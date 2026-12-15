//! Shared build configuration resolution for devcontainer Dockerfile builds.

use anyhow::Result;
use deacon_core::config::DevContainerConfig;
use deacon_core::errors::{ConfigError, DeaconError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::debug;

/// Build configuration resolved from a devcontainer configuration.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedBuildConfig {
    pub dockerfile: String,
    pub dockerfile_path: PathBuf,
    pub context: String,
    pub context_folder: PathBuf,
    pub target: Option<String>,
    /// `build.args` — each entry becomes one `--build-arg K=V` pair.
    pub build_args: HashMap<String, String>,
    /// `build.options` — Docker CLI build options passed through to the builder
    /// verbatim, as discrete argv elements (never a shell line). Spec:
    /// "an array of Docker image build options that should be passed to the
    /// build command when building a Dockerfile".
    pub options: Vec<String>,
}

/// Resolve a devcontainer Dockerfile build configuration.
///
/// Dev Container `dockerFile` and `build.dockerfile` paths are resolved
/// relative to the directory containing the active config file. The build
/// context is also interpreted relative to that config directory by callers.
pub(crate) fn resolve_devcontainer_build_config(
    config: &DevContainerConfig,
    config_path: &Path,
) -> Result<Option<ResolvedBuildConfig>> {
    if config.image.is_some() {
        return Ok(None);
    }

    let config_folder = config_path.parent().unwrap_or_else(|| Path::new("."));
    let mut context = ".".to_string();
    let mut target = None;
    let mut build_args = HashMap::new();
    let mut options: Vec<String> = Vec::new();

    let build_dockerfile = if let Some(build_value) = &config.build {
        let build_obj = build_value.as_object().ok_or_else(|| {
            DeaconError::Config(ConfigError::Validation {
                message: "build field must be an object".to_string(),
            })
        })?;

        if let Some(build_context) = build_obj.get("context").and_then(|v| v.as_str()) {
            context = build_context.to_string();
        }

        if let Some(build_target) = build_obj.get("target").and_then(|v| v.as_str()) {
            target = Some(build_target.to_string());
        }

        // `build.options` is an ARRAY of Docker CLI build options, not a map of
        // build args. It is a modelled field, so a wrong shape is the
        // developer's mistake and fails fast rather than being dropped (#492).
        if let Some(options_value) = build_obj.get("options") {
            let entries = options_value.as_array().ok_or_else(|| {
                DeaconError::Config(ConfigError::Validation {
                    message: "build.options must be an array of Docker build options".to_string(),
                })
            })?;
            for entry in entries {
                let option = entry.as_str().ok_or_else(|| {
                    DeaconError::Config(ConfigError::Validation {
                        message: format!("build.options entries must be strings, found {}", entry),
                    })
                })?;
                options.push(option.to_string());
            }
        }

        if let Some(args_obj) = build_obj.get("args").and_then(|v| v.as_object()) {
            insert_stringified_values(&mut build_args, args_obj);
        }

        build_obj
            .get("dockerfile")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    } else {
        None
    };

    let dockerfile = config.dockerfile.clone().or(build_dockerfile);

    match dockerfile {
        Some(dockerfile) => {
            let dockerfile_path = config_folder.join(&dockerfile);
            if !dockerfile_path.exists() {
                return Err(DeaconError::Config(ConfigError::NotFound {
                    path: dockerfile_path.to_string_lossy().to_string(),
                })
                .into());
            }

            Ok(Some(ResolvedBuildConfig {
                dockerfile,
                dockerfile_path,
                context,
                context_folder: config_folder.to_path_buf(),
                target,
                build_args,
                options,
            }))
        }
        None if config.build.is_some() => Err(DeaconError::Config(ConfigError::Validation {
            message: "build.dockerfile is required when using build object".to_string(),
        })
        .into()),
        None => Ok(None),
    }
}

/// Resolve the external base image a Dockerfile's target stage ultimately
/// derives from — the reference's `findBaseImage`, via
/// [`deacon_core::dockerfile_utils::resolve_base_image`]. Returns `None` when the
/// base cannot be statically determined (`FROM scratch`, an unresolved `ARG`, a
/// `target` that names no stage, or no `FROM` at all).
///
/// Used by `read-configuration --include-merged-configuration` to locate the
/// image whose `devcontainer.metadata` label seeds `mergedConfiguration` for
/// Dockerfile-based configs — matching the reference CLI, which reads the base
/// image's baked-in metadata (e.g. `mcr.microsoft.com/devcontainers/base`'s
/// `git` customizations) even before the image is built.
///
/// `global_buildx_args` are BuildKit's platform args
/// ([`deacon_core::build_platform`]), which the reference passes here too: a
/// `FROM base-${TARGETARCH}` names no stage without them (#812). This used to be a
/// second, line-oriented resolver of its own that could not see them, nor
/// in-stage `ARG`s or `${var:-word}` expressions.
pub(crate) fn resolve_dockerfile_base_image(
    content: &str,
    build_args: &HashMap<String, String>,
    target: Option<&str>,
    global_buildx_args: &HashMap<String, String>,
) -> Option<String> {
    deacon_core::dockerfile_utils::resolve_base_image(
        content,
        build_args,
        target,
        global_buildx_args,
    )
}

/// [`resolve_dockerfile_base_image`] with BuildKit's platform args read from
/// `runtime`'s engine (#812). `read-configuration` has no `--platform`, so the
/// target is the engine's own platform, as the reference's is.
///
/// The lookup is best-effort like the rest of `read-configuration`'s base-image
/// metadata: an engine that cannot report its platform cannot be inspected for a
/// `devcontainer.metadata` label either, so it yields `None` — logged, never
/// resolved with a platform invented from the host.
pub(crate) async fn resolve_dockerfile_base_image_on_engine(
    runtime: &deacon_core::docker::CliRuntime,
    content: &str,
    build_args: &HashMap<String, String>,
    target: Option<&str>,
) -> Option<String> {
    match deacon_core::build_platform::resolve_global_buildx_args(runtime, None).await {
        Ok(global_buildx_args) => {
            resolve_dockerfile_base_image(content, build_args, target, &global_buildx_args)
        }
        Err(e) => {
            debug!(
                error = %e,
                "Could not read the engine's build platform; the Dockerfile's base image \
                 contributes no metadata"
            );
            None
        }
    }
}

fn insert_stringified_values(
    options: &mut HashMap<String, String>,
    values: &serde_json::Map<String, serde_json::Value>,
) {
    for (key, value) in values {
        let val_str = value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string());
        options.insert(key.clone(), val_str);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn resolves_top_level_dockerfile_relative_to_config_file() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
        std::fs::write(temp_dir.path().join("Dockerfile"), "FROM busybox:1.36\n").unwrap();
        let config_path = config_dir.join("devcontainer.json");

        let mut config = DevContainerConfig::default();
        config.dockerfile = Some("Dockerfile".to_string());

        let resolved = resolve_devcontainer_build_config(&config, &config_path)
            .unwrap()
            .unwrap();

        assert_eq!(resolved.dockerfile, "Dockerfile");
        assert_eq!(resolved.dockerfile_path, config_dir.join("Dockerfile"));
        assert_eq!(resolved.context_folder, config_dir);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn resolves_build_object_fields() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("Containerfile"), "FROM alpine:3.19\n").unwrap();
        let config_path = config_dir.join("devcontainer.json");

        let mut config = DevContainerConfig::default();
        config.build = Some(serde_json::json!({
            "dockerfile": "Containerfile",
            "context": "..",
            "target": "dev",
            "args": { "FOO": "bar" },
            "options": [ "--label", "x=y" ]
        }));

        let resolved = resolve_devcontainer_build_config(&config, &config_path)
            .unwrap()
            .unwrap();

        assert_eq!(resolved.dockerfile_path, config_dir.join("Containerfile"));
        assert_eq!(resolved.context, "..");
        assert_eq!(resolved.target, Some("dev".to_string()));
        assert_eq!(resolved.build_args.get("FOO"), Some(&"bar".to_string()));
        // Preserved in authored order, as discrete argv elements.
        assert_eq!(resolved.options, vec!["--label", "x=y"]);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn rejects_non_array_build_options() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
        let config_path = config_dir.join("devcontainer.json");

        let mut config = DevContainerConfig::default();
        config.build = Some(serde_json::json!({
            "dockerfile": "Dockerfile",
            "options": { "BUILDKIT_INLINE_CACHE": "1" }
        }));

        let err = resolve_devcontainer_build_config(&config, &config_path).unwrap_err();
        assert!(
            err.to_string().contains("build.options must be an array"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn base_image_follows_multistage_and_arg_default() {
        // Mirrors the dockerfile-build parity fixture:
        // target `dev` FROMs `base`, which FROMs an ARG-parameterized external image.
        let content = "\
ARG VARIANT=bookworm
FROM mcr.microsoft.com/devcontainers/base:${VARIANT} AS base
ARG NODE_VERSION=20
RUN echo hi
FROM base AS dev
RUN echo dev
";
        let base =
            resolve_dockerfile_base_image(content, &HashMap::new(), Some("dev"), &HashMap::new());
        assert_eq!(
            base.as_deref(),
            Some("mcr.microsoft.com/devcontainers/base:bookworm")
        );
    }

    #[test]
    fn base_image_build_arg_overrides_default() {
        let content = "ARG VARIANT=bookworm\nFROM debian:${VARIANT}\n";
        let mut args = HashMap::new();
        args.insert("VARIANT".to_string(), "bullseye".to_string());
        assert_eq!(
            resolve_dockerfile_base_image(content, &args, None, &HashMap::new()).as_deref(),
            Some("debian:bullseye")
        );
    }

    #[test]
    fn base_image_defaults_to_last_stage_without_target() {
        let content = "FROM alpine:3.19 AS build\nFROM ubuntu:22.04 AS run\n";
        assert_eq!(
            resolve_dockerfile_base_image(content, &HashMap::new(), None, &HashMap::new())
                .as_deref(),
            Some("ubuntu:22.04")
        );
    }

    #[test]
    fn base_image_scratch_and_empty_are_none() {
        assert_eq!(
            resolve_dockerfile_base_image("FROM scratch\n", &HashMap::new(), None, &HashMap::new()),
            None
        );
        assert_eq!(
            resolve_dockerfile_base_image("RUN echo hi\n", &HashMap::new(), None, &HashMap::new()),
            None
        );
    }
}

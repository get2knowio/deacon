//! Shared build configuration resolution for devcontainer Dockerfile builds.

use anyhow::Result;
use deacon_core::config::DevContainerConfig;
use deacon_core::errors::{ConfigError, DeaconError};
use deacon_core::strict::Strictness;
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
    /// `build.cacheFrom` — a string or an array of strings — in authored order.
    /// The reference passes each after the CLI's `--cache-from`s, and none at
    /// all with `--no-cache` (`singleContainer.ts:217-231`, #949).
    pub cache_from: Vec<String>,
    /// Set when the configuration named no build context AND the default this
    /// resolved to — the Dockerfile's directory — is not the configuration's own
    /// directory: the one case where deacon's choice differs from the spec
    /// text's `"."`. Carries the warning [`Self::warn_on_defaulted_context`]
    /// emits; `None` whenever an explicit context was given or the two
    /// directories coincide.
    pub defaulted_context_warning: Option<String>,
}

impl ResolvedBuildConfig {
    /// Emit [`Self::defaulted_context_warning`], if any, on stderr (tracing
    /// `warn`). Called by the subcommands that BUILD (`build`, `up`), not by
    /// `read-configuration`, which only reads the Dockerfile.
    pub(crate) fn warn_on_defaulted_context(&self) {
        if let Some(message) = &self.defaulted_context_warning {
            tracing::warn!("{}", message);
        }
    }
}

/// Resolve a devcontainer Dockerfile build configuration.
///
/// Dev Container `dockerFile` and `build.dockerfile` paths are resolved
/// relative to the directory containing the active config file. An explicit
/// build context (`build.context`, or the legacy top-level `context` beside a
/// legacy `dockerFile`) is interpreted relative to that config directory too;
/// `context_folder.join(context)` is the directory the build runs from.
///
/// **An unset context defaults to the DOCKERFILE's directory** — the reference
/// CLI's default (`getDockerContextPath`: `context ? resolve(configDir, context)
/// : dirname(dockerfilePath)`), chosen by the owner on 2026-12-15 over the spec
/// text's `"."` (`devcontainerjson-reference.md:42`). The two only differ when
/// the Dockerfile is not beside `devcontainer.json`, e.g.
/// `"dockerfile": "../app.Dockerfile"` from `.devcontainer/<name>/`; real
/// configurations (withastro/astro) `COPY` files that sit beside such a
/// Dockerfile and build only under the reference's default. When they differ,
/// [`ResolvedBuildConfig::defaulted_context_warning`] names both directories so
/// the difference from the spec is visible. There is no probing: the default is
/// one directory, chosen from the configuration alone.
///
/// A configuration that also sets `image` is still a Dockerfile configuration
/// when it names a Dockerfile: the reference's `isDockerFileConfig` (#1034).
pub(crate) fn resolve_devcontainer_build_config(
    config: &DevContainerConfig,
    config_path: &Path,
    strictness: Strictness,
) -> Result<Option<ResolvedBuildConfig>> {
    if config.image.is_some() && !config.is_dockerfile_config() {
        return Ok(None);
    }

    let config_folder = config_path.parent().unwrap_or_else(|| Path::new("."));
    // `None` until the configuration names a context; the default is derived
    // from the Dockerfile below, once it is known.
    let mut context: Option<String> = None;
    let mut target = None;
    let mut build_args = HashMap::new();
    let mut options: Vec<String> = Vec::new();
    let mut cache_from: Vec<String> = Vec::new();

    let build_dockerfile = if let Some(build_value) = &config.build {
        let build_obj = build_value.as_object().ok_or_else(|| {
            DeaconError::Config(ConfigError::Validation {
                message: "build field must be an object".to_string(),
            })
        })?;

        if let Some(build_context) = build_obj.get("context").and_then(|v| v.as_str()) {
            context = Some(build_context.to_string());
        }

        if let Some(build_target) = build_obj.get("target").and_then(|v| v.as_str()) {
            target = Some(build_target.to_string());
        }

        // `build.options` is an ARRAY of Docker CLI build options, not a map of
        // build args. It is a modelled field, so a wrong shape is the
        // developer's mistake and fails fast rather than being dropped (#492).
        //
        // `null` and `""` are the exception (#1037): the reference spreads the
        // value into the argv (`userArgs(config.build?.options)`,
        // `src/spec-node/singleContainer.ts:242`; `userArgs`,
        // `src/spec-shutdown/dockerUtils.ts:345`), so both contribute nothing and
        // the build runs as if `options` were absent. Default mode does the same
        // with one warning; strict mode refuses them, because the spec types the
        // property as an array (`parity/spec/c95ffeed/devcontainerjson-reference.md:44`,
        // `devContainer.base.schema.json:637-643`). Every other wrong shape fails
        // on both sides already.
        let options_value = build_obj
            .get("options")
            .filter(|value| !(value.is_null() || value.as_str() == Some("")));
        if let Some(empty) = build_obj
            .get("options")
            .filter(|value| value.is_null() || value.as_str() == Some(""))
        {
            let problem = format!(
                "{}: `build.options` is {empty}; it must be an array of Docker build options",
                config_path.display()
            );
            strictness
                .tolerate(format!(
                    "{problem} (treated as no options, as the reference CLI does)"
                ))
                .map_err(|_| {
                    DeaconError::Config(ConfigError::Validation {
                        message: deacon_core::strict::StrictViolation { message: problem }
                            .to_string(),
                    })
                })?;
        }
        if let Some(options_value) = options_value {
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

        // `build.cacheFrom`: `typeof configCacheFrom === 'string' ? (configCacheFrom
        // ? [configCacheFrom] : []) : configCacheFrom || []` (`singleContainer.ts:225`).
        // The schema types it `string | string[]`
        // (`devContainer.base.schema.json`); a non-string entry is skipped.
        match build_obj.get("cacheFrom") {
            Some(serde_json::Value::String(single)) if !single.is_empty() => {
                cache_from.push(single.clone());
            }
            Some(serde_json::Value::Array(entries)) => {
                cache_from.extend(
                    entries
                        .iter()
                        .filter_map(|e| e.as_str())
                        .map(str::to_string),
                );
            }
            _ => {}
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

    // The legacy shape pairs a top-level `dockerFile` with a top-level `context`
    // (unmodeled, so it rides `extra`). The reference reads THAT context when
    // `dockerFile` is present; a `build.context` beside a legacy `dockerFile` is
    // still honored after it, as deacon always has.
    if config.dockerfile.is_some() {
        if let Some(legacy_context) = config.extra.get("context").and_then(|v| v.as_str()) {
            context = Some(legacy_context.to_string());
        }
    }

    let dockerfile = config.dockerfile.clone().or(build_dockerfile);

    match dockerfile {
        Some(dockerfile) => {
            let dockerfile_path = config_folder.join(&dockerfile);
            if !dockerfile_path.exists() {
                return Err(DeaconError::Config(ConfigError::DockerfileNotFound {
                    path: dockerfile_path.to_string_lossy().to_string(),
                })
                .into());
            }

            let (context, defaulted_context_warning) = match context {
                Some(explicit) => (explicit, None),
                None => default_context(config_folder, &dockerfile),
            };

            Ok(Some(ResolvedBuildConfig {
                dockerfile,
                dockerfile_path,
                context,
                context_folder: config_folder.to_path_buf(),
                target,
                build_args,
                options,
                cache_from,
                defaulted_context_warning,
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
/// base cannot be statically determined (an `ARG` that resolved to nothing, a
/// `target` that names no stage, or no `FROM` at all). `FROM scratch` answers
/// `scratch`, as the reference's does (#916).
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

/// The build context for a configuration that names none: the Dockerfile's own
/// directory, as a path relative to `config_folder` (`"."` when the Dockerfile
/// sits beside `devcontainer.json`), plus the warning to emit when that is not
/// the configuration's directory. See [`resolve_devcontainer_build_config`].
fn default_context(config_folder: &Path, dockerfile: &str) -> (String, Option<String>) {
    let dockerfile_dir = Path::new(dockerfile)
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let context = dockerfile_dir.to_string_lossy().into_owned();

    // Compared lexically, after collapsing `.`/`..`, which is how the reference
    // resolves both paths (`path.posix.resolve`): `sub/../Dockerfile` is beside
    // the configuration, `../Dockerfile` is not.
    let config_dir = deacon_core::workspace::absolutize(config_folder);
    let context_dir = deacon_core::workspace::absolutize(&config_folder.join(dockerfile_dir));
    let warning = (context_dir != config_dir).then(|| {
        format!(
            "No build.context is set, so the Docker build context is the Dockerfile's \
             directory '{}', not the directory of devcontainer.json '{}' (the spec's \
             \".\" default). deacon follows the reference CLI here; set \"build.context\" \
             explicitly (e.g. \"{}\") to make the choice independent of either tool.",
            context_dir.display(),
            config_dir.display(),
            context.replace('\\', "/"),
        )
    });
    (context, warning)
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

        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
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

        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();

        assert_eq!(resolved.dockerfile_path, config_dir.join("Containerfile"));
        assert_eq!(resolved.context, "..");
        assert_eq!(resolved.target, Some("dev".to_string()));
        assert_eq!(resolved.build_args.get("FOO"), Some(&"bar".to_string()));
        // Preserved in authored order, as discrete argv elements.
        assert_eq!(resolved.options, vec!["--label", "x=y"]);
    }

    /// The astro shape: `.devcontainer/minimal/devcontainer.json` naming
    /// `../app.Dockerfile`, which `COPY`s a file beside itself.
    fn nested_config(
        build: Option<serde_json::Value>,
    ) -> (tempfile::TempDir, PathBuf, DevContainerConfig) {
        let temp_dir = tempfile::tempdir().unwrap();
        let dc = temp_dir.path().join(".devcontainer");
        let minimal = dc.join("minimal");
        std::fs::create_dir_all(&minimal).unwrap();
        std::fs::write(
            dc.join("app.Dockerfile"),
            "FROM alpine:3.19\nCOPY marker.txt /\n",
        )
        .unwrap();
        std::fs::write(minimal.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
        let config_path = minimal.join("devcontainer.json");
        let config = DevContainerConfig {
            build,
            ..DevContainerConfig::default()
        };
        (temp_dir, config_path, config)
    }

    fn context_dir(resolved: &ResolvedBuildConfig) -> PathBuf {
        deacon_core::workspace::absolutize(&resolved.context_folder.join(&resolved.context))
    }

    #[test]
    fn unset_context_defaults_to_the_dockerfile_directory_with_a_warning() {
        let (temp, config_path, config) = nested_config(Some(
            serde_json::json!({ "dockerfile": "../app.Dockerfile" }),
        ));
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();
        let dc = deacon_core::workspace::absolutize(&temp.path().join(".devcontainer"));
        assert_eq!(resolved.context, "..");
        assert_eq!(context_dir(&resolved), dc);

        let warning = resolved
            .defaulted_context_warning
            .as_deref()
            .expect("the Dockerfile's directory differs from the config's: warn");
        assert!(warning.contains(&dc.display().to_string()), "{warning}");
        assert!(
            warning.contains(&config_path.parent().unwrap().display().to_string()),
            "names the configuration's directory too: {warning}"
        );
        assert!(warning.contains("build.context"), "{warning}");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn legacy_dockerfile_without_context_defaults_to_its_directory() {
        let (temp, config_path, mut config) = nested_config(None);
        config.dockerfile = Some("../app.Dockerfile".to_string());
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();
        assert_eq!(
            context_dir(&resolved),
            deacon_core::workspace::absolutize(&temp.path().join(".devcontainer"))
        );
        assert!(resolved.defaulted_context_warning.is_some());
    }

    #[test]
    fn dockerfile_beside_the_config_defaults_to_dot_without_a_warning() {
        for dockerfile in ["Dockerfile", "./Dockerfile", "sub/../Dockerfile"] {
            let (_temp, config_path, config) =
                nested_config(Some(serde_json::json!({ "dockerfile": dockerfile })));
            std::fs::create_dir_all(config_path.parent().unwrap().join("sub")).unwrap();
            let resolved =
                resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                    .unwrap()
                    .unwrap();
            assert_eq!(
                context_dir(&resolved),
                deacon_core::workspace::absolutize(config_path.parent().unwrap()),
                "{dockerfile}"
            );
            assert_eq!(resolved.defaulted_context_warning, None, "{dockerfile}");
        }
        let (_temp, config_path, config) =
            nested_config(Some(serde_json::json!({ "dockerfile": "Dockerfile" })));
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();
        assert_eq!(resolved.context, ".");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn explicit_context_wins_over_the_default_and_never_warns() {
        // `build.context` on the build shape.
        let (_temp, config_path, config) = nested_config(Some(serde_json::json!({
            "dockerfile": "../app.Dockerfile",
            "context": "."
        })));
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();
        assert_eq!(resolved.context, ".");
        assert_eq!(resolved.defaulted_context_warning, None);

        // The legacy top-level `context` beside a legacy `dockerFile`.
        let (temp, config_path, mut config) = nested_config(None);
        config.dockerfile = Some("../app.Dockerfile".to_string());
        config
            .extra
            .insert("context".to_string(), serde_json::json!("../.."));
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .unwrap();
        assert_eq!(resolved.context, "../..");
        assert_eq!(
            context_dir(&resolved),
            deacon_core::workspace::absolutize(temp.path())
        );
        assert_eq!(resolved.defaulted_context_warning, None);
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

        let err = resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
            .unwrap_err();
        assert!(
            err.to_string().contains("build.options must be an array"),
            "unexpected error: {err}"
        );
    }

    /// #1037: `"options": null` / `""` build as if `options` were absent, as the
    /// reference's `userArgs` spread does; strict mode refuses them (the spec
    /// types the property as an array). Every other wrong shape fails in both.
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn null_or_empty_build_options_are_no_options_by_default() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
        let config_path = config_dir.join("devcontainer.json");

        for options in [serde_json::Value::Null, serde_json::json!("")] {
            let mut config = DevContainerConfig::default();
            config.build = Some(serde_json::json!({
                "dockerfile": "Dockerfile",
                "options": options.clone(),
            }));
            let resolved =
                resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                    .unwrap_or_else(|e| panic!("{options}: {e}"))
                    .unwrap();
            assert!(resolved.options.is_empty(), "{options}");

            let err = resolve_devcontainer_build_config(&config, &config_path, Strictness::Strict)
                .unwrap_err();
            assert!(
                err.to_string().contains("`build.options` is")
                    && err
                        .to_string()
                        .contains("rejected because strict mode is on"),
                "{options}: {err}"
            );
        }

        for options in [
            serde_json::json!("x"),
            serde_json::json!([1]),
            serde_json::json!({}),
        ] {
            for strictness in [Strictness::Reference, Strictness::Strict] {
                let mut config = DevContainerConfig::default();
                config.build = Some(serde_json::json!({
                    "dockerfile": "Dockerfile",
                    "options": options.clone(),
                }));
                assert!(
                    resolve_devcontainer_build_config(&config, &config_path, strictness).is_err(),
                    "{options} must still fail"
                );
            }
        }
    }

    /// #1034: `image` beside `build.dockerfile` is a Dockerfile configuration
    /// (the reference's `isDockerFileConfig`), so the Dockerfile is resolved.
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn image_beside_build_dockerfile_resolves_the_dockerfile() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
        let config_path = config_dir.join("devcontainer.json");

        let mut config = DevContainerConfig::default();
        config.image = Some("alpine:3.19".to_string());
        config.build = Some(serde_json::json!({ "dockerfile": "Dockerfile" }));
        let resolved =
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .expect("a Dockerfile configuration");
        assert_eq!(resolved.dockerfile_path, config_dir.join("Dockerfile"));

        // An image configuration still resolves to no Dockerfile build.
        let mut config = DevContainerConfig::default();
        config.image = Some("alpine:3.19".to_string());
        assert!(
            resolve_devcontainer_build_config(&config, &config_path, Strictness::Reference)
                .unwrap()
                .is_none()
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
    fn base_image_scratch_is_reported_and_none_is_none() {
        assert_eq!(
            resolve_dockerfile_base_image("FROM scratch\n", &HashMap::new(), None, &HashMap::new())
                .as_deref(),
            Some("scratch")
        );
        assert_eq!(
            resolve_dockerfile_base_image("RUN echo hi\n", &HashMap::new(), None, &HashMap::new()),
            None
        );
    }
}

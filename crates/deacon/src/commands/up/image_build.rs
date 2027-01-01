//! Docker image building from Dockerfile configuration.
//!
//! This module contains:
//! - `BuildConfig` - Build configuration extracted from DevContainerConfig
//! - `extract_build_config_from_devcontainer` - Extract build config from devcontainer.json
//! - `build_image_from_config` - Build Docker image from build configuration

use crate::commands::shared::build_resolution::resolve_devcontainer_build_config;
use anyhow::{Context, Result};
use deacon_core::build::BuildOptions;
use deacon_core::config::DevContainerConfig;
use deacon_core::errors::{DeaconError, DockerError};
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::{debug, info, instrument};

/// Build configuration extracted from DevContainerConfig
#[derive(Debug, Clone)]
pub(crate) struct BuildConfig {
    pub dockerfile: String,
    pub context: String,
    pub context_folder: PathBuf,
    pub target: Option<String>,
    /// `build.args` — one `--build-arg K=V` pair each.
    pub build_args: HashMap<String, String>,
    /// `build.options` — Docker CLI build options, forwarded verbatim as
    /// discrete argv elements (#492).
    pub options: Vec<String>,
    /// `build.cacheFrom`, in authored order (#949).
    pub cache_from: Vec<String>,
}

impl BuildConfig {
    /// The build options this Dockerfile configuration's build runs with (#949):
    /// the CLI's `--cache-from`s followed by `build.cacheFrom`, and `--pull` beside
    /// `--no-cache`. The reference (`singleContainer.ts:217-231`) adds `--pull`
    /// when BuildKit runs the build or no Feature stage is built; the one build
    /// that is neither, the classic Feature build, never emits it
    /// (`classic_feature_build_option_args`). `to_docker_args` drops every
    /// `--cache-from` under `--no-cache`.
    pub(crate) fn dockerfile_build_options(&self, base: &BuildOptions) -> BuildOptions {
        let mut options = base.clone();
        options.cache_from.extend(self.cache_from.iter().cloned());
        options.pull = true;
        options
    }
}

/// Extract build configuration from DevContainerConfig.build object
pub(crate) fn extract_build_config_from_devcontainer(
    config: &DevContainerConfig,
    config_path: &std::path::Path,
    strictness: deacon_core::strict::Strictness,
) -> Result<Option<BuildConfig>> {
    let resolved = match resolve_devcontainer_build_config(config, config_path, strictness)? {
        Some(resolved) => resolved,
        None => return Ok(None),
    };
    resolved.warn_on_defaulted_context();

    let dockerfile = resolved
        .dockerfile_path
        .to_str()
        .ok_or_else(|| {
            DeaconError::Docker(DockerError::CLIError("Invalid dockerfile path".to_string()))
        })?
        .to_string();

    Ok(Some(BuildConfig {
        dockerfile,
        context: resolved.context,
        context_folder: resolved.context_folder,
        target: resolved.target,
        build_args: resolved.build_args,
        options: resolved.options,
        cache_from: resolved.cache_from,
    }))
}

/// Build Docker image from build configuration
///
/// # Arguments
///
/// * `build_config` - Build configuration extracted from devcontainer.json
/// * `build_options` - Build options containing cache and buildx settings
///
/// When `build_options.is_default()` is true, no extra arguments are added,
/// preserving existing behavior. When cache-from/cache-to/builder options
/// are set, they are passed to the docker build command via `to_docker_args()`.
#[instrument(skip(build_config, build_options, image_labels, cli))]
pub(crate) async fn build_image_from_config(
    build_config: &BuildConfig,
    build_options: &BuildOptions,
    image_labels: &[String],
    cli: &deacon_core::docker::CliRuntime,
) -> Result<String> {
    debug!(
        "Building image from Dockerfile: {}",
        build_config.dockerfile
    );

    // Log cache configuration before build starts (per research.md Decision 2).
    // Docker/BuildKit handles cache failures gracefully; we inform users of the configuration.
    if !build_options.cache_from.is_empty() {
        info!(
            cache_from = ?build_options.cache_from,
            "Using cache source(s) for build"
        );
    }
    if let Some(cache_to) = &build_options.cache_to {
        info!(
            cache_to = %cache_to,
            "Exporting build cache to destination"
        );
    }

    // Resolve context path relative to the directory containing devcontainer.json
    // This handles ".." and other relative paths correctly
    let context_path = build_config
        .context_folder
        .join(&build_config.context)
        .canonicalize()
        .context("Failed to resolve build context path")?;

    // Prepare docker build arguments
    let mut build_args = vec!["build".to_string()];

    // Add dockerfile (already a full path from extract_build_config_from_devcontainer)
    build_args.push("-f".to_string());
    build_args.push(build_config.dockerfile.clone());

    // Add build options (no-cache, cache-from, cache-to, builder) if any are set
    // When is_default() is true, to_docker_args() returns an empty vec, preserving existing behavior
    let cache_args = build_options.to_docker_args();
    if !cache_args.is_empty() {
        debug!("Adding build options: {:?}", cache_args);
        build_args.extend(cache_args);
    }

    // Add target
    if let Some(target) = &build_config.target {
        build_args.push("--target".to_string());
        build_args.push(target.clone());
    }

    // Add build args from config
    for (key, value) in &build_config.build_args {
        build_args.push("--build-arg".to_string());
        build_args.push(format!("{}={}", key, value));
    }

    // Add `build.options` verbatim, right after the build args — the position
    // and the pass-through semantics the reference CLI uses (measured at
    // 0.87.0: `options?.length && argv.push(...options)`; no filtering). Each
    // entry is its own argv element, never concatenated into a shell line.
    if !build_config.options.is_empty() {
        debug!("Adding config build.options: {:?}", build_config.options);
        build_args.extend(build_config.options.iter().cloned());
    }

    // deacon's own labels for the image (`org.deacon.localFolder`), after
    // `build.options` so they are the last word on their keys.
    for label in image_labels {
        build_args.push("--label".to_string());
        build_args.push(label.clone());
    }

    // Retrieve the image ID via `--iidfile` instead of `docker build -q`
    // stdout scraping. Dropping `-q` lets BuildKit progress stream to stderr
    // (rendered by the build-output UI); the digest still arrives reliably via
    // the file the daemon writes. The temp file must outlive the build call.
    let iidfile = tempfile::NamedTempFile::new().context("Failed to create image ID temp file")?;
    build_args.push("--iidfile".to_string());
    build_args.push(iidfile.path().display().to_string());

    // Finally add build context (must be last)
    build_args.push(
        context_path
            .to_str()
            .ok_or_else(|| {
                DeaconError::Docker(DockerError::CLIError("Invalid context path".to_string()))
            })?
            .to_string(),
    );

    let runtime_path = cli.runtime_path();
    debug!("Build command: {} {}", runtime_path, build_args.join(" "));

    // Execute the build with retry-on-transient (network blips, 429,
    // 5xx from registry). Terminal failures (Dockerfile syntax, RUN failure,
    // 401/403) fail on the first attempt — see classifier in
    // deacon_core::docker_retry.
    // Render build output per the resolved mode. No features are installed in
    // this base-Dockerfile pass, so no feature ids to register.
    let renderer = crate::ui::build_render::BuildRenderer::for_mode(
        build_options.output_mode,
        Vec::<&str>::new(),
    );
    let build_result = deacon_core::docker_retry::run_build_with_retry(
        std::path::Path::new(runtime_path),
        cli.global_args(),
        &build_args,
        crate::ui::build_render::io_for(&renderer),
    )
    .await;
    if let Some(r) = &renderer {
        r.finish(build_result.is_ok());
    }
    build_result.context("image build failed")?;

    let image_id = tokio::fs::read_to_string(iidfile.path())
        .await
        .context("Build succeeded but the image ID file could not be read")?
        .trim()
        .to_string();
    if image_id.is_empty() {
        return Err(DeaconError::Docker(DockerError::CLIError(
            "Build succeeded but wrote an empty image ID file".to_string(),
        ))
        .into());
    }
    debug!("Built image with ID: {}", image_id);

    // The `--iidfile` digest is a bare `sha256:<digest>` image ID. Returning
    // that as the resolved `config.image` works for `docker create`, but when
    // features are layered on top the generated `FROM ${base}` makes BuildKit
    // treat a bare digest as a `docker.io/library/sha256:...` repository
    // (pull access denied / 404). Tag the freshly-built image with a real,
    // deterministic `repo:tag` so any downstream `FROM` resolves to the local
    // image — mirroring `deacon build`'s `deacon-build:<hash>` base tag. The
    // digest is content-addressed, so the derived tag is stable across rebuilds.
    let tag = derive_local_build_tag(&image_id);
    tag_built_image(cli, &image_id, &tag).await?;
    debug!("Tagged built image {} as {}", image_id, tag);

    Ok(tag)
}

/// Derive a deterministic, BuildKit-`FROM`-safe `repo:tag` from a bare image
/// digest. `docker build -q` yields `sha256:<64hex>`; a bare digest used as a
/// `FROM` is resolved as a remote `docker.io/library/...` repo (404), so reuse
/// the digest's leading hex (content-addressed → stable) as the tag suffix.
fn derive_local_build_tag(image_id: &str) -> String {
    let stripped = image_id.strip_prefix("sha256:").unwrap_or(image_id);
    let short = &stripped[..stripped.len().min(12)];
    format!("deacon-build:{}", short)
}

/// Apply `tag` to the locally-built image `image_id` (`<runtime> tag`).
async fn tag_built_image(
    cli: &deacon_core::docker::CliRuntime,
    image_id: &str,
    tag: &str,
) -> Result<()> {
    let runtime_path = cli.runtime_path();
    let output = cli
        .command()
        .args(["tag", image_id, tag])
        .output()
        .await
        .with_context(|| format!("Failed to run '{} tag {} {}'", runtime_path, image_id, tag))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DeaconError::Docker(DockerError::CLIError(format!(
            "Failed to tag built image '{}' as '{}': {}",
            image_id,
            tag,
            stderr.trim()
        )))
        .into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_local_build_tag_from_digest_is_real_repo_tag() {
        // A bare `sha256:` digest used as a `FROM` 404s in BuildKit; the derived
        // tag must be a real `repo:tag` with no `sha256:` prefix.
        let tag = derive_local_build_tag(
            "sha256:f621c4937bcb40b86157263eb8c14c45ca0b4c273747da4a57bc301f895d398b",
        );
        assert_eq!(tag, "deacon-build:f621c4937bcb");
        assert!(!tag.contains("sha256:"));
        // Deterministic: same digest → same tag (content-addressed).
        assert_eq!(
            tag,
            derive_local_build_tag(
                "sha256:f621c4937bcb40b86157263eb8c14c45ca0b4c273747da4a57bc301f895d398b"
            )
        );
    }

    #[test]
    fn derive_local_build_tag_without_sha256_prefix() {
        // Defensive: a non-`sha256:` id still yields a valid-looking tag.
        assert_eq!(
            derive_local_build_tag("abcdef123456"),
            "deacon-build:abcdef123456"
        );
        assert_eq!(derive_local_build_tag("short"), "deacon-build:short");
    }
}

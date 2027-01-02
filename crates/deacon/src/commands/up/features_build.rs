//! Feature image building, on BuildKit or, as the reference falls back to, the
//! classic builder with the Feature content staged as an image (#783).
//!
//! This module contains:
//! - `FeatureBuildOutput` - Output from feature image building
//! - `build_image_with_features` - Build extended image from a base `image:` reference
//! - `build_image_with_features_from_dockerfile` - Build extended image when the
//!   base is a user-authored Dockerfile + context directory (compose `build:` shape)
//! - `prepare_feature_layer` - Resolve/stage Features and emit the install stage
//!   WITHOUT building, so a caller can fold it into a build it drives itself
//!   (`deacon build`'s single-invocation path)
//! - `copy_dir_all` - Recursive directory copy helper

use crate::commands::shared::feature_resolver::{
    FEATURE_FETCH_CONCURRENCY, direct_tarball_install_key, direct_tarball_placeholder_ref,
    direct_tarball_uri_of_install_key, github_release_install_key, github_release_placeholder_ref,
    is_github_release_install_key,
};
use crate::commands::shared::lockfile::{LockfilePolicy, resolve_lockfile_pins};
use anyhow::{Context, Result};
use deacon_core::build::BuildOptions;
use deacon_core::config::DevContainerConfig;
use deacon_core::container::ContainerIdentity;
use deacon_core::control_manifest::ControlManifestSource;
use deacon_core::dockerfile_generator::{
    DockerfileConfig, DockerfileGenerator, FeatureInstallEnv, HOST_CA_BUILD_CONTEXT,
    HOST_CA_MOUNT_TARGET, cache_to_values_from_argv, push_inline_cache_build_arg,
};
use deacon_core::errors::DeaconError;
use deacon_core::feature_ref::{
    RemoteFeatureSource, canonicalize_user_feature_id, classify_remote_feature_id,
};
use deacon_core::features::{
    FeatureDependencyResolver, InstallationPlan, OptionSetKey, OptionValue, OptionsForm,
    ResolvedFeature, options_from_json,
};
use deacon_core::host_ca::{CorporateCaSet, build_install_script};
use deacon_core::lockfile::{Lockfile, LockfileFeature, LockfilePins};
use deacon_core::oci::{DownloadedFeature, FeatureRef, default_fetcher};
use deacon_core::registry_parser::parse_registry_reference;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, info, instrument, warn};

/// Stage the corporate-CA bundle + install script into a build-context dir for
/// build-time host-CA injection (016, T038). The generated Dockerfile mounts
/// this dir at `/tmp/deacon-ca` and runs `install.sh`, which copies
/// `host-ca.crt` to the canonical path and updates the distro trust store.
/// Deterministic content → byte-stable layer for a given CA set (FR-017).
async fn stage_host_ca_context(temp_dir: &Path, set: &CorporateCaSet) -> Result<PathBuf> {
    let dir = temp_dir.join("deacon-ca");
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(dir.join("host-ca.crt"), set.pem_bundle.as_bytes()).await?;
    // The script reads the bundle from the build mount target (same constant the
    // generated RUN step mounts it at) and installs it to the canonical path.
    let script = build_install_script(&format!("{HOST_CA_MOUNT_TARGET}/host-ca.crt"));
    tokio::fs::write(dir.join("install.sh"), script.as_bytes()).await?;
    Ok(dir)
}

/// Output from building an image with features
#[derive(Debug, Clone)]
pub(crate) struct FeatureBuildOutput {
    /// Extended image tag with features installed
    pub image_tag: String,
    /// Combined environment variables from all features
    pub combined_env: HashMap<String, String>,
    /// Resolved features in installation order
    pub resolved_features: Vec<deacon_core::features::ResolvedFeature>,
    /// Lockfile entries for the features installed in this build.
    /// Keyed by the user-provided feature ID (as it appears in `devcontainer.json`).
    /// Empty when the config has no features.
    pub lockfile: Lockfile,
    /// The `devcontainer.metadata` value written onto the produced image, when
    /// the caller asked for one (`metadata_raw_config`). `None` when it did not,
    /// or when there was nothing to record.
    pub metadata_label: Option<String>,
    /// The persisted Compose build override the image was built with (#1080), when
    /// Compose built it; `None` on every other path.
    pub compose_build_override: Option<std::path::PathBuf>,
}

/// What a caller that wants a `devcontainer.metadata` label written onto the image
/// hands the Feature build: the configuration as authored, and the Feature
/// properties to leave out of each Feature's entry
/// ([`super::merged_config::feature_entry_omissions`]).
#[derive(Clone, Copy)]
pub(crate) struct MetadataLabelSource<'a> {
    pub raw_config: &'a DevContainerConfig,
    pub feature_omissions: &'a [&'a str],
}

/// Compute the `devcontainer.metadata` label a Feature build should write, from
/// the base image's own entries plus one per installed Feature plus the config
/// pick — the same construction every other deacon build shape uses (#436).
///
/// Returns `None` when the caller did not ask for a label, or when there is
/// nothing to record: the reference writes no label at all in that case.
///
/// `raw_config` MUST be the configuration as authored — the label travels with
/// the image, so a substituted host path would be wrong for every consumer but
/// the machine that built it (#373).
async fn compute_metadata_label(
    cli: &deacon_core::docker::CliRuntime,
    base_image_ref: Option<&str>,
    source: Option<MetadataLabelSource<'_>>,
    features: &[ResolvedFeature],
) -> Option<String> {
    let source = source?;
    let entries = crate::commands::up::merged_config::container_metadata_entries(
        cli,
        base_image_ref,
        source.raw_config,
        features,
        // Only `build` asks for an image label here (`up` stamps its container
        // instead), and `build` never omits a config property (#987).
        &[],
        source.feature_omissions,
    )
    .await;
    if entries.is_empty() {
        debug!("No devcontainer.metadata entries to record; leaving the label unset");
        return None;
    }
    match serde_json::to_string(&serde_json::Value::Array(entries)) {
        Ok(json) => Some(json),
        Err(e) => {
            warn!(error = %e, "Failed to serialize the devcontainer.metadata label; leaving it unset");
            None
        }
    }
}

/// The stage name every deacon-generated Feature-install layer ends at, and the
/// `--target` every build that carries one must ask for.
pub(crate) const FEATURE_TARGET_STAGE: &str = "dev_containers_target_stage";

/// The `LABEL devcontainer.metadata="…"` instruction for a serialized
/// `devcontainer.metadata` array, escaped as the reference's
/// `getDevcontainerMetadataLabel` escapes it (`imageMetadata.ts`, `toLabelString`):
/// a backslash before every `"`, `\` and `$`, so the Dockerfile parser hands the
/// value to the image byte for byte and expands nothing in it. `None` for an empty
/// array, where the reference writes no `LABEL` at all.
///
/// The value stays on one line, as deacon serializes it. The reference spreads the
/// entries over continuation lines, which only pads the array with spaces
/// (`[ {…}, {…} ]`); keeping deacon's spelling keeps the label byte-identical to
/// what its single-container builds pass as `--label` and to what the parity cases
/// pin.
///
/// This is how a COMPOSE-driven build records the label. The Dockerfile is the only
/// place it can travel intact: a `build.labels` value in the Compose override is
/// interpolated twice — by Compose reading the file, then by `docker buildx bake`,
/// to which Compose hands the build as JSON — so the `$${devcontainerId}` that
/// survives the first pass fails the second and the build with it. A
/// single-container build passes the label as a `--label` argv element instead,
/// which nothing interpolates.
pub(crate) fn metadata_label_instruction(label_json: &str) -> Option<String> {
    let trimmed = label_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return None;
    }
    Some(format!(
        "LABEL devcontainer.metadata=\"{}\"",
        escape_dockerfile_label_value(trimmed)
    ))
}

/// A `LABEL` value escaped as the reference's `toLabelString` escapes one: a
/// backslash before every `"`, `\` and `$`, so the Dockerfile parser hands the value
/// to the image byte for byte and expands nothing in it.
fn escape_dockerfile_label_value(raw: &str) -> String {
    let mut value = String::with_capacity(raw.len() + 16);
    for c in raw.chars() {
        if matches!(c, '"' | '\\' | '$') {
            value.push('\\');
        }
        value.push(c);
    }
    value
}

/// The `LABEL org.deacon.localFolder="…"` instruction for a `key=value` label
/// ([`ContainerIdentity::image_local_folder_label`]), for the Compose-driven builds
/// that record their labels in the Dockerfile rather than on the invocation (see
/// [`metadata_label_instruction`] for why). `None` for a value with no `=`.
pub(crate) fn local_folder_label_instruction(label: &str) -> Option<String> {
    let (key, value) = label.split_once('=')?;
    Some(format!(
        "LABEL {key}=\"{}\"",
        escape_dockerfile_label_value(value)
    ))
}

/// Append [`metadata_label_instruction`] to the generated Dockerfile at `path`, so
/// it lands in the document's LAST stage — the one the build ends at.
pub(crate) async fn append_metadata_label_instruction(path: &Path, label_json: &str) -> Result<()> {
    let Some(instruction) = metadata_label_instruction(label_json) else {
        return Ok(());
    };
    append_dockerfile_instruction(path, &instruction).await
}

/// Append `instruction` to the generated Dockerfile at `path`, in its LAST stage.
pub(crate) async fn append_dockerfile_instruction(path: &Path, instruction: &str) -> Result<()> {
    let mut document = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("Failed to read the generated Dockerfile {}", path.display()))?;
    if !document.ends_with('\n') {
        document.push('\n');
    }
    document.push('\n');
    document.push_str(instruction);
    document.push('\n');
    tokio::fs::write(path, document.as_bytes())
        .await
        .with_context(|| {
            format!(
                "Failed to write the generated Dockerfile {}",
                path.display()
            )
        })
}

/// Recover the `K=V` pairs from a pre-formatted argv slice's `--build-arg` flags,
/// so a `FROM $ARG` or `USER $ARG` can be resolved against the values this build
/// will really pass. Entries with no `=` declare a passthrough from the ambient
/// environment and carry no value to substitute.
fn build_arg_map(argv: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut iter = argv.iter();
    while let Some(arg) = iter.next() {
        if arg != "--build-arg" {
            continue;
        }
        if let Some((k, v)) = iter.next().and_then(|pair| pair.split_once('=')) {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

/// The stage the Feature layers build on, in a Dockerfile the caller is about to
/// append them to.
///
/// The configuration's `build.target` when it names one — that is the image the
/// user asked for, and the Features belong on top of it, which is what the
/// reference does too. Otherwise the document's final stage, aliased if it has no
/// name of its own so the appended `FROM` has something to say.
///
/// Returns `(dockerfile content to build, base stage name)`; the content differs
/// from the input only when an alias had to be added.
pub(crate) fn base_stage_for_features(
    dockerfile_content: &str,
    target: Option<&str>,
) -> Result<(String, String)> {
    match target {
        Some(target) => Ok((dockerfile_content.to_string(), target.to_string())),
        None => Ok(
            deacon_core::dockerfile_utils::ensure_dockerfile_has_final_stage_name(
                dockerfile_content,
                "dev_containers_base_stage",
            )?,
        ),
    }
}

/// Everything a caller needs to fold Feature installation into a build IT drives.
///
/// This is the half of the Feature pipeline that has nothing to do with running
/// `docker build`: resolve the declared Features, download them, order them, and
/// emit the Dockerfile stage that installs them. Handing that back — rather than
/// building a separate image and leaving the caller to `FROM` it — is what lets
/// `deacon build` produce base + Features in ONE BuildKit invocation, so no
/// daemon-local intermediate tag ever has to be resolvable by the builder (#595).
pub(crate) struct PreparedFeatureLayer {
    /// `FROM <base stage> AS dev_containers_target_stage` plus one RUN-mount per
    /// Feature. Appended verbatim after the base Dockerfile's own content.
    pub install_stage: String,
    /// The named build contexts the install stage's mounts resolve against, as
    /// `(name, path)` pairs. Kept unformatted because the two executors spell them
    /// differently: `--build-context name=path` for buildx, an
    /// `additional_contexts:` entry for a Compose-driven build (#629).
    pub build_contexts: Vec<(String, String)>,
    /// The throwaway image the Feature content was staged into, when this layer
    /// was prepared for a builder with no BuildKit build contexts (#719).
    ///
    /// The consumer removes it once the build that reads it has finished. It is
    /// tagged per process so concurrent builds cannot read each other's content,
    /// which makes it accumulate if nobody cleans up — the reference reuses one
    /// fixed tag and carries a TODO about that, and a fixed tag here would be the
    /// use-after-free `private_build_temp_dir` already documents.
    pub feature_content_image: Option<String>,
    /// Feature-contributed `containerEnv`, in install order.
    pub combined_env: HashMap<String, String>,
    /// The Features that will be installed, in installation order — one
    /// `devcontainer.metadata` entry each.
    pub resolved_features: Vec<ResolvedFeature>,
    /// Lockfile assembled from the resolved + downloaded Features.
    pub lockfile: Lockfile,
}

impl PreparedFeatureLayer {
    /// [`Self::build_contexts`] spelled the way `docker buildx build` takes them.
    pub fn buildx_context_args(&self) -> Vec<String> {
        self.build_contexts
            .iter()
            .flat_map(|(name, path)| ["--build-context".to_string(), format!("{}={}", name, path)])
            .collect()
    }
}

/// Path of the merged base + Feature Dockerfile for a COMPOSE-driven build.
///
/// It must sit inside [`feature_staging_dst_folder`], the directory deacon
/// declares as the `dev_containers_feature_content_source` build context — see
/// the write site in [`prepare_dockerfile_feature_build`] for why (#743).
/// Guarded by `the_merged_dockerfile_sits_inside_the_declared_feature_content_context`,
/// which fails on any buildx version; the defect itself only shows on 0.37+.
fn compose_feature_dockerfile_path(workspace_hash: &str) -> std::path::PathBuf {
    crate::commands::shared::feature_resolver::feature_staging_dst_folder(workspace_hash)
        .join("Dockerfile.extended")
}

/// Resolve, download and stage the configuration's Features, then emit the
/// Dockerfile stage that installs them on top of `base_stage` — WITHOUT building
/// anything.
///
/// `base_stage` is written into the generated `FROM` literally, so it must name a
/// stage declared earlier in the SAME Dockerfile the caller assembles. That
/// literal form is deliberate: BuildKit only expands a global `ARG` inside a
/// `FROM` when the `ARG` precedes every `FROM` in the file, a window that closes
/// as soon as user-authored stages are prepended.
/// `content_image_builder` is `Some(runtime)` when the builder that will consume
/// this layer has NO BuildKit build contexts — a Compose Feature build under
/// podman, whose provider runs with `DOCKER_BUILDKIT=0`, or `--buildkit never`.
/// The Feature content is then staged through an ordinary image built with that
/// runtime and read back with `COPY --from=`, which is the reference's own
/// fallback (#719). `None` uses the build context, which is what BuildKit-capable
/// builders get and what deacon has always emitted.
#[allow(clippy::too_many_arguments)]
#[instrument(skip(config, identity, host_ca_set), fields(base_stage = %base_stage))]
pub(crate) async fn prepare_feature_layer(
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    config_path: &Path,
    base_stage: &str,
    feature_install_env: FeatureInstallEnv,
    host_ca_set: Option<&CorporateCaSet>,
    lockfile_policy: LockfilePolicy,
    control_manifest: Option<&ControlManifestSource>,
    content_image_builder: Option<&deacon_core::docker::CliDocker>,
) -> Result<PreparedFeatureLayer> {
    let staged = resolve_and_stage_features(
        config,
        identity,
        config_path,
        lockfile_policy,
        control_manifest,
    )
    .await?;

    let host_ca_dir = match host_ca_set {
        Some(set) if !set.is_empty() => Some(stage_host_ca_context(&staged.temp_dir, set).await?),
        _ => None,
    };

    // Built AFTER staging, because the image's content is the staged tree.
    let feature_content = match content_image_builder {
        None => deacon_core::dockerfile_generator::FeatureContentSource::BuildContext,
        Some(cli) => {
            let tag = cli
                .build_feature_content_image(&staged.features_source_dir, &identity.workspace_hash)
                .await
                .context("Failed to stage Feature content for a builder without build contexts")?;
            debug!(tag = %tag, "Staged Feature content as an image (no BuildKit build contexts)");
            deacon_core::dockerfile_generator::FeatureContentSource::Image(tag)
        }
    };

    let generator = DockerfileGenerator::new(DockerfileConfig {
        base_image: base_stage.to_string(),
        target_stage: FEATURE_TARGET_STAGE.to_string(),
        features_source_dir: staged.features_source_dir.display().to_string(),
        feature_install_env,
        host_ca_build_context: host_ca_dir.as_ref().map(|p| p.display().to_string()),
        config_container_env: config.container_env().clone(),
        feature_content: feature_content.clone(),
    });
    let install_stage = generator.generate_install_stage_from(&staged.plan, base_stage)?;

    let mut build_contexts = Vec::new();
    if let Some(ref ca_dir) = host_ca_dir {
        build_contexts.push((
            HOST_CA_BUILD_CONTEXT.to_string(),
            ca_dir.display().to_string(),
        ));
    }
    // Only in build-context mode. In image mode the content is a `FROM` stage in
    // the document, and passing the flag would be rejected by the very builder
    // that made us choose image mode in the first place.
    if matches!(
        feature_content,
        deacon_core::dockerfile_generator::FeatureContentSource::BuildContext
    ) {
        build_contexts.push((
            "dev_containers_feature_content_source".to_string(),
            staged.features_source_dir.display().to_string(),
        ));
    }

    Ok(PreparedFeatureLayer {
        install_stage,
        build_contexts,
        feature_content_image: match &feature_content {
            deacon_core::dockerfile_generator::FeatureContentSource::Image(tag) => {
                Some(tag.clone())
            }
            deacon_core::dockerfile_generator::FeatureContentSource::BuildContext => None,
        },
        combined_env: staged.combined_env,
        resolved_features: staged.plan.features.clone(),
        lockfile: staged.lockfile,
    })
}

/// Internal: result of resolving + downloading + staging features for a build.
struct StagedFeatures {
    plan: InstallationPlan,
    combined_env: HashMap<String, String>,
    temp_dir: PathBuf,
    features_source_dir: PathBuf,
    /// Lockfile assembled from the resolved + downloaded features.
    /// Keyed by the user-provided feature ID (as it appears in
    /// `devcontainer.json`), matching upstream `generateLockfile` in
    /// `devcontainers/cli` `src/spec-configuration/lockfile.ts`.
    lockfile: Lockfile,
}

/// Build an extended Docker image with features installed.
///
/// `builder` picks the form ([`resolve_feature_builder`]): BuildKit with the
/// Feature content in a build context, or the classic builder with it staged into
/// an image first (#783).
///
/// This is the `image:`-shape entry point: `config.image` must be set. The
/// returned image extends the base image with one BuildKit RUN-mount per
/// resolved feature, targeting a synthesized stage named
/// `dev_containers_target_stage`.
///
/// For the compose `build:` shape, see [`build_image_with_features_from_dockerfile`].
///
/// # Arguments
///
/// * `config` - DevContainer configuration containing features to install (and `image`)
/// * `identity` - Container identity for deterministic naming
/// * `_workspace_folder` - Workspace folder path (reserved for future use)
/// * `build_options` - Optional build options for cache-from/cache-to/buildx settings
///
/// When `build_options` is provided and not default, cache arguments are included
/// in the generated build command. This enables cache-from/cache-to/no-cache/builder
/// options to propagate to feature builds per spec (data-model.md).
#[allow(clippy::too_many_arguments)]
#[instrument(skip(config, identity, build_options, cli, metadata_raw_config))]
pub(crate) async fn build_image_with_features(
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    _workspace_folder: &Path,
    config_path: &Path,
    build_options: Option<&BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    builder: FeatureBuilder,
    lockfile_policy: LockfilePolicy,
    metadata_raw_config: Option<MetadataLabelSource<'_>>,
    control_manifest: Option<&ControlManifestSource>,
) -> Result<FeatureBuildOutput> {
    info!(?builder, "Building extended image with features");
    // `up`'s single-container tag. A Compose `image:` service is built through
    // Compose instead (#1082), under the reference's `vsc-<folder>-<sha256>`.
    let extended_image_tag = feature_image_tag(identity);

    // Get base image
    let base_image = config
        .image
        .as_ref()
        .ok_or_else(|| DeaconError::Runtime("No base image specified".to_string()))?;

    // Parse features from config
    let features_obj = config
        .features()
        .as_object()
        .ok_or_else(|| DeaconError::Runtime("Features must be an object".to_string()))?;

    if features_obj.is_empty() {
        return Ok(FeatureBuildOutput {
            image_tag: base_image.clone(),
            combined_env: HashMap::new(),
            resolved_features: Vec::new(),
            lockfile: Lockfile {
                features: HashMap::new(),
            },
            metadata_label: None,
            compose_build_override: None,
        });
    }

    // Refuse what the classic builder cannot honour BEFORE downloading anything.
    let classic_option_args = match builder {
        FeatureBuilder::BuildKit => None,
        FeatureBuilder::Classic { why } => Some(classic_feature_build_option_args(
            why,
            build_options,
            host_ca_set,
        )?),
    };

    let staged = resolve_and_stage_features(
        config,
        identity,
        config_path,
        lockfile_policy,
        control_manifest,
    )
    .await?;

    // Generate Dockerfile.
    //
    // Spec parity (#89): surface `_REMOTE_USER`, `_REMOTE_USER_HOME`,
    // `_CONTAINER_USER`, `_CONTAINER_USER_HOME` to every feature's
    // `install.sh`. These are resolved from the base image's
    // `devcontainer.metadata` LABEL + baked-in `USER` folded under the user
    // config — NOT from the user config alone, since `remoteUser` is commonly
    // declared by the base image. Empty values are still emitted so
    // `${_REMOTE_USER:-}` resolves to "" rather than `<unset>`.
    let feature_install_env = crate::commands::up::merged_config::resolve_feature_install_env(
        cli, base_image, config, // No Dockerfile on this path: the base IS the image.
        None,
    )
    .await;

    // Build-time host-CA injection (016, T038/T039): stage the bundle + script
    // when a non-empty corporate set was supplied.
    let host_ca_build_context = match host_ca_set {
        Some(set) if !set.is_empty() => {
            let dir = stage_host_ca_context(&staged.temp_dir, set).await?;
            Some(dir.display().to_string())
        }
        _ => None,
    };

    // The classic builder has no build contexts, so the staged Feature tree is
    // built into an image the install stage reads with `COPY --from=` (#719, #783).
    // Built AFTER staging, because the image's content is the staged tree.
    let feature_content_image = match builder {
        FeatureBuilder::BuildKit => None,
        FeatureBuilder::Classic { why } => {
            let tag = cli
                .build_feature_content_image(&staged.features_source_dir, &identity.workspace_hash)
                .await
                .context("Failed to stage Feature content for a build without BuildKit")?;
            debug!(tag = %tag, why, "Staged Feature content as an image (classic builder)");
            Some(tag)
        }
    };
    let feature_content = match &feature_content_image {
        None => deacon_core::dockerfile_generator::FeatureContentSource::BuildContext,
        Some(tag) => deacon_core::dockerfile_generator::FeatureContentSource::Image(tag.clone()),
    };

    let dockerfile_config = DockerfileConfig {
        base_image: base_image.clone(),
        target_stage: "dev_containers_target_stage".to_string(),
        features_source_dir: staged.features_source_dir.display().to_string(),
        feature_install_env,
        host_ca_build_context,
        config_container_env: config.container_env().clone(),
        feature_content,
    };

    let generator = DockerfileGenerator::new(dockerfile_config.clone());
    let generated = generator.generate(&staged.plan);
    let result = match generated {
        Ok(dockerfile_content) => {
            build_generated_feature_image(
                cli,
                &generator,
                dockerfile_content,
                &staged,
                &extended_image_tag,
                base_image,
                build_options,
                classic_option_args,
                metadata_raw_config,
                identity.image_local_folder_label(),
            )
            .await
        }
        Err(e) => Err(e.into()),
    };
    // Reclaim the staged content image on BOTH paths: a failed build leaves one
    // behind just as surely as a successful one.
    drop_feature_content_image(cli, feature_content_image.as_deref()).await;
    let metadata_label = result?;

    info!("Successfully built extended image: {}", extended_image_tag);

    Ok(FeatureBuildOutput {
        image_tag: extended_image_tag,
        combined_env: staged.combined_env,
        resolved_features: staged.plan.features.clone(),
        lockfile: staged.lockfile,
        metadata_label,
        compose_build_override: None,
    })
}

/// The tag `up`'s single-container Feature builds produce.
fn feature_image_tag(identity: &ContainerIdentity) -> String {
    format!("deacon-devcontainer-features:{}", identity.workspace_hash)
}

/// Run the image-reference Feature build over an already generated document, on
/// the builder `classic_option_args` selects: `None` is BuildKit, `Some(args)` is
/// the classic builder with its vetted option flags. Returns the
/// `devcontainer.metadata` label the build wrote, if any.
#[allow(clippy::too_many_arguments)]
async fn build_generated_feature_image(
    cli: &deacon_core::docker::CliRuntime,
    generator: &DockerfileGenerator,
    mut dockerfile_content: String,
    staged: &StagedFeatures,
    extended_image_tag: &str,
    base_image: &str,
    build_options: Option<&BuildOptions>,
    classic_option_args: Option<Vec<String>>,
    metadata_raw_config: Option<MetadataLabelSource<'_>>,
    local_folder_label: Option<String>,
) -> Result<Option<String>> {
    // No Dockerfile of the user's on this path, so the reference's prefix is
    // either nothing or its injected default frontend (#732). Without build
    // contexts the only possible answer is no directive at all.
    if let Some(directive) = feature_syntax_directive(
        cli,
        None,
        classic_option_args.is_none(),
        build_options.is_some_and(|o| o.omit_syntax_directive),
    )
    .await
    {
        dockerfile_content = format!("{directive}\n{dockerfile_content}");
    }

    // Write Dockerfile
    let dockerfile_path = staged.temp_dir.join("Dockerfile.extended");
    tokio::fs::write(&dockerfile_path, dockerfile_content.as_bytes()).await?;

    debug!("Generated Dockerfile at {}", dockerfile_path.display());

    log_cache_configuration(build_options);

    // `devcontainer.metadata`, when the caller wants one recorded, computed from
    // the base image the `FROM` names — knowable before the build, which is what
    // lets it ride this invocation instead of a second one (#595). The image is
    // already local: `resolve_feature_install_env` above pulled it.
    let metadata_label = compute_metadata_label(
        cli,
        Some(base_image),
        metadata_raw_config,
        &staged.plan.features,
    )
    .await;
    // Plus deacon's own `org.deacon.localFolder`, the harness's and `deacon`'s handle
    // on which workspace the image is for.
    let extra_labels: Vec<String> = metadata_label
        .iter()
        .map(|m| format!("devcontainer.metadata={}", m))
        .chain(local_folder_label)
        .collect();

    let build_args = match classic_option_args {
        // `base_image` here is a REGISTRY reference the configuration named, so every
        // buildx driver can resolve this build's `FROM` and no builder is pinned (#595).
        None => generator.generate_build_args(
            &dockerfile_path,
            extended_image_tag,
            build_options,
            &extra_labels,
        ),
        // The reference's non-BuildKit form: plain `build`, no build contexts. The
        // content arrives as a `FROM` stage in the document. The context is an
        // empty directory, as the reference's is: nothing on this path reads it,
        // and the classic builder would upload all of it.
        Some(option_args) => {
            let empty_context = staged.temp_dir.join("empty-build-context");
            tokio::fs::create_dir_all(&empty_context)
                .await
                .with_context(|| {
                    format!(
                        "Failed to create the empty build context {}",
                        empty_context.display()
                    )
                })?;
            let mut args = vec!["build".to_string()];
            args.extend(option_args);
            for label in &extra_labels {
                args.push("--label".to_string());
                args.push(label.clone());
            }
            args.extend([
                "--build-arg".to_string(),
                format!("_DEV_CONTAINERS_BASE_IMAGE={base_image}"),
                "--target".to_string(),
                FEATURE_TARGET_STAGE.to_string(),
                "-f".to_string(),
                dockerfile_path.display().to_string(),
                "-t".to_string(),
                extended_image_tag.to_string(),
                empty_context.display().to_string(),
            ]);
            args
        }
    };

    debug!("Building image with args: {:?}", build_args);
    let mode = build_options.map(|o| o.output_mode).unwrap_or_default();
    let renderer = crate::ui::build_render::BuildRenderer::for_mode(
        mode,
        staged.plan.features.iter().map(|f| f.id.as_str()),
    );
    let build_result = cli
        .build_image(&build_args, crate::ui::build_render::io_for(&renderer))
        .await;
    if let Some(r) = &renderer {
        r.finish(build_result.is_ok());
    }
    let _image_id = build_result?;

    Ok(metadata_label)
}

/// The document, the Feature layer and the label a Dockerfile-based Feature build
/// needs, resolved WITHOUT running anything.
///
/// Two executors consume it: `up`'s single-container path, which runs one
/// `docker buildx build`, and the Compose `build:` path, which hands the same
/// document to `docker compose build` so the service's own `build:` keys keep
/// applying (#629). Sharing the preparation is what keeps those two from drifting
/// on what a Feature layer is.
/// Remove the throwaway Feature-content image once the build that read it is done.
///
/// Best-effort and deliberately quiet: the build has already succeeded or failed
/// on its own terms, and failing it now over a leftover tag would report the wrong
/// thing. Skipped entirely in build-context mode, where no image was created.
///
/// Not optional bookkeeping — the tag carries the pid so concurrent builds cannot
/// read each other's content, which means nothing else will ever reuse or reclaim
/// it. Measured before this existed: one 7-test podman run left 5 images behind.
pub(crate) async fn drop_feature_content_image(
    cli: &deacon_core::docker::CliDocker,
    tag: Option<&str>,
) {
    let Some(tag) = tag else { return };
    match cli
        .command()
        .args(["image", "rm", "-f", tag])
        .output()
        .await
    {
        Ok(out) if out.status.success() => {
            debug!(tag = %tag, "Removed the staged Feature-content image")
        }
        Ok(out) => debug!(
            tag = %tag,
            stderr = %String::from_utf8_lossy(&out.stderr).trim(),
            "Could not remove the staged Feature-content image"
        ),
        Err(e) => {
            debug!(tag = %tag, error = %e, "Could not remove the staged Feature-content image")
        }
    }
}

pub(crate) struct DockerfileFeatureBuild {
    /// The resolved Features and the stage that installs them.
    pub prepared: PreparedFeatureLayer,
    /// Where the merged base + Feature document was written. Outside the build
    /// context on purpose — deacon does not write into the user's workspace.
    pub dockerfile_path: PathBuf,
    /// `devcontainer.metadata` for the produced image, when the caller asked for
    /// one. Computed from the base image BEFORE the build so the build itself can
    /// write it, rather than a second build `FROM` a daemon-local tag (#595).
    pub metadata_label: Option<String>,
}

/// Resolve the Features, emit the merged Dockerfile, and compute the metadata
/// label for a build whose base is a user-authored Dockerfile.
///
/// `base_dockerfile_content` must already have its base stage named
/// (`base_stage_for_features` / `ensure_dockerfile_has_final_stage_name`), and
/// `declared_build_args` are the `ARG` values the build will really pass, so a
/// `FROM $ARG` or `USER $ARG` resolves against them rather than against a guess.
/// `target_platform` is the build's `--platform`, when it has one: with the
/// engine's own platform it sets BuildKit's `TARGETARCH` & co., which a
/// `FROM base-${TARGETARCH}` needs to name a stage at all (#812).
#[allow(clippy::too_many_arguments)]
#[instrument(
    skip(
        config,
        identity,
        base_dockerfile_content,
        declared_build_args,
        metadata_raw_config
    ),
    fields(base_stage = %base_dockerfile_final_stage, target = ?target)
)]
/// `content_image_builder` is passed through to [`prepare_feature_layer`], and the
/// decision belongs to the CALLER. That mirrors the reference, which gates on
/// `!params.isPodman` in its COMPOSE resolver (`dockerCompose.ts:191`) and on a
/// BuildKit version probe elsewhere — two different questions that happen to share
/// an answer.
pub(crate) async fn prepare_dockerfile_feature_build(
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    base_dockerfile_content: &str,
    base_dockerfile_final_stage: &str,
    config_path: &Path,
    target: Option<&str>,
    declared_build_args: &HashMap<String, String>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    lockfile_policy: LockfilePolicy,
    metadata_raw_config: Option<MetadataLabelSource<'_>>,
    control_manifest: Option<&ControlManifestSource>,
    content_image_builder: Option<&deacon_core::docker::CliDocker>,
    omit_syntax_directive: bool,
    target_platform: Option<&str>,
) -> Result<DockerfileFeatureBuild> {
    info!(
        "Preparing feature layer on top of user-authored Dockerfile (stage={})",
        base_dockerfile_final_stage
    );

    let features_obj = config
        .features()
        .as_object()
        .ok_or_else(|| DeaconError::Runtime("Features must be an object".to_string()))?;
    if features_obj.is_empty() {
        return Err(DeaconError::Runtime(
            "prepare_dockerfile_feature_build called with no features".to_string(),
        )
        .into());
    }

    // The entries the base contributes come from the EXTERNAL image this
    // Dockerfile derives from, resolved from the document itself — the
    // reference's `findBaseImage`. Resolved up front because its environment
    // also participates in `USER ${NAME}` resolution just below (#686).
    let global_buildx_args =
        deacon_core::build_platform::resolve_global_buildx_args(cli, target_platform)
            .await
            .context("Failed to resolve the build platform for the Dockerfile's FROM and USER")?;
    let base_image_ref = deacon_core::dockerfile_utils::resolve_base_image(
        base_dockerfile_content,
        declared_build_args,
        target,
        &global_buildx_args,
    );
    // The reference inspects this image before it builds, and fails the run on
    // `scratch` (#916) and on a base it cannot inspect or pull (#929).
    let base_image_info =
        super::merged_config::require_base_image(cli, base_image_ref.as_deref()).await?;
    let base_image_env = base_image_info
        .as_ref()
        .map(|info| info.env.clone())
        .unwrap_or_default();

    // `_REMOTE_USER` / `_CONTAINER_USER` for this shape. The "base" is a *stage
    // name* inside the user's Dockerfile, so there is no image to inspect until
    // that stage has been built — but the Dockerfile itself may say who it runs
    // as, and the reference reads exactly that (`findUserStatement`) before
    // falling back to the base image (#89).
    let dockerfile_user = deacon_core::dockerfile_utils::find_user_statement(
        base_dockerfile_content,
        declared_build_args,
        &base_image_env,
        &global_buildx_args,
        target,
    );
    //
    // The fallback is the base image's: its `Config.User` (else `root`) and the
    // `remoteUser` / `containerUser` its `devcontainer.metadata` records, folded
    // under the configuration's — the reference's `dockerfileUser ||
    // imageDetails.Config.User || 'root'` and `findContainerUsers`
    // (`imageMetadata.ts`, `internalGetImageBuildInfoFromDockerfile`). It matters
    // most for an `image:` Compose service, whose one-`FROM` document names no
    // user at all (#1082).
    let feature_install_env = match (base_image_ref.as_deref(), base_image_info.as_ref()) {
        (Some(base_image), Some(info)) => {
            let image_user = dockerfile_user
                .as_deref()
                .unwrap_or_else(|| info.user.as_deref().unwrap_or("root"));
            super::merged_config::resolve_feature_install_env_from_image(
                base_image,
                info.labels.get("devcontainer.metadata"),
                Some(image_user),
                config,
            )
        }
        _ => FeatureInstallEnv::resolve(
            config.effective_remote_user().as_deref(),
            config.effective_container_user().as_deref(),
            dockerfile_user.as_deref(),
        ),
    };

    let prepared = prepare_feature_layer(
        config,
        identity,
        config_path,
        base_dockerfile_final_stage,
        feature_install_env,
        host_ca_set,
        lockfile_policy,
        control_manifest,
        content_image_builder,
    )
    .await?;

    // Final Dockerfile: the decided `# syntax=` line + user prologue + feature
    // install stage. The decision keeps the user's own directive unless the
    // reference would replace or omit it (#732).
    let syntax_directive = feature_syntax_directive(
        cli,
        Some(base_dockerfile_content),
        prepared.feature_content_image.is_none(),
        omit_syntax_directive,
    )
    .await;
    let combined = merge_dockerfile_with_feature_stage(
        base_dockerfile_content,
        &prepared,
        syntax_directive.as_deref(),
    );

    // Write the merged Dockerfile to a temp dir (NOT into the user's context dir,
    // so we never pollute the workspace) — specifically into the SAME directory
    // deacon declares as the `dev_containers_feature_content_source` build
    // context, which is what makes it readable on a Compose-driven build.
    //
    // buildx 0.37 gates reading a local path outside the build context behind an
    // `fs.read` entitlement, and a Compose `build.dockerfile:` IS such a local
    // read (a CLI `-f` is not — that one is client-sent, which is why the
    // single-container executors are unaffected). Declaring a directory as a
    // named local context grants the entitlement for it, so the Dockerfile has to
    // live INSIDE the context, not one level above it: staging it in the parent
    // failed with `additional privileges requested: pass "--allow=fs.read=…"`
    // and built nothing (#743). This is also the reference CLI's layout — its
    // `Dockerfile-with-features` sits in the same `dstFolder` it passes as
    // `additional_contexts` — which is why the reference never hit this.
    let dockerfile_path = compose_feature_dockerfile_path(&identity.workspace_hash);
    if let Some(dir) = dockerfile_path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    tokio::fs::write(&dockerfile_path, combined.as_bytes()).await?;
    debug!(
        "Wrote merged Dockerfile ({} bytes) at {}",
        combined.len(),
        dockerfile_path.display()
    );

    let metadata_label = compute_metadata_label(
        cli,
        base_image_ref.as_deref(),
        metadata_raw_config,
        &prepared.resolved_features,
    )
    .await;

    Ok(DockerfileFeatureBuild {
        prepared,
        dockerfile_path,
        metadata_label,
    })
}

/// Build an extended Docker image with features installed when the base
/// description is a user-authored Dockerfile under `base_context_dir`.
///
/// Used by `up`'s single-container Dockerfile path: the stage-name parser rewrites
/// the user's final `FROM` to carry a deterministic alias, then we concatenate our
/// feature-install stage that targets that alias. The merged Dockerfile is written
/// to a temp directory and built with the user's original context directory so the
/// existing `COPY`/`ADD` directives keep resolving the right files.
///
/// The Compose `build:` shape does NOT come through here: it shares the
/// preparation ([`prepare_dockerfile_feature_build`]) but lets Compose drive the
/// build, so the service's own `build:` keys keep applying (#629).
///
/// # Arguments
///
/// * `config` - DevContainer configuration containing features to install
/// * `identity` - Container identity for deterministic naming
/// * `base_dockerfile_content` - The user's Dockerfile contents, already
///   processed by `base_stage_for_features` so the stage the Features install on
///   carries the name `base_dockerfile_final_stage`
/// * `base_dockerfile_final_stage` - The name of that stage; our feature-install
///   stage will `FROM <stage>`
/// * `base_context_dir` - The configuration's build context, resolved to an
///   absolute path. This is passed as the BuildKit context so the user's
///   relative `COPY`/`ADD` paths keep working
/// * `target` - The configuration's `build.target`, when it declares one. The
///   caller has already resolved it into `base_dockerfile_final_stage`; it is
///   passed again so a `FROM $ARG` / `USER $ARG` is read against the right stage.
/// * `build_options` - Optional build options for cache-from/cache-to/buildx settings
/// * `extra_build_args` - argv the base half of this build needs and the Feature
///   half does not: the configuration's `build.args` as `--build-arg K=V` pairs
///   and its `build.options` verbatim. Since the base is built by THIS invocation
///   rather than by an earlier one, anything the base needs has to arrive here.
#[allow(clippy::too_many_arguments)]
#[instrument(
    skip(
        config,
        identity,
        base_dockerfile_content,
        build_options,
        extra_build_args,
        metadata_raw_config
    ),
    fields(
        base_stage = %base_dockerfile_final_stage,
        base_context = %base_context_dir.display(),
        target = ?target,
    )
)]
pub(crate) async fn build_image_with_features_from_dockerfile(
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    base_dockerfile_content: &str,
    base_dockerfile_final_stage: &str,
    base_context_dir: &Path,
    config_path: &Path,
    target: Option<&str>,
    build_options: Option<&BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    builder: FeatureBuilder,
    lockfile_policy: LockfilePolicy,
    metadata_raw_config: Option<MetadataLabelSource<'_>>,
    extra_build_args: &[String],
    control_manifest: Option<&ControlManifestSource>,
) -> Result<FeatureBuildOutput> {
    // Refuse what the classic builder cannot honour BEFORE downloading anything.
    let classic_option_args = match builder {
        FeatureBuilder::BuildKit => None,
        FeatureBuilder::Classic { why } => Some(classic_feature_build_option_args(
            why,
            build_options,
            host_ca_set,
        )?),
    };
    let build = prepare_dockerfile_feature_build(
        config,
        identity,
        base_dockerfile_content,
        base_dockerfile_final_stage,
        config_path,
        target,
        // The `--build-arg` values this build carries, as a map, so a `FROM $ARG`
        // or `USER $ARG` in the Dockerfile resolves to what the build will
        // actually use.
        &build_arg_map(extra_build_args),
        host_ca_set,
        cli,
        lockfile_policy,
        metadata_raw_config,
        control_manifest,
        // The classic builder has no build contexts: stage the content as an image.
        classic_option_args.is_some().then_some(cli),
        build_options.is_some_and(|o| o.omit_syntax_directive),
        build_options.and_then(|o| o.platform.as_deref()),
    )
    .await?;
    let DockerfileFeatureBuild {
        prepared,
        dockerfile_path,
        metadata_label,
    } = build;

    let result = run_dockerfile_feature_build(
        cli,
        identity,
        &prepared,
        &dockerfile_path,
        metadata_label.as_deref(),
        base_context_dir,
        build_options,
        classic_option_args,
        extra_build_args,
    )
    .await;
    // Reclaim the staged content image on BOTH paths: a failed build leaves one
    // behind just as surely as a successful one.
    drop_feature_content_image(cli, prepared.feature_content_image.as_deref()).await;
    let extended_image_tag = result?;

    info!(
        "Successfully built extended image from Dockerfile: {}",
        extended_image_tag
    );

    Ok(FeatureBuildOutput {
        image_tag: extended_image_tag,
        combined_env: prepared.combined_env,
        resolved_features: prepared.resolved_features,
        lockfile: prepared.lockfile,
        metadata_label,
        compose_build_override: None,
    })
}

/// Run the single build of a Dockerfile-based Feature build, on BuildKit when
/// `classic_option_args` is `None` and on the classic builder (with those vetted
/// option flags) otherwise. Returns the tag it produced.
#[allow(clippy::too_many_arguments)]
async fn run_dockerfile_feature_build(
    cli: &deacon_core::docker::CliRuntime,
    identity: &ContainerIdentity,
    prepared: &PreparedFeatureLayer,
    dockerfile_path: &Path,
    metadata_label: Option<&str>,
    base_context_dir: &Path,
    build_options: Option<&BuildOptions>,
    classic_option_args: Option<Vec<String>>,
    extra_build_args: &[String],
) -> Result<String> {
    let extended_image_tag = feature_image_tag(identity);

    log_cache_configuration(build_options);

    // Build args: hand-rolled here (NOT the generator's defaults) because the
    // generator passes `--build-arg _DEV_CONTAINERS_BASE_IMAGE=...` which is
    // unused (and emits a BuildKit warning) when the FROM is literal. We
    // still pass `--target` so BuildKit stops at our feature stage even if
    // the user has further stages after it, plus `--build-context` so the
    // RUN-mount lines resolve to the staged features directory.
    //
    // No `--builder` is pinned. Every input this invocation resolves is either a
    // stage in the Dockerfile it was handed or an image a registry can serve, so
    // any buildx driver can execute it and the builder the user selected is the
    // one that should (#595). `cli` is unused for driver detection here for the
    // same reason.
    //
    // The classic form is the reference's non-BuildKit one: plain `build`, and the
    // Feature content is a `FROM` stage in the document rather than a context (#783).
    let mut build_args: Vec<String> = match classic_option_args {
        None => {
            let mut args = vec![
                "buildx".to_string(),
                "build".to_string(),
                "--load".to_string(),
            ];
            if let Some(opts) = build_options {
                if !opts.is_default() {
                    args.extend(opts.to_docker_args());
                }
            }
            // Before `extra_build_args` (the configuration's own `--build-arg`s
            // and `build.options`), so an authored `BUILDKIT_INLINE_CACHE`
            // overrides this default. Scan `build.options` for `--cache-to`
            // too: BuildKit rejects combining an inline exporter with the
            // default build-arg. The classic arm below does not: the reference
            // adds the arg only on its `buildx build` branch.
            let option_cache_tos = cache_to_values_from_argv(extra_build_args);
            let cache_tos: Vec<&str> = build_options
                .and_then(|opts| opts.cache_to.as_deref())
                .into_iter()
                .chain(option_cache_tos)
                .collect();
            push_inline_cache_build_arg(&mut args, cache_tos);
            args
        }
        Some(option_args) => {
            let mut args = vec!["build".to_string()];
            args.extend(option_args);
            args
        }
    };

    // The base half's own `build.args` / `build.options`. They reach BuildKit here
    // because there is no separate base build any more (#595).
    build_args.extend(extra_build_args.iter().cloned());

    // `devcontainer.metadata`, when the caller wants one recorded — computed
    // BEFORE the build, so this invocation can write it (#595).
    if let Some(metadata) = metadata_label {
        build_args.push("--label".to_string());
        build_args.push(format!("devcontainer.metadata={}", metadata));
    }
    if let Some(label) = identity.image_local_folder_label() {
        build_args.push("--label".to_string());
        build_args.push(label);
    }

    // Empty on the classic builder: host-CA injection was refused, and the Feature
    // content is an image there, not a context.
    build_args.extend(prepared.buildx_context_args());
    build_args.extend(vec![
        "--target".to_string(),
        FEATURE_TARGET_STAGE.to_string(),
        "-f".to_string(),
        dockerfile_path.display().to_string(),
        "-t".to_string(),
        extended_image_tag.clone(),
        base_context_dir.display().to_string(),
    ]);

    debug!("Building image with args: {:?}", build_args);
    let mode = build_options.map(|o| o.output_mode).unwrap_or_default();
    let renderer = crate::ui::build_render::BuildRenderer::for_mode(
        mode,
        prepared.resolved_features.iter().map(|f| f.id.as_str()),
    );
    let build_result = cli
        .build_image(&build_args, crate::ui::build_render::io_for(&renderer))
        .await;
    if let Some(r) = &renderer {
        r.finish(build_result.is_ok());
    }
    let _image_id = build_result.with_context(|| {
        format!(
            "Failed to build feature-extended image from Dockerfile {} (context {})",
            dockerfile_path.display(),
            base_context_dir.display(),
        )
    })?;

    Ok(extended_image_tag)
}

/// Splice a prepared Feature-install stage onto the end of a base Dockerfile,
/// producing the single document one BuildKit invocation builds.
///
/// `syntax_directive` is the decided `# syntax=` line
/// ([`feature_syntax_directive`]). As in the reference, it REPLACES the base
/// document's own leading directive rather than adding a second one; when it
/// names the user's directive the result is the base content verbatim. The
/// install stage is appended after a blank line so the two never share one
/// instruction.
pub(crate) fn merge_dockerfile_with_feature_stage(
    base_dockerfile_content: &str,
    prepared: &PreparedFeatureLayer,
    syntax_directive: Option<&str>,
) -> String {
    let mut combined = deacon_core::feature_syntax_directive::apply_syntax_directive(
        base_dockerfile_content,
        syntax_directive,
    );
    if !combined.ends_with('\n') {
        combined.push('\n');
    }
    combined.push('\n');
    combined.push_str(&prepared.install_stage);
    combined
}

/// Decide the `# syntax=` line heading the generated Feature Dockerfile — the
/// reference's `dockerfilePrefixContent` (#732), via the pure
/// [`deacon_core::feature_syntax_directive::feature_dockerfile_syntax_directive`].
///
/// `base_dockerfile` is the user's Dockerfile, `None` for an image-reference
/// configuration. `uses_build_contexts` is whether the generated document reads
/// its Feature content through a BuildKit named build context; when it does not
/// (#719's image fallback), the reference's BuildKit version is cleared too, and
/// the only possible answer is the user's own directive, so nothing is probed.
///
/// The engine and BuildKit versions are read with the same two commands the
/// reference runs. A probe that fails is NOT an error, because it is not one in
/// the reference either: an unknown engine counts as older than 23.0.0 and an
/// unknown BuildKit as unable to use build contexts. The failure is logged, never
/// guessed past silently. The BuildKit probe is skipped when the engine alone
/// settles the answer.
pub(crate) async fn feature_syntax_directive(
    cli: &deacon_core::docker::CliRuntime,
    base_dockerfile: Option<&str>,
    uses_build_contexts: bool,
    omit_syntax_directive: bool,
) -> Option<String> {
    use deacon_core::feature_syntax_directive::{
        SKIP_DEFAULT_SYNTAX_MIN_ENGINE, SyntaxDirectiveInputs, feature_dockerfile_syntax_directive,
        version_triplet,
    };

    let parsed = base_dockerfile.map(deacon_core::dockerfile_utils::extract_dockerfile);
    let probe = !omit_syntax_directive && uses_build_contexts;

    let docker_engine_version = if probe {
        match cli.server_version_output().await {
            Ok(out) => {
                let version = version_triplet(&out);
                if version.is_none() {
                    debug!(output = %out, "Engine version has no MAJOR.MINOR.PATCH; treating it as unknown (older than 23.0.0), as the reference does");
                }
                version
            }
            Err(e) => {
                debug!(error = %e, "Could not read the engine version; treating it as unknown (older than 23.0.0), as the reference does");
                None
            }
        }
    } else {
        None
    };

    let engine_settles_it =
        docker_engine_version.is_some_and(|v| v >= SKIP_DEFAULT_SYNTAX_MIN_ENGINE);
    let buildkit_version = if probe && !engine_settles_it {
        match cli.buildx_version_output().await {
            Ok(out) => {
                let version = version_triplet(&out);
                if version.is_none() {
                    debug!(output = %out, "BuildKit version has no MAJOR.MINOR.PATCH; treating it as unknown, as the reference does");
                }
                version
            }
            Err(e) => {
                debug!(error = %e, "Could not read the BuildKit version; treating it as unknown, as the reference does");
                None
            }
        }
    } else {
        None
    };

    let directive = feature_dockerfile_syntax_directive(SyntaxDirectiveInputs {
        omit_syntax_directive,
        docker_engine_version,
        buildkit_version,
        base_dockerfile: parsed.as_ref(),
    });
    debug!(
        ?docker_engine_version,
        ?buildkit_version,
        omit_syntax_directive,
        uses_build_contexts,
        directive = ?directive,
        "Decided the Feature Dockerfile's syntax directive"
    );
    directive
}

/// One requested Feature instance: the resource it names plus the options it was
/// requested with. Both halves are the Feature's identity per
/// `feature-dependencies.md` §Definition: Feature Equality, so the set is a `Vec` and not
/// a map keyed by id — the same Feature appears once per distinct option set (#489) and
/// once per declared version (#430).
struct RequestedFeature {
    /// Install key: the tag-bearing OCI reference or `local:<abs path>`.
    canonical_id: String,
    feature_ref: FeatureRef,
    /// Options AS AUTHORED. Declared defaults are applied downstream, at the point they
    /// are consumed, so they cannot blur two differently-authored instances together.
    options: HashMap<String, OptionValue>,
    /// The JSON type the options were authored as — `false` is not `{}` (#1006).
    options_form: OptionsForm,
}

/// Is this exact Feature — same resource AND same option set — already requested?
///
/// The resource half is compared by NAME (the id without version or digest) rather than
/// by install key, deliberately. A hard dependency is written without a pin more often
/// than not (`ghcr.io/devcontainers/features/common-utils`), and a user who declared that
/// Feature at a specific version has already satisfied it — installing a second copy at
/// `:latest` would ignore their pin. The user's own two-version declaration is a
/// deliberate double install (#430), an auto-pulled hard dependency is not.
///
/// The options half is what `feature-dependencies.md` §(B1) means by skipping only "the
/// **exact** Feature": a `dependsOn` asking for different options than the one already in
/// the set names a DIFFERENT Feature, and both install (#489).
fn already_installed(
    requested: &[RequestedFeature],
    dep_install_key: &str,
    dep_option_set: &OptionSetKey,
) -> bool {
    let dep_resource = deacon_core::features::canonical_feature_id(dep_install_key);
    requested.iter().any(|r| {
        deacon_core::features::canonical_feature_id(&r.canonical_id) == dep_resource
            && OptionSetKey::of_authored(&r.options_form, &r.options) == *dep_option_set
    })
}

/// One Feature to fetch: the key its result is stored under, the reference to
/// fetch, and the id as the user wrote it (which is what a lockfile pin and an
/// error message are keyed on).
struct FeatureFetch<'a> {
    canonical_id: &'a str,
    feature_ref: &'a FeatureRef,
    user_feature_id: &'a str,
}

/// Fetch several Features concurrently, at most [`FEATURE_FETCH_CONCURRENCY`]
/// at a time, returning every outcome in INPUT order.
///
/// Concurrency changes only when the network work happens. Callers consume the
/// outcomes in input order, so which Feature's failure is reported, and the
/// order the downloads land in, are what the one-at-a-time loop produced. The
/// fetcher is safe to share: credentials resolve once per registry behind a
/// `OnceCell`, and a cache entry is extracted into a uniquely named staging
/// directory and published atomically, so two references to the same layer
/// cannot corrupt each other's cache entry.
async fn fetch_features_concurrently<C: deacon_core::oci::HttpClient>(
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
    fetches: &[FeatureFetch<'_>],
    pins: &LockfilePins,
) -> Vec<Result<DownloadedFeature>> {
    use futures::stream::{self, StreamExt};
    stream::iter(fetches)
        .map(|f| async move {
            fetch_feature_honoring_pins(fetcher, f.feature_ref, f.user_feature_id, pins)
                .await
                .map_err(|e| pinned_fetch_error(e, f.user_feature_id, pins))
        })
        .buffered(FEATURE_FETCH_CONCURRENCY)
        .collect()
        .await
}

/// Fetch concurrently the OCI dependencies in one Feature's `dependsOn` that are
/// not downloaded yet, keyed by canonical reference. Every outcome is kept,
/// failures included: the caller takes one only where it would have fetched that
/// dependency itself, so this reports nothing on its own. A key that does not
/// parse as an OCI reference is left out; the caller reports it as before.
async fn prefetch_dependencies<C: deacon_core::oci::HttpClient>(
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
    deps: &[(String, serde_json::Value)],
    downloaded_features: &HashMap<String, DownloadedFeature>,
    pins: &LockfilePins,
) -> HashMap<String, Result<DownloadedFeature>> {
    let mut wanted: Vec<(String, FeatureRef, &str)> = Vec::new();
    for (dep_key, _) in deps {
        if dep_key.starts_with("./") || dep_key.starts_with("../") || dep_key.starts_with('/') {
            continue; // local: nothing to fetch
        }
        if deacon_core::feature_ref::is_github_release_feature_id(dep_key) {
            continue; // GitHub Releases: fetched by the caller (#1012)
        }
        if deacon_core::feature_ref::is_direct_tarball_feature_id(dep_key) {
            continue; // a direct tarball: fetched by the caller (#992)
        }
        let Ok(canonical_dep) = canonicalize_user_feature_id(dep_key) else {
            continue;
        };
        let Ok((registry_url, namespace, name, tag)) = parse_registry_reference(&canonical_dep)
        else {
            continue;
        };
        let dep_ref = FeatureRef::new(registry_url, namespace, name, tag);
        let canonical = dep_ref.reference();
        if downloaded_features.contains_key(&canonical)
            || wanted.iter().any(|(c, _, _)| *c == canonical)
        {
            continue;
        }
        wanted.push((canonical, dep_ref, dep_key.as_str()));
    }
    if wanted.is_empty() {
        return HashMap::new();
    }
    let fetches: Vec<FeatureFetch<'_>> = wanted
        .iter()
        .map(|(canonical, feature_ref, user_id)| FeatureFetch {
            canonical_id: canonical.as_str(),
            feature_ref,
            user_feature_id: user_id,
        })
        .collect();
    let outcomes = fetch_features_concurrently(fetcher, &fetches, pins).await;
    wanted
        .into_iter()
        .map(|(canonical, _, _)| canonical)
        .zip(outcomes)
        .collect()
}

/// Fetch one OCI Feature, pinned to the lockfile's `integrity` for
/// `user_feature_id` when the lockfile recorded one (#571).
///
/// The pin is a LOOKUP KEY, not an after-the-fact comparison: see
/// [`deacon_core::oci::FeatureFetcher::fetch_feature_pinned`].
async fn fetch_feature_honoring_pins<C: deacon_core::oci::HttpClient>(
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
    feature_ref: &FeatureRef,
    user_feature_id: &str,
    pins: &LockfilePins,
) -> Result<DownloadedFeature> {
    let pin = pins.pin_for(user_feature_id);
    if let Some(digest) = pin {
        debug!(
            feature = %user_feature_id,
            integrity = %digest,
            "Resolving Feature at the digest the lockfile pins"
        );
    }
    Ok(fetcher.fetch_feature_pinned(feature_ref, pin).await?)
}

/// Name the lockfile as the thing that shaped a failed fetch, since a registry
/// asked for a digest it does not have answers with an ordinary 404 or 401 and
/// nothing in that answer mentions a workspace file.
///
/// Deliberately does NOT assert that the content changed. A pinned request can
/// also fail for the reasons an unpinned one does — the registry is
/// unreachable, or the caller is not logged in — and the reference's own
/// message for this case hedges the same way ("You may not have permission to
/// access this Feature, or may not be logged in"). What is certain, and what
/// the user cannot see otherwise, is which digest was asked for and why.
fn pinned_fetch_error(
    error: anyhow::Error,
    user_feature_id: &str,
    pins: &LockfilePins,
) -> anyhow::Error {
    let Some(digest) = pins.pin_for(user_feature_id) else {
        return error;
    };
    error.context(format!(
        "Feature '{}' could not be resolved at {}, the digest the lockfile pins it to. \
         If the Feature's published content changed since the lockfile was written, this \
         refusal is the lockfile doing its job: re-resolve it with `deacon upgrade`, or \
         pass --no-lockfile to resolve by tag for this run.",
        user_feature_id, digest
    ))
}

/// Shared core: parse features from `config`, download them, resolve the
/// installation plan, and stage feature directories into a deterministic temp
/// directory so BuildKit can mount them as the
/// `dev_containers_feature_content_source` build context.
///
/// `config_path` is the absolute path to the resolved `devcontainer.json`.
/// It anchors local feature references (`./feature-X`, `../shared/foo`) so
/// they resolve relative to the config file's directory per the spec,
/// regardless of whether the config was auto-discovered or supplied via
/// `--config` (#69).
#[instrument(skip(config, identity))]
async fn resolve_and_stage_features(
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    config_path: &Path,
    lockfile_policy: LockfilePolicy,
    control_manifest: Option<&ControlManifestSource>,
) -> Result<StagedFeatures> {
    let features_obj = config
        .features()
        .as_object()
        .ok_or_else(|| DeaconError::Runtime("Features must be an object".to_string()))?;

    // Anchor for local feature path resolution: the directory containing
    // the resolved devcontainer.json (#69).
    let config_dir = config_path
        .parent()
        .ok_or_else(|| {
            DeaconError::Runtime(format!(
                "Cannot determine parent directory of config file '{}'",
                config_path.display()
            ))
        })?
        .to_path_buf();

    // Anchor for the spec's `.devcontainer/` containment rule (#488): the
    // workspace folder, which `ContainerIdentity` already carries canonicalized
    // as the `devcontainer.local_folder` label. It is `None` only when the
    // workspace path could not be canonicalized — a workspace that does not
    // exist, which every other step here would fail on anyway — so fail fast
    // rather than skip the check.
    let workspace_root = identity.local_folder.clone().ok_or_else(|| {
        DeaconError::Runtime(
            "Cannot determine the workspace folder for local feature path validation".to_string(),
        )
    })?;

    // Create feature fetcher (used for OCI refs only)
    let fetcher = default_fetcher()?;

    // The content pins the on-disk lockfile imposes on this resolution (#571).
    // Keyed by the Feature id AS WRITTEN, because that is the key
    // `generateLockfile` writes and the key the reference looks up
    // (`lockfile?.features[userFeatureId]?.integrity`) — for a declared Feature
    // that is the `features` map key, and for an auto-installed `dependsOn`
    // target it is the dependency key as the Feature's metadata spells it.
    let pins = resolve_lockfile_pins(lockfile_policy, config_path).await?;

    // Parse, classify, and (for OCI refs) fetch features.
    //
    // Local references are resolved relative to `config_dir` and short-
    // circuit the OCI fetcher entirely. We synthesize a `DownloadedFeature`
    // pointing at the on-disk directory so the downstream staging pipeline
    // (copy into BuildKit context + dependency resolution + Dockerfile
    // generation) treats them identically to fetched features.
    //
    // Every map below is keyed by a feature's INSTALL KEY: the tag-bearing OCI
    // reference (`ghcr.io/devcontainers/features/git:1.3.1`) or `local:<abs path>`.
    // The key must carry the version. A `features` map may legally declare one Feature
    // at two versions — `feature-dependencies.md` §Definition: Feature Equality makes
    // OCI equality depend on the manifest digest, and §Feature authorship states that
    // "a single Feature may be installed more than once" — and keying on the tag-less
    // resource name silently collapsed the two entries into one install (#430).
    let mut requested: Vec<RequestedFeature> = Vec::new();
    // Install key → user-provided feature ID (the key as it appears in
    // `devcontainer.json`). The lockfile MUST be keyed by the user-provided form to
    // match upstream `generateLockfile`.
    let mut user_id_by_canonical: HashMap<String, String> = HashMap::new();
    let mut downloaded_features: HashMap<String, DownloadedFeature> = HashMap::new();

    for (feature_id, feature_options) in features_obj.iter() {
        // An absolute path is classified LOCAL even though the spec forbids it
        // (#495 reversed the #126 capability): `resolve_local_feature_dir`
        // rejects it with the accurate diagnostic and the migration, where
        // falling through to OCI parsing would report a registry 404 instead.
        let is_local = feature_id.starts_with("./")
            || feature_id.starts_with("../")
            || feature_id.starts_with('/');

        let (canonical_id, feature_ref) = if is_local {
            // Resolve `./foo` and `../shared/foo` against the config file's
            // directory (spec contract — *not* the workspace folder, *not*
            // the CWD, regardless of how the config was loaded), then enforce
            // the spec's `.devcontainer/` containment rule (#488).
            let canonical_path = deacon_core::features::resolve_local_feature_dir(
                feature_id,
                &config_dir,
                &workspace_root,
            )?;

            let metadata_path = canonical_path.join("devcontainer-feature.json");
            if !metadata_path.exists() {
                return Err(DeaconError::Runtime(format!(
                    "Local feature at '{}' is missing devcontainer-feature.json (resolved from '{}' relative to {})",
                    canonical_path.display(),
                    feature_id,
                    config_dir.display()
                ))
                .into());
            }
            let metadata =
                deacon_core::features::parse_feature_metadata(&metadata_path).map_err(|e| {
                    DeaconError::Runtime(format!(
                        "Failed to parse local feature metadata at '{}': {}",
                        metadata_path.display(),
                        e
                    ))
                })?;

            // #1027: the folder name must match the id, and the folder must hold
            // install.sh.
            deacon_core::feature_strict::check_local_feature_layout(
                feature_id,
                &canonical_path,
                &metadata,
                fetcher.strictness(),
            )?;

            // Canonical id for local features: the absolute resolved path.
            // Stable across re-runs from the same config, and uniquely
            // distinguishes "./foo" from any OCI ref.
            let canonical_id = format!("local:{}", canonical_path.display());

            // Synthesize a DownloadedFeature pointing at the local dir.
            // The digest field is reserved for OCI layer cache keys; for
            // local features we use a deterministic marker derived from
            // the absolute path so cache invariants don't trip on it.
            let digest = format!("local:{}", canonical_path.display());
            downloaded_features.insert(
                canonical_id.clone(),
                DownloadedFeature {
                    path: canonical_path.clone(),
                    metadata,
                    digest: digest.clone(),
                    manifest_digest: digest,
                },
            );

            // Build a placeholder FeatureRef — never used for fetching,
            // but kept for downstream APIs that key on this struct. The
            // `reference()` field surfaces the user-visible spelling for
            // logs/errors.
            let feature_ref = FeatureRef::new(
                "local".to_string(),
                "fs".to_string(),
                canonical_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| feature_id.clone()),
                None,
            );
            (canonical_id, feature_ref)
        } else if let RemoteFeatureSource::DirectTarball(tarball) =
            classify_remote_feature_id(feature_id).map_err(|e| {
                DeaconError::Runtime(format!("Invalid feature ID '{}': {}", feature_id, e))
            })?
        {
            // A direct `https://` tarball (#992): fetched here, pinned by the
            // `integrity` the lockfile records under its URL
            // (`lockfile?.features[uri]?.integrity` in the reference's `fetchFeatures`).
            let canonical_id = direct_tarball_install_key(&tarball);
            if !downloaded_features.contains_key(&canonical_id) {
                let downloaded = fetcher
                    .fetch_direct_tarball(&tarball, pins.pin_for(&tarball.tarball_uri))
                    .await
                    .with_context(|| format!("Failed to fetch feature '{}'", feature_id))?;
                downloaded_features.insert(canonical_id.clone(), downloaded);
            }
            (canonical_id, direct_tarball_placeholder_ref(&tarball))
        } else if let RemoteFeatureSource::GithubRelease(release) =
            classify_remote_feature_id(feature_id).map_err(|e| {
                DeaconError::Runtime(format!("Invalid feature ID '{}': {}", feature_id, e))
            })?
        {
            // The deprecated GitHub Releases form (#1012): fetched here, like a local
            // Feature is read here, so the concurrent OCI fetch below skips it.
            let canonical_id = github_release_install_key(&release);
            if !downloaded_features.contains_key(&canonical_id) {
                let downloaded = fetcher
                    .fetch_github_release(&release)
                    .await
                    .with_context(|| format!("Failed to fetch feature '{}'", feature_id))?;
                downloaded_features.insert(canonical_id.clone(), downloaded);
            }
            (canonical_id, github_release_placeholder_ref(&release))
        } else {
            let canonical_ref = canonicalize_user_feature_id(feature_id).map_err(|e| {
                DeaconError::Runtime(format!("Invalid feature ID '{}': {}", feature_id, e))
            })?;
            let (registry_url, namespace, name, tag) = parse_registry_reference(&canonical_ref)
                .map_err(|e| {
                    DeaconError::Runtime(format!("Invalid feature ID '{}': {}", feature_id, e))
                })?;

            let feature_ref = FeatureRef::new(registry_url, namespace, name, tag);
            // Tag-bearing, and normalized (an untagged ref becomes `:latest`), so two
            // spellings of the SAME version still collapse to one install while two
            // versions stay two (#430).
            let canonical_id = feature_ref.reference();
            (canonical_id, feature_ref)
        };

        user_id_by_canonical.insert(canonical_id.clone(), feature_id.clone());

        requested.push(RequestedFeature {
            canonical_id,
            feature_ref,
            options: options_from_json(feature_options),
            options_form: OptionsForm::of(feature_options),
        });
    }

    // Download remaining (OCI) features; local features are already staged
    // in `downloaded_features` above.
    debug!(
        "Downloading {} OCI feature(s); {} local feature(s) already resolved",
        requested.len() - downloaded_features.len(),
        downloaded_features.len()
    );
    //
    // Fetched concurrently. Two instances of one Feature (same reference, different
    // options) share a canonical id and are fetched once, as before.
    let mut seen_fetch: HashSet<&str> = HashSet::new();
    let declared_fetches: Vec<FeatureFetch<'_>> = requested
        .iter()
        .filter(|entry| !downloaded_features.contains_key(&entry.canonical_id)) // local: nothing to fetch
        .filter(|entry| seen_fetch.insert(entry.canonical_id.as_str()))
        .map(|entry| FeatureFetch {
            canonical_id: entry.canonical_id.as_str(),
            feature_ref: &entry.feature_ref,
            user_feature_id: user_id_by_canonical
                .get(&entry.canonical_id)
                .map(String::as_str)
                .unwrap_or(entry.canonical_id.as_str()),
        })
        .collect();
    let declared_outcomes = fetch_features_concurrently(&fetcher, &declared_fetches, &pins).await;
    let mut declared_downloads = Vec::with_capacity(declared_outcomes.len());
    for (fetch, outcome) in declared_fetches.iter().zip(declared_outcomes) {
        declared_downloads.push((fetch.canonical_id.to_string(), outcome?));
    }
    drop(declared_fetches);
    downloaded_features.extend(declared_downloads);

    // Auto-install transitive `dependsOn` (HARD) dependencies.
    //
    // Per spec (https://containers.dev/implementors/features/#dependson) a
    // feature's `dependsOn` targets MUST be installed; the reference CLI fetches
    // and installs them even when the user did not declare them. We compute the
    // transitive closure here and add any missing dependency to the feature set
    // — with the options given on the `dependsOn` entry — before resolving the
    // install order. (`installsAfter` is a soft *ordering* hint and is NOT
    // auto-installed; that stays the resolver's job.)
    //
    // The "same resource AND same options → skip" guard makes a user's own declaration of
    // a dependency win when the options agree, and terminates on dependency cycles: the
    // instance set is bounded by the option sets that appear in the metadata graph.
    //
    // Scanning is per RESOURCE, not per instance: `dependsOn` lives in the Feature's
    // metadata, so every instance of one Feature declares the same dependencies.
    let mut to_scan: Vec<String> = requested.iter().map(|r| r.canonical_id.clone()).collect();
    let mut scanned: HashSet<String> = HashSet::new();
    while let Some(scan_id) = to_scan.pop() {
        if !scanned.insert(scan_id.clone()) {
            continue;
        }
        let Some(downloaded) = downloaded_features.get(&scan_id) else {
            continue;
        };
        // Deterministic order despite the metadata map being unordered.
        let mut deps: Vec<(String, serde_json::Value)> = downloaded
            .metadata
            .depends_on
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        deps.sort_by(|a, b| a.0.cmp(&b.0));

        // Prefetch this Feature's OCI dependencies concurrently. The loop below is
        // unchanged and still decides, one dependency at a time, whether to fetch;
        // where it would, it takes the prefetched OUTCOME instead. A prefetched
        // failure therefore surfaces only where the one-at-a-time loop would have
        // fetched and failed, and a dependency the loop skips (already installed)
        // is never reported, only fetched for nothing.
        let mut prefetched =
            prefetch_dependencies(&fetcher, &deps, &downloaded_features, &pins).await;

        for (dep_key, dep_options_value) in deps {
            let dep_options = options_from_json(&dep_options_value);
            let dep_options_form = OptionsForm::of(&dep_options_value);
            let dep_option_set = OptionSetKey::of_authored(&dep_options_form, &dep_options);
            // Absolute stays classified local so `resolve_local_feature_dir`
            // rejects it per #495 — see the declared-features loop above.
            let is_local =
                dep_key.starts_with("./") || dep_key.starts_with("../") || dep_key.starts_with('/');

            let (dep_canonical, dep_ref) = if is_local {
                let canonical_path = deacon_core::features::resolve_local_feature_dir(
                    &dep_key,
                    &config_dir,
                    &workspace_root,
                )
                .map_err(|e| {
                    DeaconError::Runtime(format!(
                        "dependsOn local feature '{}' (of '{}'): {}",
                        dep_key, scan_id, e
                    ))
                })?;
                let dep_canonical = format!("local:{}", canonical_path.display());
                if already_installed(&requested, &dep_canonical, &dep_option_set) {
                    continue;
                }
                if !downloaded_features.contains_key(&dep_canonical) {
                    let metadata_path = canonical_path.join("devcontainer-feature.json");
                    let metadata = deacon_core::features::parse_feature_metadata(&metadata_path)
                        .map_err(|e| {
                            DeaconError::Runtime(format!(
                                "Failed to parse dependsOn local feature metadata at '{}': {}",
                                metadata_path.display(),
                                e
                            ))
                        })?;
                    deacon_core::feature_strict::check_local_feature_layout(
                        &dep_key,
                        &canonical_path,
                        &metadata,
                        fetcher.strictness(),
                    )?;
                    let digest = dep_canonical.clone();
                    downloaded_features.insert(
                        dep_canonical.clone(),
                        DownloadedFeature {
                            path: canonical_path.clone(),
                            metadata,
                            digest: digest.clone(),
                            manifest_digest: digest,
                        },
                    );
                }
                let dep_ref = FeatureRef::new(
                    "local".to_string(),
                    "fs".to_string(),
                    canonical_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| dep_key.clone()),
                    None,
                );
                (dep_canonical, dep_ref)
            } else if let Ok(RemoteFeatureSource::DirectTarball(tarball)) =
                classify_remote_feature_id(&dep_key)
            {
                let dep_canonical = direct_tarball_install_key(&tarball);
                if already_installed(&requested, &dep_canonical, &dep_option_set) {
                    continue;
                }
                if !downloaded_features.contains_key(&dep_canonical) {
                    let downloaded = fetcher
                        .fetch_direct_tarball(&tarball, pins.pin_for(&tarball.tarball_uri))
                        .await
                        .map_err(|e| {
                            DeaconError::Runtime(format!(
                                "dependsOn feature '{}' (of '{}'): {}",
                                dep_key, scan_id, e
                            ))
                        })?;
                    downloaded_features.insert(dep_canonical.clone(), downloaded);
                }
                (dep_canonical, direct_tarball_placeholder_ref(&tarball))
            } else if let Ok(RemoteFeatureSource::GithubRelease(release)) =
                classify_remote_feature_id(&dep_key)
            {
                let dep_canonical = github_release_install_key(&release);
                if already_installed(&requested, &dep_canonical, &dep_option_set) {
                    continue;
                }
                if !downloaded_features.contains_key(&dep_canonical) {
                    let downloaded = fetcher.fetch_github_release(&release).await.map_err(|e| {
                        DeaconError::Runtime(format!(
                            "dependsOn feature '{}' (of '{}'): {}",
                            dep_key, scan_id, e
                        ))
                    })?;
                    downloaded_features.insert(dep_canonical.clone(), downloaded);
                }
                (dep_canonical, github_release_placeholder_ref(&release))
            } else {
                let canonical_dep = canonicalize_user_feature_id(&dep_key).map_err(|e| {
                    DeaconError::Runtime(format!(
                        "Invalid dependsOn feature ref '{}' (of '{}'): {}",
                        dep_key, scan_id, e
                    ))
                })?;
                let (registry_url, namespace, name, tag) = parse_registry_reference(&canonical_dep)
                    .map_err(|e| {
                        DeaconError::Runtime(format!(
                            "Invalid dependsOn feature ref '{}' (of '{}'): {}",
                            dep_key, scan_id, e
                        ))
                    })?;
                let dep_ref = FeatureRef::new(registry_url, namespace, name, tag);
                let dep_canonical = dep_ref.reference();
                if already_installed(&requested, &dep_canonical, &dep_option_set) {
                    continue;
                }
                info!(
                    feature = %scan_id,
                    dependency = %dep_key,
                    "Auto-installing transitive dependsOn feature"
                );
                if !downloaded_features.contains_key(&dep_canonical) {
                    let downloaded = match prefetched.remove(&dep_canonical) {
                        Some(outcome) => outcome?,
                        None => fetch_feature_honoring_pins(&fetcher, &dep_ref, &dep_key, &pins)
                            .await
                            .map_err(|e| pinned_fetch_error(e, &dep_key, &pins))?,
                    };
                    downloaded_features.insert(dep_canonical.clone(), downloaded);
                }
                (dep_canonical, dep_ref)
            };

            user_id_by_canonical
                .entry(dep_canonical.clone())
                .or_insert_with(|| dep_key.clone());
            to_scan.push(dep_canonical.clone());
            requested.push(RequestedFeature {
                canonical_id: dep_canonical,
                feature_ref: dep_ref,
                options: dep_options,
                options_form: dep_options_form,
            });
        }
    }

    // Create resolved features
    let mut resolved_features = Vec::new();
    for entry in &requested {
        let canonical_id = &entry.canonical_id;
        let reference = entry.feature_ref.reference();
        let downloaded = downloaded_features.get(canonical_id).ok_or_else(|| {
            DeaconError::Runtime(format!("Downloaded feature not found for {}", reference))
        })?;

        // Options AS AUTHORED — the Feature's declared defaults are applied where they
        // are consumed (`DockerfileGenerator::build_environment_variables`), because this
        // map is half the Feature's identity (#489) and the spec compares authored
        // options.
        let options = entry.options.clone();

        resolved_features.push(ResolvedFeature {
            id: canonical_id.clone(),
            // Record the features-object reference AS WRITTEN (e.g. `./feature-lib`
            // for locals, or the OCI ref string) so dependency resolution can match
            // `dependsOn`/`installsAfter` keys that use the features-object syntax
            // (issue #155). Local features carry a synthetic empty FeatureRef whose
            // `reference()` is NOT the user path, so prefer the user-facing id and
            // fall back to the normalized reference only when it's unavailable.
            source: user_id_by_canonical
                .get(canonical_id)
                .cloned()
                .unwrap_or_else(|| reference.clone()),
            options,
            options_form: entry.options_form.clone(),
            metadata: downloaded.metadata.clone(),
        });
    }

    // Resolve dependencies.
    //
    // The user expresses `overrideFeatureInstallOrder` with the feature
    // IDs *as written in devcontainer.json* (e.g. `./feature-charlie`,
    // `ghcr.io/foo/bar:1`). Internally we key every feature by its
    // *canonical* ID (`local:<abs path>` for local features, the
    // registry/namespace/name triple for OCI refs). Translate the
    // override list to canonical form before handing it to the
    // resolver — otherwise `validate_override_order` complains that the
    // user-given path "does not exist in feature set" (#69 follow-up).
    let canonical_by_user: HashMap<String, String> = user_id_by_canonical
        .iter()
        .map(|(canon, user)| (user.clone(), canon.clone()))
        .collect();
    let override_order = config.override_feature_install_order.clone().map(|order| {
        order
            .into_iter()
            .map(|user_id| {
                canonical_by_user.get(&user_id).cloned().unwrap_or(user_id) // unknown ids surface in the validate step with the user form
            })
            .collect::<Vec<_>>()
    });
    // Same ingress rule as the `features` map keys, applied to the dependency
    // references the resolved Features declare (#505).
    deacon_core::features::validate_feature_dependency_references(&resolved_features)?;

    // #1026: each Feature's options against the options it declares.
    for feature in &resolved_features {
        deacon_core::feature_strict::check_feature_options(feature, fetcher.strictness())?;
    }

    let resolver = FeatureDependencyResolver::new(override_order);
    crate::commands::shared::feature_resolver::process_unmatched_override_entries(
        &resolver,
        &resolved_features,
        &fetcher,
    )
    .await?;
    let installation_plan = resolver.resolve(&resolved_features)?;

    debug!(
        "Resolved {} features into {} levels",
        installation_plan.len(),
        installation_plan.levels.len()
    );

    // Collect combined env from feature metadata in plan order so later
    // features win. Per #124 — feature container_env values may legally
    // reference `${devcontainerId}`, `${localWorkspaceFolder}`, etc. and
    // must be substituted before being baked into the BuildKit image.
    let substitution_context = {
        let config_dir = config_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut ctx = deacon_core::variable::SubstitutionContext::new(config_dir)?;
        let id_labels: Vec<(String, String)> = identity.id_hash_labels();
        ctx.devcontainer_id = deacon_core::container::compute_dev_container_id(&id_labels);
        ctx
    };
    let mut substitution_report = deacon_core::variable::SubstitutionReport::new();
    let mut combined_env = HashMap::new();
    for level in &installation_plan.levels {
        for &feature_index in level {
            if let Some(feature) = installation_plan.feature_at(feature_index) {
                for (key, value) in &feature.metadata.container_env {
                    let substituted_value =
                        deacon_core::variable::VariableSubstitution::substitute_string(
                            value,
                            &substitution_context,
                            &mut substitution_report,
                        );
                    combined_env.insert(key.clone(), substituted_value);
                }
            }
        }
    }

    // Create temporary directory for features and Dockerfile. The path is derived
    // by the same helper `read-configuration` reports as `dstFolder`, so the two
    // commands can never name different directories.
    // Created through the per-user, private-parent helper (#850): this tree is
    // the content the Feature install stage runs as root.
    let temp_dir = crate::commands::shared::feature_resolver::create_feature_staging_root(
        &identity.workspace_hash,
    )
    .await?;

    // Create features directory structure for BuildKit context
    let features_dir = crate::commands::shared::feature_resolver::feature_staging_dst_folder(
        &identity.workspace_hash,
    );
    tokio::fs::create_dir_all(&features_dir).await?;

    // Copy features to the BuildKit context directory. The destination name must
    // be the one `DockerfileGenerator` writes as the bind-mount `source=`, so it
    // is derived by that generator's own helper rather than re-spelled here.
    let mut install_index = 0usize;
    for level in installation_plan.levels.iter() {
        for &feature_index in level {
            let feature = installation_plan.feature_at(feature_index).ok_or_else(|| {
                DeaconError::Runtime(format!("Feature #{} not found in plan", feature_index))
            })?;

            // Keyed by the feature's id, not its install key: every instance of one
            // Feature shares the same downloaded content and differs only in the options
            // it is executed with (#489).
            let downloaded = downloaded_features.get(&feature.id).ok_or_else(|| {
                DeaconError::Runtime(format!("Downloaded feature {} not found", feature.id))
            })?;

            let feature_dir_name =
                deacon_core::dockerfile_generator::DockerfileGenerator::feature_staging_dir_name(
                    feature,
                    install_index,
                );
            install_index += 1;
            let feature_dest = features_dir.join(&feature_dir_name);
            let src = downloaded.path.clone();
            // copy_dir_all is sync std::fs; offload to the blocking pool so we
            // don't stall the runtime on a recursive file copy.
            let dest = feature_dest.clone();
            tokio::task::spawn_blocking(move || copy_dir_all(&src, &dest))
                .await
                .map_err(|e| DeaconError::Runtime(format!("copy_dir_all join error: {}", e)))??;
            // A v1 GitHub Releases collection runs its own `install.sh`, which sources
            // `devcontainer-features.env` for its `_BUILD_ARG_*` options (#1012).
            if is_github_release_install_key(&feature.id) {
                let authored = features_obj
                    .get(feature.source.as_str())
                    .cloned()
                    .unwrap_or_else(|| {
                        // An auto-installed `dependsOn` target: its options as given there.
                        if feature.options.is_empty() {
                            serde_json::Value::Bool(true)
                        } else {
                            serde_json::to_value(&feature.options)
                                .unwrap_or(serde_json::Value::Bool(true))
                        }
                    });
                let metadata_id = feature.metadata.id.clone();
                tokio::task::spawn_blocking(move || {
                    deacon_core::oci::write_v1_feature_env(&feature_dest, &metadata_id, &authored)
                })
                .await
                .map_err(|e| DeaconError::Runtime(format!("feature env join error: {}", e)))??;
            }
        }
    }

    let lockfile =
        build_lockfile_from_features(&requested, &downloaded_features, &user_id_by_canonical);

    // Feature advisories (#676). Emitted HERE, between resolution and the
    // image build, which is where the reference emits them
    // (`logFeatureAdvisories` inside `generateFeaturesConfig`) and the last
    // moment the warning can still precede an install.
    //
    // Driven off the lockfile because that is what carries the RESOLVED
    // version — `node:1` becomes `1.6.3` — and an advisory range is written
    // against real versions. Matching the authored id instead would parse `1`
    // as `[1]`, fall outside `[1.0.7, 1.1.10)`, and silently miss every
    // advisory while looking like it worked.
    emit_feature_advisories(&lockfile, control_manifest).await;

    Ok(StagedFeatures {
        plan: installation_plan,
        combined_env,
        temp_dir,
        features_source_dir: features_dir,
        lockfile,
    })
}

/// Warn about advisories affecting the resolved Features, if a manifest names any.
///
/// Best-effort by design: an unreachable manifest must not fail a build over a
/// WARNING surface. The refusal surface (`disallowedFeatures`) already loaded
/// the same source at the command layer and failed the run there if it could
/// not, so by the time this runs a broken source has already been reported.
async fn emit_feature_advisories(
    lockfile: &Lockfile,
    control_manifest: Option<&ControlManifestSource>,
) {
    let Some(source) = control_manifest else {
        return;
    };
    let Ok(cache_dir) = deacon_core::progress::get_cache_dir() else {
        return;
    };
    let manifest = match deacon_core::control_manifest::load(source, &cache_dir).await {
        Ok(manifest) => manifest,
        Err(e) => {
            debug!(error = %e, "skipping Feature advisories: the control manifest is unavailable");
            return;
        }
    };
    if manifest.feature_advisories.is_empty() {
        return;
    }

    // The advisory key is the registry-qualified id WITHOUT a version, which is
    // the lockfile's `resolved` ref with its digest removed.
    let installed: Vec<(String, String)> = lockfile
        .features
        .values()
        .map(|feature| {
            let id = feature
                .resolved
                .split_once('@')
                .map(|(before, _)| before)
                .unwrap_or(&feature.resolved);
            (id.to_string(), feature.version.clone())
        })
        .collect();

    if let Some(block) = deacon_core::control_manifest::format_advisories(&manifest, &installed) {
        warn!("{block}");
    }
}

/// Assemble the canonical lockfile from resolved + downloaded features.
///
/// Mirrors upstream `generateLockfile` in `devcontainers/cli`
/// `src/spec-configuration/lockfile.ts`:
/// - Keys: the user-provided feature ID (as written in `devcontainer.json`).
/// - `resolved`: `{registry}/{repository}@{digest}` via
///   [`LockfileFeature::from_resolved`].
/// - `integrity`: the manifest digest.
/// - `dependsOn`: alphabetically-sorted vec of dependency keys taken
///   verbatim from `metadata.dependsOn`, or `None` when empty.
///
/// Features whose metadata lacks a version field fall back to the tag from
/// the user reference (e.g. `"1"`) and ultimately to `"0.0.0"` so the
/// schema's semver validation never blocks lockfile assembly. A WARN log is
/// emitted so the gap is visible in CI output.
fn build_lockfile_from_features(
    requested: &[RequestedFeature],
    downloaded_features: &HashMap<String, DownloadedFeature>,
    user_id_by_canonical: &HashMap<String, String>,
) -> Lockfile {
    let mut entries: HashMap<String, LockfileFeature> = HashMap::new();

    // Keyed by user-provided id, so the several instances of one Feature (#489) collapse
    // to the single resolved digest they all share.
    for RequestedFeature {
        canonical_id,
        feature_ref,
        ..
    } in requested
    {
        let Some(downloaded) = downloaded_features.get(canonical_id) else {
            // Should never happen — the caller populated downloaded_features
            // from the same feature_refs vec. If it does, skip rather than
            // silently emit a half-valid entry.
            warn!(
                feature = %canonical_id,
                "Skipping lockfile entry: downloaded feature missing from map"
            );
            continue;
        };

        // Local features (`./foo`, `../shared/bar`) have no fetchable
        // OCI identity — their canonical id is `local:<abs path>` and
        // their FeatureRef is a synthetic placeholder. They MUST NOT be
        // recorded in the lockfile: the lockfile's `resolved` schema
        // demands a `registry/path@sha256:...` form, and a local
        // checkout's content can change underneath us anyway. Upstream
        // `@devcontainers/cli` excludes local features from the lockfile
        // for the same reasons (#69 follow-up).
        if canonical_id.starts_with("local:") {
            debug!(
                feature = %canonical_id,
                "Skipping lockfile entry for local feature (no OCI identity to record)"
            );
            continue;
        }
        // GitHub Releases Features have no digest to record; the reference's
        // `generateLockfile` keeps only `oci` and `direct-tarball` sources (#1012).
        if is_github_release_install_key(canonical_id) {
            debug!(
                feature = %canonical_id,
                "Skipping lockfile entry for GitHub Releases feature (no digest to record)"
            );
            continue;
        }

        let user_id = user_id_by_canonical
            .get(canonical_id)
            .cloned()
            .unwrap_or_else(|| canonical_id.clone());

        let depends_on = if downloaded.metadata.depends_on.is_empty() {
            None
        } else {
            let mut deps: Vec<String> = downloaded.metadata.depends_on.keys().cloned().collect();
            deps.sort();
            Some(deps)
        };

        // A direct tarball is recorded with its URL as `resolved` and the archive's
        // `sha256` as `integrity` (`generateLockfile`: `source.tarballUri`,
        // `set.computedDigest`), #992.
        if let Some(tarball_uri) = direct_tarball_uri_of_install_key(canonical_id) {
            entries.insert(
                user_id,
                LockfileFeature {
                    version: downloaded.metadata.version.clone().unwrap_or_default(),
                    resolved: tarball_uri.to_string(),
                    integrity: downloaded.manifest_digest.clone(),
                    depends_on,
                },
            );
            continue;
        }

        let version = match &downloaded.metadata.version {
            Some(v) if !v.is_empty() => v.clone(),
            _ => {
                let fallback = feature_ref.tag();
                warn!(
                    feature = %user_id,
                    fallback = %fallback,
                    "Feature metadata has no version field; using tag as fallback for lockfile entry"
                );
                fallback.to_string()
            }
        };

        let entry = LockfileFeature::from_resolved(
            &feature_ref.registry,
            &feature_ref.repository(),
            &downloaded.manifest_digest,
            version,
            depends_on,
        );

        entries.insert(user_id, entry);
    }

    Lockfile { features: entries }
}

/// Why BuildKit was EXPLICITLY switched off for this invocation, if it was.
///
/// Distinct from [`deacon_core::build::buildkit::probe_buildkit`], which asks
/// whether the selected runtime HAS BuildKit. Both questions have to be answered,
/// and answering only the second is what let `--buildkit never --platform <arch>`
/// build for the host architecture and exit 0 ([#592]).
///
/// It is also distinct from `build`'s `should_use_buildkit`, which returns `false`
/// both when the user disabled BuildKit and when they simply did not ask for it.
/// The second case still runs BuildKit on any modern Docker, so gating on it would
/// refuse the ordinary `deacon build --platform linux/amd64`, which works.
///
/// So the question this answers is narrower and decidable: did something
/// EXPLICITLY turn BuildKit off — `--buildkit never`, or a falsey
/// `DOCKER_BUILDKIT` in the environment the build inherits?
///
/// [#592]: https://github.com/get2knowio/deacon/issues/592
pub(crate) fn buildkit_disabled(
    buildkit_option: Option<&crate::cli::BuildKitOption>,
) -> Option<&'static str> {
    if matches!(buildkit_option, Some(crate::cli::BuildKitOption::Never)) {
        return Some("--buildkit never");
    }
    // `--buildkit auto` and an unset flag both defer to the environment, and the
    // build passes that environment through untouched.
    match std::env::var("DOCKER_BUILDKIT") {
        Ok(value) if value == "0" || value.eq_ignore_ascii_case("false") => {
            Some("DOCKER_BUILDKIT=0")
        }
        _ => None,
    }
}

/// The builder a Feature build deacon runs itself is on (#783): `up`'s
/// single-container build, and the `image:` arm of a Compose Feature build on
/// `up` and `build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeatureBuilder {
    /// `<runtime> buildx build`, with the Feature content in a named build context
    /// that each install `RUN` mounts.
    BuildKit,
    /// `<runtime> build`, with the Feature content staged into an image first and
    /// copied into the install stage with `COPY --from=`. `why` names what chose
    /// it, for the log and for any refusal of an option this builder cannot honour.
    Classic { why: &'static str },
}

/// Pick the builder for `up`'s single-container Feature build, as the reference does.
///
/// The reference (`addContainerFeatures`, `containerFeatures.ts`) has no BuildKit
/// version when `--buildkit never` was passed or when `<docker-path> buildx version`
/// fails, and with none it builds a Feature-content image and runs plain
/// `docker build`. It does not refuse. deacon refused on a failed probe and ignored
/// `--buildkit never` (#783).
///
/// Podman ([`BuildKitProbe::Buildah`]) keeps the BuildKit form. The reference's own
/// `podman buildx version` succeeds there and Buildah serves the build contexts and
/// `RUN --mount`s that form uses. `--buildkit never` still selects the classic
/// form on podman, which is also what the reference does.
///
/// [`BuildKitProbe::Buildah`]: deacon_core::build::buildkit::BuildKitProbe::Buildah
pub(crate) async fn resolve_feature_builder(
    cli: &deacon_core::docker::CliRuntime,
    buildkit: Option<&crate::cli::BuildKitOption>,
) -> FeatureBuilder {
    use deacon_core::build::buildkit::{BuildKitProbe, probe_buildkit};
    if matches!(buildkit, Some(crate::cli::BuildKitOption::Never)) {
        return FeatureBuilder::Classic {
            why: "--buildkit never",
        };
    }
    match probe_buildkit(cli).await {
        BuildKitProbe::Available | BuildKitProbe::Buildah => FeatureBuilder::BuildKit,
        BuildKitProbe::Unavailable => {
            info!(
                runtime = %cli.runtime_path(),
                "`buildx version` failed; building Features without BuildKit, as the reference does"
            );
            FeatureBuilder::Classic {
                why: "the runtime has no buildx",
            }
        }
    }
}

/// Refuse the inputs a classic (non-BuildKit) Feature build cannot honour.
///
/// The reference drops `--cache-to` on this path. On `up`'s single-container
/// route deacon drops it too by default, with a warning, before calling this
/// (#916, `commands/up/container.rs`), so a `cache_to` that reaches here is one
/// `--strict` kept, or one on the Compose route, where `--buildkit never` is
/// deacon's own extension; both are refused. `--cache-from`
/// and `--no-cache` are flags the classic builder accepts, and they pass through.
/// Build-time host-CA injection mounts the bundle through a BuildKit build context
/// and a `RUN --mount`, and the classic builder has neither, so it is refused.
pub(crate) fn classic_feature_build_option_args(
    why: &str,
    build_options: Option<&BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
) -> Result<Vec<String>> {
    if host_ca_set.is_some_and(|set| !set.is_empty()) {
        return Err(DeaconError::Runtime(format!(
            "Host-CA injection into a Feature build requires BuildKit, but {why} \
             selected the classic builder. Remove --inject-host-ca, or build with BuildKit."
        ))
        .into());
    }
    let mut args = Vec::new();
    if let Some(opts) = build_options {
        for (flag, set) in [
            ("--cache-to", opts.cache_to.is_some()),
            ("--builder", opts.builder.is_some()),
            ("--platform", opts.platform.is_some()),
        ] {
            if set {
                return Err(DeaconError::Runtime(format!(
                    "{flag} requires BuildKit, but {why} selected the classic builder \
                     for this Feature build. Remove {flag}, or build with BuildKit."
                ))
                .into());
            }
        }
        // With `--no-cache`, no `--cache-from` and no `--pull`: the reference adds
        // `--pull` only when BuildKit runs the build or no Feature stage is built
        // (`singleContainer.ts:217-222`), and this build is neither (#949).
        if opts.no_cache {
            args.push("--no-cache".to_string());
        } else {
            for source in &opts.cache_from {
                args.push("--cache-from".to_string());
                args.push(source.clone());
            }
        }
    }
    Ok(args)
}

fn log_cache_configuration(build_options: Option<&BuildOptions>) {
    if let Some(opts) = build_options {
        if !opts.cache_from.is_empty() {
            info!(
                cache_from = ?opts.cache_from,
                "Using cache source(s) for feature build"
            );
        }
        if let Some(cache_to) = &opts.cache_to {
            info!(
                cache_to = %cache_to,
                "Exporting feature build cache to destination"
            );
        }
    }
}

/// Recursively copy a directory
///
/// A symlink is copied as a symlink with its target verbatim, never followed:
/// following it would put whatever the link names on the host — possibly a
/// file outside the Feature — into the image build context. This is also what
/// the reference CLI does (`ncp` without `dereference`). On platforms without
/// unprivileged symlinks the copy fails, naming the link, rather than
/// dereferencing it.
pub(crate) fn copy_dir_all(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> std::io::Result<()> {
    std::fs::create_dir_all(&dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        // `DirEntry::file_type` does not follow a symlink.
        let ty = entry.file_type()?;
        let target = dst.as_ref().join(entry.file_name());
        if ty.is_symlink() {
            copy_symlink(&entry.path(), &target)?;
        } else if ty.is_dir() {
            copy_dir_all(entry.path(), target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(link: &Path, dst: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(link)?, dst)
}

#[cfg(not(unix))]
fn copy_symlink(link: &Path, _dst: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "cannot copy symbolic link {} into the Feature build context on this platform",
            link.display()
        ),
    ))
}

#[cfg(all(test, unix))]
mod copy_dir_all_tests {
    use super::copy_dir_all;

    /// A link to a host file outside the tree is copied as the link, not as
    /// the host file's content, and a link back up the tree is not descended.
    #[test]
    fn symlinks_are_copied_as_links_not_followed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, b"host secret").unwrap();
        let src = tmp.path().join("feature");
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::write(src.join("install.sh"), b"echo hi").unwrap();
        std::os::unix::fs::symlink(&outside, src.join("leak")).unwrap();
        std::os::unix::fs::symlink("..", src.join("lib/up")).unwrap();
        std::os::unix::fs::symlink("../install.sh", src.join("lib/install")).unwrap();

        let dst = tmp.path().join("copy");
        copy_dir_all(&src, &dst).unwrap();

        assert_eq!(std::fs::read(dst.join("install.sh")).unwrap(), b"echo hi");
        for (name, target) in [
            ("leak", outside.as_path()),
            ("lib/up", std::path::Path::new("..")),
            ("lib/install", std::path::Path::new("../install.sh")),
        ] {
            let meta = std::fs::symlink_metadata(dst.join(name)).unwrap();
            assert!(meta.file_type().is_symlink(), "{name} must stay a link");
            assert_eq!(std::fs::read_link(dst.join(name)).unwrap(), target);
        }
    }
}

#[cfg(test)]
mod metadata_label_instruction_tests {
    use super::*;

    /// The reference's escaping (`toLabelString`): a backslash before every `"`,
    /// `\` and `$`, so neither the Dockerfile's quoting nor its variable expansion
    /// touches the value — the `${devcontainerId}` a docker-in-docker Feature's
    /// metadata carries reaches the image as written.
    #[test]
    fn escapes_quotes_backslashes_and_dollars_as_the_reference_does() {
        let label = r#"[{"mounts":[{"source":"dind-var-lib-docker-${devcontainerId}"}]},{"remoteEnv":{"T":"$TEST","Q":"a\"b\\c"}}]"#;
        assert_eq!(
            metadata_label_instruction(label).unwrap(),
            concat!(
                r#"LABEL devcontainer.metadata="[{\"mounts\":[{\"source\":\"dind-var-lib-docker-\${devcontainerId}\"}]},"#,
                r#"{\"remoteEnv\":{\"T\":\"\$TEST\",\"Q\":\"a\\\"b\\\\c\"}}]""#,
            )
        );
    }

    /// deacon's `org.deacon.localFolder` is written the same way, so a workspace path
    /// with a `$` or a quote in it reaches the image verbatim.
    #[test]
    fn the_local_folder_label_is_escaped_like_the_metadata_label() {
        assert_eq!(
            local_folder_label_instruction(r#"org.deacon.localFolder=/w/a$b"c\d"#).unwrap(),
            r#"LABEL org.deacon.localFolder="/w/a\$b\"c\\d""#
        );
        assert_eq!(local_folder_label_instruction("no-equals-sign"), None);
    }

    /// Nothing to record, no `LABEL` — as the reference, which returns `''`.
    #[test]
    fn an_empty_array_writes_no_instruction() {
        assert_eq!(metadata_label_instruction("[]"), None);
    }

    /// The instruction lands at the END of the generated document, so it belongs to
    /// the stage the build ends at.
    #[tokio::test]
    async fn the_instruction_is_appended_to_the_last_stage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Dockerfile-with-features");
        tokio::fs::write(&path, "FROM a AS b\nFROM b AS dev_containers_target_stage")
            .await
            .unwrap();
        append_metadata_label_instruction(&path, r#"[{"remoteUser":"node"}]"#)
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            concat!(
                "FROM a AS b\nFROM b AS dev_containers_target_stage\n\n",
                "LABEL devcontainer.metadata=\"[{\\\"remoteUser\\\":\\\"node\\\"}]\"\n",
            )
        );
    }
}

#[cfg(test)]
mod merge_syntax_directive_tests {
    use super::*;

    fn layer() -> PreparedFeatureLayer {
        PreparedFeatureLayer {
            install_stage: "FROM base AS dev_containers_target_stage\n".to_string(),
            build_contexts: Vec::new(),
            feature_content_image: None,
            combined_env: HashMap::new(),
            resolved_features: Vec::new(),
            lockfile: Lockfile {
                features: HashMap::new(),
            },
        }
    }

    /// The decided directive heads the merged document and REPLACES the base's
    /// own, so a pre-23 engine's injected 1.4 is the only directive BuildKit sees
    /// (#732). A second `# syntax=` would be a comment, not a directive.
    #[test]
    fn the_decided_directive_replaces_the_base_documents_own() {
        let base = "# syntax=docker/dockerfile:1.2\nFROM debian AS base\n";
        assert_eq!(
            merge_dockerfile_with_feature_stage(
                base,
                &layer(),
                Some("# syntax=docker/dockerfile:1.4")
            ),
            "# syntax=docker/dockerfile:1.4\nFROM debian AS base\n\n\
             FROM base AS dev_containers_target_stage\n"
        );
    }

    /// On a current engine the decision is the user's own directive, and the
    /// merged document is the base verbatim plus the install stage — what deacon
    /// emitted before #732.
    #[test]
    fn keeping_the_users_directive_leaves_the_base_verbatim() {
        let base = "# syntax=docker/dockerfile:1.2\nFROM debian AS base";
        assert_eq!(
            merge_dockerfile_with_feature_stage(
                base,
                &layer(),
                Some("# syntax=docker/dockerfile:1.2")
            ),
            "# syntax=docker/dockerfile:1.2\nFROM debian AS base\n\n\
             FROM base AS dev_containers_target_stage\n"
        );
        assert_eq!(
            merge_dockerfile_with_feature_stage("FROM debian AS base\n", &layer(), None),
            "FROM debian AS base\n\nFROM base AS dev_containers_target_stage\n"
        );
    }

    /// `--omit-syntax-directive` drops the user's directive too.
    #[test]
    fn no_directive_drops_the_users_own() {
        let base = "# syntax=docker/dockerfile:1.2\nFROM debian AS base\n";
        assert_eq!(
            merge_dockerfile_with_feature_stage(base, &layer(), None),
            "FROM debian AS base\n\nFROM base AS dev_containers_target_stage\n"
        );
    }
}

#[cfg(test)]
mod lockfile_assembly_tests {
    use super::*;
    use deacon_core::features::FeatureMetadata;

    #[test]
    fn options_from_json_handles_object_and_non_object() {
        // Object → typed options (the `dependsOn` value side and the `features`
        // value side share this shape).
        let opts = options_from_json(&serde_json::json!({
            "version": "22",
            "moby": true,
            "count": 3
        }));
        assert_eq!(
            opts.get("version"),
            Some(&OptionValue::String("22".to_string()))
        );
        assert_eq!(opts.get("moby"), Some(&OptionValue::Boolean(true)));
        assert!(matches!(opts.get("count"), Some(OptionValue::Number(_))));

        // Non-object (e.g. `dependsOn: { "ref": true }`) → no option entries; what it
        // authors is its `OptionsForm` (#1006).
        assert!(options_from_json(&serde_json::Value::Bool(true)).is_empty());
        assert!(options_from_json(&serde_json::json!("str")).is_empty());
    }

    fn make_downloaded(version: Option<&str>, digest: &str) -> DownloadedFeature {
        DownloadedFeature {
            path: PathBuf::from("/tmp/unused"),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                version: version.map(|s| s.to_string()),
                ..FeatureMetadata::default()
            },
            digest: digest.to_string(),
            manifest_digest: digest.to_string(),
        }
    }

    fn make_downloaded_with_deps(version: &str, digest: &str, deps: &[&str]) -> DownloadedFeature {
        let mut depends_on = HashMap::new();
        for d in deps {
            depends_on.insert(d.to_string(), serde_json::Value::Bool(true));
        }
        DownloadedFeature {
            path: PathBuf::from("/tmp/unused"),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                version: Some(version.to_string()),
                depends_on: depends_on.into_iter().collect(),
                ..FeatureMetadata::default()
            },
            digest: digest.to_string(),
            manifest_digest: digest.to_string(),
        }
    }

    #[test]
    fn build_lockfile_keys_by_user_provided_id() {
        // Mirrors upstream `generateLockfile`: the lockfile key is the
        // user-provided feature ID, not the canonical (no-tag) form.
        let feature_ref = FeatureRef::new(
            "ghcr.io".to_string(),
            "devcontainers".to_string(),
            "node".to_string(),
            Some("1".to_string()),
        );
        let canonical = "ghcr.io/devcontainers/node".to_string();
        let user_id = "ghcr.io/devcontainers/node:1".to_string();

        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(
            canonical.clone(),
            make_downloaded(
                Some("1.6.1"),
                "sha256:1111111111111111111111111111111111111111111111111111111111111111",
            ),
        );

        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), user_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref,
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );

        assert_eq!(lockfile.features.len(), 1);
        let entry = lockfile
            .features
            .get(&user_id)
            .expect("lockfile must be keyed by the user-provided feature ID");
        assert_eq!(entry.version, "1.6.1");
        assert_eq!(
            entry.resolved,
            "ghcr.io/devcontainers/node@sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        assert_eq!(
            entry.integrity,
            "sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        assert!(entry.depends_on.is_none());
    }

    /// #264 guard: the lockfile writer must record the OCI *manifest* digest,
    /// not the layer/blob digest used for on-disk caching — even when they
    /// differ, as they always do in practice.
    #[test]
    fn build_lockfile_uses_manifest_digest_not_layer_digest() {
        let feature_ref = FeatureRef::new(
            "ghcr.io".to_string(),
            "devcontainers".to_string(),
            "python".to_string(),
            Some("1".to_string()),
        );
        let canonical = "ghcr.io/devcontainers/python".to_string();
        let user_id = "ghcr.io/devcontainers/python:1".to_string();

        let layer_digest =
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let manifest_digest =
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
        assert_ne!(layer_digest, manifest_digest);

        let downloaded = DownloadedFeature {
            path: PathBuf::from("/tmp/unused"),
            metadata: FeatureMetadata {
                id: "python".to_string(),
                version: Some("1.2.3".to_string()),
                ..FeatureMetadata::default()
            },
            digest: layer_digest,
            manifest_digest: manifest_digest.clone(),
        };

        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(canonical.clone(), downloaded);
        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), user_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref,
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );

        let entry = lockfile
            .features
            .get(&user_id)
            .expect("lockfile must contain the feature entry");
        assert_eq!(
            entry.resolved,
            format!("ghcr.io/devcontainers/python@{}", manifest_digest)
        );
        assert_eq!(entry.integrity, manifest_digest);
    }

    #[test]
    fn build_lockfile_falls_back_to_tag_when_version_missing() {
        // Some features ship without a `version` in their metadata; rather
        // than block lockfile generation we fall back to the tag the user
        // requested (e.g. "1"). This is best-effort — the WARN is the
        // observable signal that something is off.
        let feature_ref = FeatureRef::new(
            "ghcr.io".to_string(),
            "x".to_string(),
            "y".to_string(),
            Some("3".to_string()),
        );
        let canonical = "ghcr.io/x/y".to_string();
        let user_id = "ghcr.io/x/y:3".to_string();

        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(
            canonical.clone(),
            make_downloaded(
                None,
                "sha256:2222222222222222222222222222222222222222222222222222222222222222",
            ),
        );

        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), user_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref,
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );

        // Tag was "3", so that's the version used for the lockfile entry.
        // Note: "3" is not valid semver, so a subsequent `write_lockfile`
        // call would fail validation — but the assembly itself is best-effort.
        let entry = lockfile.features.get(&user_id).unwrap();
        assert_eq!(entry.version, "3");
    }

    #[test]
    fn build_lockfile_sorts_depends_on_alphabetically() {
        // Upstream `generateLockfile` sorts `dependsOn` so byte-identical
        // output is stable across runs and across implementations.
        let feature_ref = FeatureRef::new(
            "ghcr.io".to_string(),
            "x".to_string(),
            "y".to_string(),
            Some("1".to_string()),
        );
        let canonical = "ghcr.io/x/y".to_string();
        let user_id = "ghcr.io/x/y:1".to_string();

        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(
            canonical.clone(),
            make_downloaded_with_deps(
                "1.0.0",
                "sha256:3333333333333333333333333333333333333333333333333333333333333333",
                &["zeta", "alpha", "mu"],
            ),
        );

        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), user_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref,
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );

        let entry = lockfile.features.get(&user_id).unwrap();
        let deps = entry.depends_on.as_ref().unwrap();
        assert_eq!(deps, &["alpha", "mu", "zeta"]);
    }

    #[test]
    fn build_lockfile_omits_empty_depends_on() {
        let feature_ref = FeatureRef::new(
            "ghcr.io".to_string(),
            "x".to_string(),
            "y".to_string(),
            Some("1".to_string()),
        );
        let canonical = "ghcr.io/x/y".to_string();
        let user_id = "ghcr.io/x/y:1".to_string();

        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(
            canonical.clone(),
            make_downloaded(
                Some("1.0.0"),
                "sha256:4444444444444444444444444444444444444444444444444444444444444444",
            ),
        );

        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), user_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref,
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );

        let entry = lockfile.features.get(&user_id).unwrap();
        assert!(entry.depends_on.is_none());
    }

    /// The reference's `generateLockfile` keeps only `oci` and `direct-tarball`
    /// sources, so a GitHub Releases Feature — which has no digest to pin — is never
    /// recorded (#1012).
    #[test]
    fn build_lockfile_omits_github_releases_features() {
        let release = deacon_core::feature_ref::parse_github_release_feature_id(
            "codspace/myfeatures/helloworld",
        )
        .unwrap();
        let canonical = github_release_install_key(&release);
        let mut downloaded_features = HashMap::new();
        let mut downloaded = make_downloaded(None, "");
        downloaded.digest =
            "sha256:5555555555555555555555555555555555555555555555555555555555555555".to_string();
        downloaded_features.insert(canonical.clone(), downloaded);
        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), release.user_feature_id.clone());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref: github_release_placeholder_ref(&release),
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );
        assert!(lockfile.features.is_empty(), "{:?}", lockfile.features);
    }

    /// #992: the reference's `generateLockfile` records a `direct-tarball` source
    /// keyed by its URL, with `resolved` the URL and `integrity` the archive's
    /// sha256 — the suite's `lockfile/expected.devcontainer-lock.json` entry.
    #[test]
    fn build_lockfile_records_a_direct_tarball_feature_by_its_url() {
        let url = "https://github.com/codspace/features/releases/download/tarball02/devcontainer-feature-docker-in-docker.tgz";
        let tarball = deacon_core::feature_ref::parse_direct_tarball_feature_id(url).unwrap();
        let canonical = direct_tarball_install_key(&tarball);
        let digest = "sha256:41607bd6aba3975adcd0641cc479e67b04abd21763ba8a41ea053bcc04a6a818";
        let mut downloaded_features = HashMap::new();
        downloaded_features.insert(canonical.clone(), make_downloaded(Some("2.0.1"), digest));
        let mut user_id_by_canonical = HashMap::new();
        user_id_by_canonical.insert(canonical.clone(), url.to_string());

        let lockfile = build_lockfile_from_features(
            &[RequestedFeature {
                options_form: OptionsForm::Object,
                canonical_id: canonical,
                feature_ref: direct_tarball_placeholder_ref(&tarball),
                options: HashMap::new(),
            }],
            &downloaded_features,
            &user_id_by_canonical,
        );
        let entry = lockfile.features.get(url).expect("keyed by the URL");
        assert_eq!(entry.version, "2.0.1");
        assert_eq!(entry.resolved, url);
        assert_eq!(entry.integrity, digest);
        assert_eq!(entry.depends_on, None);
    }
}

#[cfg(test)]
mod local_feature_resolution_tests {
    //! Spec parity (#69): `./feature-X` and `../shared/feature` references in
    //! a `devcontainer.json` resolve relative to the config file's directory,
    //! not the workspace folder and not the CWD. These tests pin that
    //! contract for both `up` and any future path that calls
    //! `resolve_and_stage_features` with a config containing local features.
    //!
    //! Docker is not required for these tests — they exercise the parse
    //! path that the issue's reproduction blew up on (`registry: "."`).

    use super::*;
    use deacon_core::container::ContainerIdentity;
    use tempfile::TempDir;

    /// Build a temp tree like the upstream reproduction:
    ///   <root>/
    ///     .devcontainer/
    ///       example/
    ///         devcontainer.json     ← references "./feature-alpha"
    ///         feature-alpha/
    ///           devcontainer-feature.json
    ///           install.sh
    ///
    /// The config sits one level BELOW `.devcontainer/` deliberately: it keeps
    /// the config-relative claim sharp (a workspace-relative resolver would look
    /// in `<root>/feature-alpha` and find nothing) while satisfying the
    /// `.devcontainer/` containment rule #488 added.
    fn build_local_feature_workspace() -> TempDir {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let example = root.join(".devcontainer").join("example");
        std::fs::create_dir_all(&example).unwrap();

        std::fs::write(
            example.join("devcontainer.json"),
            r#"{
  "image": "alpine:3.18",
  "features": { "./feature-alpha": {} }
}
"#,
        )
        .unwrap();

        let feature_dir = example.join("feature-alpha");
        std::fs::create_dir_all(&feature_dir).unwrap();
        std::fs::write(
            feature_dir.join("devcontainer-feature.json"),
            r#"{
  "id": "feature-alpha",
  "version": "1.0.0",
  "name": "Alpha"
}
"#,
        )
        .unwrap();
        std::fs::write(feature_dir.join("install.sh"), "#!/bin/sh\nexit 0\n").unwrap();

        temp
    }

    #[tokio::test]
    async fn local_feature_resolves_relative_to_config_dir() {
        let temp = build_local_feature_workspace();
        let config_path = temp
            .path()
            .join(".devcontainer")
            .join("example")
            .join("devcontainer.json");
        let raw = std::fs::read_to_string(&config_path).unwrap();
        let config: DevContainerConfig = serde_json::from_str(&raw).unwrap();

        let identity = ContainerIdentity::new(temp.path(), &config);

        let staged = resolve_and_stage_features(
            &config,
            &identity,
            &config_path,
            LockfilePolicy::Write,
            None,
        )
        .await
        .expect("local feature should resolve successfully");

        // The installation plan should contain exactly one feature, whose
        // canonical id encodes the resolved absolute path.
        assert_eq!(staged.plan.features.len(), 1);
        let resolved = &staged.plan.features[0];
        assert!(
            resolved.id.starts_with("local:"),
            "local feature canonical id should be 'local:<abs>', got {}",
            resolved.id
        );
        assert!(
            resolved.id.contains("feature-alpha"),
            "canonical id should embed the local feature name, got {}",
            resolved.id
        );

        // The staged tree must contain the feature's contents (install.sh).
        // Walk just one level deep — each feature gets its own subdirectory
        // under `features_source_dir`.
        let mut staged_install_seen = false;
        for sub in std::fs::read_dir(&staged.features_source_dir).unwrap() {
            let sub = sub.unwrap();
            if sub.path().join("install.sh").exists() {
                staged_install_seen = true;
                break;
            }
        }
        assert!(
            staged_install_seen,
            "local feature contents (install.sh) should be copied into the BuildKit context"
        );
    }

    /// #743: a Compose `build.dockerfile:` is a LOCAL read, and buildx 0.37 gates
    /// reading anything outside a declared build context behind an `fs.read`
    /// entitlement. Declaring a directory as a named local context grants it for
    /// that directory, so the merged document has to live INSIDE the content
    /// context — not one level above it, which is where it used to be written and
    /// which failed with `additional privileges requested: pass "--allow=fs.read=…"`
    /// having built nothing.
    ///
    /// Hermetic and version-independent on purpose: the defect only reproduces on
    /// buildx >= 0.37, so a test that needed one would have been green on every
    /// machine that had the bug — including this project's CI until the runner
    /// image moved. This asserts the INVARIANT instead, so moving the write site
    /// back fails here on any buildx.
    #[test]
    fn the_merged_dockerfile_sits_inside_the_declared_feature_content_context() {
        use crate::commands::shared::feature_resolver::{
            feature_staging_dst_folder, feature_staging_root,
        };

        let hash = "0123abcd-build";
        let declared_context = feature_staging_dst_folder(hash);
        let dockerfile = compose_feature_dockerfile_path(hash);

        assert_eq!(
            dockerfile.parent(),
            Some(declared_context.as_path()),
            "the merged Dockerfile must sit in the directory declared as \
             dev_containers_feature_content_source ({}), or a Compose-driven build \
             cannot read it on buildx >= 0.37; got {}",
            declared_context.display(),
            dockerfile.display()
        );
        assert!(
            dockerfile.starts_with(&declared_context),
            "{} must be inside the declared context {}",
            dockerfile.display(),
            declared_context.display()
        );
        // The specific regression: the staging ROOT is the parent of the context,
        // so a document written there is outside every context deacon declares.
        assert_ne!(
            dockerfile.parent(),
            Some(feature_staging_root(hash).as_path()),
            "the staging root is outside the declared build context"
        );
    }

    /// #1026: `up`/`build` staging checks each Feature's options against the
    /// options it declares. In default mode a finding is only a warning (the
    /// message itself is asserted in `deacon_core::feature_strict`): staging
    /// succeeds and the options reach the install plan exactly as authored.
    #[tokio::test]
    async fn staging_warns_on_invalid_feature_options_and_keeps_them() {
        let temp = build_local_feature_workspace();
        let example = temp.path().join(".devcontainer").join("example");
        std::fs::write(
            example
                .join("feature-alpha")
                .join("devcontainer-feature.json"),
            r#"{
  "id": "feature-alpha",
  "version": "1.0.0",
  "name": "Alpha",
  "options": { "channel": { "type": "string", "enum": ["stable", "beta"] } }
}
"#,
        )
        .unwrap();
        let config_path = example.join("devcontainer.json");
        std::fs::write(
            &config_path,
            r#"{
  "image": "alpine:3.18",
  "features": { "./feature-alpha": { "channel": "nightly" } }
}
"#,
        )
        .unwrap();
        let config: DevContainerConfig =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let identity = ContainerIdentity::new(temp.path(), &config);

        let staged = resolve_and_stage_features(
            &config,
            &identity,
            &config_path,
            LockfilePolicy::Write,
            None,
        )
        .await
        .expect("default mode tolerates an invalid option value");

        assert_eq!(
            staged.plan.features[0].options.get("channel"),
            Some(&deacon_core::features::OptionValue::String(
                "nightly".to_string()
            ))
        );
    }

    /// #1027: in default mode a local Feature whose folder name disagrees with
    /// its `id` still stages (one warning; the message is asserted in
    /// `deacon_core::feature_strict`), as the reference stages it.
    #[tokio::test]
    async fn staging_tolerates_a_local_feature_id_mismatch_by_default() {
        let temp = build_local_feature_workspace();
        let example = temp.path().join(".devcontainer").join("example");
        std::fs::write(
            example
                .join("feature-alpha")
                .join("devcontainer-feature.json"),
            r#"{ "id": "alpha", "version": "1.0.0", "name": "Alpha" }"#,
        )
        .unwrap();
        let config_path = example.join("devcontainer.json");
        let config: DevContainerConfig =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let identity = ContainerIdentity::new(temp.path(), &config);

        let staged = resolve_and_stage_features(
            &config,
            &identity,
            &config_path,
            LockfilePolicy::Write,
            None,
        )
        .await
        .expect("default mode tolerates the id mismatch");
        assert_eq!(staged.plan.features.len(), 1);
        assert_eq!(staged.plan.features[0].metadata.id, "alpha");
    }

    #[tokio::test]
    async fn missing_local_feature_path_surfaces_clear_error() {
        // Spec parity (#69): a bad local path must produce a clear error
        // naming both the user-provided reference and the resolution base,
        // rather than the cryptic `registry: "."` OCI failure.
        let temp = TempDir::new().unwrap();
        let example = temp.path().join(".devcontainer").join("example");
        std::fs::create_dir_all(&example).unwrap();
        let config_path = example.join("devcontainer.json");
        std::fs::write(
            &config_path,
            r#"{
  "image": "alpine:3.18",
  "features": { "./missing-feature": {} }
}
"#,
        )
        .unwrap();
        let raw = std::fs::read_to_string(&config_path).unwrap();
        let config: DevContainerConfig = serde_json::from_str(&raw).unwrap();
        let identity = ContainerIdentity::new(temp.path(), &config);

        let err = resolve_and_stage_features(
            &config,
            &identity,
            &config_path,
            LockfilePolicy::Write,
            None,
        )
        .await
        .err()
        .expect("missing local feature path must error");
        let msg = err.to_string();
        assert!(
            msg.contains("./missing-feature"),
            "error must include the user-provided reference, got: {msg}"
        );
        assert!(
            msg.contains("not accessible"),
            "error must explain the failure mode, got: {msg}"
        );
        assert!(
            !msg.contains("registry"),
            "error must NOT misclassify the local path as an OCI ref, got: {msg}"
        );
    }
}

#[cfg(test)]
mod concurrent_fetch_tests {
    use super::*;
    use deacon_core::oci::{FeatureFetcher, HttpClient, HttpResponse};
    use deacon_core::retry::{JitterStrategy, RetryConfig};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    type HttpResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

    /// A registry that answers every request with an error naming the URL, after a
    /// delay, and records how many requests were in flight at once. The FIRST
    /// Feature's requests are the slowest, so an implementation that reported
    /// outcomes in completion order would put it last.
    #[derive(Default)]
    struct SlowRegistry {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    impl SlowRegistry {
        async fn answer(&self, url: &str) -> HttpResult<()> {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            let delay = if url.contains("/acme/f0/") { 300 } else { 60 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Err(format!("unreachable: {url}").into())
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for SlowRegistry {
        async fn get(&self, url: &str) -> HttpResult<bytes::Bytes> {
            self.answer(url).await.map(|_| bytes::Bytes::new())
        }
        async fn get_with_headers(
            &self,
            url: &str,
            _headers: HashMap<String, String>,
        ) -> HttpResult<bytes::Bytes> {
            self.answer(url).await.map(|_| bytes::Bytes::new())
        }
        async fn get_with_headers_and_response(
            &self,
            url: &str,
            _headers: HashMap<String, String>,
        ) -> HttpResult<HttpResponse> {
            self.answer(url).await?;
            unreachable!("answer always fails")
        }
        async fn head(&self, url: &str, _headers: HashMap<String, String>) -> HttpResult<u16> {
            self.answer(url).await.map(|_| 404)
        }
    }

    #[tokio::test]
    async fn fetches_overlap_bounded_and_report_in_declaration_order() {
        let cache = tempfile::tempdir().unwrap();
        let no_retries = RetryConfig::new(
            0,
            Duration::from_millis(1),
            Duration::from_millis(1),
            JitterStrategy::default(),
        );
        let fetcher = FeatureFetcher::with_retry_config(
            SlowRegistry::default(),
            cache.path().to_path_buf(),
            no_retries,
        );
        let refs: Vec<(String, FeatureRef)> = (0..12)
            .map(|i| {
                let r = FeatureRef::new(
                    "ghcr.io".to_string(),
                    "acme".to_string(),
                    format!("f{i}"),
                    Some("1".to_string()),
                );
                (r.reference(), r)
            })
            .collect();
        let fetches: Vec<FeatureFetch<'_>> = refs
            .iter()
            .map(|(id, r)| FeatureFetch {
                canonical_id: id,
                feature_ref: r,
                user_feature_id: id,
            })
            .collect();

        let outcomes =
            fetch_features_concurrently(&fetcher, &fetches, &LockfilePins::default()).await;

        assert_eq!(outcomes.len(), 12);
        for (i, outcome) in outcomes.iter().enumerate() {
            let err = format!("{:#}", outcome.as_ref().expect_err("every fetch fails"));
            assert!(
                err.contains(&format!("/acme/f{i}/")),
                "outcome {i} must be feature f{i}'s, got: {err}"
            );
        }
        let max = fetcher_client_max_in_flight(&fetcher);
        assert!(max > 1, "fetches must overlap, max in flight was {max}");
        assert!(
            max <= FEATURE_FETCH_CONCURRENCY,
            "at most {FEATURE_FETCH_CONCURRENCY} at once, max in flight was {max}"
        );
    }

    fn fetcher_client_max_in_flight(fetcher: &FeatureFetcher<SlowRegistry>) -> usize {
        fetcher.client().max_in_flight.load(Ordering::SeqCst)
    }
}

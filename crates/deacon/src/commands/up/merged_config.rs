//! Configuration merging logic for the up command.
//!
//! This module contains:
//! - `MergedConfigurationOptions` - Options for building enriched merged configuration
//! - `build_merged_configuration_with_options` - Build enriched merged configuration
//! - `inspect_for_merged_configuration` - Inspect container/image for labels
//! - `extract_feature_metadata_from_config` - Extract feature metadata from config
//! - `extract_feature_metadata_from_resolved` - Extract feature metadata from resolved features

use anyhow::Result;
use deacon_core::config::DevContainerConfig;
use deacon_core::docker::Docker;
use deacon_core::dockerfile_generator::FeatureInstallEnv;
use deacon_core::features::ResolvedFeature;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use tracing::debug;

/// Options for building enriched merged configuration with label metadata.
#[derive(Debug, Default)]
pub(crate) struct MergedConfigurationOptions {
    /// Labels from the image (devcontainer.metadata label, etc.)
    pub image_labels: Option<HashMap<String, String>>,
    /// Reference to the source image
    pub image_ref: Option<String>,
    /// Labels from the running container
    pub container_labels: Option<HashMap<String, String>>,
    /// ID of the running container
    pub container_id: Option<String>,
    /// Compose service name (for service-aware provenance)
    pub service_name: Option<String>,
    /// Resolved features from installation plan (contains full metadata)
    pub resolved_features: Option<Vec<deacon_core::features::ResolvedFeature>>,
}

/// Build enriched merged configuration with optional label metadata.
///
/// Use this variant when image/container labels are available from Docker inspection.
pub(crate) fn build_merged_configuration_with_options(
    config: &DevContainerConfig,
    config_path: &Path,
    options: MergedConfigurationOptions,
) -> Result<serde_json::Value> {
    use deacon_core::config::merge::{EnrichedMergedConfiguration, LabelSet, LayeredConfigMerger};

    // Get base merged configuration with layer provenance
    let merged = LayeredConfigMerger::merge_with_provenance(&[(config.clone(), config_path)], true);

    // Extract feature metadata entries from config.features
    // Per spec: preserve order of features as declared in configuration
    // Prefer resolved features (full metadata) over config extraction (minimal)
    let feature_metadata = if let Some(ref resolved) = options.resolved_features {
        extract_feature_metadata_from_resolved(resolved, options.service_name.clone())
    } else {
        extract_feature_metadata_from_config(config.features())
    };

    // Create enriched configuration with feature metadata
    let mut enriched =
        EnrichedMergedConfiguration::from_merged(merged).with_feature_metadata(feature_metadata);

    // Add image metadata if available
    // Per spec: keep field present with null labels when image was inspected but had no labels
    if options.image_labels.is_some() || options.image_ref.is_some() {
        enriched = enriched.with_image_metadata(LabelSet::from_image(
            options.image_labels,
            options.image_ref,
        ));
    }

    // Add container metadata if available
    // Per spec: keep field present with null labels when container was inspected but had no labels
    if options.container_labels.is_some() || options.container_id.is_some() {
        let label_set = if let Some(service) = &options.service_name {
            LabelSet::from_service(service, options.container_labels, options.container_id)
        } else {
            LabelSet::from_container(options.container_labels, options.container_id)
        };
        enriched = enriched.with_container_metadata(label_set);
    }

    Ok(serde_json::to_value(enriched)?)
}

/// Collect the container's and the image's labels for merged configuration enrichment.
///
/// This async helper consolidates the logic used across multiple enrichment sites
/// (compose reconnect, fresh compose, single container) to eliminate code duplication
/// and ensure consistent use of the injected runtime abstraction.
///
/// # Arguments
/// * `docker` - Container runtime implementing the Docker trait
/// * `container` - The inspect of the container the caller already holds; its labels are
///   fixed at create time, so it is read rather than inspected again
/// * `image_ref` - Optional image reference to inspect for labels
/// * `service_name` - Optional compose service name for service-aware provenance
/// * `resolved_features` - Optional resolved features from installation plan
pub(crate) async fn inspect_for_merged_configuration(
    docker: &impl Docker,
    container: &deacon_core::docker::ContainerInfo,
    image_ref: Option<&str>,
    service_name: Option<String>,
    resolved_features: Option<Vec<deacon_core::features::ResolvedFeature>>,
) -> MergedConfigurationOptions {
    let container_labels = if container.labels.is_empty() {
        None
    } else {
        Some(container.labels.clone())
    };

    // Inspect image to get labels
    let image_labels = if let Some(img_ref) = image_ref {
        if let Ok(Some(info)) = docker.inspect_image(img_ref).await {
            if info.labels.is_empty() {
                None
            } else {
                Some(info.labels)
            }
        } else {
            None
        }
    } else {
        None
    };

    MergedConfigurationOptions {
        image_labels,
        image_ref: image_ref.map(String::from),
        container_labels,
        container_id: Some(container.id.clone()),
        service_name,
        resolved_features,
    }
}

/// Extract feature metadata entries from the config features field.
///
/// Features in config are stored as a JSON object mapping feature IDs to options.
/// This function extracts each feature as a FeatureMetadataEntry with:
/// - id: The feature identifier (key)
/// - options: The options value (may be empty object, boolean true, or object with options)
/// - provenance: Order index based on declaration order
///
/// **Note on phased implementation (see research.md Decision 6)**:
/// This uses `from_config_entry()` which extracts minimal metadata from config.
/// Full feature metadata (version, name, description, etc.) requires resolved
/// `FeatureMetadata` which isn't available at this point in the flow. Use
/// `from_resolved()` when resolved features are threaded through.
///
/// Per the spec, we preserve declaration order. Since JSON objects don't guarantee
/// order, we iterate over the object but this may not be deterministic across
/// implementations. For truly deterministic ordering, the config would need to be
/// parsed with order-preserving deserialization.
pub(crate) fn extract_feature_metadata_from_config(
    features: &serde_json::Value,
) -> Vec<deacon_core::config::merge::FeatureMetadataEntry> {
    use deacon_core::config::merge::FeatureMetadataEntry;

    let Some(features_obj) = features.as_object() else {
        return vec![];
    };

    features_obj
        .iter()
        .enumerate()
        .map(|(order, (id, options))| {
            FeatureMetadataEntry::from_config_entry(id.clone(), options.clone(), order)
        })
        .collect()
}

/// Extract feature metadata entries from resolved features.
///
/// This uses the full resolved feature metadata including version, name,
/// description, etc. from the installation plan.
pub(crate) fn extract_feature_metadata_from_resolved(
    features: &[deacon_core::features::ResolvedFeature],
    service: Option<String>,
) -> Vec<deacon_core::config::merge::FeatureMetadataEntry> {
    use deacon_core::config::merge::FeatureMetadataEntry;

    features
        .iter()
        .enumerate()
        .map(|(order, f)| {
            // Convert options HashMap<String, OptionValue> to serde_json::Value
            let options = serde_json::to_value(&f.options).ok();
            FeatureMetadataEntry::from_resolved(
                f.id.clone(),
                f.source.clone(),
                options,
                &f.metadata,
                order,
                service.clone(),
            )
        })
        .collect()
}

/// Merge image metadata into the resolved configuration.
///
/// This is the call-site invoked during configuration resolution, before the
/// image is built or pulled. The image isn't locally available yet, so the
/// real merge happens later in [`merge_image_metadata_and_inspect`]
/// once the image has materialized. We keep this thin stub at the resolution
/// stage so future enhancements (e.g. pre-pull) have a hook.
pub(crate) async fn merge_image_metadata_into_config(
    config: DevContainerConfig,
    _workspace_folder: &Path,
) -> Result<DevContainerConfig> {
    if let Some(image_name) = &config.image {
        debug!(
            "Image-based configuration detected: {} (metadata merge deferred to post-build)",
            image_name
        );
    } else {
        debug!("No image specified in configuration - skipping image metadata merge");
    }

    Ok(config)
}

/// Inspect `image_ref` in the local image store, pulling it first when it is
/// not there (#840).
///
/// This is the reference CLI's `inspectDockerImage(params, image, pullImageOnError
/// = true)`: inspect; on a miss, pull; inspect again. (The reference tries to read
/// the image's configuration from the registry before falling back to the pull;
/// deacon goes straight to the pull, which leaves the image where the very next
/// step — creating the container — needs it anyway.)
///
/// Inspecting FIRST is what keeps a local-only image — a tag deacon or the user
/// just built, one loaded from a tarball — working: it is never pulled. A pull
/// that fails is an ERROR naming the image and carrying the runtime's own
/// diagnostic; there is no fallback to "no metadata", because that fallback is
/// exactly how the first `up` on a cold store silently dropped `remoteUser`,
/// `capAdd`, `securityOpt`, `init` and the image's lifecycle hooks while the
/// second `up` honored them. A failed INSPECT is treated like a miss, as the
/// reference treats it: the pull then decides, and reports.
///
/// The pull goes through [`Docker::pull_image`], i.e. the runtime's own command
/// builder — `--docker-path`, `--docker-arg` and Podman's image-reference
/// qualification all apply.
pub(crate) async fn inspect_or_pull_image(
    docker: &impl Docker,
    image_ref: &str,
) -> Result<deacon_core::docker::ImageInfo> {
    use anyhow::Context;

    match docker.inspect_image(image_ref).await {
        Ok(Some(info)) => return Ok(info),
        Ok(None) => debug!(
            "Image '{}' is not in the local image store; pulling it to read its \
             devcontainer.metadata (#840)",
            image_ref
        ),
        Err(e) => debug!(
            "Inspecting image '{}' failed ({}); pulling it to read its \
             devcontainer.metadata (#840)",
            image_ref, e
        ),
    }

    docker.pull_image(image_ref).await.with_context(|| {
        format!(
            "Image '{}' is not in the local image store and could not be pulled",
            image_ref
        )
    })?;

    docker
        .inspect_image(image_ref)
        .await
        .with_context(|| format!("Failed to inspect image '{}' after pulling it", image_ref))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Image '{}' was pulled but is still not in the local image store",
                image_ref
            )
        })
}

/// Obtain the image a build derives from, before the build, failing the run when
/// it cannot be inspected (#929).
///
/// `image` is the base a Dockerfile's target stage resolves to
/// ([`deacon_core::dockerfile_utils::resolve_base_image`]), a Compose service's
/// `image:`, or an image-reference configuration's `image`. The reference reads
/// its `devcontainer.metadata` and `USER` with `inspectDockerImage(…, true)`
/// before it builds anything (`getImageBuildInfoFromDockerfile` /
/// `getImageBuildInfoFromImage`) and fails the run when the inspect, the registry
/// lookup and `docker pull` all fail — even where BuildKit could still build,
/// e.g. a `FROM mybase` that a `--build-context mybase=docker-image://…` (or a
/// Compose `additional_contexts:` entry) supplies. MEASURED at oracle 0.93.0:
/// `build` and `up` exit 1 with `Command failed: docker pull mybase`, on
/// Dockerfile and Compose configurations alike. deacon used to log the pull
/// failure and build an image missing every entry the base would have
/// contributed.
///
/// `scratch` fails first, without asking the engine
/// ([`deacon_core::dockerfile_utils::ensure_inspectable_base_image`], #916), and
/// `None` — an `ARG` that resolved to nothing — inspects nothing, as the
/// reference's `baseImage && await inspectDockerImage(baseImage)` does. The
/// reference's message is `Command failed: docker pull <image>`; deacon's names the
/// image as the build's base and carries the runtime's diagnostic.
pub(crate) async fn require_base_image(
    docker: &impl Docker,
    image: Option<&str>,
) -> Result<Option<deacon_core::docker::ImageInfo>> {
    deacon_core::dockerfile_utils::ensure_inspectable_base_image(image)?;
    let Some(image) = image else {
        return Ok(None);
    };
    // One sentence naming the image, with the runtime's own diagnostic, rather than
    // the engine error it wraps: `up` reports a bare `DockerError` as "Docker CLI
    // operation failed", which does not say that it was the BASE that is missing.
    inspect_or_pull_image(docker, image)
        .await
        .map(Some)
        .map_err(|e| {
            anyhow::anyhow!(
                "The base image '{image}' the build derives from could not be inspected or \
                 pulled: {}",
                e.root_cause()
            )
        })
}

/// [`merge_image_metadata_and_inspect`] without the inspect; the tests' entry point.
#[cfg(test)]
pub(crate) async fn merge_image_metadata_after_image_ready(
    docker: &impl Docker,
    image_ref: &str,
    user_config: DevContainerConfig,
) -> Result<DevContainerConfig> {
    Ok(
        merge_image_metadata_and_inspect(docker, image_ref, user_config)
            .await?
            .0,
    )
}

/// Merge the image's `devcontainer.metadata` LABEL into the user config.
///
/// Per the upstream spec (`docs/specs/devcontainer-reference.md` § Image
/// Metadata): when an image is used, the CLI MUST read the
/// `devcontainer.metadata` LABEL — either a single partial `devcontainer.json`
/// object or an array of partial entries — and merge each entry into the resolved configuration with
/// **lower precedence than the user's devcontainer.json**.
///
/// The image is obtained first with [`inspect_or_pull_image`]: an `image:`
/// configuration's image is usually NOT in the local store yet when this runs
/// (#840), and the merge must not depend on whether some earlier `up` happened
/// to pull it. A feature-extended or Dockerfile-built tag is already local and
/// is only inspected.
///
/// Behaviour (#70, #840):
/// - If the image is absent locally and cannot be pulled, FAIL with the pull's
///   diagnostic. Creating the container would need the same pull, so this
///   moves the failure earlier rather than adding one — and it never proceeds
///   with a configuration missing the image's `remoteUser`, `capAdd`, hooks …
/// - If the LABEL is absent, return the config unchanged.
/// - If the LABEL is present but malformed (not valid JSON, or entries
///   that don't deserialize as `DevContainerConfig`), surface a warn with
///   the parse error and return the config unchanged. We do not fail the
///   `up` flow on a bad image label — the spec says image metadata is the
///   *lower-precedence* layer, so a broken label simply contributes nothing.
/// - On success, each entry is folded into the resolved config via the
///   existing `ConfigMerger`, with the user's config winning on conflict.
///
/// The image's inspect is handed back too, so a later step that needs it
/// (`updateRemoteUserUID` reads the image's `USER` and platform) does not ask the engine
/// again.
pub(crate) async fn merge_image_metadata_and_inspect(
    docker: &impl Docker,
    image_ref: &str,
    user_config: DevContainerConfig,
) -> Result<(DevContainerConfig, deacon_core::docker::ImageInfo)> {
    let info = inspect_or_pull_image(docker, image_ref).await?;

    let config = apply_metadata_label(
        &format!("Image '{}'", image_ref),
        info.labels.get("devcontainer.metadata"),
        user_config,
    );
    Ok((config, info))
}

/// Fold the `devcontainer.metadata` label a CREATED container carries into
/// `user_config`, at lower precedence than the user's configuration (#842).
///
/// For a Compose `build:` service that declares no Features, the image the
/// service runs does not exist until `docker compose up` has built it, so
/// [`merge_image_metadata_and_inspect`] has nothing to read beforehand.
/// The container inherits its image's labels, and the reference reads the
/// metadata from the container at exactly this point (`getContainerProperties`
/// after `startContainer`). Only call this where nothing was merged before the
/// container was created: a label deacon stamped already includes the
/// configuration's own entry, and folding it again would repeat every
/// concatenated field.
///
/// `Config.Labels` is fixed at create time, so the inspect of the container the caller
/// already holds is read rather than a new one.
pub(crate) fn merge_inspected_container_metadata(
    info: &deacon_core::docker::ContainerInfo,
    user_config: DevContainerConfig,
) -> DevContainerConfig {
    apply_metadata_label(
        &format!("Container '{}'", info.id),
        info.labels.get("devcontainer.metadata"),
        user_config,
    )
}

/// Resolve the four spec-mandated feature-install env vars (`_REMOTE_USER`,
/// `_REMOTE_USER_HOME`, `_CONTAINER_USER`, `_CONTAINER_USER_HOME`) for a
/// feature build on top of `base_image`.
///
/// Why this exists (#89): the feature build bakes these values into the
/// generated Dockerfile, so they must be known *before* the build runs. But
/// `remoteUser` frequently comes from the base image's `devcontainer.metadata`
/// LABEL rather than the user's devcontainer.json — e.g.
/// `mcr.microsoft.com/devcontainers/base` declares `{"remoteUser": "vscode"}` —
/// and [`merge_image_metadata_and_inspect`] only folds that in *after*
/// the build. Resolving from the user config alone therefore emitted
/// `_REMOTE_USER=""`, which silently breaks any feature that does
/// `su - "$_REMOTE_USER" -c ...`.
///
/// Precedence (mirrors upstream `@devcontainers/cli`):
/// `remoteUser` → user config, else image metadata, else `containerUser`;
/// `containerUser` → user config, else image metadata, else the image's
/// baked-in `USER`, else `root`.
///
/// The metadata is applied to a **clone** of the config purely to derive the
/// effective users; the clone is discarded. The real merge stays where it is,
/// post-build. This is deliberate — the feature-extended image inherits the
/// base's `devcontainer.metadata` LABEL verbatim (deacon emits no LABEL of its
/// own), so merging here *and* post-build would fold the same entries twice and
/// duplicate concatenated fields like `runArgs`. Sharing
/// [`apply_metadata_label`] keeps this resolution byte-identical to the
/// post-build merge.
///
/// Best-effort: if the image can't be inspected or pulled we warn and fall back
/// to the user config alone. We don't fail the build — configs whose features
/// never read `_REMOTE_USER` are unaffected — but the warning makes the gap
/// visible instead of silent.
/// `dockerfile_user` is the `USER` the Dockerfile being built declares, when the
/// caller has one to offer. It takes the place of the base image's baked-in
/// `USER` — upstream's `imageBuildInfo.user` is
/// `findUserStatement(…) || imageDetails.Config.User || 'root'` — and, like it,
/// still yields to a `containerUser` the config or the image metadata declares.
pub(crate) async fn resolve_feature_install_env(
    docker: &impl Docker,
    base_image: &str,
    config: &DevContainerConfig,
    dockerfile_user: Option<&str>,
) -> FeatureInstallEnv {
    let info = match docker.ensure_image_available(base_image).await {
        Ok(Some(info)) => Some(info),
        Ok(None) => {
            tracing::warn!(
                "Image '{}' is unavailable locally and could not be pulled; resolving \
                 feature install env (_REMOTE_USER, _CONTAINER_USER) from devcontainer.json \
                 alone. Features that depend on these may misbehave — set \"remoteUser\" / \
                 \"containerUser\" explicitly to be sure (#89).",
                base_image
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                "Failed to inspect image '{}' while resolving feature install env \
                 (_REMOTE_USER, _CONTAINER_USER); falling back to devcontainer.json alone: {}",
                base_image,
                e
            );
            None
        }
    };

    let Some(info) = info else {
        return resolve_feature_install_env_from_image(base_image, None, dockerfile_user, config);
    };

    // The image was inspected successfully, so an absent `Config.User` really
    // does mean `root` (upstream: `imageDetails.Config.User || 'root'`).
    let image_user = dockerfile_user.unwrap_or_else(|| info.user.as_deref().unwrap_or("root"));

    let env = resolve_feature_install_env_from_image(
        base_image,
        info.labels.get("devcontainer.metadata"),
        Some(image_user),
        config,
    );

    debug!(
        remote_user = ?env.remote_user,
        container_user = ?env.container_user,
        image_user = %image_user,
        "Resolved feature install env from image metadata + config (#89)"
    );

    env
}

/// Pure helper behind [`resolve_feature_install_env`]. Extracted so the
/// precedence rules can be unit-tested without a Docker mock (mirrors
/// [`apply_metadata_label`]).
///
/// `image_user` is `None` when the image could not be inspected at all — in
/// which case there is no metadata label either and resolution degrades to the
/// user config alone.
pub(crate) fn resolve_feature_install_env_from_image(
    base_image: &str,
    label: Option<&String>,
    image_user: Option<&str>,
    config: &DevContainerConfig,
) -> FeatureInstallEnv {
    // Fold the image's metadata in at lower precedence than the user config,
    // then read the effective users back off the result.
    let effective = apply_metadata_label(&format!("Image '{}'", base_image), label, config.clone());

    FeatureInstallEnv::resolve(
        effective.effective_remote_user().as_deref(),
        effective.effective_container_user().as_deref(),
        image_user,
    )
}

/// Pure helper: merge the given `devcontainer.metadata` label (raw JSON string)
/// into `user_config`. Extracted from [`merge_image_metadata_and_inspect`]
/// so the parse + merge logic can be unit-tested without a Docker mock (#70).
///
/// `source` is a human-readable descriptor of where the label came from (e.g.
/// `image 'alpine:3.18'`, `container 'c0ffee'`) and is used only for
/// diagnostics. The fold itself is source-agnostic: `container_metadata::
/// resolve_config_against_container` feeds it a CONTAINER inspect's label
/// (#527), which is the same array shape.
pub(crate) fn apply_metadata_label(
    source: &str,
    label_value: Option<&String>,
    user_config: DevContainerConfig,
) -> DevContainerConfig {
    use deacon_core::config::{ConfigMerger, LifecycleHookLayer};

    let Some(label_json) = label_value else {
        debug!(
            "{} has no devcontainer.metadata label; nothing to merge (#70)",
            source
        );
        return user_config;
    };

    // The label may be a single object or an array of partial config entries;
    // both forms are accepted per the image-metadata spec (#70, #300).
    let entries: Vec<DevContainerConfig> =
        match deacon_core::config::parse_image_metadata_label(label_json) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    "{} has a devcontainer.metadata label that is not a valid \
                     devcontainer metadata object/array; proceeding without merge: {}",
                    source,
                    e
                );
                return user_config;
            }
        };

    if entries.is_empty() {
        return user_config;
    }

    debug!(
        "Merging {} entry(ies) from {} devcontainer.metadata label as the \
         lower-precedence layer (#70)",
        entries.len(),
        source
    );

    // The five lifecycle hooks do NOT last-win: the spec's image-metadata Merge
    // Logic table gives each one a "Collected list of all <phase>Commands", with
    // "the devcontainer.json is considered last" — so an image hook and a
    // devcontainer.json hook for the SAME phase both run, image first (#467).
    // The fold below is last-wins by construction (correct for `remoteUser`,
    // `containerEnv`, `waitFor` and every other row of that table), so record
    // the entries' hooks as ordered layers first and let
    // `aggregate_lifecycle_commands` replay them ahead of the config's own.
    //
    // Collected BEFORE the fold, because after it the entries' hooks are gone.
    let hook_layers: Vec<LifecycleHookLayer> = entries
        .iter()
        .filter_map(LifecycleHookLayer::from_config)
        .collect();
    // The config's OWN hooks, which the fold must not blend the entries' into.
    let config_own_hooks = LifecycleHookLayer::of(&user_config);

    // Spec ordering: image metadata is lower precedence, user config is
    // higher. ConfigMerger::merge_image_metadata folds left-to-right with later
    // entries winning, so push image entries first then the user config.
    let mut chain: Vec<DevContainerConfig> = entries;
    chain.push(user_config);
    let mut merged = ConfigMerger::merge_image_metadata(&chain);

    // Each hook now has exactly one home. The five singular fields carry only
    // what the devcontainer.json itself declared — restored here because the
    // fold's last-wins would otherwise leave an ENTRY's hook in a field the
    // config left unset, and `aggregate_lifecycle_commands` reads both the
    // layers and the singular fields, so that hook would run TWICE.
    config_own_hooks.apply_to(&mut merged);

    // Prepend: these layers sit below anything the config already carried.
    // (`merge_configs` concatenates the chain's own layers, which are empty here
    // — the entries are freshly parsed from the label — so this is the only
    // place the image's layers enter.)
    if !hook_layers.is_empty() {
        let mut layers = hook_layers;
        layers.append(&mut merged.metadata_lifecycle_layers);
        merged.metadata_lifecycle_layers = layers;
    }
    merged
}

/// The properties upstream picks from the **configuration** for a
/// `devcontainer.metadata` entry (`pickConfigProperties`, the `SV` list in the
/// pinned oracle 0.87.0 bundle). Deliberately ordered as upstream orders it.
///
/// Note there is no `entrypoint` here: `entrypoint` is a *Feature* property (see
/// [`FEATURE_PICK`]), not a `devcontainer.json` one, and upstream picks it only
/// from Features.
const CONFIG_PICK: &[&str] = &[
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
    "waitFor",
    "customizations",
    "mounts",
    "containerEnv",
    "containerUser",
    "init",
    "privileged",
    "capAdd",
    "securityOpt",
    "remoteUser",
    "userEnvProbe",
    "remoteEnv",
    "overrideCommand",
    "portsAttributes",
    "otherPortsAttributes",
    "forwardPorts",
    "shutdownAction",
    "updateRemoteUserUID",
    "hostRequirements",
];

/// The properties upstream picks from an installed **Feature** for its
/// `devcontainer.metadata` entry (`pickFeatureProperties`, the `RV` list in the
/// pinned oracle 0.87.0 bundle).
///
/// `containerEnv` is intentionally absent: a Feature's `containerEnv` is baked
/// into the feature-extended image's own `ENV`, so upstream does not re-record
/// it in the label. Copying it here would double-count it on read-back.
const FEATURE_PICK: &[&str] = &[
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
    "init",
    "privileged",
    "capAdd",
    "securityOpt",
    "entrypoint",
    "mounts",
    "customizations",
];

/// Pick `keys` out of a serialized record, dropping null/empty values.
///
/// The drop is what stands in for upstream's `key in object` test. Upstream
/// picks from the *parsed JSON document*, so a key the author never wrote is
/// simply absent; deacon picks from a typed struct, whose serialization
/// materializes a default (`[]`, `null`) for every unset field. Without the
/// drop, deacon would record keys the author never wrote — a bigger divergence
/// than losing an authored-but-empty `"securityOpt": []`.
fn pick_nonempty(record: &serde_json::Value, keys: &[&str]) -> serde_json::Map<String, Value> {
    let mut picked = serde_json::Map::new();
    if let Some(full) = record.as_object() {
        for k in keys {
            if let Some(v) = full.get(*k) {
                let empty = match v {
                    serde_json::Value::Null => true,
                    serde_json::Value::Array(a) => a.is_empty(),
                    serde_json::Value::Object(o) => o.is_empty(),
                    serde_json::Value::String(s) => s.is_empty(),
                    _ => false,
                };
                if !empty {
                    picked.insert((*k).to_string(), v.clone());
                }
            }
        }
    }
    picked
}

/// Serialize the config's metadata-relevant ("picked") properties into a single
/// `devcontainer.metadata` entry (#322). This is the entry deacon appends after
/// the image's own metadata entries and the Feature entries, so config living
/// only in devcontainer.json — notably `remoteEnv` — is recoverable from the
/// container by exec/read-configuration/set-up. Mirrors upstream
/// `pickConfigProperties`. Null/empty values are dropped so the entry stays
/// minimal.
///
/// **Pass the config as authored, before variable substitution** (#373). The
/// reference records `pick(config.raw, …)`, so a mount written
/// `source=${localWorkspaceFolder}/ro,…` is recorded with the template intact.
/// Recording the substituted value bakes the *building* machine's filesystem
/// layout into a label that travels with the image, making it wrong for every
/// consumer but the one that produced it.
///
/// `omit` names config properties to leave out of the entry even when authored — the
/// reference's `omitDevcontainerPropertyOverride`. See [`config_entry_omissions`].
pub(crate) fn config_metadata_entry(
    config: &DevContainerConfig,
    omit: &[&str],
) -> serde_json::Value {
    let mut full = serde_json::to_value(config).unwrap_or(serde_json::Value::Null);
    // The reference picks from the parsed document, so a `null` the author wrote inside
    // a picked property (`containerEnv: {"CB": null}`, which deacon types as the string
    // `"null"`) is recorded as `null` (#932). A top-level `null` is put back too, and
    // then dropped by the pick like any other empty value.
    config.insert_authored_nulls(&mut full, |_| false);
    let keys: Vec<&str> = CONFIG_PICK
        .iter()
        .copied()
        .filter(|k| !omit.contains(k))
        .collect();
    serde_json::Value::Object(pick_nonempty(&full, &keys))
}

/// The config properties `up` leaves out of the `devcontainer.metadata` config
/// entry it stamps (#987): `remoteEnv` under `--omit-config-remote-env-from-metadata`,
/// nothing otherwise. The reference's `getOmitDevcontainerPropertyOverride`
/// (`containerFeatures.ts`), applied on every path that writes the label (image,
/// Dockerfile, Compose).
///
/// Only the LABEL loses the property. The configuration `up` runs lifecycle hooks
/// with, and the merged configuration it reports, still carry `remoteEnv` — the
/// reference omits it from the label alone, so a secret-bearing `remoteEnv` is not
/// persisted on the container while the hooks still see it.
pub(crate) fn config_entry_omissions(omit_config_remote_env: bool) -> &'static [&'static str] {
    if omit_config_remote_env {
        &["remoteEnv"]
    } else {
        &[]
    }
}

/// Serialize one installed Feature into its `devcontainer.metadata` entry
/// (#373): `{"id": <feature id as written in devcontainer.json>, …picked}`.
///
/// The reference records one such entry per installed Feature, which is what
/// lets a consumer reading the label back reconstruct the Feature set an image
/// carries. `id` comes from [`ResolvedFeature::source`] — the reference uses
/// `sourceInformation.userFeatureId`, i.e. the key exactly as authored
/// (`./features/conf-env`, `ghcr.io/owner/repo/feat:1`), not deacon's internal
/// canonical id (`local:/abs/path`).
///
/// The picked properties named in `omit` are left out — the reference's
/// `omitPropertyOverride` for Feature entries (`getDevcontainerMetadata`,
/// `imageMetadata.ts:291`), which `build --skip-persisting-customizations-from-features`
/// sets to `['customizations']` (`containerFeatures.ts:251`). `id` is never omitted.
pub(crate) fn feature_metadata_entry(
    feature: &ResolvedFeature,
    omit: &[&str],
) -> serde_json::Value {
    let mut entry = serde_json::Map::new();
    entry.insert(
        "id".to_string(),
        serde_json::Value::String(feature.source.clone()),
    );
    let full = serde_json::to_value(&feature.metadata).unwrap_or(serde_json::Value::Null);
    let keys: Vec<&str> = FEATURE_PICK
        .iter()
        .copied()
        .filter(|k| !omit.contains(k))
        .collect();
    entry.extend(pick_nonempty(&full, &keys));
    serde_json::Value::Object(entry)
}

/// The Feature properties `build` leaves out of each Feature's `devcontainer.metadata`
/// entry: `customizations` under `--skip-persisting-customizations-from-features`,
/// nothing otherwise (`containerFeatures.ts`: `omitPropertyOverride`).
pub(crate) fn feature_entry_omissions(skip_customizations: bool) -> &'static [&'static str] {
    if skip_customizations {
        &["customizations"]
    } else {
        &[]
    }
}

/// The `devcontainer.metadata` entries for an image plus the config and Features
/// deacon is about to apply to it (#322): the image's own metadata entries (from
/// its `devcontainer.metadata` LABEL, which the feature-extended image inherits
/// from the base), then one entry per installed Feature
/// ([`feature_metadata_entry`], #373), then the config entry from
/// [`config_metadata_entry`]. That is upstream's
/// `[...baseImageMetadata.raw, ...featureEntries, pickConfigProperties(config.raw)]`,
/// lowest precedence first.
///
/// `config` MUST be the configuration as authored — before variable
/// substitution — for the reason spelled out on [`config_metadata_entry`].
///
/// The two consumers differ in what an EMPTY list means, which is why they share
/// the entries rather than the serialized label: `up` stamps `[]` on the container
/// regardless (see [`build_container_metadata_label`]), while `build` writes no
/// label at all — both measured against the pinned oracle 0.87.0.
/// `image_ref` is `None` when there is no image to inherit from — a Dockerfile
/// whose base cannot be resolved to a concrete name (`FROM scratch`, an unset
/// `ARG`). The Feature and config entries are still recorded; only the inherited
/// ones are absent, which is what "nothing to inherit" means.
pub(crate) async fn container_metadata_entries(
    docker: &impl Docker,
    image_ref: Option<&str>,
    config: &DevContainerConfig,
    features: &[ResolvedFeature],
    omit: &[&str],
    feature_omit: &[&str],
) -> Vec<serde_json::Value> {
    let inspected = match image_ref {
        Some(r) => docker.inspect_image(r).await.ok().flatten(),
        None => None,
    };
    metadata_entries_for_image(inspected.as_ref(), config, features, omit, feature_omit)
}

/// [`container_metadata_entries`] over an inspect of the image the caller already
/// holds (`None`: no image, or none could be inspected — nothing is inherited).
pub(crate) fn metadata_entries_for_image(
    inspected: Option<&deacon_core::docker::ImageInfo>,
    config: &DevContainerConfig,
    features: &[ResolvedFeature],
    omit: &[&str],
    feature_omit: &[&str],
) -> Vec<serde_json::Value> {
    let mut entries: Vec<serde_json::Value> = match inspected {
        Some(info) => match info.labels.get("devcontainer.metadata") {
            Some(label) => match serde_json::from_str::<serde_json::Value>(label) {
                Ok(serde_json::Value::Array(a)) => a,
                Ok(other) => vec![other], // single-object legacy form
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        },
        None => Vec::new(),
    };

    // One entry per installed Feature, in installation order, between the image's
    // inherited entries and the config's (#373). Always non-empty (it carries at
    // least `id`), so no emptiness filter applies here.
    entries.extend(
        features
            .iter()
            .map(|f| feature_metadata_entry(f, feature_omit)),
    );

    let cfg_entry = config_metadata_entry(config, omit);
    let cfg_nonempty = cfg_entry
        .as_object()
        .map(|o| !o.is_empty())
        .unwrap_or(false);
    if cfg_nonempty {
        entries.push(cfg_entry);
    }
    entries
}

/// Build the `devcontainer.metadata` JSON to stamp on the created container
/// (#322), from [`container_metadata_entries`].
///
/// Always returns a JSON array, matching the reference CLI, which stamps
/// `devcontainer.metadata` on every container it creates and uses `[]` when there is
/// nothing to record.
///
/// This used to return `None` in that case, on the reasoning that the container "just
/// keeps the base image's inherited label". That reasoning does not apply to the branch it
/// guarded: `entries` is populated FROM the image's label, so the empty-and-empty case is
/// exactly the one where no inherited label exists — the container ended up with no
/// `devcontainer.metadata` label at all where the reference has `[]`. Measured against the
/// pinned oracle 0.87.0 by the declarative `chan-container-state` differential (024).
///
/// `inspected` is an inspect of `image_ref` the caller already holds, taken since the
/// image last changed; `None` inspects it here.
pub(crate) async fn build_container_metadata_label(
    docker: &impl Docker,
    image_ref: &str,
    inspected: Option<&deacon_core::docker::ImageInfo>,
    config: &DevContainerConfig,
    features: &[ResolvedFeature],
    omit: &[&str],
) -> Option<String> {
    // `up` records every Feature property: the omission is a `build`-only flag.
    let entries = match inspected {
        Some(info) => metadata_entries_for_image(Some(info), config, features, omit, &[]),
        None => {
            container_metadata_entries(docker, Some(image_ref), config, features, omit, &[]).await
        }
    };
    serde_json::to_string(&serde_json::Value::Array(entries)).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use deacon_core::features::{FeatureMetadata, OptionValue, ResolvedFeature};

    use super::*;

    #[test]
    fn config_metadata_entry_picks_only_config_properties() {
        // remoteEnv/remoteUser/capAdd/customizations are picked; image/build/name/
        // features/forwardPorts and null/empty values are dropped (#322).
        let config: DevContainerConfig = serde_json::from_str(
            r#"{
                "name": "demo",
                "image": "alpine:3.19",
                "forwardPorts": [3000],
                "features": { "ghcr.io/x/y:1": {} },
                "remoteUser": "root",
                "remoteEnv": { "R": "1" },
                "capAdd": ["NET_ADMIN"],
                "securityOpt": [],
                "customizations": { "vscode": { "extensions": ["x"] } }
            }"#,
        )
        .unwrap();
        let entry = config_metadata_entry(&config, &[]);
        let obj = entry.as_object().unwrap();
        // picked:
        assert_eq!(obj.get("remoteUser").and_then(|v| v.as_str()), Some("root"));
        assert!(obj.contains_key("remoteEnv"));
        assert!(obj.contains_key("capAdd"));
        assert!(obj.contains_key("customizations"));
        // `forwardPorts` IS in upstream's config pick list (#373); deacon omitted it.
        assert!(obj.contains_key("forwardPorts"));
        // NOT picked / dropped:
        assert!(!obj.contains_key("image"));
        assert!(!obj.contains_key("name"));
        assert!(!obj.contains_key("features"));
        assert!(!obj.contains_key("securityOpt"), "empty arrays are dropped");
        // `entrypoint` is a Feature property, never a config one — upstream's
        // config pick list has no such key (#373).
        assert!(!obj.contains_key("entrypoint"));
    }

    /// #373: the config entry records the configuration AS AUTHORED. Callers pass
    /// the pre-substitution config, and nothing in this function may resolve a
    /// `${…}` template — the label travels with the image, so a substituted host
    /// path would be wrong for every consumer but the machine that built it.
    #[test]
    fn config_metadata_entry_preserves_variable_templates_verbatim() {
        let config: DevContainerConfig = serde_json::from_str(
            r#"{
                "image": "alpine:3.19",
                "mounts": ["source=${localWorkspaceFolder}/ro,target=/mnt/ro,type=bind,readonly"],
                "containerEnv": { "TPL": "${localWorkspaceFolder}/x", "ID": "${devcontainerId}" },
                "remoteEnv": { "R": "${containerWorkspaceFolder}/y" }
            }"#,
        )
        .unwrap();
        let entry = config_metadata_entry(&config, &[]);
        let obj = entry.as_object().unwrap();
        assert_eq!(
            obj["mounts"][0].as_str(),
            Some("source=${localWorkspaceFolder}/ro,target=/mnt/ro,type=bind,readonly")
        );
        assert_eq!(
            obj["containerEnv"]["TPL"].as_str(),
            Some("${localWorkspaceFolder}/x")
        );
        assert_eq!(
            obj["containerEnv"]["ID"].as_str(),
            Some("${devcontainerId}")
        );
        assert_eq!(
            obj["remoteEnv"]["R"].as_str(),
            Some("${containerWorkspaceFolder}/y")
        );
    }

    /// #394: the `devcontainer.metadata` label records `containerEnv`/`remoteEnv`
    /// in the order the author wrote them, and does so byte-identically for
    /// identical input. Both fields were `HashMap`, whose iteration order is
    /// randomized per process, so two `up` runs over the same configuration
    /// produced containers whose label BYTES differed. Serializing the same
    /// document twice here would not catch that — the same map instance iterates
    /// the same way — so this parses the document afresh each time, which is what
    /// a second `up` does.
    #[test]
    fn config_metadata_entry_records_env_in_authored_order() {
        // Keys chosen so authored order is neither alphabetical nor reverse.
        let document = r#"{
                "image": "alpine:3.19",
                "containerEnv": {
                    "ZULU": "1", "ALPHA": "2", "MIKE": "3", "BRAVO": "4"
                },
                "remoteEnv": { "R_ZULU": "z", "R_ALPHA": "a", "R_MIKE": "m" }
            }"#;

        let serialize_once = || {
            let config: DevContainerConfig = serde_json::from_str(document).unwrap();
            serde_json::to_string(&config_metadata_entry(&config, &[])).unwrap()
        };

        let first = serialize_once();
        assert_eq!(
            first,
            r#"{"containerEnv":{"ZULU":"1","ALPHA":"2","MIKE":"3","BRAVO":"4"},"remoteEnv":{"R_ZULU":"z","R_ALPHA":"a","R_MIKE":"m"}}"#,
            "the label entry must record the authored key order, not a map's iteration order"
        );
        for _ in 0..8 {
            assert_eq!(first, serialize_once(), "label bytes must be reproducible");
        }
    }

    /// #373: every installed Feature gets an entry keyed by the id AS WRITTEN in
    /// devcontainer.json — that is what lets a consumer reading the label back
    /// reconstruct the Feature set. Measured against oracle 0.87.0, which records
    /// `{"id": "./features/probe", "postCreateCommand": …, "mounts": […]}` for a
    /// local Feature and omits its `containerEnv` (already baked into the image ENV).
    #[test]
    fn feature_metadata_entry_records_authored_id_and_picked_properties() {
        let mut metadata = empty_metadata("probe");
        metadata.post_create_command = Some(serde_json::json!("echo from-feature"));
        metadata.mounts = vec![serde_json::json!({
            "source": "probe-vol", "target": "/mnt/probe", "type": "volume"
        })];
        metadata
            .container_env
            .insert("FEAT".to_string(), "1".to_string());
        let feature = ResolvedFeature {
            options_form: Default::default(),
            // deacon's internal canonical id for a local Feature; NOT what the
            // label records.
            id: "local:/abs/path/features/probe".to_string(),
            source: "./features/probe".to_string(),
            options: HashMap::new(),
            metadata,
        };

        let entry = feature_metadata_entry(&feature, &[]);
        let obj = entry.as_object().unwrap();
        assert_eq!(obj["id"].as_str(), Some("./features/probe"));
        assert_eq!(obj["postCreateCommand"].as_str(), Some("echo from-feature"));
        assert_eq!(obj["mounts"][0]["source"].as_str(), Some("probe-vol"));
        assert!(
            !obj.contains_key("containerEnv"),
            "a Feature's containerEnv is baked into the image ENV; upstream does not \
             re-record it in the label, and doing so would double-count it on read-back"
        );
        // Unset properties are absent rather than recorded as empty defaults.
        assert!(!obj.contains_key("capAdd"));
        assert!(!obj.contains_key("entrypoint"));
    }

    /// `build --skip-persisting-customizations-from-features` maps to omitting
    /// exactly `customizations` from each Feature entry (`containerFeatures.ts:251`).
    #[test]
    fn feature_entry_omissions_name_customizations_only_under_the_flag() {
        assert_eq!(feature_entry_omissions(true), ["customizations"]);
        assert!(feature_entry_omissions(false).is_empty());
    }

    /// The omission drops a Feature's `customizations` and keeps everything else it
    /// contributes, `id` included — what `imageMetadata.test.ts` asserts on the
    /// produced image (`init` and `privileged` survive, `customizations` does not).
    #[test]
    fn feature_metadata_entry_omits_customizations_when_asked() {
        let mut metadata = empty_metadata("a");
        metadata.init = Some(true);
        metadata.customizations = Some(serde_json::json!({
            "vscode": { "extensions": ["one", "two"] }
        }));
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/localFeatureA".to_string(),
            source: "./localFeatureA".to_string(),
            options: HashMap::new(),
            metadata,
        };

        let kept = feature_metadata_entry(&feature, feature_entry_omissions(false));
        assert_eq!(
            kept["customizations"]["vscode"]["extensions"],
            serde_json::json!(["one", "two"])
        );

        let omitted = feature_metadata_entry(&feature, feature_entry_omissions(true));
        let obj = omitted.as_object().unwrap();
        assert!(!obj.contains_key("customizations"));
        assert_eq!(obj["id"].as_str(), Some("./localFeatureA"));
        assert_eq!(obj["init"].as_bool(), Some(true));
    }

    #[test]
    fn config_metadata_entry_empty_for_bare_config() {
        let config: DevContainerConfig =
            serde_json::from_str(r#"{ "name": "x", "image": "alpine:3.19" }"#).unwrap();
        assert!(
            config_metadata_entry(&config, &[])
                .as_object()
                .unwrap()
                .is_empty()
        );
    }

    /// #987: `--omit-config-remote-env-from-metadata` maps to omitting exactly
    /// `remoteEnv`, as the reference's `getOmitDevcontainerPropertyOverride` does.
    #[test]
    fn config_entry_omissions_name_remote_env_only_under_the_flag() {
        assert_eq!(config_entry_omissions(true), ["remoteEnv"]);
        assert!(config_entry_omissions(false).is_empty());
    }

    /// #987: the omission drops `remoteEnv` from the config entry and nothing else;
    /// without it the same config records `remoteEnv` as before.
    #[test]
    fn config_metadata_entry_omits_remote_env_when_asked() {
        let config: DevContainerConfig = serde_json::from_str(
            r#"{
                "image": "alpine:3.19",
                "remoteEnv": { "TEST": "ENV" },
                "containerEnv": { "C": "1" },
                "postCreateCommand": "echo hi"
            }"#,
        )
        .unwrap();

        let kept = config_metadata_entry(&config, config_entry_omissions(false));
        assert_eq!(kept["remoteEnv"]["TEST"], "ENV");

        let omitted = config_metadata_entry(&config, config_entry_omissions(true));
        let obj = omitted.as_object().unwrap();
        assert!(!obj.contains_key("remoteEnv"), "{omitted}");
        assert_eq!(obj["containerEnv"]["C"], "1");
        assert_eq!(obj["postCreateCommand"], "echo hi");
        // Only `remoteEnv` goes: the rest is the unomitted entry, key for key.
        let mut expected = kept.as_object().unwrap().clone();
        expected.remove("remoteEnv");
        assert_eq!(obj, &expected);
    }

    // ============================================================================
    // T016: Tests for feature order preservation in metadata extraction
    // Per data-model.md: "Ordering from the user configuration/lockfile must be
    // preserved when serializing mergedConfiguration outputs"
    // ============================================================================

    /// Helper to create a minimal FeatureMetadata with just required fields.
    fn empty_metadata(id: &str) -> FeatureMetadata {
        FeatureMetadata {
            id: id.to_string(),
            version: None,
            name: None,
            description: None,
            documentation_url: None,
            license_url: None,
            options: Default::default(),
            container_env: Default::default(),
            customizations: None,
            mounts: Vec::new(),
            init: None,
            privileged: None,
            cap_add: Vec::new(),
            security_opt: Vec::new(),
            entrypoint: None,
            installs_after: Vec::new(),
            depends_on: Default::default(),
            on_create_command: None,
            update_content_command: None,
            post_create_command: None,
            post_start_command: None,
            post_attach_command: None,
        }
    }

    /// Test that extract_feature_metadata_from_config preserves declaration order.
    ///
    /// Features declared in non-alphabetical order should retain their original
    /// position in the resulting metadata array.
    #[test]
    fn test_extract_from_config_preserves_declaration_order() {
        // Create features object with non-alphabetical keys
        // Using serde_json::json! macro which preserves insertion order with preserve_order feature
        let features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {"version": "20"},
            "ghcr.io/devcontainers/features/go:1": {},
            "ghcr.io/devcontainers/features/python:1": {"version": "3.11"},
            "ghcr.io/devcontainers/features/rust:1": true
        });

        let entries = extract_feature_metadata_from_config(&features);

        // Verify order matches declaration order (not alphabetical)
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].id, "ghcr.io/devcontainers/features/node:1");
        assert_eq!(entries[1].id, "ghcr.io/devcontainers/features/go:1");
        assert_eq!(entries[2].id, "ghcr.io/devcontainers/features/python:1");
        assert_eq!(entries[3].id, "ghcr.io/devcontainers/features/rust:1");

        // Verify provenance order indexes match array position
        assert_eq!(entries[0].provenance.as_ref().unwrap().order, Some(0));
        assert_eq!(entries[1].provenance.as_ref().unwrap().order, Some(1));
        assert_eq!(entries[2].provenance.as_ref().unwrap().order, Some(2));
        assert_eq!(entries[3].provenance.as_ref().unwrap().order, Some(3));
    }

    /// Test that order is preserved even when some features have empty metadata.
    ///
    /// Empty options ({}) vs options with values should not affect ordering.
    #[test]
    fn test_extract_from_config_preserves_order_with_empty_metadata() {
        let features = serde_json::json!({
            "feature-c": {},
            "feature-a": {"key": "value"},
            "feature-b": {}
        });

        let entries = extract_feature_metadata_from_config(&features);

        // Order preserved: c, a, b (not alphabetical: a, b, c)
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "feature-c");
        assert_eq!(entries[1].id, "feature-a");
        assert_eq!(entries[2].id, "feature-b");

        // First and third have no options (empty object -> None)
        assert!(entries[0].options.is_none());
        assert!(entries[1].options.is_some());
        assert!(entries[2].options.is_none());
    }

    /// Test that extract_feature_metadata_from_resolved preserves slice order.
    ///
    /// Resolved features are already in declaration order from the resolution pipeline;
    /// this function must preserve that order.
    #[test]
    fn test_extract_from_resolved_preserves_order() {
        let resolved_features = vec![
            ResolvedFeature {
                options_form: Default::default(),
                id: "ghcr.io/devcontainers/features/python:1".to_string(),
                source: "oci://ghcr.io/devcontainers/features/python:1.2.3".to_string(),
                options: HashMap::new(),
                metadata: FeatureMetadata {
                    name: Some("Python".to_string()),
                    version: Some("1.2.3".to_string()),
                    ..empty_metadata("python")
                },
            },
            ResolvedFeature {
                options_form: Default::default(),
                id: "ghcr.io/devcontainers/features/node:1".to_string(),
                source: "oci://ghcr.io/devcontainers/features/node:1.0.0".to_string(),
                options: {
                    let mut opts = HashMap::new();
                    opts.insert("version".to_string(), OptionValue::String("20".to_string()));
                    opts
                },
                metadata: FeatureMetadata {
                    name: Some("Node.js".to_string()),
                    version: Some("1.0.0".to_string()),
                    ..empty_metadata("node")
                },
            },
            ResolvedFeature {
                options_form: Default::default(),
                id: "ghcr.io/devcontainers/features/go:1".to_string(),
                source: "oci://ghcr.io/devcontainers/features/go:1.0.0".to_string(),
                options: HashMap::new(),
                metadata: empty_metadata("go"),
            },
        ];

        let entries = extract_feature_metadata_from_resolved(&resolved_features, None);

        // Order preserved: python, node, go (matching input slice order)
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "ghcr.io/devcontainers/features/python:1");
        assert_eq!(entries[1].id, "ghcr.io/devcontainers/features/node:1");
        assert_eq!(entries[2].id, "ghcr.io/devcontainers/features/go:1");

        // Verify provenance order indexes
        assert_eq!(entries[0].provenance.as_ref().unwrap().order, Some(0));
        assert_eq!(entries[1].provenance.as_ref().unwrap().order, Some(1));
        assert_eq!(entries[2].provenance.as_ref().unwrap().order, Some(2));

        // Verify full metadata is extracted when available
        assert_eq!(entries[0].name, Some("Python".to_string()));
        assert_eq!(entries[0].version, Some("1.2.3".to_string()));
        assert_eq!(entries[1].name, Some("Node.js".to_string()));
        // Third has empty metadata
        assert!(entries[2].name.is_none());
        assert!(entries[2].version.is_none());
    }

    /// Test that order is preserved when resolved features have varying metadata completeness.
    ///
    /// Some features may have rich metadata while others have minimal/empty metadata;
    /// the order must be preserved regardless.
    #[test]
    fn test_extract_from_resolved_preserves_order_with_varying_metadata() {
        let resolved_features = vec![
            // Feature with empty metadata
            ResolvedFeature {
                options_form: Default::default(),
                id: "feature-z".to_string(),
                source: "source-z".to_string(),
                options: HashMap::new(),
                metadata: empty_metadata("feature-z"),
            },
            // Feature with full metadata
            ResolvedFeature {
                options_form: Default::default(),
                id: "feature-a".to_string(),
                source: "source-a".to_string(),
                options: HashMap::new(),
                metadata: FeatureMetadata {
                    name: Some("Feature A".to_string()),
                    version: Some("1.0.0".to_string()),
                    description: Some("A description".to_string()),
                    documentation_url: Some("https://example.com".to_string()),
                    container_env: {
                        let mut env = deacon_core::IndexMap::new();
                        env.insert("KEY".to_string(), "value".to_string());
                        env
                    },
                    ..empty_metadata("feature-a")
                },
            },
            // Feature with partial metadata
            ResolvedFeature {
                options_form: Default::default(),
                id: "feature-m".to_string(),
                source: "source-m".to_string(),
                options: HashMap::new(),
                metadata: FeatureMetadata {
                    name: Some("Feature M".to_string()),
                    ..empty_metadata("feature-m")
                },
            },
        ];

        let entries = extract_feature_metadata_from_resolved(
            &resolved_features,
            Some("service1".to_string()),
        );

        // Order preserved: z, a, m
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, "feature-z");
        assert_eq!(entries[1].id, "feature-a");
        assert_eq!(entries[2].id, "feature-m");

        // Service name is propagated to all entries
        for entry in &entries {
            assert_eq!(
                entry.provenance.as_ref().unwrap().service,
                Some("service1".to_string())
            );
        }
    }

    /// Test that extract_feature_metadata_from_config handles null/non-object gracefully.
    #[test]
    fn test_extract_from_config_handles_non_object() {
        // Null features
        let null_features = serde_json::Value::Null;
        assert!(extract_feature_metadata_from_config(&null_features).is_empty());

        // Array features (invalid per spec, but should not panic)
        let array_features = serde_json::json!(["feature-a", "feature-b"]);
        assert!(extract_feature_metadata_from_config(&array_features).is_empty());

        // String features (invalid)
        let string_features = serde_json::json!("feature-a");
        assert!(extract_feature_metadata_from_config(&string_features).is_empty());
    }

    /// Test that empty resolved features slice produces empty output.
    #[test]
    fn test_extract_from_resolved_handles_empty_slice() {
        let entries = extract_feature_metadata_from_resolved(&[], None);
        assert!(entries.is_empty());
    }

    /// Test JSON serialization roundtrip preserves order of feature metadata.
    ///
    /// When metadata entries are serialized to JSON and back, order must be preserved.
    #[test]
    fn test_feature_metadata_json_roundtrip_preserves_order() {
        let features = serde_json::json!({
            "z-feature": {"opt": "val"},
            "a-feature": {},
            "m-feature": true
        });

        let entries = extract_feature_metadata_from_config(&features);

        // Serialize to JSON
        let json_str = serde_json::to_string(&entries).unwrap();

        // Deserialize back
        let deserialized: Vec<deacon_core::config::merge::FeatureMetadataEntry> =
            serde_json::from_str(&json_str).unwrap();

        // Order preserved through roundtrip
        assert_eq!(deserialized.len(), 3);
        assert_eq!(deserialized[0].id, "z-feature");
        assert_eq!(deserialized[1].id, "a-feature");
        assert_eq!(deserialized[2].id, "m-feature");

        // Provenance order preserved
        assert_eq!(deserialized[0].provenance.as_ref().unwrap().order, Some(0));
        assert_eq!(deserialized[1].provenance.as_ref().unwrap().order, Some(1));
        assert_eq!(deserialized[2].provenance.as_ref().unwrap().order, Some(2));
    }
}

#[cfg(test)]
mod image_metadata_merge_tests {
    //! Spec parity (#70): the image's `devcontainer.metadata` LABEL is a
    //! JSON array of partial devcontainer entries that MUST be merged with
    //! the user's devcontainer.json as the *lower-precedence* layer (user
    //! config wins on conflict).

    use super::apply_metadata_label;
    use deacon_core::config::DevContainerConfig;

    /// #467: a hook the image declares for a phase the config ALSO declares
    /// must survive as a layer instead of being overwritten — the spec collects
    /// lifecycle commands across layers rather than last-winning them.
    #[test]
    fn image_metadata_same_phase_hook_is_kept_as_a_layer() {
        let label = r#"[{
            "onCreateCommand":  "img-onCreate",
            "postCreateCommand": "img-postCreate"
        }]"#
        .to_string();

        let user = DevContainerConfig {
            on_create_command: Some(serde_json::json!("ws-onCreate")),
            post_create_command: Some(serde_json::json!(["/bin/sh", "-c", "ws-postCreate"])),
            ..DevContainerConfig::default()
        };

        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);

        assert_eq!(
            merged.metadata_lifecycle_layers.len(),
            1,
            "the label's single entry must contribute exactly one hook layer"
        );
        let layer = &merged.metadata_lifecycle_layers[0];
        assert_eq!(
            layer.on_create_command,
            Some(serde_json::json!("img-onCreate"))
        );
        assert_eq!(
            layer.post_create_command,
            Some(serde_json::json!("img-postCreate"))
        );

        // The singular fields keep the CONFIG's own hooks, unblended.
        assert_eq!(
            merged.on_create_command,
            Some(serde_json::json!("ws-onCreate")),
            "the config's own hook must remain the singular value"
        );
        assert_eq!(
            merged.post_create_command,
            Some(serde_json::json!(["/bin/sh", "-c", "ws-postCreate"])),
            "the array command form must survive unchanged"
        );
    }

    /// The other half of #467, and the one that regressed first: a hook the
    /// image declares for a phase the config does NOT declare must land in the
    /// layer ONLY. Left in the singular field as well it would run twice.
    #[test]
    fn image_metadata_only_hook_lands_in_the_layer_and_not_the_singular_field() {
        let label = r#"[{ "postStartCommand": "img-postStart" }]"#.to_string();

        let merged =
            apply_metadata_label("alpine:3.18", Some(&label), DevContainerConfig::default());

        assert_eq!(
            merged.metadata_lifecycle_layers.len(),
            1,
            "the image's hook must be recorded as a layer"
        );
        assert_eq!(
            merged.metadata_lifecycle_layers[0].post_start_command,
            Some(serde_json::json!("img-postStart"))
        );
        assert_eq!(
            merged.post_start_command, None,
            "the image's hook must NOT also remain in the singular field, or \
             aggregation would queue it twice"
        );
    }

    /// Last-wins properties are untouched by the collection rule: only the five
    /// lifecycle hooks are collected, everything else in the Merge Logic table
    /// still resolves to a single winner.
    #[test]
    fn collecting_hooks_does_not_make_remote_user_collect() {
        let label = r#"[{
            "remoteUser": "metauser",
            "onCreateCommand": "img-onCreate"
        }]"#
        .to_string();

        let user = DevContainerConfig {
            remote_user: Some("root".to_string()),
            on_create_command: Some(serde_json::json!("ws-onCreate")),
            ..DevContainerConfig::default()
        };

        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);

        assert_eq!(
            merged.remote_user.as_deref(),
            Some("root"),
            "remoteUser is 'Last value wins' — the config's value must win outright"
        );
        assert_eq!(merged.metadata_lifecycle_layers.len(), 1);
    }

    /// Multiple label entries each contribute a layer, in label order, and an
    /// entry carrying no hook at all contributes none.
    #[test]
    fn image_metadata_layers_preserve_label_order_and_skip_hookless_entries() {
        let label = r#"[
            { "onCreateCommand": "first" },
            { "remoteUser": "someone" },
            { "onCreateCommand": "second" }
        ]"#
        .to_string();

        let merged =
            apply_metadata_label("alpine:3.18", Some(&label), DevContainerConfig::default());

        assert_eq!(
            merged.metadata_lifecycle_layers.len(),
            2,
            "the hookless middle entry must not contribute a layer"
        );
        assert_eq!(
            merged.metadata_lifecycle_layers[0].on_create_command,
            Some(serde_json::json!("first"))
        );
        assert_eq!(
            merged.metadata_lifecycle_layers[1].on_create_command,
            Some(serde_json::json!("second"))
        );
    }

    fn user_config_with_env(pairs: &[(&str, &str)]) -> DevContainerConfig {
        let mut container_env = deacon_core::IndexMap::new();
        for (k, v) in pairs {
            container_env.insert((*k).to_string(), (*v).to_string());
        }
        DevContainerConfig {
            container_env: Some(container_env),
            ..DevContainerConfig::default()
        }
    }

    #[test]
    fn image_metadata_container_env_merges_in_at_lower_precedence() {
        // Image label declares two containerEnv keys, one of which the user
        // also declares. After the merge:
        //   - IMAGE_LAYER (image only) must be present
        //   - CONFIG_LAYER (user only) must be present
        //   - MERGED_LAYER (both) must take the user's value (user wins)
        let label = r#"[{
            "remoteUser": "root",
            "containerEnv": {
                "IMAGE_LAYER":  "from-image",
                "MERGED_LAYER": "image-loses"
            }
        }]"#
        .to_string();

        let user =
            user_config_with_env(&[("CONFIG_LAYER", "from-user"), ("MERGED_LAYER", "user-wins")]);

        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);

        assert_eq!(
            merged.container_env().get("IMAGE_LAYER"),
            Some(&"from-image".to_string()),
            "image-only containerEnv key must survive the merge (#70)"
        );
        assert_eq!(
            merged.container_env().get("CONFIG_LAYER"),
            Some(&"from-user".to_string()),
            "user containerEnv key must survive the merge"
        );
        assert_eq!(
            merged.container_env().get("MERGED_LAYER"),
            Some(&"user-wins".to_string()),
            "on conflict, user devcontainer.json wins over image metadata (#70)"
        );
    }

    #[test]
    fn image_metadata_remote_user_only_applied_when_user_did_not_set_it() {
        // Image declares remoteUser=root; user devcontainer.json leaves it unset.
        // After merge, remoteUser should be "root" from the image layer.
        let label = r#"[{ "remoteUser": "root" }]"#.to_string();
        let user = DevContainerConfig::default();
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);
        assert_eq!(merged.remote_user.as_deref(), Some("root"));

        // When the user explicitly sets remoteUser, the user wins.
        let user = DevContainerConfig {
            remote_user: Some("devuser".to_string()),
            ..DevContainerConfig::default()
        };
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);
        assert_eq!(merged.remote_user.as_deref(), Some("devuser"));
    }

    #[test]
    fn object_form_image_metadata_label_is_applied() {
        let label = r#"{
            "containerEnv": {
                "R4_PREBUILT": "object"
            },
            "remoteEnv": {
                "R4_PREBUILT_REMOTE": "remote"
            },
            "init": true
        }"#
        .to_string();
        let user = DevContainerConfig::default();
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);

        assert_eq!(
            merged.container_env().get("R4_PREBUILT"),
            Some(&"object".to_string())
        );
        assert_eq!(
            merged
                .remote_env()
                .get("R4_PREBUILT_REMOTE")
                .and_then(|v| v.as_deref()),
            Some("remote")
        );
        assert_eq!(merged.init, Some(true));
    }

    #[test]
    fn missing_label_is_a_noop() {
        let user = user_config_with_env(&[("X", "1")]);
        let user_clone = user.clone();
        let merged = apply_metadata_label("alpine:3.18", None, user);
        assert_eq!(merged.container_env, user_clone.container_env);
    }

    #[test]
    fn malformed_label_does_not_panic_and_returns_user_config_unchanged() {
        // Spec parity (#70): a malformed image label must not break `up`.
        // The user's config is the higher-precedence layer; we keep it
        // as-is and log a warning (covered by tracing, not asserted here).
        let user = user_config_with_env(&[("X", "1")]);
        let user_clone = user.clone();
        let label = r#"this is not JSON"#.to_string();
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);
        assert_eq!(merged.container_env, user_clone.container_env);

        // Also handle "valid JSON but not a devcontainer config object/array".
        let user = user_config_with_env(&[("X", "1")]);
        let user_clone = user.clone();
        let label = r#"true"#.to_string();
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);
        assert_eq!(merged.container_env, user_clone.container_env);
    }

    #[test]
    fn empty_array_label_is_a_noop() {
        let user = user_config_with_env(&[("X", "1")]);
        let user_clone = user.clone();
        let label = r#"[]"#.to_string();
        let merged = apply_metadata_label("alpine:3.18", Some(&label), user);
        assert_eq!(merged.container_env, user_clone.container_env);
    }
}

#[cfg(test)]
mod feature_install_env_tests {
    //! Spec parity (#89): the four `_*_USER` env vars handed to every feature's
    //! `install.sh` must be resolved from the base image's
    //! `devcontainer.metadata` LABEL and baked-in `USER` folded *under* the
    //! user's devcontainer.json — not from the user config alone.

    use super::resolve_feature_install_env_from_image;
    use deacon_core::config::DevContainerConfig;

    /// The `mcr.microsoft.com/devcontainers/base` family declares its
    /// `remoteUser` via the image label rather than the user's config.
    fn base_image_label() -> String {
        r#"[
            { "id": "ghcr.io/devcontainers/features/common-utils:2" },
            { "remoteUser": "vscode" }
        ]"#
        .to_string()
    }

    #[test]
    fn remote_user_comes_from_image_metadata_when_config_is_silent() {
        // The regression that motivated this (#89): devcontainer.json sets
        // neither remoteUser nor containerUser, the base image declares
        // remoteUser=vscode, and features doing `su - "$_REMOTE_USER"` were
        // handed an empty string and silently failed to install.
        let env = resolve_feature_install_env_from_image(
            "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
            Some(&base_image_label()),
            Some("root"),
            &DevContainerConfig::default(),
        );

        assert_eq!(
            env.remote_user.as_deref(),
            Some("vscode"),
            "_REMOTE_USER must come from the image's devcontainer.metadata label"
        );
        assert_eq!(
            env.remote_user_home.as_deref(),
            Some("/home/vscode"),
            "_REMOTE_USER_HOME must follow the resolved remote user"
        );
        // containerUser is unset in both config and label, so it falls back to
        // the image's baked-in USER.
        assert_eq!(env.container_user.as_deref(), Some("root"));
        assert_eq!(env.container_user_home.as_deref(), Some("/root"));
    }

    #[test]
    fn user_config_wins_over_image_metadata() {
        let user = DevContainerConfig {
            remote_user: Some("devuser".to_string()),
            ..DevContainerConfig::default()
        };
        let env = resolve_feature_install_env_from_image(
            "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
            Some(&base_image_label()),
            Some("root"),
            &user,
        );
        assert_eq!(env.remote_user.as_deref(), Some("devuser"));
        assert_eq!(env.remote_user_home.as_deref(), Some("/home/devuser"));
    }

    #[test]
    fn remote_user_falls_back_to_container_user_then_image_user() {
        // No remoteUser anywhere, but containerUser is set: _REMOTE_USER
        // defaults to _CONTAINER_USER per the features spec.
        let user = DevContainerConfig {
            container_user: Some("builder".to_string()),
            ..DevContainerConfig::default()
        };
        let env = resolve_feature_install_env_from_image("img", None, Some("root"), &user);
        assert_eq!(env.remote_user.as_deref(), Some("builder"));
        assert_eq!(env.container_user.as_deref(), Some("builder"));

        // Nothing set anywhere: both fall through to the image's USER.
        let env = resolve_feature_install_env_from_image(
            "img",
            None,
            Some("node"),
            &DevContainerConfig::default(),
        );
        assert_eq!(env.remote_user.as_deref(), Some("node"));
        assert_eq!(env.container_user.as_deref(), Some("node"));
        assert_eq!(env.remote_user_home.as_deref(), Some("/home/node"));
    }

    #[test]
    fn uninspectable_image_degrades_to_user_config() {
        // Image could not be pulled/inspected (image_user = None). We still
        // honor whatever the config states rather than inventing a user.
        let user = DevContainerConfig {
            remote_user: Some("devuser".to_string()),
            ..DevContainerConfig::default()
        };
        let env = resolve_feature_install_env_from_image("img", None, None, &user);
        assert_eq!(env.remote_user.as_deref(), Some("devuser"));

        // With nothing to go on, everything stays None — the generator emits
        // empty strings and the caller has already warned.
        let env = resolve_feature_install_env_from_image(
            "img",
            None,
            None,
            &DevContainerConfig::default(),
        );
        assert_eq!(env.remote_user, None);
        assert_eq!(env.container_user, None);
    }

    #[test]
    fn malformed_label_does_not_break_resolution() {
        let bad = "{ not a json array }".to_string();
        let env = resolve_feature_install_env_from_image(
            "img",
            Some(&bad),
            Some("root"),
            &DevContainerConfig::default(),
        );
        // Falls back to the image USER rather than failing the build.
        assert_eq!(env.remote_user.as_deref(), Some("root"));
        assert_eq!(env.container_user.as_deref(), Some("root"));
    }
}

/// #840: the first `up` on a COLD image store must merge exactly what the second
/// one does. A runtime that reports the image absent until it is pulled stands
/// in for the cold store; the call log is the assertion that the merge obtained
/// the image (inspect → pull → inspect) instead of skipping the label.
#[cfg(test)]
mod cold_store_tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use deacon_core::config::DevContainerConfig;
    use deacon_core::docker::{ContainerInfo, Docker, ExecConfig, ExecResult, ImageInfo};
    use deacon_core::errors::{DockerError, Result};

    use super::merge_image_metadata_after_image_ready;

    const LABEL: &str = r#"[{"remoteUser":"vscode","capAdd":["SYS_PTRACE"],"init":true}]"#;

    /// An image store holding one image whose label is [`LABEL`]: present from the
    /// start when `local`, otherwise present only once `pull_image` succeeded.
    struct ImageStore {
        present: Mutex<bool>,
        pull_error: Option<&'static str>,
        inspect_error_first: bool,
        calls: Mutex<Vec<String>>,
    }

    impl ImageStore {
        fn new(local: bool) -> Self {
            Self {
                present: Mutex::new(local),
                pull_error: None,
                inspect_error_first: false,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn unsupported<T>(what: &str) -> Result<T> {
            Err(DockerError::CLIError(format!("{what} is not part of this test")).into())
        }
    }

    impl Docker for ImageStore {
        async fn ping(&self) -> Result<()> {
            Ok(())
        }

        async fn list_containers(&self, _: Option<&str>) -> Result<Vec<ContainerInfo>> {
            Self::unsupported("list_containers")
        }

        async fn inspect_container(&self, _: &str) -> Result<Option<ContainerInfo>> {
            Self::unsupported("inspect_container")
        }

        async fn inspect_image(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
            let first = self.calls.lock().unwrap().is_empty();
            self.calls
                .lock()
                .unwrap()
                .push(format!("inspect {image_ref}"));
            if first && self.inspect_error_first {
                return Err(DockerError::CLIError("daemon hiccup".to_string()).into());
            }
            if !*self.present.lock().unwrap() {
                return Ok(None);
            }
            Ok(Some(ImageInfo {
                id: "sha256:img".to_string(),
                labels: HashMap::from([("devcontainer.metadata".to_string(), LABEL.to_string())]),
                user: None,
                env: HashMap::new(),
                platform: None,
                ..Default::default()
            }))
        }

        async fn pull_image(&self, image_ref: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("pull {image_ref}"));
            if let Some(e) = self.pull_error {
                return Err(DockerError::CLIError(e.to_string()).into());
            }
            *self.present.lock().unwrap() = true;
            Ok(())
        }

        async fn exec(&self, _: &str, _: &[String], _: ExecConfig) -> Result<ExecResult> {
            Self::unsupported("exec")
        }

        async fn stop_container(&self, _: &str, _: Option<u32>) -> Result<()> {
            Self::unsupported("stop_container")
        }
    }

    fn assert_label_merged(config: &DevContainerConfig) {
        assert_eq!(config.remote_user.as_deref(), Some("vscode"));
        assert_eq!(config.cap_add(), ["SYS_PTRACE".to_string()]);
        assert_eq!(config.init, Some(true));
    }

    #[tokio::test]
    async fn cold_store_pulls_then_merges_the_image_metadata() {
        let store = ImageStore::new(false);
        let merged =
            merge_image_metadata_after_image_ready(&store, "img:1", DevContainerConfig::default())
                .await
                .expect("a pullable image merges");
        assert_label_merged(&merged);
        assert_eq!(
            store.calls(),
            ["inspect img:1", "pull img:1", "inspect img:1"],
            "a cold store must be inspected, pulled, then inspected again"
        );
    }

    #[tokio::test]
    async fn cold_and_warm_store_merge_the_same_configuration() {
        let cold = ImageStore::new(false);
        let warm = ImageStore::new(true);
        let user = DevContainerConfig {
            container_env: Some([("A".to_string(), "1".to_string())].into_iter().collect()),
            ..DevContainerConfig::default()
        };
        let from_cold = merge_image_metadata_after_image_ready(&cold, "img:1", user.clone())
            .await
            .unwrap();
        let from_warm = merge_image_metadata_after_image_ready(&warm, "img:1", user)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&from_cold).unwrap(),
            serde_json::to_value(&from_warm).unwrap()
        );
    }

    #[tokio::test]
    async fn local_image_is_never_pulled() {
        // A local-only image (a tag deacon just built, a `docker load`ed one) has
        // no registry to pull from; inspecting first is what keeps it working.
        let store = ImageStore::new(true);
        let merged = merge_image_metadata_after_image_ready(
            &store,
            "local:tag",
            DevContainerConfig::default(),
        )
        .await
        .unwrap();
        assert_label_merged(&merged);
        assert_eq!(store.calls(), ["inspect local:tag"]);
    }

    #[tokio::test]
    async fn failed_pull_is_an_error_naming_the_image_and_the_cause() {
        let store = ImageStore {
            pull_error: Some("pull access denied for nope"),
            ..ImageStore::new(false)
        };
        let err =
            merge_image_metadata_after_image_ready(&store, "nope:1", DevContainerConfig::default())
                .await
                .expect_err(
                    "an image that is neither local nor pullable must fail, not merge nothing",
                );
        let msg = format!("{err:#}");
        assert!(msg.contains("'nope:1'"), "names the image: {msg}");
        assert!(
            msg.contains("pull access denied"),
            "carries the pull's diagnostic: {msg}"
        );
        assert_eq!(store.calls(), ["inspect nope:1", "pull nope:1"]);
    }

    #[tokio::test]
    async fn failed_inspect_is_treated_like_a_miss() {
        // The reference's `inspectDockerImage` pulls on ANY inspect failure.
        let store = ImageStore {
            inspect_error_first: true,
            ..ImageStore::new(false)
        };
        let merged =
            merge_image_metadata_after_image_ready(&store, "img:1", DevContainerConfig::default())
                .await
                .unwrap();
        assert_label_merged(&merged);
        assert_eq!(
            store.calls(),
            ["inspect img:1", "pull img:1", "inspect img:1"]
        );
    }

    /// #929: a base image that is neither local nor pullable fails the build, even
    /// though BuildKit might still have built it from a named build context.
    #[tokio::test]
    async fn unpullable_base_image_fails_the_build_naming_it() {
        let store = ImageStore {
            pull_error: Some("pull access denied for mybase"),
            ..ImageStore::new(false)
        };
        let err = super::require_base_image(&store, Some("mybase"))
            .await
            .expect_err("an uninspectable base must fail the run (#929)");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("The base image 'mybase' the build derives from"),
            "{msg}"
        );
        assert!(msg.contains("pull access denied for mybase"), "{msg}");
        assert_eq!(store.calls(), ["inspect mybase", "pull mybase"]);
    }

    /// A local base is only inspected; `scratch` fails without asking the engine
    /// (#916); no base (an `ARG` that resolved to nothing) inspects nothing.
    #[tokio::test]
    async fn base_image_requirement_inspects_only_what_the_reference_inspects() {
        let local = ImageStore::new(true);
        let info = super::require_base_image(&local, Some("alpine:3.19"))
            .await
            .unwrap();
        assert!(info.is_some());
        assert_eq!(local.calls(), ["inspect alpine:3.19"]);

        let store = ImageStore::new(false);
        assert!(
            super::require_base_image(&store, Some("scratch"))
                .await
                .is_err()
        );
        assert!(
            super::require_base_image(&store, None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.calls().is_empty(), "{:?}", store.calls());
    }

    /// #987: the stamped label keeps the image's own entries and the config entry,
    /// minus `remoteEnv`, under the omission.
    #[tokio::test]
    async fn container_label_omits_config_remote_env_under_the_flag() {
        let store = ImageStore::new(true);
        let config: DevContainerConfig = serde_json::from_str(
            r#"{ "image": "img:1", "remoteEnv": { "TEST": "ENV" }, "postCreateCommand": "x" }"#,
        )
        .unwrap();

        let with = super::build_container_metadata_label(&store, "img:1", None, &config, &[], &[])
            .await
            .expect("a label");
        let with: serde_json::Value = serde_json::from_str(&with).unwrap();
        assert_eq!(with[1]["remoteEnv"]["TEST"], "ENV", "{with}");

        let without = super::build_container_metadata_label(
            &store,
            "img:1",
            None,
            &config,
            &[],
            super::config_entry_omissions(true),
        )
        .await
        .expect("a label");
        let without: serde_json::Value = serde_json::from_str(&without).unwrap();
        let entries = without.as_array().unwrap();
        assert_eq!(entries.len(), 2, "{without}");
        assert_eq!(entries[0]["remoteUser"], "vscode", "image entry kept");
        assert!(entries[1].get("remoteEnv").is_none(), "{without}");
        assert_eq!(entries[1]["postCreateCommand"], "x");
    }

    /// #987: a config whose only picked property is `remoteEnv` leaves an empty
    /// entry under the omission, and an empty entry is dropped — the reference's
    /// `.filter(config => Object.keys(config).length)`.
    #[tokio::test]
    async fn config_entry_emptied_by_the_omission_is_dropped() {
        let store = ImageStore::new(true);
        let config: DevContainerConfig =
            serde_json::from_str(r#"{ "image": "img:1", "remoteEnv": { "TEST": "ENV" } }"#)
                .unwrap();
        let label = super::build_container_metadata_label(
            &store,
            "img:1",
            None,
            &config,
            &[],
            super::config_entry_omissions(true),
        )
        .await
        .expect("a label");
        let label: serde_json::Value = serde_json::from_str(&label).unwrap();
        assert_eq!(
            label,
            serde_json::from_str::<serde_json::Value>(LABEL).unwrap()
        );
    }
}

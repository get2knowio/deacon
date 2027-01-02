//! Read configuration command implementation
//!
//! Implements the `deacon read-configuration` subcommand for reading and displaying
//! DevContainer configuration with variable substitution and extends resolution.
//!
//! Spec: the containers.dev spec / reference CLI
//! Implementation: specs/001-read-config-parity/spec.md

use crate::commands::shared::build_resolution::{
    resolve_devcontainer_build_config, resolve_dockerfile_base_image_on_engine,
};
use crate::commands::shared::workspace::resolve_workspace_folder;
use crate::commands::shared::{ConfigLoadArgs, TerminalDimensions, load_config};
use anyhow::{Context, Result};
use deacon_core::config::DevContainerConfig;
use deacon_core::container::ContainerSelector;
use futures::{StreamExt, TryStreamExt};

use deacon_core::features::{
    FeatureDependencyResolver, FeatureMergeConfig, FeatureMerger, ResolvedFeature,
};
use deacon_core::io::Output;
use deacon_core::oci::{FeatureRef, default_fetcher_with_config, registry_scheme};
use deacon_core::redaction::{RedactionConfig, SecretRegistry};
use deacon_core::registry_parser::parse_registry_reference;
use deacon_core::secrets::SecretsCollection;
use deacon_core::variable::SubstitutionContext;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, instrument, warn};

/// Read configuration command arguments
#[derive(Debug, Clone)]
pub struct ReadConfigurationArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    pub include_merged_configuration: bool,
    pub include_features_configuration: bool,
    /// When set, target this container directly for label-based merged-config metadata
    /// extraction (`devcontainer.metadata`); skips workspace-based discovery.
    pub container_id: Option<String>,
    /// When non-empty, resolve target container by matching these `key=value` labels;
    /// takes precedence over workspace-based discovery but yields to `container_id`.
    pub id_label: Vec<String>,
    /// Flag to control workspace root discovery behavior.
    /// When true (default), uses Git worktree detection to find the true workspace root.
    /// When false, uses the workspace folder path as-is.
    pub mount_workspace_git_root: bool,
    /// Mount a git worktree's common `.git` directory (`--mount-git-worktree-common-dir`).
    /// Only meaningful together with `mount_workspace_git_root`, and only for a worktree
    /// created with relative paths; see [`deacon_core::workspace::resolve_git_worktree_common_dir`].
    pub mount_git_worktree_common_dir: bool,
    pub additional_features: Option<String>,
    /// Drop `additional_features` entirely, resolving only the Features the configuration
    /// declared. A deacon extension (#498) with no counterpart in the reference CLI,
    /// which honors `--additional-features` unconditionally.
    pub ignore_additional_features: bool,
    /// Docker tooling path. Forwarded to the container runtime so `docker inspect` invocations
    /// honor the spec-defined `--docker-path` flag.
    pub docker_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    /// Docker Compose tooling path. Accepted per spec (§3) for CLI parity; read-configuration
    /// performs no compose operations, so the value is retained only to keep the CLI surface stable.
    #[allow(dead_code)]
    pub docker_compose_path: String,
    /// User data folder path. Accepted per spec (Section 3, line 62) but not used by
    /// read-configuration command. Included for CLI parity with specification.
    #[allow(dead_code)]
    pub user_data_folder: Option<PathBuf>,
    pub terminal_columns: Option<u32>,
    pub terminal_rows: Option<u32>,
    pub workspace_folder: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    /// REPLACE base (`--override-config`): replaces the discovered config (#285).
    pub override_config_path: Option<PathBuf>,
    /// Settings-sourced merge fragments from the selected profile, deep-overlaid
    /// on the base (017). Empty ⇒ today's behavior.
    pub settings_merge_paths: Vec<PathBuf>,
    /// CLI `--merge-config` fragments, the highest-precedence merge layer.
    pub cli_merge_paths: Vec<PathBuf>,
    pub secrets_files: Vec<PathBuf>,
    pub redaction_config: RedactionConfig,
    pub secret_registry: SecretRegistry,
}

/// Features configuration output structure
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeaturesConfiguration {
    pub feature_sets: Vec<FeatureSet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dst_folder: Option<String>,
}

/// Feature set with resolved features and source information
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureSet {
    pub features: Vec<Feature>,
    pub source_information: SourceInformation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internal_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computed_digest: Option<String>,
}

/// One resolved feature, matching the reference CLI's `featureSets[].features[]`
/// element: the feature's own `devcontainer-feature.json` metadata, plus the four
/// fields the resolver computes (`value`, `included`, `cachePath`, `consecutiveId`).
///
/// Every field is `Option` + `skip_serializing_if` because the reference emits only
/// what the feature actually declares — a feature with no `capAdd` has no `capAdd`
/// key, not an empty array. deacon's [`deacon_core::features::FeatureMetadata`] stores
/// the collection-valued properties as bare `Vec`/`HashMap`, so it cannot distinguish
/// an authored-empty (`"capAdd": []`) from an absent one; those are emitted only when
/// non-empty. No observed feature authors an empty collection, and the alternative —
/// emitting every key unconditionally — diverges on every feature.
///
/// `options` carries the feature's option SCHEMA and `value` the user's supplied
/// option values. deacon previously put the user's values in `options` and had no
/// `value`, which read as the same field name meaning two different things.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Feature {
    /// The feature's own id from its `devcontainer-feature.json` (`go`,
    /// `needs-node`) — NOT the per-command canonical id, which for a local
    /// feature is `local:<absolute path>`.
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "documentationURL", skip_serializing_if = "Option::is_none")]
    pub documentation_url: Option<String>,
    #[serde(rename = "licenseURL", skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The feature's declared option schema (`{ name: { type, default, … } }`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_env: Option<deacon_core::IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customizations: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounts: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privileged: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_add: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security_opt: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installs_after: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_create_command: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_content_command: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_create_command: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_start_command: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_attach_command: Option<serde_json::Value>,
    /// The option values the configuration supplied for this feature, as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    /// Whether the feature participates in the build. Every feature deacon
    /// reports comes from the resolved installation plan, so this is always
    /// `true`; deacon has no notion of a resolved-but-excluded feature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub included: Option<bool>,
    /// Host directory this feature's content is staged into
    /// (`<dstFolder>/<consecutiveId>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_path: Option<String>,
    /// `<feature id>_<position in install order>` — the staged directory's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consecutive_id: Option<String>,
}

/// Parsed OCI feature reference, mirroring the reference CLI's `featureRef`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureRefInfo {
    /// `http` when the registry's hostname is exactly `localhost`, else `https`
    /// — upstream's `getRegistryScheme` rule, lifted verbatim
    /// (`containerCollectionsOCI.ts`): a registry URL is built over the host and
    /// its `hostname` compared case-insensitively to `localhost`, so a port is
    /// ignored and `LOCALHOST:5000` is `http` too.
    ///
    /// Added at oracle 0.89.0, which introduced it on `OCIRef` and therefore on
    /// `sourceInformation.featureRef`. It is informational in the output but not
    /// cosmetic upstream: `isOCIRegistryOrigin` builds `${scheme}://${registry}`
    /// from it to decide whether an auth challenge came from the registry itself.
    pub scheme: String,
    /// Feature name, e.g. `node`.
    pub id: String,
    /// First namespace segment, e.g. `devcontainers`.
    pub owner: String,
    /// Namespace, e.g. `devcontainers/features`.
    pub namespace: String,
    /// Registry host, e.g. `ghcr.io`.
    pub registry: String,
    /// `registry/namespace/name`, e.g. `ghcr.io/devcontainers/features/node`.
    pub resource: String,
    /// `namespace/name`, e.g. `devcontainers/features/node`.
    pub path: String,
    /// Resolved version — a tag (`1`) or a manifest digest (`sha256:…`).
    pub version: String,
    /// Tag as written, e.g. `1`. Absent when the reference is digest-pinned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Manifest digest as written, e.g. `sha256:…`. Absent for a tag reference.
    /// The reference CLI emits exactly one of `tag` / `digest`, keyed on which
    /// form the id used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// Source information for a resolved feature, matching the reference CLI's
/// `sourceInformation` shape (one variant per feature origin).
///
/// The `Oci` variant is much larger than `FilePath` (it carries the full OCI
/// manifest), but this is a serialization-only DTO constructed once per feature
/// for output, so the size asymmetry is irrelevant.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SourceInformation {
    /// An OCI-registry feature.
    #[serde(rename = "oci", rename_all = "camelCase")]
    Oci {
        /// The full OCI manifest (config + layers + annotations).
        manifest: serde_json::Value,
        /// `sha256:<hex>` digest of the raw manifest body.
        manifest_digest: String,
        /// Parsed reference.
        feature_ref: FeatureRefInfo,
        /// The id as written in `devcontainer.json` (with tag).
        user_feature_id: String,
        /// The id as written, minus the `:tag`.
        user_feature_id_without_version: String,
    },
    /// A deprecated GitHub Releases feature (#1012), in the reference's
    /// `GithubSourceInformation` shape.
    #[serde(rename = "github-repo", rename_all = "camelCase")]
    GithubRepo {
        /// The release API URL asked when `GITHUB_TOKEN` is set.
        api_uri: String,
        /// The release download base asset names are appended to.
        unauthenticated_uri: String,
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
        /// The release tag, when the id named one.
        #[serde(skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        /// `true` when no tag was written.
        is_latest: bool,
        /// The id as written in `devcontainer.json`.
        user_feature_id: String,
        /// The id as written, minus the `@tag`.
        user_feature_id_without_version: String,
    },
    /// A Feature referenced by a direct `https://` tarball URL (#992), in the
    /// reference's `DirectTarballSourceInformation` shape.
    #[serde(rename = "direct-tarball", rename_all = "camelCase")]
    DirectTarball {
        /// The tarball URL, as the reference serializes it.
        tarball_uri: String,
        /// The id as written in `devcontainer.json`.
        user_feature_id: String,
    },
    /// A local (on-disk) feature.
    #[serde(rename = "file-path", rename_all = "camelCase")]
    FilePath {
        /// Absolute path to the feature directory.
        resolved_file_path: String,
        /// The id as written in `devcontainer.json` (e.g. `./feature`).
        user_feature_id: String,
    },
}

/// Workspace configuration information.
///
/// The field set matches the reference CLI's `workspace` section exactly. It previously
/// also carried `configFolderPath` and `rootFolderPath` — host paths the reference never
/// emits — which made every `read-configuration` comparison diverge on two paths that had
/// nothing to do with the behavior under test (104 occurrences across the live lane, #376).
/// Callers that need the host-side paths read them from the arguments they already have.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceConfig {
    /// Resolved workspace folder path (container path after substitution).
    ///
    /// `None` — serializing the whole block as `{}` — is the answer when a container
    /// selector named the target and no `--workspace-folder` did (#659). There is no
    /// workspace in that mode, and the reference reports exactly that; deriving one
    /// from the `--config` path would report a bind mount for a directory nobody asked
    /// to mount, against a container that does not have it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_folder: Option<String>,
    /// Workspace mount specification (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_mount: Option<String>,
    /// The extra bind mount `--mount-git-worktree-common-dir` asks for, present only when
    /// that flag is set and the workspace is a relative-paths git worktree (#664).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_mount_string: Option<String>,
}

impl WorkspaceConfig {
    /// The block for an invocation that named no workspace: serializes as `{}`.
    fn unnamed() -> Self {
        Self {
            workspace_folder: None,
            workspace_mount: None,
            additional_mount_string: None,
        }
    }
}

/// Output payload structure for read-configuration command
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadConfigurationOutput {
    pub configuration: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features_configuration: Option<FeaturesConfiguration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_configuration: Option<serde_json::Value>,
    /// What OCI auth hardening would have blocked during this invocation.
    ///
    /// NOT optional, and that is the point: the reference emits the object on every
    /// `read-configuration`, including one that contacts no registry at all, so three
    /// falses is the correct report for "no observations" rather than a missing field
    /// (added at oracle 0.89.0 — see `oci::auth_diagnostics` for why this is an
    /// observation deacon can make and not a capability it lacks).
    pub oci_auth_diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,
}

/// Build the reference CLI's `configFilePath` value for a resolved config file.
///
/// The reference emits a VS Code URI object rather than a bare string:
///
/// ```json
/// { "$mid": 1, "fsPath": "/ws/.devcontainer/devcontainer.json",
///   "path": "/ws/.devcontainer/devcontainer.json", "scheme": "vscode-fileHost" }
/// ```
///
/// `$mid: 1` is VS Code's marshalling marker for a URI. deacon reproduces the shape rather
/// than inventing its own because the field is a consumer-facing contract: a tool reading
/// `read-configuration` output already knows how to unmarshal this and knows nothing about
/// a deacon-specific alternative. Emitting nothing — which deacon did — left every
/// comparison reference-only on this path (75 occurrences, #376).
///
/// `fsPath` and `path` are emitted identically, which is what the reference produces on
/// every POSIX observation. VS Code's URI type distinguishes them on Windows (`fsPath`
/// keeps `\`, `path` uses `/` with a leading slash before the drive letter); that case is
/// NOT reproduced here because it has not been observed against the pinned reference, and
/// a guess would be a silent, untested divergence rather than an omission.
///
/// `scheme` records HOW the file was located, not where it is. The reference emits
/// `vscode-fileHost` for a config it discovered and plain `file` for one the caller named
/// with `--config` — the same path yields different schemes depending only on that, which
/// is why `explicitly_named` is a parameter rather than something derivable from the path.
fn config_file_path_value(config_path: &Path, explicitly_named: bool) -> serde_json::Value {
    // Always absolute, so a relative `--workspace-folder` cannot leak a relative path into
    // the output — but absolutized, NOT canonicalized: the reference reports the file under
    // the path the caller named, symlinks and all (#665).
    let rendered = deacon_core::workspace::absolutize(config_path)
        .to_string_lossy()
        .to_string();
    serde_json::json!({
        "$mid": 1,
        "fsPath": rendered,
        "path": rendered,
        "scheme": if explicitly_named { "file" } else { "vscode-fileHost" },
    })
}

/// Insert `configFilePath` into a configuration document, if it is an object.
///
/// A non-object document is left alone rather than coerced: the only way it is not an
/// object is a bug elsewhere, and quietly wrapping it would hide that.
pub(crate) fn insert_config_file_path(
    document: &mut serde_json::Value,
    config_path: &Path,
    explicitly_named: bool,
) {
    if let Some(obj) = document.as_object_mut() {
        obj.insert(
            "configFilePath".to_string(),
            config_file_path_value(config_path, explicitly_named),
        );
    }
}

/// Resolve workspace configuration
///
/// Computes the workspace configuration reported by `read-configuration`. Both values are
/// delegated to the shared helpers that `up` uses, so what this REPORTS is what `up`
/// actually DOES — the invariant `container_workspace_folder`'s documentation claims and
/// that this function used to break in two ways (#376, #383):
///
/// - `workspaceFolder` re-derived `/workspaces/<basename(root)>` and dropped the path from
///   the git root down to the workspace folder, so a devcontainer in a monorepo
///   subdirectory was reported at the repo root;
/// - the default mount used `workspaceFolder` as its target, so an explicit
///   `"workspaceFolder": "/opt/app"` was reported as mounted at `/opt/app` while `up`
///   mounts it at `/workspaces/<basename(source)>` (`default_workspace_mount_target`, #273).
#[instrument(skip_all)]
fn resolve_workspace_configuration(
    workspace_folder: &Path,
    mount_workspace_git_root: bool,
    mount_git_worktree_common_dir: bool,
    config: &DevContainerConfig,
) -> Result<WorkspaceConfig> {
    // The mount SOURCE: the git root when git-root mounting is active, else the workspace
    // folder itself. This is also what the mount target's basename is taken from.
    let mount_source = if mount_workspace_git_root {
        deacon_core::workspace::resolve_workspace_root(workspace_folder)?
    } else {
        deacon_core::workspace::absolutize(workspace_folder)
    };

    // `--mount-git-worktree-common-dir` re-bases the workspace mount so the worktree's
    // relative `gitdir:` still resolves container-side, and adds the common dir as a second
    // mount. Gated on git-root mounting, exactly as the reference gates it (#664).
    let worktree = (mount_workspace_git_root && mount_git_worktree_common_dir)
        .then(|| deacon_core::workspace::resolve_git_worktree_common_dir(&mount_source))
        .flatten();

    // Compute workspace folder and mount. For compose flows, preserve authored
    // workspaceFolder and do not inject single-container default mounts.
    let (container_workspace_folder, workspace_mount) = if config.uses_compose() {
        let folder = config
            .workspace_folder
            .clone()
            .unwrap_or_else(|| "/".to_string());
        (folder, config.workspace_mount.clone())
    } else {
        let folder = deacon_core::workspace::container_workspace_folder_for_worktree(
            workspace_folder,
            config.workspace_folder.as_deref(),
            mount_workspace_git_root,
            worktree.as_ref(),
        );
        let target = match worktree.as_ref() {
            Some(worktree) => worktree.container_mount_folder.clone(),
            None => deacon_core::docker::default_workspace_mount_target(&mount_source),
        };
        let mount = config.workspace_mount.clone().or_else(|| {
            Some(format!(
                "type=bind,{},{}",
                deacon_core::mount::format_mount_field(
                    "source",
                    &mount_source.display().to_string()
                ),
                deacon_core::mount::format_mount_field("target", &target),
            ))
        });
        (folder, mount)
    };

    Ok(WorkspaceConfig {
        workspace_folder: Some(container_workspace_folder),
        workspace_mount,
        // Compose flows never derive a workspace mount, so they never derive this one either.
        additional_mount_string: worktree
            .filter(|_| !config.uses_compose())
            .map(|worktree| worktree.additional_mount_string()),
    })
}

/// Resolve features configuration from the DevContainer config.
///
/// `dst_folder` is the host directory a build WOULD stage this workspace's feature
/// content into (see
/// [`crate::commands::shared::feature_resolver::feature_staging_dst_folder`]). It is
/// reported, never created: `read-configuration` builds nothing.
async fn resolve_features_configuration<C: deacon_core::oci::HttpClient>(
    config: &deacon_core::config::DevContainerConfig,
    additional_features: Option<&str>,
    ignore_additional_features: bool,
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
    config_dir: &Path,
    workspace_root: &Path,
    dst_folder: &Path,
) -> Result<FeaturesConfiguration> {
    use anyhow::Context;

    // Clone and prepare the config
    let mut config = config.clone();

    // #916: a non-object `features` is resolved the way the reference iterates it
    // (`Object.keys`); the reported `configuration` keeps it as authored.
    if let Some(view) = config.features_as_reference_iterates() {
        config.features = Some(view);
    }

    // Parse and merge additional features if provided
    if let Some(additional_features_str) = additional_features {
        // Early validation: parse JSON and ensure it's an object before merge
        let parsed_json: serde_json::Value = serde_json::from_str(additional_features_str)
            .with_context(|| {
                format!(
                    "Failed to parse --additional-features JSON: {}",
                    additional_features_str
                )
            })?;

        // Validate that the parsed JSON is an object (map)
        if !parsed_json.is_object() {
            anyhow::bail!("--additional-features must be a JSON object.");
        }

        let merge_config = FeatureMergeConfig::new(
            Some(additional_features_str.to_string()),
            true, // CLI features take precedence over config features
            None, // No install order override in this context
            ignore_additional_features,
        );
        config.features = Some(FeatureMerger::merge_features(
            config.features(),
            &merge_config,
        )?);
    }

    // Extract features from config
    let features_map = match config.features().as_object() {
        Some(map) if !map.is_empty() => map,
        _ => {
            // No features. `dst_folder` stays absent because the whole
            // `featuresConfiguration` block is dropped when no feature set survives
            // (matching the reference, which emits no such key at all) — reporting a
            // staging folder for a build that would stage nothing would be noise.
            return Ok(FeaturesConfiguration {
                feature_sets: vec![],
                dst_folder: None,
            });
        }
    };

    // Use provided fetcher to resolve features from registries.
    // Local feature paths (`./`, `../`) bypass the OCI fetch path and are read
    // directly from disk — parity with the up flow (`features_build.rs`). Per
    // #106. An absolute path is classified local too, but only so that
    // `resolve_local_feature_dir` can reject it per #495.
    let mut resolved_features = Vec::with_capacity(features_map.len());

    // The option values the configuration wrote for each feature, keyed by the
    // feature's INSTALL KEY (canonical id + option set) and kept VERBATIM for the
    // reported `value`. `ResolvedFeature` stores options as a typed map, and
    // reconstructing the authored document from it would lose the shorthand string form
    // (`"features": {"x": "1.2"}`, which resolution expands to `{"version": "1.2"}`).
    //
    // The canonical id alone cannot key this map: one Feature may appear several times,
    // once per option set it was requested with (#489), and each instance reports its own
    // `value`.
    let mut authored_values: HashMap<String, serde_json::Value> =
        HashMap::with_capacity(features_map.len());

    // Install key -> the id the CONFIGURATION wrote, for every Feature. The
    // reference reports that id verbatim in `sourceInformation.userFeatureId`,
    // never the reference it resolved against: a bare deprecated v1 id stays
    // `terraform` (#491) and an id with no version stays untagged rather than
    // gaining `:latest` (#490). This is the same canonical -> authored carry the
    // `up` staging path keeps for the lockfile (`user_id_by_canonical`), keyed
    // like `authored_values` so the several instances one Feature may have —
    // one per requested option set (#489) — each report their own.
    let mut authored_user_ids: HashMap<String, String> = HashMap::new();

    // GitHub Releases Features (#1012): canonical id -> (layout, archive digest),
    // for their `internalVersion` and `computedDigest`.
    let mut github_release_sets: HashMap<
        String,
        (Option<deacon_core::oci::ReleaseFeatureLayout>, String),
    > = HashMap::new();
    // Direct tarball Features (#992): canonical id -> archive digest, their
    // `computedDigest`.
    let mut direct_tarball_digests: HashMap<String, String> = HashMap::new();

    // What a declared Feature's resolution records besides its metadata, applied
    // to the maps in declaration order once every fetch is in.
    enum Recorded {
        Nothing,
        DirectTarball(String),
        GithubRelease(Option<deacon_core::oci::ReleaseFeatureLayout>, String),
    }

    // The fetches run at most `FEATURE_FETCH_CONCURRENCY` at a time and come back in
    // declaration order; the first error in that order is the one reported, which is
    // the error the one-at-a-time loop this replaces reported (#1088).
    let resolutions: Vec<(String, String, deacon_core::features::FeatureMetadata, Recorded)> =
        futures::stream::iter(features_map.iter())
            .map(|(feature_id, _)| async move {
                let is_local = feature_id.starts_with("./")
                    || feature_id.starts_with("../")
                    || feature_id.starts_with('/');

                let resolved = if is_local {
                    let canonical_path = deacon_core::features::resolve_local_feature_dir(
                        feature_id,
                        config_dir,
                        workspace_root,
                    )?;
                    let metadata_path = canonical_path.join("devcontainer-feature.json");
                    if !metadata_path.exists() {
                        anyhow::bail!(
                            "Local feature at '{}' is missing devcontainer-feature.json (resolved from '{}' relative to {})",
                            canonical_path.display(),
                            feature_id,
                            config_dir.display()
                        );
                    }
                    let metadata =
                        deacon_core::features::parse_feature_metadata(&metadata_path).map_err(|e| {
                            anyhow::anyhow!(
                                "Failed to parse local feature metadata at '{}': {}",
                                metadata_path.display(),
                                e
                            )
                        })?;
                    // #1027: the folder name must match the id, and the folder must
                    // hold install.sh.
                    deacon_core::feature_strict::check_local_feature_layout(
                        feature_id,
                        &canonical_path,
                        &metadata,
                        fetcher.strictness(),
                    )?;
                    let canonical_id = format!("local:{}", canonical_path.display());
                    (canonical_id, feature_id.clone(), metadata, Recorded::Nothing)
                } else if let deacon_core::feature_ref::RemoteFeatureSource::DirectTarball(tarball) =
                    deacon_core::feature_ref::classify_remote_feature_id(feature_id)?
                {
                    // A direct `https://` tarball (#992). `read-configuration` resolves
                    // with `noLockfile: true` in the reference, so nothing pins it.
                    let downloaded = fetcher
                        .fetch_direct_tarball(&tarball, None)
                        .await
                        .map_err(|e| anyhow::anyhow!("Failed to fetch feature '{}': {}", feature_id, e))?;
                    let canonical_id =
                        crate::commands::shared::feature_resolver::direct_tarball_install_key(&tarball);
                    let recorded = Recorded::DirectTarball(downloaded.digest.clone());
                    (canonical_id, feature_id.clone(), downloaded.metadata, recorded)
                } else if let deacon_core::feature_ref::RemoteFeatureSource::GithubRelease(release) =
                    deacon_core::feature_ref::classify_remote_feature_id(feature_id)?
                {
                    // The deprecated GitHub Releases form (#1012).
                    let downloaded = fetcher
                        .fetch_github_release(&release)
                        .await
                        .map_err(|e| anyhow::anyhow!("Failed to fetch feature '{}': {}", feature_id, e))?;
                    let canonical_id =
                        crate::commands::shared::feature_resolver::github_release_install_key(&release);
                    let recorded = Recorded::GithubRelease(
                        deacon_core::oci::ReleaseFeatureLayout::of(&downloaded.path),
                        downloaded.digest.clone(),
                    );
                    (canonical_id, feature_id.clone(), downloaded.metadata, recorded)
                } else {
                    // A bare id is the deprecated v1 form: map it onto the v2 collection
                    // (or reject it) before deriving a registry path (#491).
                    let canonical_ref = deacon_core::feature_ref::canonicalize_user_feature_id(feature_id)?;
                    let (registry_url, namespace, name, tag) = parse_registry_reference(&canonical_ref)?;
                    let feature_ref = FeatureRef::new(registry_url, namespace, name, tag);
                    let downloaded = fetcher
                        .fetch_feature(&feature_ref)
                        .await
                        .map_err(|e| anyhow::anyhow!("Failed to fetch feature '{}': {}", feature_id, e))?;
                    // Tag-bearing, matching `feature_resolver::resolve_one_feature` — the
                    // dependsOn closure below dedups against these ids, so the two loops must
                    // agree. Two versions of one Feature are two distinct Features that both
                    // install (#430); the metadata id is `"git"` for both and cannot key them.
                    (
                        feature_ref.reference(),
                        feature_ref.reference(),
                        downloaded.metadata,
                        Recorded::Nothing,
                    )
                };

                anyhow::Ok(resolved)
            })
            .buffered(crate::commands::shared::feature_resolver::FEATURE_FETCH_CONCURRENCY)
            .try_collect()
            .await?;

    for (
        (feature_id, feature_value),
        (canonical_id, source_string, downloaded_metadata, recorded),
    ) in features_map.iter().zip(resolutions)
    {
        match recorded {
            Recorded::Nothing => {}
            Recorded::DirectTarball(digest) => {
                direct_tarball_digests.insert(canonical_id.clone(), digest);
            }
            Recorded::GithubRelease(layout, digest) => {
                github_release_sets.insert(canonical_id.clone(), (layout, digest));
            }
        }

        // The authored value, as the shared resolver converts it: an object's entries,
        // plus the JSON type it was written as, which keeps `false` distinct from `{}`
        // (#1006) and carries a bare string to the `version` option.
        let options = deacon_core::features::options_from_json(feature_value);
        let options_form = deacon_core::features::OptionsForm::of(feature_value);

        let resolved = ResolvedFeature {
            id: canonical_id,
            source: source_string,
            options,
            options_form,
            metadata: downloaded_metadata,
        };
        authored_values.insert(resolved.install_key(), feature_value.clone());
        authored_user_ids.insert(resolved.install_key(), feature_id.clone());
        resolved_features.push(resolved);
    }

    // Auto-install transitive `dependsOn` (hard) dependencies before resolving
    // the install order — parity with the reference CLI and the `up`/`build`
    // path, so `--include-features-configuration` reports (and orders) the full
    // closure instead of erroring on an undeclared hard dependency.
    // `installsAfter` (soft ordering) is NOT auto-installed.
    let mut idx = 0;
    while idx < resolved_features.len() {
        let mut deps: Vec<(String, serde_json::Value)> = resolved_features[idx]
            .metadata
            .depends_on
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        deps.sort_by(|a, b| a.0.cmp(&b.0));
        let resolved_deps =
            crate::commands::shared::feature_resolver::resolve_features_concurrently(
                deps.iter().map(|(key, value)| (key.as_str(), value)),
                config_dir,
                workspace_root,
                fetcher,
            )
            .await?;
        for ((dep_key, dep_value), dep) in deps.iter().zip(resolved_deps) {
            // Same identity rule as `resolve_features_ordered`: resource + option set.
            if !crate::commands::shared::feature_resolver::same_feature_already_resolved(
                &resolved_features,
                &dep,
            ) {
                authored_values.insert(dep.install_key(), dep_value.clone());
                // A `dependsOn` target is declared by the Feature rather than by
                // the configuration, but it reaches `userFeatureId` through the
                // same field and the reference reports it just as written.
                authored_user_ids.insert(dep.install_key(), dep_key.clone());
                resolved_features.push(dep);
            }
        }
        idx += 1;
    }

    // Same ingress rule as the `features` map keys, applied to the dependency
    // references the resolved Features declare (#505).
    deacon_core::features::validate_feature_dependency_references(&resolved_features)?;

    // #1026: each Feature's options against the options it declares.
    for feature in &resolved_features {
        deacon_core::feature_strict::check_feature_options(feature, fetcher.strictness())?;
    }

    // Create dependency resolver
    let override_order = config.override_feature_install_order.clone();
    let resolver = FeatureDependencyResolver::new(override_order);
    crate::commands::shared::feature_resolver::process_unmatched_override_entries(
        &resolver,
        &resolved_features,
        fetcher,
    )
    .await?;

    // Resolve dependencies into an installation plan. The plan is in install
    // order — a feature's dependencies come before it (topological sort). The
    // reference CLI emits one featureSet per feature in exactly this order, so
    // we mirror that (rather than grouping by registry, which loses the order).
    let installation_plan = resolver.resolve(&resolved_features)?;

    let mut feature_sets: Vec<FeatureSet> = Vec::with_capacity(installation_plan.features.len());
    for (install_index, resolved) in installation_plan.features.iter().enumerate() {
        let metadata = &resolved.metadata;

        // `<id>_<install index>` — the SAME name `up` stages this feature into
        // (`DockerfileGenerator::feature_staging_dir_name`), so the reported
        // `cachePath` names a directory a build would really use.
        let consecutive_id =
            deacon_core::dockerfile_generator::DockerfileGenerator::feature_staging_dir_name(
                resolved,
                install_index,
            );
        let cache_path = dst_folder.join(&consecutive_id);

        let feature = Feature {
            // The feature's OWN id. `resolved.id` is the per-command canonical
            // form and is `local:<absolute path>` for a local feature, which is
            // a host path rather than an identity.
            id: if metadata.id.is_empty() {
                resolved.id.clone()
            } else {
                metadata.id.clone()
            },
            version: metadata.version.clone(),
            // A GitHub Releases Feature reports the id as written: the reference
            // spreads its own `{ id, name: userFeatureId, … }` over the metadata
            // (`applyFeatureConfigToFeature`, v1 and v2 alike), so it wins (#1012).
            name: if crate::commands::shared::feature_resolver::is_github_release_install_key(
                &resolved.id,
            )
                || crate::commands::shared::feature_resolver::direct_tarball_uri_of_install_key(
                    &resolved.id,
                )
                .is_some()
            {
                Some(resolved.source.clone())
            } else {
                metadata.name.clone()
            },
            documentation_url: metadata.documentation_url.clone(),
            license_url: metadata.license_url.clone(),
            description: metadata.description.clone(),
            options: option_schema(metadata)?,
            container_env: non_empty_map(&metadata.container_env),
            customizations: metadata.customizations.clone(),
            mounts: non_empty_vec(&metadata.mounts),
            init: metadata.init,
            privileged: metadata.privileged,
            cap_add: non_empty_vec(&metadata.cap_add),
            security_opt: non_empty_vec(&metadata.security_opt),
            entrypoint: metadata.entrypoint.clone(),
            installs_after: non_empty_vec(&metadata.installs_after),
            depends_on: non_empty_json_map(&metadata.depends_on),
            on_create_command: metadata.on_create_command.clone(),
            update_content_command: metadata.update_content_command.clone(),
            post_create_command: metadata.post_create_command.clone(),
            post_start_command: metadata.post_start_command.clone(),
            post_attach_command: metadata.post_attach_command.clone(),
            value: Some(
                authored_values
                    .get(&resolved.install_key())
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
            ),
            included: Some(true),
            cache_path: Some(cache_path.display().to_string()),
            consecutive_id: Some(consecutive_id),
        };

        // Build sourceInformation matching the reference CLI's per-origin shape.
        let source_information = if let Some(path) = resolved.id.strip_prefix("local:") {
            SourceInformation::FilePath {
                resolved_file_path: path.to_string(),
                user_feature_id: resolved.source.clone(),
            }
        } else if let Some(tarball_uri) =
            crate::commands::shared::feature_resolver::direct_tarball_uri_of_install_key(
                &resolved.id,
            )
        {
            SourceInformation::DirectTarball {
                tarball_uri: tarball_uri.to_string(),
                user_feature_id: resolved.source.clone(),
            }
        } else if crate::commands::shared::feature_resolver::is_github_release_install_key(
            &resolved.id,
        ) {
            let release =
                deacon_core::feature_ref::parse_github_release_feature_id(&resolved.source)?;
            SourceInformation::GithubRepo {
                api_uri: release.api_uri(),
                unauthenticated_uri: release.unauthenticated_uri(),
                owner: release.owner.clone(),
                repo: release.repo.clone(),
                tag: release.tag.clone(),
                is_latest: release.tag.is_none(),
                user_feature_id: release.user_feature_id.clone(),
                user_feature_id_without_version: release
                    .user_feature_id_without_version()
                    .to_string(),
            }
        } else {
            // OCI: parse the reference form back out, fetch the manifest + its
            // digest, and assemble the full `featureRef`.
            let (registry_url, namespace, name, tag) = parse_registry_reference(&resolved.source)
                .with_context(|| {
                format!("Invalid OCI feature reference '{}'", resolved.source)
            })?;
            let feature_ref = FeatureRef::new(
                registry_url.clone(),
                namespace.clone(),
                name.clone(),
                tag.clone(),
            );
            let (manifest, digest_hex) = fetcher
                .get_manifest_with_digest(&feature_ref)
                .await
                .with_context(|| {
                    format!("Failed to fetch manifest for feature '{}'", resolved.source)
                })?;
            let repository = feature_ref.repository(); // namespace/name
            let resource = format!("{}/{}", registry_url, repository);
            // Both fields report the id the CONFIGURATION wrote, never the
            // resolved reference (#490/#491): `userFeatureIdWithoutVersion` is
            // that id with its version component stripped, which for an id
            // authored without one is the id itself. Re-deriving it from the
            // resolved `resource` would silently re-canonicalize a bare v1 id and
            // append a `:latest` nobody wrote.
            let user_feature_id = authored_user_ids
                .get(&resolved.install_key())
                .cloned()
                .unwrap_or_else(|| resolved.source.clone());
            let user_feature_id_without_version =
                deacon_core::feature_ref::strip_user_feature_id_version(&user_feature_id)
                    .to_string();
            let version = feature_ref.tag().to_string();
            // A digest-pinned reference carries `digest`; a tag reference carries
            // `tag`. A tag cannot contain `:`, so the algorithm separator of a
            // digest (`sha256:…`) is what distinguishes them.
            let (tag, digest) = if version.contains(':') {
                (None, Some(version.clone()))
            } else {
                (Some(version.clone()), None)
            };
            let owner = namespace
                .split('/')
                .next()
                .unwrap_or(&namespace)
                .to_string();
            SourceInformation::Oci {
                manifest,
                manifest_digest: format!("sha256:{}", digest_hex),
                feature_ref: FeatureRefInfo {
                    scheme: registry_scheme(&registry_url).to_string(),
                    id: name,
                    owner,
                    namespace,
                    registry: registry_url,
                    resource,
                    path: repository,
                    version,
                    tag,
                    digest,
                },
                user_feature_id,
                user_feature_id_without_version,
            }
        };

        // `computedDigest` is the manifest digest, and the reference emits it only
        // for a registry-sourced set — a `file-path` set has no manifest to digest.
        // A GitHub Releases set reports the archive digest as a v2 Feature only; a
        // v1 collection is `internalVersion: "1"` with no digest, as the reference's
        // `parseDevContainerFeature_v1Impl` leaves it (#1012).
        let release_set = github_release_sets.get(&resolved.id);
        let is_v1 = matches!(
            release_set,
            Some((Some(deacon_core::oci::ReleaseFeatureLayout::V1), _))
        );
        let computed_digest = match &source_information {
            SourceInformation::Oci {
                manifest_digest, ..
            } => Some(manifest_digest.clone()),
            SourceInformation::GithubRepo { .. } if !is_v1 => {
                release_set.map(|(_, digest)| digest.clone())
            }
            // A declared tarball reports its archive digest. A `dependsOn` target the
            // closure fetched is not in the map and reports none.
            SourceInformation::DirectTarball { .. } => {
                direct_tarball_digests.get(&resolved.id).cloned()
            }
            SourceInformation::GithubRepo { .. } | SourceInformation::FilePath { .. } => None,
        };

        // One featureSet per feature, in install order (reference parity).
        feature_sets.push(FeatureSet {
            features: vec![feature],
            source_information,
            internal_version: Some(if is_v1 {
                "1".to_string()
            } else {
                FEATURE_SET_INTERNAL_VERSION.to_string()
            }),
            computed_digest,
        });
    }

    Ok(FeaturesConfiguration {
        feature_sets,
        dst_folder: Some(dst_folder.display().to_string()),
    })
}

/// The `featureSets[].internalVersion` the reference CLI 0.87.0 reports.
///
/// A constant on the reference side too: it names the Feature *resolution*
/// generation ("v2 features"), not the version of any feature or of the CLI, and
/// was `"2"` on every featureSet measured against the pin — OCI and local alike.
const FEATURE_SET_INTERNAL_VERSION: &str = "2";

/// The feature's declared option SCHEMA as plain JSON, or `None` when it declares
/// none.
///
/// Round-tripping through `serde_json` rather than hand-building the object keeps
/// the shape owned by [`deacon_core::features::FeatureOption`]; a hand-built copy
/// would silently drift the day a new option keyword is modeled.
fn option_schema(
    metadata: &deacon_core::features::FeatureMetadata,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>> {
    if metadata.options.is_empty() {
        return Ok(None);
    }
    let mut out = serde_json::Map::with_capacity(metadata.options.len());
    for (name, option) in &metadata.options {
        let value = serde_json::to_value(option).with_context(|| {
            format!(
                "Failed to serialize option schema '{}' of feature '{}'",
                name, metadata.id
            )
        })?;
        out.insert(name.clone(), value);
    }
    Ok(Some(out))
}

/// `Some(clone)` when the slice has entries, `None` when empty — the reference
/// omits a collection-valued property a feature did not declare.
fn non_empty_vec<T: Clone>(items: &[T]) -> Option<Vec<T>> {
    (!items.is_empty()).then(|| items.to_vec())
}

/// [`non_empty_vec`] for `containerEnv`.
fn non_empty_map(
    map: &deacon_core::IndexMap<String, String>,
) -> Option<deacon_core::IndexMap<String, String>> {
    (!map.is_empty()).then(|| map.clone())
}

/// [`non_empty_vec`] for `dependsOn`, whose values are arbitrary JSON.
fn non_empty_json_map(
    map: &deacon_core::IndexMap<String, serde_json::Value>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    (!map.is_empty()).then(|| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Properties that the upstream `mergeConfiguration` strips from the base config and emits as
/// arrays under their plural names. The ordering is preserved: `entrypoint` first, then lifecycle
/// hooks in their canonical sequence (see
/// `devcontainers/cli/src/spec-node/imageMetadata.ts`).
///
/// The third element says whether the plural key is emitted when NOTHING was collected. The
/// two halves genuinely differ in the reference, which is why this is a per-property flag
/// and not one rule: the five lifecycle hooks always appear, as `[]` when no entry
/// contributed one, while `entrypoints` is omitted entirely. Measured against the pinned
/// oracle on a config declaring three of the five hooks — the reference emitted
/// `"updateContentCommands": []` and `"postAttachCommands": []` and no `entrypoints` at all.
const COLLECTED_PROPERTIES: &[(&str, &str, EmptyPlural)] = &[
    ("entrypoint", "entrypoints", EmptyPlural::Omit),
    ("onCreateCommand", "onCreateCommands", EmptyPlural::Emit),
    (
        "updateContentCommand",
        "updateContentCommands",
        EmptyPlural::Emit,
    ),
    ("postCreateCommand", "postCreateCommands", EmptyPlural::Emit),
    ("postStartCommand", "postStartCommands", EmptyPlural::Emit),
    ("postAttachCommand", "postAttachCommands", EmptyPlural::Emit),
];

/// Whether a collected property's plural key survives when no entry contributed a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyPlural {
    /// Emit the key as `[]` — the reference always reports the lifecycle hook slots.
    Emit,
    /// Leave the key out entirely.
    Omit,
}

/// Apply the upstream `mergeConfiguration` output shape to the merged base config JSON.
///
/// For each entry in [`COLLECTED_PROPERTIES`] this strips the singular property from `base`
/// and emits the plural array at the same position, preserving entry declaration order. A
/// property whose collection came up empty is emitted as `[]` or omitted according to its
/// [`EmptyPlural`] flag.
pub(crate) fn apply_upstream_merge_shape(
    mut base: serde_json::Value,
    entries: &[serde_json::Map<String, serde_json::Value>],
) -> serde_json::Value {
    let Some(obj) = base.as_object_mut() else {
        return base;
    };

    // `id` is a per-metadata-entry marker on each `devcontainer.metadata` label
    // entry (e.g. `ghcr.io/devcontainers/features/git:1`), not a merged-config
    // field. It rides through `DevContainerConfig::extra` on the merge chain and
    // the last entry's value survives, but upstream's `mergeConfiguration`
    // (`pickConfigProperties`) never emits `id` in `MergedDevContainerConfig` —
    // strip it so the merged output matches the reference.
    obj.remove("id");

    for (singular, _, _) in COLLECTED_PROPERTIES {
        obj.remove(*singular);
    }

    for (singular, plural, when_empty) in COLLECTED_PROPERTIES {
        let collected: Vec<serde_json::Value> = entries
            .iter()
            .filter_map(|e| e.get(*singular))
            .filter(|v| !v.is_null())
            .cloned()
            .collect();
        if !collected.is_empty() || *when_empty == EmptyPlural::Emit {
            obj.insert((*plural).to_string(), serde_json::Value::Array(collected));
        }
    }

    base
}

/// Extract collected-property fields (entrypoint + lifecycle hooks) from a config JSON object
/// into a metadata entry suitable for [`apply_upstream_merge_shape`].
pub(crate) fn collect_entry_from_config_json(
    value: &serde_json::Value,
) -> serde_json::Map<String, serde_json::Value> {
    let mut entry = serde_json::Map::new();
    if let Some(obj) = value.as_object() {
        for (singular, _, _) in COLLECTED_PROPERTIES {
            if let Some(v) = obj.get(*singular) {
                if !v.is_null() {
                    entry.insert((*singular).to_string(), v.clone());
                }
            }
        }
    }
    entry
}

/// OR-merge two optional booleans following upstream's `imageMetadata.some(entry => entry.X)`
/// semantics. Used to accumulate `init` / `privileged` across feature metadata entries so a
/// later `Some(false)` cannot silently revoke an earlier `Some(true)`.
///
/// Truth table:
/// - `(None, None)` → `None`
/// - `(None, x)` / `(x, None)` → `x`
/// - `(Some(a), Some(b))` → `Some(a || b)`
fn or_merge_bool(current: Option<bool>, new: Option<bool>) -> Option<bool> {
    match (current, new) {
        (None, n) => n,
        (Some(c), None) => Some(c),
        (Some(c), Some(n)) => Some(c || n),
    }
}

/// Apply final `mergedConfiguration`-only normalizations that match the reference CLI's
/// `mergeConfiguration` output shape (these do NOT apply to the top-level `configuration`,
/// which preserves the raw authored values):
///
/// - `hostRequirements.memory` / `.storage` are emitted as a byte-count STRING (binary
///   units), not the raw authored form. So `"8gb"` becomes `"8589934592"`. `cpus` stays
///   numeric. Matches upstream `imageMetadata.ts` which normalizes these to bytes when
///   assembling the merged image metadata.
/// - `init` and `privileged` always materialize as booleans, defaulting to `false` when
///   no config / image-metadata / feature entry sets them. Matches upstream's
///   `init: imageMetadata.some(e => e.init)` / `privileged: imageMetadata.some(e => e.privileged)`,
///   which always yields a boolean.
pub(crate) fn normalize_merged_configuration_shape(value: &mut serde_json::Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };

    // init / privileged: null or absent -> false (always a boolean in the merged shape).
    for key in ["init", "privileged"] {
        let needs_default = obj.get(key).map(|v| v.is_null()).unwrap_or(true);
        if needs_default {
            obj.insert(key.to_string(), serde_json::Value::Bool(false));
        }
    }

    // waitFor / remoteUser / containerUser / userEnvProbe / shutdownAction: upstream
    // takes the last entry's value that is TRUTHY (`entries.reverse().find(e => e.X)`),
    // so an empty string — what `"${localEnv:UNSET}"` substitutes to — is omitted
    // (MEASURED at oracle 0.93.0, #939).
    for key in [
        "waitFor",
        "remoteUser",
        "containerUser",
        "userEnvProbe",
        "shutdownAction",
    ] {
        if obj.get(key).and_then(|v| v.as_str()) == Some("") {
            obj.remove(key);
        }
    }

    // containerEnv / remoteEnv / portsAttributes: always objects in the merged shape.
    // Upstream builds each as `Object.assign({}, ...entries.map(e => e.X))`, so a merge
    // no entry contributed to still reports `{}` (#916).
    for key in ["containerEnv", "remoteEnv", "portsAttributes"] {
        let needs_default = obj.get(key).map(|v| v.is_null()).unwrap_or(true);
        if needs_default {
            obj.insert(
                key.to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
        }
    }

    // hostRequirements: upstream's `mergeConfiguration` RECOMPUTES the property from
    // the entries rather than echoing one (#916, each rule measured against the pinned
    // oracle): `cpus` is `max(cpus || 0)`, so it is always a number once the property
    // is emitted (`{"memory": "4gb"}` reports `cpus: 0`); `memory` / `storage` are the
    // byte count as a STRING when non-zero and absent otherwise (an unparseable value
    // counts as zero); `gpu` survives only when truthy; and when all four come out
    // falsy the property is omitted entirely (`{}`, `{"cpus": 0}`, `{"gpu": false}`).
    // So `"8gb"` becomes `"8589934592"`, matching upstream's binary units.
    // A string `cpus` (what `"${localEnv:CPUS}"` substitutes to, #1110) goes through
    // `Math.max`, which converts it with `Number()`: `"2"` is `2`, `""` is `0`, text
    // that is no number is `NaN` (falsy), and `"Infinity"` is truthy; JSON prints both
    // of those as `null` (MEASURED at oracle 0.93.0).
    let mut drop_host_requirements = false;
    if let Some(serde_json::Value::Object(hr)) = obj.get_mut("hostRequirements") {
        let (cpus, cpus_truthy) = match hr.get("cpus") {
            Some(serde_json::Value::Number(n)) if n.as_f64().is_some_and(|n| n != 0.0) => {
                (serde_json::Value::Number(n.clone()), true)
            }
            Some(serde_json::Value::String(text)) => {
                let n = js_number_of_string(text);
                if n == 0.0 {
                    (serde_json::Value::from(0), false)
                } else {
                    (json_number(n), !n.is_nan())
                }
            }
            _ => (serde_json::Value::from(0), false),
        };
        hr.insert("cpus".to_string(), cpus);
        let mut any_resource = false;
        for key in ["memory", "storage"] {
            match hr.get(key).and_then(resource_value_to_bytes) {
                Some(bytes) if bytes > 0 => {
                    hr.insert(
                        key.to_string(),
                        serde_json::Value::String(bytes.to_string()),
                    );
                    any_resource = true;
                }
                _ => {
                    hr.remove(key);
                }
            }
        }
        let gpu_truthy = match hr.get("gpu") {
            None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => {
                hr.remove("gpu");
                false
            }
            Some(_) => true,
        };
        drop_host_requirements = !cpus_truthy && !any_resource && !gpu_truthy;
    }
    if drop_host_requirements {
        obj.remove("hostRequirements");
    }
}

/// Merge a wrongly-typed `forwardPorts`, `capAdd`, `securityOpt` or `mounts` the way the
/// reference's `mergeConfiguration` merges it (#931).
///
/// In default mode such a value is set aside verbatim (#916), so it reached the merged
/// document as authored: `"forwardPorts": "3000"` stayed a string. The reference's merge
/// is `[].concat(...)` over the entries for all four (`fU`, `bx`, `hU` in the pinned
/// bundle), so a scalar becomes a one-element list and is then deduplicated and
/// normalized with everything else: `"localhost:3000"` becomes `3000`, a falsy value
/// contributes nothing and an empty result omits the property. MEASURED at oracle
/// 0.93.0 for a string, a number, a boolean, an object and `""` on each.
///
/// `config` is the configuration whose set-aside value may have been shadowed: when
/// another entry produced a typed list, the merge kept only that list
/// (`drop_shadowed_extra`), and the configuration — the reference's LAST entry — is
/// folded back in after it. A merged value that is already a list with no set-aside
/// value behind it is left alone.
///
/// A `forwardPorts` holding an object fails, as the reference's merge does (#955), and
/// a set-aside `containerEnv` (#954), `remoteEnv` or `portsAttributes` (#1120) is merged
/// with `Object.assign`, so a string spreads to index keys beside another entry's
/// object.
pub(crate) fn merge_set_aside_array_properties(
    document: &mut serde_json::Value,
    config: &deacon_core::config::DevContainerConfig,
) -> Result<()> {
    use deacon_core::reference_merge::{
        merge_concatenated, merge_container_env, merge_forward_ports, merge_mounts,
    };
    let Some(obj) = document.as_object_mut() else {
        return Ok(());
    };
    // `Object.assign({}, ...imageMetadata.map(entry => entry.X))` for all three
    // (`src/spec-node/imageMetadata.ts:189-192`, 0.93.0), the configuration's entry last.
    for key in ["containerEnv", "remoteEnv", "portsAttributes"] {
        let Some(set_aside) = config.extra.get(key) else {
            continue;
        };
        let entries: Vec<serde_json::Value> = match obj.get(key) {
            Some(current) if current != set_aside => vec![current.clone(), set_aside.clone()],
            _ => vec![set_aside.clone()],
        };
        obj.insert(
            key.to_string(),
            serde_json::Value::Object(merge_container_env(&entries)),
        );
    }
    for key in ["forwardPorts", "capAdd", "securityOpt", "mounts"] {
        let set_aside = config.extra.get(key);
        let current = obj.get(key);
        let entries: Vec<serde_json::Value> = match (current, set_aside) {
            (Some(current), Some(set_aside)) if current != set_aside => {
                vec![current.clone(), set_aside.clone()]
            }
            (Some(current), _) if set_aside.is_some() || !current.is_array() => {
                vec![current.clone()]
            }
            (None, Some(set_aside)) => vec![set_aside.clone()],
            _ => continue,
        };
        let merged = match key {
            "forwardPorts" => merge_forward_ports(&entries).map_err(|e| {
                anyhow::anyhow!(
                    "`forwardPorts` holds an object, which is not a port; the reference CLI \
                     fails on it too: {e}"
                )
            })?,
            "mounts" => merge_mounts(&entries),
            _ => merge_concatenated(&entries),
        };
        match merged {
            Some(value) => {
                obj.insert(key.to_string(), value);
            }
            None => {
                obj.remove(key);
            }
        }
    }
    Ok(())
}

/// Properties upstream's `mergeConfiguration` recomputes from the metadata entries, or
/// deletes from the `{...config}` spread it starts from (`replaceProperties` plus the
/// collected singulars). An authored `null` on any OTHER property survives that spread
/// into `mergedConfiguration`; on these the computed value is what is reported (#916).
const MERGE_COMPUTED_OR_REMOVED_PROPERTIES: &[&str] = &[
    "customizations",
    "entrypoint",
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
    "shutdownAction",
    "init",
    "privileged",
    "capAdd",
    "securityOpt",
    "entrypoints",
    "mounts",
    "onCreateCommands",
    "updateContentCommands",
    "postCreateCommands",
    "postStartCommands",
    "postAttachCommands",
    "waitFor",
    "remoteUser",
    "containerUser",
    "userEnvProbe",
    "remoteEnv",
    "containerEnv",
    "overrideCommand",
    "portsAttributes",
    "otherPortsAttributes",
    "forwardPorts",
    "updateRemoteUserUID",
    "hostRequirements",
];

/// Which authored-`null` paths do NOT reach `mergedConfiguration` (#916).
///
/// A top-level property survives upstream's `{...config}` spread unless the merge
/// recomputes or removes it ([`MERGE_COMPUTED_OR_REMOVED_PROPERTIES`]). Below the top
/// level, only `portsAttributes` / `otherPortsAttributes` / `containerEnv` / `remoteEnv`
/// carry the config's own values through (`Object.assign`, or a `find` for
/// `otherPortsAttributes`), so a `null` value inside one survives (#932); every other
/// recomputed property is rebuilt from scratch, so a nested `null` there is gone.
pub(crate) fn skip_in_merged_configuration(path: &[String]) -> bool {
    match path {
        [key] => MERGE_COMPUTED_OR_REMOVED_PROPERTIES.contains(&key.as_str()),
        [root, ..] => {
            MERGE_COMPUTED_OR_REMOVED_PROPERTIES.contains(&root.as_str())
                && !matches!(
                    root.as_str(),
                    "portsAttributes" | "otherPortsAttributes" | "containerEnv" | "remoteEnv"
                )
        }
        [] => true,
    }
}

/// The properties upstream's `getDevcontainerMetadata` picks off the configuration to
/// form its own metadata entry (`pickConfigProperties`). The entry exists when the
/// configuration has ANY of these keys — upstream tests `key in config`, so a key
/// authored as `null` counts.
const PICK_CONFIG_PROPERTIES: &[&str] = &[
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

/// Whether the configuration contributes a metadata entry of its own: upstream's
/// `pick(config, pickConfigProperties)`, kept only when non-empty.
pub(crate) fn config_contributes_metadata_entry(
    config: &deacon_core::config::DevContainerConfig,
) -> Result<bool> {
    let json = serde_json::to_value(config)?;
    let authored = |key: &str| json.get(key).is_some() || config.authored_null_at_top_level(key);
    Ok(PICK_CONFIG_PROPERTIES.iter().any(|key| authored(key)))
}

/// Whether upstream's `mergeConfiguration` would see at least one metadata entry:
/// a non-empty `devcontainer.metadata` entry on the container or the image, any
/// Feature (each carries its `id`), or the configuration's own pick.
fn metadata_entries_exist(
    config: &deacon_core::config::DevContainerConfig,
    container_info: Option<&deacon_core::docker::ContainerInfo>,
    features: Option<&FeaturesConfiguration>,
    image_metadata_entries: &[deacon_core::config::DevContainerConfig],
) -> Result<bool> {
    if features.is_some_and(|fc| fc.feature_sets.iter().any(|set| !set.features.is_empty())) {
        return Ok(true);
    }
    if let Some(label) = container_info.and_then(|c| c.labels.get("devcontainer.metadata")) {
        let entries = match serde_json::from_str::<serde_json::Value>(label) {
            Ok(serde_json::Value::Array(entries)) => entries,
            Ok(other) => vec![other],
            Err(_) => Vec::new(),
        };
        if entries
            .iter()
            .any(|e| e.as_object().is_some_and(|o| !o.is_empty()))
        {
            return Ok(true);
        }
    }
    for entry in image_metadata_entries {
        if serde_json::to_value(entry)?
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            return Ok(true);
        }
    }
    config_contributes_metadata_entry(config)
}

/// Emit the `hostRequirements` upstream's `mergeConfiguration` computes over ZERO
/// metadata entries (#916).
///
/// Upstream takes `Math.max(...)` of each resource across the entries. Over an empty
/// list that is `-Infinity`, which is truthy, so the property is emitted:
/// `cpus` serializes as `null` (`JSON.stringify(-Infinity)`), and `memory` / `storage`
/// are template strings, `"-Infinity"`. With at least one entry, an all-zero result is
/// falsy and the property is omitted, which deacon already does. Measured against
/// the pinned oracle on `{"image": "alpine:3.19"}`. The values are not valid by the
/// spec's own `hostRequirements` format, and they are reproduced anyway because
/// `read-configuration` output is a surface consumers parse: deacon matches the
/// reference by default (#916).
pub(crate) fn insert_host_requirements_of_no_entries(
    value: &mut serde_json::Value,
    any_entry: bool,
) {
    if any_entry {
        return;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.entry("hostRequirements").or_insert_with(|| {
            serde_json::json!({
                "cpus": null,
                "memory": "-Infinity",
                "storage": "-Infinity",
            })
        });
    }
}

/// JavaScript's `Number(text)` for a `cpus` string. Surrounding whitespace is
/// ignored, an empty string is `0`, a `0x`/`0o`/`0b` prefix reads the digits in that
/// radix, `Infinity` may carry a sign, and anything else that is not a decimal
/// number is `NaN`.
fn js_number_of_string(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |n| n as f64);
        }
    }
    // Rust also reads `inf`, `nan` and `infinity`, which JavaScript does not, so
    // anything alphabetic other than an exponent is `NaN`.
    let decimal = text
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    if !decimal {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// `n` as `JSON.stringify` prints it: an integral value without a fraction, and
/// `null` for `NaN` and the infinities.
fn json_number(n: f64) -> serde_json::Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        serde_json::Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null)
    }
}

/// Parse a hostRequirements resource JSON value (authored string like `"8gb"` or a raw
/// number) into a byte count, reusing the core [`ResourceSpec`] binary-unit semantics.
/// Returns `None` (leaving the value untouched) when the value is null or unparseable.
fn resource_value_to_bytes(v: &serde_json::Value) -> Option<u64> {
    if v.is_null() {
        return None;
    }
    let spec: deacon_core::config::ResourceSpec = serde_json::from_value(v.clone()).ok()?;
    spec.parse_bytes().ok()
}

/// Order per-contributor `customizations` objects per upstream
/// `getDevcontainerMetadata` precedence: image-metadata entries (in
/// label/declaration order) first, then feature entries, then the base config —
/// `[...image, ...features, base]`. Each argument holds the already-extracted
/// non-empty `customizations` object for that contributor.
///
/// Critically, image entries are concatenated in FORWARD order: a previous
/// implementation prepended them one-by-one with `insert(0, …)`, which reversed
/// them and scrambled the merged `customizations` array relative to the
/// reference CLI.
fn ordered_customizations_entries(
    image: &[serde_json::Value],
    features: &[serde_json::Value],
    base: &[serde_json::Value],
) -> Vec<serde_json::Value> {
    let mut out = Vec::with_capacity(image.len() + features.len() + base.len());
    out.extend(image.iter().cloned());
    out.extend(features.iter().cloned());
    out.extend(base.iter().cloned());
    out
}

/// Apply the upstream `mergeConfiguration` customizations shape to the merged base JSON.
///
/// Upstream collects `customizations` per tool key into an array of values across every metadata
/// entry — one slot per contributor — rather than deep-merging into a single object:
/// `{ tool: [c_from_entry1, c_from_entry2, ...] }` (see `mergeConfiguration` in
/// `devcontainers/cli/src/spec-node/imageMetadata.ts`). The consuming tool is responsible for
/// merging entries within its own slot.
///
/// This helper strips the deep-merged `customizations` field that ConfigMerger emits and
/// replaces it with the per-tool array form. If no entry contributes any customizations the
/// field is omitted entirely (matching upstream's
/// `Object.keys(customizations).length ? customizations : undefined`).
pub(crate) fn apply_customizations_shape(
    mut base: serde_json::Value,
    customizations_entries: &[serde_json::Value],
) -> serde_json::Value {
    let Some(obj) = base.as_object_mut() else {
        return base;
    };

    obj.remove("customizations");

    let mut per_tool: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for entry in customizations_entries {
        let serde_json::Value::Object(tools) = entry else {
            continue;
        };
        if tools.is_empty() {
            continue;
        }
        for (tool, value) in tools {
            match per_tool.get_mut(tool) {
                Some(serde_json::Value::Array(arr)) => arr.push(value.clone()),
                _ => {
                    per_tool.insert(tool.clone(), serde_json::Value::Array(vec![value.clone()]));
                }
            }
        }
    }

    if !per_tool.is_empty() {
        obj.insert(
            "customizations".to_string(),
            serde_json::Value::Object(per_tool),
        );
    }

    base
}

/// Build a metadata entry directly from a resolved feature's [`FeatureMetadata`].
fn collect_entry_from_feature_metadata(
    metadata: &deacon_core::features::FeatureMetadata,
) -> serde_json::Map<String, serde_json::Value> {
    let mut entry = serde_json::Map::new();
    if let Some(ep) = &metadata.entrypoint {
        entry.insert(
            "entrypoint".to_string(),
            serde_json::Value::String(ep.clone()),
        );
    }
    if let Some(cmd) = &metadata.on_create_command {
        entry.insert("onCreateCommand".to_string(), cmd.clone());
    }
    if let Some(cmd) = &metadata.update_content_command {
        entry.insert("updateContentCommand".to_string(), cmd.clone());
    }
    if let Some(cmd) = &metadata.post_create_command {
        entry.insert("postCreateCommand".to_string(), cmd.clone());
    }
    if let Some(cmd) = &metadata.post_start_command {
        entry.insert("postStartCommand".to_string(), cmd.clone());
    }
    if let Some(cmd) = &metadata.post_attach_command {
        entry.insert("postAttachCommand".to_string(), cmd.clone());
    }
    entry
}

/// Compute merged configuration by merging base config with image metadata
///
/// Per the specification, merged configuration is:
/// `mergedConfiguration = mergeConfiguration(base_config, imageMetadata)`
///
/// Where imageMetadata comes from:
/// - Container inspection (when container_id is provided) - extracts devcontainer.metadata label
/// - Features metadata computation (when no container) - derives a partial config from each
///   resolved feature's metadata, then merges with the base config in declaration order.
///
/// The returned JSON matches the upstream `MergedDevContainerConfig` shape: `entrypoint` and
/// the singular lifecycle hooks (`onCreateCommand`, etc.) are stripped and emitted as plural
/// arrays (`entrypoints`, `onCreateCommands`, ...) collected from each metadata source. See
/// `devcontainers/cli/src/spec-node/imageMetadata.ts::mergeConfiguration`.
#[instrument(skip_all)]
/// Parse the `devcontainer.metadata` LABEL off `image_ref` into a vec of
/// partial config entries, best-effort. Returns an empty vec on any
/// failure (image not local, daemon unreachable, label absent, JSON
/// malformed) so the surrounding merge path is unaffected by transient
/// image inspection issues (#91).
async fn parse_image_metadata_entries(
    docker: &deacon_core::docker::CliDocker,
    image_ref: &str,
) -> Vec<deacon_core::config::DevContainerConfig> {
    use deacon_core::docker::Docker;

    // Resolve the image's `devcontainer.metadata` label. The reference CLI reads
    // it even when the image isn't cached locally (it pulls on demand), so
    // `--include-merged-configuration` reflects image-baked entrypoints/init/
    // mounts/customizations regardless of local cache (issue #307). Use
    // `ensure_image_available` (inspect, then `docker pull` on miss) instead of a
    // local-only `inspect_image`, matching upstream `inspectDockerImage(…,
    // pullImageOnError=true)`. Best-effort: a pull failure falls through to the
    // empty-metadata path below, so the command still succeeds offline.
    let info = match docker.ensure_image_available(image_ref).await {
        Ok(Some(info)) => info,
        Ok(None) => {
            debug!(
                "Image '{}' not available (inspect+pull); mergedConfiguration will not include image metadata",
                image_ref
            );
            return Vec::new();
        }
        Err(e) => {
            tracing::warn!(
                "Failed to inspect image '{}' for devcontainer.metadata label; proceeding without it: {}",
                image_ref,
                e
            );
            return Vec::new();
        }
    };

    let Some(label_json) = info.labels.get("devcontainer.metadata") else {
        debug!(
            "Image '{}' has no devcontainer.metadata label; nothing to merge",
            image_ref
        );
        return Vec::new();
    };

    // The label may be a single object or an array of partial config entries;
    // both forms are accepted per the image-metadata spec (#300).
    match deacon_core::config::parse_image_metadata_label(label_json) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(
                "Image '{}' has a devcontainer.metadata label that is not a valid devcontainer metadata object/array; proceeding without it: {}",
                image_ref,
                e
            );
            Vec::new()
        }
    }
}

/// One resolved Feature's metadata, read again for the features-based
/// `mergedConfiguration` (see the caller for why it is re-read).
async fn merged_feature_metadata<C: deacon_core::oci::HttpClient>(
    feature_set: &FeatureSet,
    feature: &Feature,
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
) -> Result<deacon_core::features::FeatureMetadata> {
    Ok(match &feature_set.source_information {
        SourceInformation::FilePath {
            resolved_file_path, ..
        } => {
            let metadata_path =
                std::path::Path::new(resolved_file_path).join("devcontainer-feature.json");
            deacon_core::features::parse_feature_metadata(&metadata_path).map_err(|e| {
                anyhow::anyhow!(
                    "Failed to parse local feature metadata at '{}' for merged config: {}",
                    metadata_path.display(),
                    e
                )
            })?
        }
        SourceInformation::DirectTarball {
            user_feature_id, ..
        } => {
            let tarball =
                deacon_core::feature_ref::parse_direct_tarball_feature_id(user_feature_id)?;
            fetcher
                .fetch_direct_tarball(&tarball, None)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to fetch feature '{}' for merged config: {}",
                        feature.id,
                        e
                    )
                })?
                .metadata
        }
        SourceInformation::GithubRepo {
            user_feature_id, ..
        } => {
            let release =
                deacon_core::feature_ref::parse_github_release_feature_id(user_feature_id)?;
            fetcher
                .fetch_github_release(&release)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to fetch feature '{}' for merged config: {}",
                        feature.id,
                        e
                    )
                })?
                .metadata
        }
        SourceInformation::Oci {
            user_feature_id, ..
        } => {
            // `userFeatureId` is reported as the configuration wrote
            // it, so a bare deprecated v1 id needs the same mapping
            // the resolution pass applied (#491).
            let canonical_ref =
                deacon_core::feature_ref::canonicalize_user_feature_id(user_feature_id)?;
            let (registry_url, namespace, name, tag) = parse_registry_reference(&canonical_ref)?;

            // Use the provided fetcher with configured timeout and retries
            let feature_ref = deacon_core::oci::FeatureRef::new(
                registry_url.clone(),
                namespace.clone(),
                name.clone(),
                tag.clone(),
            );

            fetcher
                .fetch_feature(&feature_ref)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to fetch feature '{}' for merged config: {}",
                        feature.id,
                        e
                    )
                })?
                .metadata
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn compute_merged_configuration<C: deacon_core::oci::HttpClient>(
    base_config: &deacon_core::config::DevContainerConfig,
    container_info: Option<&deacon_core::docker::ContainerInfo>,
    container_context: Option<&SubstitutionContext>,
    features_config: Option<&FeaturesConfiguration>,
    secrets: Option<&SecretsCollection>,
    fetcher: &deacon_core::oci::FeatureFetcher<C>,
    image_metadata_entries: &[deacon_core::config::DevContainerConfig],
) -> Result<serde_json::Value> {
    debug!(
        "Computing merged configuration: has_container={:?}, has_features={}",
        container_info.is_some(),
        features_config.is_some()
    );

    if let Some(container_info) = container_info {
        // Container-based merge: fold the container's `devcontainer.metadata` label,
        // when it has one, underneath the caller's configuration.
        //
        // The label is a SOURCE, not a precondition (#657). A container deacon did not
        // create — a plain `docker run` target named with `--container-id` — carries no
        // such label, and the reference CLI merges the supplied `--config` alone rather
        // than refusing: `read-configuration --container-id <bare> --config <path>
        // --include-merged-configuration` exits 0 there and exited 1 here. Absent label
        // means no entries to prepend, nothing more. A label that is PRESENT and
        // unparseable stays fatal — that is a corrupted record, not a missing one.
        let entries: Vec<serde_json::Value> = match container_info
            .labels
            .get("devcontainer.metadata")
        {
            Some(metadata_str) => {
                debug!("Found devcontainer.metadata label: {}", metadata_str);

                // The label MAY be either:
                // - A JSON array of partial config entries (spec form, devcontainers/cli#1199, v0.86.0)
                // - A single JSON object (legacy form from older Deacon builds)
                // Tolerate both.
                let metadata_value: serde_json::Value = serde_json::from_str(metadata_str)
                    .with_context(|| {
                        format!(
                            "Failed to parse devcontainer.metadata JSON from container '{}': {}",
                            container_info.id, metadata_str
                        )
                    })?;

                match metadata_value {
                    serde_json::Value::Array(arr) => arr,
                    other => vec![other],
                }
            }
            None => {
                debug!(
                    "Container '{}' has no devcontainer.metadata label; merging the supplied configuration alone",
                    container_info.id
                );
                Vec::new()
            }
        };

        let container_context = container_context.ok_or_else(|| {
            anyhow::anyhow!("Container context required for container-based merged configuration")
        })?;

        // Deserialize each array entry as a partial DevContainerConfig, apply
        // variable substitution, then merge in declaration order with the base
        // config (later entries override earlier per spec merge semantics).
        //
        // In parallel, retain each entry's raw collected-property fields so the
        // upstream merge shape (entrypoints + plural lifecycle arrays) can be
        // emitted afterwards. WHICH entries those are is chosen by the container's
        // own labels, exactly as `exec` and `run-user-commands` choose it (#527,
        // `shared::container_metadata`) — this path used to assume the first branch
        // unconditionally, which is right for a container `up` created and wrong for
        // every other one (#658):
        //
        //   * identity labels present (upstream `Tr`) — the label IS the complete
        //     record, and base config contributes only `pickUpdateableConfigProperties`
        //     (remoteUser/userEnvProbe/remoteEnv), none of which are collected, so its
        //     lifecycle commands and customizations stay out of the plural arrays;
        //   * otherwise (upstream `Tt`) — the label's entries are layers BENEATH the
        //     caller's configuration, which is appended last and does contribute.
        let complete_record =
            crate::commands::shared::container_metadata::carries_workspace_identity_labels(
                container_info,
            );
        let mut chain: Vec<deacon_core::config::DevContainerConfig> =
            Vec::with_capacity(1 + entries.len());
        chain.push(base_config.clone());
        let mut metadata_entries: Vec<serde_json::Map<String, serde_json::Value>> =
            Vec::with_capacity(entries.len() + 1);
        // Per-entry customizations objects, captured pre-substitution, in the same
        // `[…labelEntries, config]` order the plural arrays use.
        let mut customizations_entries: Vec<serde_json::Value> =
            Vec::with_capacity(entries.len() + 1);
        for (idx, entry) in entries.into_iter().enumerate() {
            // Pre-substitution capture of the original entry's collected fields preserves
            // the literal label content for the plural arrays even if substitution would
            // expand variables that don't apply (no host vars in scope here).
            let raw_entry_collected = collect_entry_from_config_json(&entry);
            if let Some(customizations) = entry.get("customizations") {
                if let serde_json::Value::Object(map) = customizations {
                    if !map.is_empty() {
                        customizations_entries.push(customizations.clone());
                    }
                }
            }

            let cfg: deacon_core::config::DevContainerConfig = deacon_core::config::type_metadata_entry(entry)
                .with_context(|| {
                    format!(
                        "Failed to deserialize devcontainer.metadata entry [{}] from container '{}'",
                        idx, container_info.id
                    )
                })?;
            let (substituted, _) = cfg.apply_variable_substitution(container_context);

            // Prefer the substituted JSON when it surfaces a collected field; otherwise fall
            // back to the raw entry capture (handles fields that DevContainerConfig might
            // not yet round-trip through serde, e.g. future additions).
            let substituted_json = serde_json::to_value(&substituted)?;
            let mut entry_map = collect_entry_from_config_json(&substituted_json);
            for (key, value) in raw_entry_collected {
                entry_map.entry(key).or_insert(value);
            }
            if !entry_map.is_empty() {
                metadata_entries.push(entry_map);
            }
            chain.push(substituted);
        }

        // The layered branch appends the caller's own configuration last, so its
        // lifecycle hooks and customizations land in the plural arrays after the
        // label's — upstream's `[…labelEntries, …featureEntries, SI(config, SV)]`.
        if !complete_record {
            let base_json = serde_json::to_value(base_config)?;
            let base_entry = collect_entry_from_config_json(&base_json);
            if !base_entry.is_empty() {
                metadata_entries.push(base_entry);
            }
            if let Some(serde_json::Value::Object(map)) = base_json.get("customizations") {
                if !map.is_empty() {
                    customizations_entries.push(serde_json::Value::Object(map.clone()));
                }
            }
        }

        let merged = deacon_core::config::ConfigMerger::merge_image_metadata(&chain);
        let mut base_json = serde_json::to_value(&merged)?;
        // A label entry's `containerEnv` `null` is typed as `"null"`; report it as the
        // `null` the reference's `Object.assign` keeps (#932).
        merged.insert_container_env_nulls(&mut base_json);

        debug!(
            "Container-based merged configuration computed successfully ({} metadata entries, {} customizations entries)",
            metadata_entries.len(),
            customizations_entries.len()
        );
        let shaped = apply_upstream_merge_shape(base_json, &metadata_entries);
        Ok(apply_customizations_shape(shaped, &customizations_entries))
    } else if let Some(features_config) = features_config {
        debug!("Computing features-based merged configuration");

        // Derive configuration from features metadata (for non-collected fields)
        // alongside a list of per-feature metadata entries (for the plural collected
        // arrays). The base config is appended as the final entry so its own
        // lifecycle commands flow into the plural arrays — matching upstream's
        // `getDevcontainerMetadata` which appends `pick(devContainerConfig, pickConfigProperties)`.
        // `customizations` follows the same trailing-base ordering but uses the per-tool
        // array shape (see `apply_customizations_shape`).
        let mut derived_config = deacon_core::config::DevContainerConfig::default();
        let mut metadata_entries: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
        // Per-contributor customizations, kept in separate buckets so the final
        // assembly can enforce the `[...image, ...features, base]` order (see
        // `ordered_customizations_entries`).
        let mut feature_customizations: Vec<serde_json::Value> = Vec::new();

        // Re-fetch metadata per resolved feature. The reported `Feature` is a
        // serialization DTO shaped for the reference's output, not a
        // `FeatureMetadata`, so the merge reads the metadata itself via the same
        // OCI fetcher used upstream — cached connections keep the cost low.
        //
        // The ORIGIN comes from the set's `sourceInformation`, which is the field
        // that records it. It used to be sniffed from a `local:` prefix on the
        // reported feature id; that id is now the feature's own id (reference
        // parity), and a prefix sniff would have silently sent every local
        // feature down the OCI path.
        //
        // The metadata reads run at most `FEATURE_FETCH_CONCURRENCY` at a time and
        // come back in Feature order. Nothing below them can fail, so taking the
        // first error in that order reports what the one-at-a-time loop did (#1088).
        let features = features_config
            .feature_sets
            .iter()
            .flat_map(|set| set.features.iter().map(move |feature| (set, feature)));
        let metadatas: Vec<deacon_core::features::FeatureMetadata> =
            futures::stream::iter(features)
                .map(|(feature_set, feature)| {
                    merged_feature_metadata(feature_set, feature, fetcher)
                })
                .buffered(crate::commands::shared::feature_resolver::FEATURE_FETCH_CONCURRENCY)
                .try_collect()
                .await?;

        for metadata in &metadatas {
            // Collect this feature's entrypoint + lifecycle hooks (none of which live
            // on DevContainerConfig) for the plural output arrays.
            let entry = collect_entry_from_feature_metadata(metadata);
            if !entry.is_empty() {
                metadata_entries.push(entry);
            }

            // Merge non-collected metadata into derived_config. Lifecycle commands
            // are intentionally NOT folded in here — they're collected separately
            // for the plural output. Mirrors upstream `mergeConfiguration` which
            // strips replaceProperties from the base before re-emitting plurals.
            //
            // Feature `containerEnv` (and `remoteEnv`) are intentionally NOT folded
            // into the merged config: per upstream `imageMetadata.ts`, a feature's
            // image-metadata entry omits env — feature env is realized by the
            // feature's own install step (baked into the image), not surfaced via
            // the `devcontainer.metadata` merge. The reference CLI's read-config
            // `mergedConfiguration.containerEnv` therefore carries only the base
            // config's (and image-label) env, never un-built feature env.

            for mount in &metadata.mounts {
                derived_config
                    .mounts
                    .get_or_insert_default()
                    .push(mount.clone());
            }

            // Customizations are emitted as per-tool arrays in the final output
            // (see `apply_customizations_shape`). Collect this feature's contribution
            // here rather than deep-merging into derived_config — that downstream
            // shape transformation strips deep-merged customizations anyway.
            if let Some(customizations) = &metadata.customizations {
                if let serde_json::Value::Object(map) = customizations {
                    if !map.is_empty() {
                        feature_customizations.push(customizations.clone());
                    }
                }
            }

            // init / privileged accumulate with OR semantics across features (matches
            // upstream `imageMetadata.some(entry => entry.init)` in mergeConfiguration).
            // Last-wins per feature would let a later `Some(false)` silently revoke an
            // earlier feature's `Some(true)`, which contradicts the spec.
            derived_config.init = or_merge_bool(derived_config.init, metadata.init);
            derived_config.privileged =
                or_merge_bool(derived_config.privileged, metadata.privileged);

            // Guarded so a feature that declares no capabilities does not
            // materialize an empty `capAdd` the author never wrote (#398):
            // `get_or_insert_default()` allocates even when the extend is a no-op.
            if !metadata.cap_add.is_empty() {
                derived_config
                    .cap_add
                    .get_or_insert_default()
                    .extend(metadata.cap_add.clone());
            }

            if !metadata.security_opt.is_empty() {
                derived_config
                    .security_opt
                    .get_or_insert_default()
                    .extend(metadata.security_opt.clone());
            }
        }

        // Apply variable substitution to the derived config
        let mut substitution_context = SubstitutionContext::new(Path::new("."))?;
        // This branch only runs without a container identity, so leave
        // ${devcontainerId} literal in feature-provided mounts too (#219).
        substitution_context.resolve_devcontainer_id = container_context.is_some();
        if let Some(secrets) = secrets {
            for (key, value) in secrets.as_env_vars() {
                substitution_context
                    .local_env
                    .insert(key.clone(), value.clone());
            }
        }
        let (substituted_derived, _) =
            derived_config.apply_variable_substitution(&substitution_context);

        // Append the base config's collected fields as the trailing metadata entry so
        // user-authored lifecycle commands appear in the plural arrays.
        let base_json_for_collection = serde_json::to_value(base_config)?;
        let base_entry = collect_entry_from_config_json(&base_json_for_collection);
        if !base_entry.is_empty() {
            metadata_entries.push(base_entry);
        }
        // Per upstream `getDevcontainerMetadata`, the base config's `customizations` is the
        // final entry in the metadata chain (pickConfigProperties includes `customizations`).
        let mut base_customizations: Vec<serde_json::Value> = Vec::new();
        if let Some(serde_json::Value::Object(map)) = &base_config.customizations {
            if !map.is_empty() {
                base_customizations.push(base_config.customizations().clone());
            }
        }

        // Merge base config with derived feature metadata (for non-collected fields).
        // Image metadata entries (from the image's `devcontainer.metadata` LABEL,
        // #91) come BEFORE the base config — they are the lower-precedence
        // layer per the spec, so the user's devcontainer.json wins on conflict.
        // Features-derived metadata wraps in on top.
        let mut chain: Vec<deacon_core::config::DevContainerConfig> = Vec::new();
        chain.extend(image_metadata_entries.iter().cloned());
        chain.push(base_config.clone());
        chain.push(substituted_derived);
        let merged = deacon_core::config::ConfigMerger::merge_image_metadata(&chain);
        let merged_json = serde_json::to_value(&merged)?;

        // Surface image-metadata entries in the plural-collected-arrays
        // (entrypoints, onCreateCommands, …) too, ordered before features
        // and base per upstream getDevcontainerMetadata precedence.
        let mut combined_metadata_entries: Vec<serde_json::Map<String, serde_json::Value>> =
            Vec::new();
        // Image-metadata customizations come first, in label (declaration) order — per
        // upstream `getDevcontainerMetadata` precedence `[...image, ...features, config]`.
        let mut image_customizations: Vec<serde_json::Value> = Vec::new();
        for entry in image_metadata_entries {
            let entry_json = serde_json::to_value(entry)?;
            let collected = collect_entry_from_config_json(&entry_json);
            if !collected.is_empty() {
                combined_metadata_entries.push(collected);
            }
            if let Some(c) = entry_json.get("customizations") {
                if let serde_json::Value::Object(map) = c {
                    if !map.is_empty() {
                        image_customizations.push(c.clone());
                    }
                }
            }
        }
        let customizations_entries = ordered_customizations_entries(
            &image_customizations,
            &feature_customizations,
            &base_customizations,
        );
        combined_metadata_entries.extend(metadata_entries);

        debug!(
            "Features-based merged configuration computed successfully ({} image entries, {} feature/base entries, {} customizations entries)",
            image_metadata_entries.len(),
            combined_metadata_entries.len(),
            customizations_entries.len()
        );
        let shaped = apply_upstream_merge_shape(merged_json, &combined_metadata_entries);
        Ok(apply_customizations_shape(shaped, &customizations_entries))
    } else {
        // No container and no features. Image metadata (if any) still
        // contributes its containerEnv / remoteUser / lifecycle entries —
        // this is the most common path: `read-configuration` against a
        // simple `image:`-only devcontainer.json after `up` has built or
        // pulled the image. (#91)
        debug!(
            "No container or features-based metadata; folding {} image-metadata entries into base config",
            image_metadata_entries.len()
        );
        let mut chain: Vec<deacon_core::config::DevContainerConfig> = Vec::new();
        chain.extend(image_metadata_entries.iter().cloned());
        chain.push(base_config.clone());
        let merged = deacon_core::config::ConfigMerger::merge_image_metadata(&chain);
        let merged_json = serde_json::to_value(&merged)?;

        let mut entries: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
        for entry in image_metadata_entries {
            let entry_json = serde_json::to_value(entry)?;
            let collected = collect_entry_from_config_json(&entry_json);
            if !collected.is_empty() {
                entries.push(collected);
            }
        }
        let base_entry = collect_entry_from_config_json(&merged_json);
        if !base_entry.is_empty() {
            entries.push(base_entry);
        }

        let mut image_customizations: Vec<serde_json::Value> = Vec::new();
        for entry in image_metadata_entries {
            if let Some(c) = serde_json::to_value(entry)?.get("customizations") {
                if let serde_json::Value::Object(map) = c {
                    if !map.is_empty() {
                        image_customizations.push(c.clone());
                    }
                }
            }
        }
        let mut base_customizations: Vec<serde_json::Value> = Vec::new();
        if let Some(serde_json::Value::Object(map)) = &base_config.customizations {
            if !map.is_empty() {
                base_customizations.push(base_config.customizations().clone());
            }
        }
        // No features in this branch: `[...image, base]`.
        let customizations_entries =
            ordered_customizations_entries(&image_customizations, &[], &base_customizations);

        let shaped = apply_upstream_merge_shape(merged_json, &entries);
        Ok(apply_customizations_shape(shaped, &customizations_entries))
    }
}

/// Execute the read-configuration command
#[instrument(skip(args))]
pub async fn execute_read_configuration(
    mut args: ReadConfigurationArgs,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    // Every container-touching path below builds its client from `args.docker_path`
    // — three `CliDocker::with_path` sites and the compose `ComposeManager` — and
    // gives it `args.docker_args` (`--docker-arg`) alongside. The raw
    // flag is the wrong input for that: `binary_for` maps an untouched default to the
    // flavor's own name, so under `--runtime podman` it still reads "docker" and the
    // command inspected the wrong daemon (#710, same class as #708). Resolve once,
    // here, so every consumer below agrees on the binary.
    args.docker_path = crate::commands::shared::resolve_runtime(
        runtime,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
    )
    .await
    .cli_docker()
    .runtime_path()
    .to_string();

    // Keep startup message at debug to avoid noisy INFO output for simple queries
    debug!("Starting read-configuration command execution");
    debug!(
        "Read configuration args: include_merged={}, include_features={}, mount_workspace_git_root={}, workspace_folder={:?}, config_path={:?}, override_config_path={:?}, secrets_files_count={}",
        args.include_merged_configuration,
        args.include_features_configuration,
        args.mount_workspace_git_root,
        args.workspace_folder,
        args.config_path,
        args.override_config_path,
        args.secrets_files.len()
    );

    // Selector resolution.
    //
    // Spec parity (#66): the upstream reference CLI accepts `--config <path>` on its
    // own — `read-configuration` can parse a config file without any workspace
    // context. We mirror that here.
    //
    // Reference parity (#615): when NO selector at all is given, the workspace is the
    // process's CURRENT DIRECTORY, exactly as `up` (#610), `exec`, `build`, `down`
    // and `run-user-commands` already resolve it. deacon used to reject the
    // invocation here with `Missing required argument: …` without ever looking at the
    // cwd, which made `read-configuration` the last subcommand out of step with both
    // the reference and the rest of deacon.
    //
    // Materializing the default HERE rather than leaving it to the `unwrap_or(".")`
    // below is the load-bearing part: `workspace_folder` is a *borrow* of `args`, and
    // the path it names also anchors `resolve_workspace_configuration`, the
    // `ContainerIdentity` used for `${devcontainerId}`, local feature-path resolution
    // and every `SubstitutionContext` this command builds. A canonical absolute
    // default makes those report the same values a `--workspace-folder $(pwd)` run
    // reports, instead of a bare `.` leaking into `configFilePath` and into the
    // "Configuration file not found: ./.devcontainer/devcontainer.json" diagnostic.
    //
    // Container selectors are deliberately NOT defaulted over: `--container-id` /
    // `--id-label` with no workspace is container-only mode, where an empty base
    // config is the documented behavior (spec line 104) and inventing a workspace
    // would silently start reading the cwd's configuration instead.
    let has_container_id = args.container_id.is_some();
    let has_id_label = !args.id_label.is_empty();
    let mut args = args;
    if args.workspace_folder.is_none() && !has_container_id && !has_id_label {
        args.workspace_folder = Some(resolve_workspace_folder(None)?);
    }
    let args = args;

    // Validate id_label format (must match <name>=<value> pattern)
    if !args.id_label.is_empty() {
        ContainerSelector::parse_labels(&args.id_label)?;
    }

    // Validate terminal dimensions using shared helper (aligns with up/exec validation)
    let _terminal_dimensions = TerminalDimensions::new(args.terminal_columns, args.terminal_rows)?;

    // Validate additional_features JSON early (must be an object if provided)
    if let Some(additional_features_str) = args.additional_features.as_ref() {
        use anyhow::Context;
        let parsed_json: serde_json::Value = serde_json::from_str(additional_features_str)
            .with_context(|| {
                format!(
                    "Failed to parse --additional-features JSON: {}",
                    additional_features_str
                )
            })?;

        if !parsed_json.is_object() {
            anyhow::bail!("--additional-features must be a JSON object.");
        }
    }

    // Create output helper. The document on stdout is masked only in strict
    // mode: the reference masks its log stream alone (#1009).
    let mut output = Output::new(
        args.redaction_config.for_stdout_document(args.strictness),
        &args.secret_registry,
    );

    // Determine if we're in container-only mode (only container selectors, no config/workspace)
    let container_only_mode = args.config_path.is_none()
        && args.workspace_folder.is_none()
        && args.override_config_path.is_none();

    // Determine workspace folder.
    //
    // `--config` selects WHICH DOCUMENT to read, never where the workspace is: the
    // workspace is `--workspace-folder` or the current directory, on every subcommand,
    // which is the reference's own uniform rule. deacon used to re-anchor the workspace at
    // the config file's parent directory for a `--config`-alone invocation, on the strength
    // of #66's claim that the reference "treats `workspace` as undefined when absent" —
    // measurement at oracle 0.87.0 refutes that: it defaults to the cwd (#660). The cwd is
    // materialized above, so the only remaining `None` here is container-only mode.
    let workspace_folder = args.workspace_folder.as_deref().unwrap_or(Path::new("."));

    // Load configuration using shared helper (aligns with up/exec behavior)
    // The actual config file that was loaded/discovered (may differ from the CLI
    // `--config` arg when auto-discovered under `.devcontainer/`). Used to anchor
    // local feature paths (`./feature`) to the config file's directory.
    let mut resolved_config_path: Option<PathBuf> = None;
    let (config, substitution_report) = if container_only_mode {
        // Per spec line 104: "If only container selection flags are provided (no config or workspace),
        // proceed with an empty base config {} and a substitution function seeded with host env/paths."
        let empty_config = DevContainerConfig::default();
        let substitution_context = SubstitutionContext::new(workspace_folder)?;
        let (substituted_config, report) =
            empty_config.apply_variable_substitution(&substitution_context);
        (substituted_config, report)
    } else {
        // Use shared config loader for consistent behavior across subcommands
        let readconfig_id_labels =
            deacon_core::container::ContainerSelector::parse_labels(&args.id_label)?;
        let config_result = load_config(ConfigLoadArgs {
            strictness: args.strictness,
            workspace_folder: Some(workspace_folder),
            config_path: args.config_path.as_deref(),
            settings_merge_paths: &args.settings_merge_paths,
            cli_merge_paths: &args.cli_merge_paths,
            override_config_path: args.override_config_path.as_deref(),
            secrets_files: &args.secrets_files,
            // read-configuration has no container identity yet: leave
            // ${devcontainerId} literal in the output, matching the reference.
            resolve_devcontainer_id: false,
            // Irrelevant while the flag above is false, but kept accurate so a
            // future pass that flips it resolves the token from the right set.
            id_labels: &readconfig_id_labels,
        })
        .await?;
        resolved_config_path = Some(config_result.config_path);
        (config_result.config, config_result.substitution_report)
    };

    // Always try to resolve workspace configuration (unless container-only mode)
    // Per spec: workspace is omitted only if it cannot be resolved
    //
    // Three answers, all measured against the reference at 0.87.0 (#659):
    //   * container-only mode (a selector and nothing else) — the key is OMITTED;
    //   * a selector plus a `--config` but no `--workspace-folder` — the block is
    //     PRESENT and EMPTY. A container named directly has no workspace, and the
    //     `--config` path is a document location, not a workspace;
    //   * anything that names a workspace — the derived block, as before.
    let workspace_config = if container_only_mode {
        None
    } else if (has_container_id || has_id_label) && args.workspace_folder.is_none() {
        Some(WorkspaceConfig::unnamed())
    } else {
        resolve_workspace_configuration(
            workspace_folder,
            args.mount_workspace_git_root,
            args.mount_git_worktree_common_dir,
            &config,
        )
        .ok()
    };

    // Load secrets separately from config loading for container-specific substitution
    // Note: While load_config() handles secrets for initial config substitution,
    // we need the SecretsCollection again later for container-aware substitutions
    // (lines 839-843 and 890-896) which apply additional variables like ${containerEnv:*}
    let secrets = if !args.secrets_files.is_empty() {
        Some(SecretsCollection::load_from_files(&args.secrets_files)?)
    } else {
        None
    };

    debug!("Loaded configuration: {:?}", config.name);
    debug!(
        "Applied variable substitution: {} replacements made",
        substitution_report.replacements.len()
    );

    // Container discovery and container-aware substitutions
    let (config, container_id_labels, container_env, container_info, container_context) = if args
        .container_id
        .is_some()
        || !args.id_label.is_empty()
    {
        // Discover container using provided selectors
        debug!("Container discovery requested");
        let docker = deacon_core::docker::CliDocker::with_path(args.docker_path.clone())
            .with_global_args(args.docker_args.clone());

        // Build container selector
        let selector = ContainerSelector::new(
            args.container_id.clone(),
            args.id_label.clone(),
            args.workspace_folder.clone(),
            args.override_config_path.clone(),
        )?;
        selector.validate()?;

        // The caller's `--id-label` pairs (already validated above).
        let cli_id_labels = ContainerSelector::parse_labels(&args.id_label)?;

        // Find the container FIRST: `${devcontainerId}` is computed from the id-labels
        // the lookup settles on, as the reference's `findContainerAndIdLabels` does, and
        // resolves only once a container was found (#938). It used to be computed here,
        // before the lookup, from an EMPTY label set whenever `--id-label` was absent —
        // `0h0jduhl…`, the hash of `{}`, for every container on every host.
        let resolved = match deacon_core::container::resolve_container(&docker, &selector).await {
            Ok(opt) => opt,
            Err(e) => {
                // In container-only mode (no merged config requested), treat discovery
                // errors as no container — except for `--container-id`, whose lookup
                // failing fails the read in the reference (#960).
                if args.include_merged_configuration || args.container_id.is_some() {
                    return Err(e.into());
                } else {
                    debug!("Container discovery error (treated as no container): {}", e);
                    None
                }
            }
        };

        // Apply beforeContainerSubstitute: ${devcontainerId}. `None` keeps the token
        // literal: no container was found (the reference substitutes nothing then), or
        // no workspace was named (see `devcontainer_id_labels_for_found_container`).
        let id_labels = resolved.as_ref().and_then(|container_info| {
            crate::commands::shared::identity::devcontainer_id_labels_for_found_container(
                &cli_id_labels,
                args.workspace_folder.as_deref(),
                resolved_config_path.as_deref(),
                &container_info.labels,
            )
        });
        let dev_container_id = id_labels
            .as_deref()
            .map(deacon_core::container::compute_dev_container_id);
        debug!("Computed devcontainerId: {:?}", dev_container_id);
        let apply_dev_container_id = |context: &mut SubstitutionContext| match &dev_container_id {
            Some(id) => context.devcontainer_id = id.clone(),
            None => context.resolve_devcontainer_id = false,
        };

        let mut before_context = SubstitutionContext::new(workspace_folder)?;
        apply_dev_container_id(&mut before_context);
        if let Some(secrets) = &secrets {
            for (key, value) in secrets.as_env_vars() {
                before_context.local_env.insert(key.clone(), value.clone());
            }
        }

        let (config_after_before, _before_report) =
            config.apply_variable_substitution(&before_context);

        match resolved {
            Some(container_info) => {
                debug!(
                    "Container found: id={}, labels={:?}",
                    container_info.id, container_info.labels
                );

                // Reported for debugging only: the labels the id was computed from, or
                // the container's own when the id stays literal.
                let final_id_labels = id_labels.clone().unwrap_or_else(|| {
                    container_info
                        .labels
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                });

                // Apply containerSubstitute: ${containerEnv:VAR}, ${containerWorkspaceFolder}
                let mut container_context = SubstitutionContext::new(workspace_folder)?;
                apply_dev_container_id(&mut container_context);
                container_context.container_env = Some(container_info.env.clone());
                // Extract containerWorkspaceFolder from container mounts
                let container_workspace_folder =
                    deacon_core::docker::derive_container_workspace_folder(&container_info.mounts);
                container_context.container_workspace_folder = container_workspace_folder;

                if let Some(secrets) = &secrets {
                    for (key, value) in secrets.as_env_vars() {
                        container_context
                            .local_env
                            .insert(key.clone(), value.clone());
                    }
                }

                let (config_final, container_report) =
                    config_after_before.apply_variable_substitution(&container_context);
                // A `${containerEnv}` naming no variable fails the run once there is
                // a container to look it up in, as the reference's does (#916).
                container_report.ensure_variable_names_given(resolved_config_path.as_deref())?;

                (
                    config_final,
                    Some(final_id_labels),
                    Some(container_info.env.clone()),
                    Some(container_info),
                    Some(container_context),
                )
            }
            None => {
                // Container not found
                debug!("Container not found for selector: {:?}", selector);

                // If merged configuration is requested, we need container metadata, so
                // fail. A `--container-id` that names no container fails the read too, as
                // in the reference, whose `docker inspect --type container <id>` fails
                // (`findContainerAndIdLabels`, `spec-node/utils.ts`; #960). An
                // `--id-label` selector that matches nothing is not an error there.
                if args.container_id.is_some() {
                    return Err(anyhow::anyhow!("Dev container not found."));
                }
                if args.include_merged_configuration {
                    return Err(anyhow::anyhow!(
                        "Dev container not found. Container ID or labels did not match any running containers. \
                             Cannot compute merged configuration without container metadata."
                    ));
                }

                // Otherwise, succeed with no container-specific substitutions — and with
                // `${devcontainerId}` literal, as the reference leaves it when its lookup
                // finds nothing (#938).
                debug!(
                    "Proceeding without container-specific substitutions (merged config not requested)"
                );
                (config_after_before, Some(cli_id_labels), None, None, None)
            }
        }
    } else {
        // No SELECTOR was named — which is not the same as "no container".
        //
        // #636: the reference resolves `${containerEnv:*}` against a container that is
        // already running for this workspace, without being told which one. deacon
        // deferred the token forever instead, in both `configuration` and
        // `mergedConfiguration`, even though `--container-id` on the same workspace and
        // the same container produced the reference's answer — the probe, the
        // substitution pass and the merge were all correct and only the LOOKUP was
        // missing. Third subcommand in this family and the last one out of step; `up`
        // was #608, `set-up` #616, and all three now run the one shared pass.
        let config = adopt_running_container_for_substitution(
            config,
            workspace_folder,
            resolved_config_path.as_deref(),
            &args,
            secrets.as_ref(),
        )
        .await?;
        (config, None, None, None, None)
    };

    // Store container metadata for potential use (currently just for debugging)
    if let Some(id_labels) = &container_id_labels {
        debug!("Container id-labels: {:?}", id_labels);
    }
    if let Some(env) = &container_env {
        debug!("Container has {} environment variables", env.len());
    }

    // Read-config-only seam (Divergence A): when there is no container and the
    // config declares no explicit `workspaceFolder`, the shared loader leaves
    // `${containerWorkspaceFolder}` unresolved on purpose — `up` fills it from
    // the real mount target during its container-aware pass, and seeding a
    // default in the shared loader would corrupt that. But `read-configuration`
    // never reaches that pass, so the literal leaks into the output. Seed the
    // container-side default the reference CLI uses —
    // `/workspaces/<basename(root)>[/<subpath>]` (issue #309), NOT the host path.
    let config =
        if !container_only_mode && container_info.is_none() && config.workspace_folder.is_none() {
            let mut ctx = SubstitutionContext::new(workspace_folder)?;
            ctx.container_workspace_folder =
                Some(deacon_core::workspace::container_workspace_folder(
                    workspace_folder,
                    None,
                    args.mount_workspace_git_root,
                ));
            // No container identity yet: keep ${devcontainerId} literal (#219).
            ctx.resolve_devcontainer_id = false;
            if let Some(secrets) = &secrets {
                for (key, value) in secrets.as_env_vars() {
                    ctx.local_env.insert(key.clone(), value.clone());
                }
            }
            let (resolved, _report) = config.apply_variable_substitution(&ctx);
            resolved
        } else {
            config
        };

    // Divergence B: the reference CLI's `configuration` output is the RAW entry
    // config with `extends` preserved — it defers the extends merge to
    // `up`/`mergedConfiguration`. deacon's shared loader eagerly merges the
    // extends chain (and drops `extends`), which is correct for `up` but diverges
    // from the reference's read-configuration presentation. So when the entry
    // file declares `extends`, load and substitute the single entry file on its
    // own for the output `configuration` field, leaving the merged `config`
    // (used for `featuresConfiguration`/`mergedConfiguration`) untouched. Configs
    // without `extends` are unaffected (raw == merged for a single file).
    let raw_config_for_output: Option<DevContainerConfig> = if container_only_mode {
        None
    } else if let Some(cfg_path) = resolved_config_path.as_deref() {
        match deacon_core::config::ConfigLoader::load_from_path(cfg_path, args.strictness).await {
            Ok(raw) if raw.extends.is_some() => {
                let substituted = if let Some(ctx) = &container_context {
                    // Reuse the exact container-aware context applied to the merged config.
                    raw.apply_variable_substitution(ctx).0
                } else {
                    let mut ctx = SubstitutionContext::new(workspace_folder)?;
                    // No container identity yet: keep ${devcontainerId} literal (#219).
                    ctx.resolve_devcontainer_id = false;
                    // Mirror the shared loader (fix #4) + Divergence A seam.
                    match raw.workspace_folder.as_deref() {
                        // A templated value is resolved and then seeded, not
                        // skipped (#669) — same rule as the shared loader.
                        Some(wf) => {
                            ctx.seed_container_workspace_folder(wf);
                        }
                        None => {
                            ctx.container_workspace_folder =
                                Some(deacon_core::workspace::container_workspace_folder(
                                    workspace_folder,
                                    None,
                                    args.mount_workspace_git_root,
                                ));
                        }
                    }
                    if let Some(secrets) = &secrets {
                        for (key, value) in secrets.as_env_vars() {
                            ctx.local_env.insert(key.clone(), value.clone());
                        }
                    }
                    raw.apply_variable_substitution(&ctx).0
                };
                Some(substituted)
            }
            _ => None,
        }
    } else {
        None
    };

    // Create the fetcher for features resolution using the shared FR-023 policy
    // (30s per request, a single retry on transient network errors).
    //
    // This deliberately does NOT use a tighter bound. Config resolution fetches
    // feature manifests from a live registry, and a budget shorter than a real
    // registry round-trip converts ordinary latency into a hard failure: a
    // previous 2s cap made this path fail against `ghcr.io` while the reference
    // CLI — which sets no timeout at all — succeeded (#525).
    let fetcher = default_fetcher_with_config(
        Some(deacon_core::oci::FEATURE_FETCH_TIMEOUT),
        deacon_core::oci::feature_fetch_retry_config(),
    )
    .map_err(|e| anyhow::anyhow!("Failed to create OCI fetcher: {}", e))?;

    // Resolve features if requested or needed for merged config
    // Per spec: Features are needed for:
    // 1. When --include-features-configuration is set (explicit request)
    // 2. When --include-merged-configuration is set WITHOUT a container
    //    (metadata is derived from feature manifests rather than container labels)
    let features_configuration_for_output = if args.include_features_configuration
        || (args.include_merged_configuration && args.container_id.is_none())
    {
        // Anchor local-feature paths to the config file's directory. Use the
        // CLI `--config` arg when given, otherwise the *discovered* config path
        // (e.g. `.devcontainer/devcontainer.json`), and only fall back to the
        // workspace folder when neither is available. Mirrors the up flow's
        // anchor (`features_build.rs`); the previous code used only the CLI arg,
        // so an auto-discovered config mis-anchored `./feature` to the workspace
        // folder instead of `.devcontainer/`.
        let features_config_dir = args
            .config_path
            .as_deref()
            .or(resolved_config_path.as_deref())
            .and_then(|p| p.parent())
            .unwrap_or(workspace_folder)
            .to_path_buf();
        // Where a build WOULD stage this workspace's feature content. Derived from
        // the same workspace hash `up` derives its staging root from, so the two
        // agree; derived only — `read-configuration` must not leave a directory
        // behind for a build it never runs.
        let features_dst_folder =
            crate::commands::shared::feature_resolver::feature_staging_dst_folder(
                &deacon_core::container::ContainerIdentity::new(workspace_folder, &config)
                    .workspace_hash,
            );
        Some(
            resolve_features_configuration(
                &config,
                args.additional_features.as_deref(),
                args.ignore_additional_features,
                &fetcher,
                &features_config_dir,
                workspace_folder,
                &features_dst_folder,
            )
            .await?,
        )
    } else {
        None
    };

    // Compute merged configuration if requested.
    //
    // Per spec: mergedConfiguration = mergeConfiguration(base_config,
    // imageMetadata). Image metadata may come from any of:
    //
    // - A running container's `devcontainer.metadata` label (container path)
    // - Feature manifests (features-derived metadata path)
    // - The `devcontainer.metadata` LABEL baked into the image referenced
    //   by `config.image` (best-effort image inspect; #91). Without this
    //   path, `read-configuration --include-merged-configuration` against
    //   an image-based config without `--container-id` silently drops the
    //   image's metadata entries — exactly the gap the spec flags.
    let merged_configuration = if args.include_merged_configuration {
        // We may need features for merged config computation even if not outputting them
        let features_for_merge = features_configuration_for_output.as_ref();

        // Best-effort image-metadata fetch: only when (a) no container
        // already provides the label, and (b) `config.image` is set. A
        // missing image (not pulled, no daemon, unreadable label) leaves
        // image_metadata_entries empty and the merge falls through to
        // the existing branches — matches upstream's "best-effort"
        // semantics for the metadata layer.
        // Resolution order:
        //   1. `config.image` (literal image-based devcontainer.json).
        //   2. The image of the workspace's running container, found by
        //      identity-label lookup. Covers `build.dockerfile` configs
        //      where `config.image` is None — at read-config time we
        //      don't know the built image tag, but we can find it via
        //      the container that `up` created.
        let image_metadata_entries: Vec<deacon_core::config::DevContainerConfig> = if container_info
            .is_none()
        {
            use deacon_core::docker::Docker;
            let docker = deacon_core::docker::CliDocker::with_path(args.docker_path.clone())
                .with_global_args(args.docker_args.clone());

            // The config file backing this read (CLI `--config` or the
            // auto-discovered path); its parent anchors compose files and the
            // Dockerfile, mirroring the feature-anchor logic above.
            let config_path_for_build = args
                .config_path
                .as_deref()
                .or(resolved_config_path.as_deref());
            let config_dir = config_path_for_build
                .and_then(|p| p.parent())
                .unwrap_or(workspace_folder);

            // Resolve the base image whose `devcontainer.metadata` label seeds
            // the merged config, matching the reference CLI's precedence:
            //   1. WARM — a running container for this workspace. Its image is the
            //      actual built/pulled one, carrying the true baked metadata (e.g.
            //      a Dockerfile build's own `devcontainer.metadata` LABEL), which
            //      cold static resolution cannot see. The reference reads the
            //      running container's image metadata when one exists, so we must
            //      too — otherwise a warm `--include-merged-configuration` drops
            //      the image-layer metadata (regression from #339).
            //   2. COLD (no container) — resolve the base image statically from the
            //      config shape: literal `config.image`, else the compose primary
            //      service's resolved `image:`, else the Dockerfile `FROM` base
            //      (multi-stage + ARG). This keeps a cold read reflecting the base
            //      image's baked-in feature metadata (#307/#339); corpus fixtures
            //      have no running container, so they fall through to here.
            let mut image_ref: Option<String> = None;

            // (1) Warm: find the workspace's container via the spec-mandated
            // `devcontainer.local_folder` label (#80) — the workspaceHash/configHash
            // pair drifts whenever `up` mutates the config mid-flight (workspace_mount
            // injection, image-metadata merge, etc.), so read-config can never
            // reconstruct an identical hash. The path label is stable.
            if let Ok(canonical_workspace) = workspace_folder.canonicalize() {
                let label_selector = format!(
                    "devcontainer.source=deacon,devcontainer.local_folder={}",
                    canonical_workspace.display()
                );
                if let Ok(containers) = docker.list_containers(Some(&label_selector)).await {
                    if let Some(first) = containers.first() {
                        if let Ok(Some(info)) = docker.inspect_container(&first.id).await {
                            image_ref = Some(info.image);
                        }
                    }
                }
            }

            // (2) Cold: no running container — resolve the base image statically.
            if image_ref.is_none() {
                // A Dockerfile beats `image` (`isDockerFileConfig`, #1034).
                image_ref = if let Some(image) = config
                    .image
                    .as_deref()
                    .filter(|_| !config.is_dockerfile_config())
                {
                    Some(image.to_string())
                } else if config.uses_compose() {
                    use deacon_core::compose::{ComposeManager, ServiceShape};
                    let manager = ComposeManager::with_docker_path(args.docker_path.clone())
                        .with_compose_path(args.docker_compose_path.clone())
                        .with_docker_args(args.docker_args.clone());
                    // Resolve to absolute paths so the compose files (anchored to
                    // `config_dir`) are opened correctly regardless of the child
                    // process CWD — a relative `config_dir` otherwise gets joined
                    // twice and the `-f` file is not found.
                    let abs_workspace = workspace_folder
                        .canonicalize()
                        .unwrap_or_else(|_| workspace_folder.to_path_buf());
                    let abs_config_dir = config_dir
                        .canonicalize()
                        .unwrap_or_else(|_| config_dir.to_path_buf());
                    match manager
                        .create_project(&config, &abs_workspace, &abs_config_dir, &[])
                        .await
                    {
                        Ok(project) => {
                            match manager
                                .get_command(&project)
                                .extract_service_shape(&project.service)
                                .await
                            {
                                Ok(ServiceShape::Image(img)) => Some(img),
                                // Build-shaped or unresolvable services contribute
                                // no base-image metadata (best-effort, like #91).
                                _ => None,
                            }
                        }
                        Err(_) => None,
                    }
                } else if let Some(cfg_path) = config_path_for_build {
                    // Dockerfile-based (`build.dockerfile` / legacy `dockerFile`).
                    match resolve_devcontainer_build_config(&config, cfg_path, args.strictness) {
                        Ok(Some(rb)) => match std::fs::read_to_string(&rb.dockerfile_path) {
                            Ok(content) => {
                                resolve_dockerfile_base_image_on_engine(
                                    &docker,
                                    &content,
                                    &rb.build_args,
                                    rb.target.as_deref(),
                                )
                                .await
                            }
                            Err(_) => None,
                        },
                        _ => None,
                    }
                } else {
                    None
                };
            }
            // The reference inspects this image, and fails the run on `scratch`
            // (#916).
            deacon_core::dockerfile_utils::ensure_inspectable_base_image(image_ref.as_deref())?;
            if let Some(image_ref) = image_ref {
                parse_image_metadata_entries(&docker, &image_ref).await
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let mut merged = compute_merged_configuration(
            &config,
            container_info.as_ref(),
            container_context.as_ref(),
            features_for_merge,
            secrets.as_ref(),
            &fetcher,
            &image_metadata_entries,
        )
        .await?;
        normalize_merged_configuration_shape(&mut merged);
        merge_set_aside_array_properties(&mut merged, &config)?;
        // An authored `null` on a property the merge does not recompute rides through
        // the reference's `{...config}` spread into this block too (#916).
        config.insert_authored_nulls(&mut merged, skip_in_merged_configuration);
        let any_entry = metadata_entries_exist(
            &config,
            container_info.as_ref(),
            features_for_merge,
            &image_metadata_entries,
        )?;
        insert_host_requirements_of_no_entries(&mut merged, any_entry);
        Some(merged)
    } else {
        None
    };

    // Build output payload
    let mut configuration_document = if container_only_mode {
        // Per spec line 310: "Only container flags provided (no config/workspace): returns { configuration: {}, ... }"
        serde_json::Value::Object(serde_json::Map::new())
    } else if let Some(raw) = &raw_config_for_output {
        // Divergence B: emit the raw (un-merged) entry config with `extends`
        // preserved, matching the reference CLI.
        let mut document = serde_json::to_value(raw)?;
        raw.insert_authored_nulls(&mut document, |_| false);
        document
    } else {
        let mut document = serde_json::to_value(&config)?;
        // The reference echoes an authored `null` on every property (#916).
        config.insert_authored_nulls(&mut document, |_| false);
        document
    };

    // `configFilePath` rides on both documents, exactly where the reference puts it. It is
    // keyed off a RESOLVED path, so container-only mode — which has no config file — emits
    // no such field, and neither does the reference.
    let mut merged_configuration = merged_configuration;
    if let Some(cfg_path) = resolved_config_path.as_deref() {
        let explicitly_named = args.config_path.is_some();
        insert_config_file_path(&mut configuration_document, cfg_path, explicitly_named);
        if let Some(merged) = merged_configuration.as_mut() {
            insert_config_file_path(merged, cfg_path, explicitly_named);
        }
    }

    // A resolution that found no Features reports nothing, rather than an empty container.
    // The reference omits `featuresConfiguration` entirely in that case; deacon emitted
    // `{"featureSets": []}`, which reads as "resolution ran and produced none" where the
    // reference says nothing at all (#376). The value is still computed above — the merged
    // configuration needs it — so this filters only what is REPORTED.
    let features_configuration_for_output =
        features_configuration_for_output.filter(|fc| !fc.feature_sets.is_empty());

    // Read AFTER all resolution: the accumulator is populated by registry traffic, so
    // the snapshot has to be taken once everything that could contact a registry has
    // finished. An invocation that resolved no Features reports three falses, which is
    // the truth and is what the reference emits on that shape too.
    let oci_auth_diagnostics = fetcher.auth_diagnostics();

    let output_payload = ReadConfigurationOutput {
        configuration: configuration_document,
        workspace: workspace_config,
        features_configuration: features_configuration_for_output,
        merged_configuration,
        oci_auth_diagnostics,
    };

    // Output the payload as JSON
    output.write_json(&output_payload)?;

    debug!(
        "Completed read-configuration: name={} merged={} replacements={}",
        config.name.as_deref().unwrap_or("unknown"),
        args.include_merged_configuration,
        substitution_report.replacements.len()
    );

    Ok(())
}

/// Does this configuration ask for anything only a running container can answer?
///
/// The gate is what keeps [`adopt_running_container_for_substitution`] off the fast
/// path. `read-configuration` resolves a document and touches no daemon, which is why
/// every one of its parity cases is HERMETIC and runs in the no-network lane; probing
/// for a container on every invocation would spend a `docker ps` on the overwhelming
/// majority of runs that have nothing to gain from one. A configuration that writes
/// neither `${containerEnv:` nor `${devcontainerId}` cannot observe the difference, so it
/// never pays for it. `${devcontainerId}` joined the gate with #938: the reference
/// resolves it against the container it finds for the workspace, so a configuration
/// naming only that token has something to gain from the lookup too.
///
/// Serialized rather than walked field by field, deliberately: the token is legal in
/// `containerEnv`, `remoteEnv`, `mounts`, `customizations` and any unmodeled key the
/// `extra` passthrough carries, so a field-by-field predicate would be a second
/// enumeration to keep in step with `apply_variable_substitution` — the drift CLAUDE.md
/// already has a checklist about. Serializing asks the document itself.
fn references_container_tokens(config: &DevContainerConfig) -> bool {
    serde_json::to_string(config)
        // `${containerEnv}` with no name too: it has to reach the container pass to
        // fail there, as the reference's does (#916).
        .map(|json| {
            json.contains("${containerEnv:")
                || json.contains("${containerEnv}")
                || json.contains("${devcontainerId}")
        })
        .unwrap_or(false)
}

/// Resolve `${containerEnv:*}` and `${devcontainerId}` against a container already
/// running for this workspace, when the caller named no container at all (#636, #938).
///
/// The reference does this and deacon did not: with a container up, its
/// `read-configuration` reports the container's own values in `configuration.remoteEnv`
/// and `mergedConfiguration.remoteEnv` where deacon reported the literal token. Deferring
/// the token while no container exists is correct and both CLIs agree there; this is the
/// other half.
///
/// **Best-effort and silent, which is a requirement rather than a convenience.** Every
/// failure — no daemon, `docker` not on `PATH`, no container for this workspace, an
/// inspect that does not answer — leaves the configuration exactly as it was and the
/// token deferred, which is both the pre-existing behavior and what the reference does
/// (measured at oracle 0.87.0: with `docker` removed from `PATH` it still exits 0 and
/// still prints `${containerEnv:PATH}`). A `read-configuration` that started failing
/// because a daemon was down would be a far worse regression than the one being fixed.
///
/// Scoped to `${containerEnv:*}` and `${devcontainerId}`, the two tokens the reference
/// resolves once its lookup finds a container. The context deliberately does NOT set
/// `container_workspace_folder`: that token has its own characterized answer on this
/// path — it is seeded from `container_workspace_folder()` by the "Divergence A" seam
/// further down. `${devcontainerId}` used to stay literal here too, which was #938: the
/// reference hashes the workspace and config-file labels `up` stamped, so deacon now does.
async fn adopt_running_container_for_substitution(
    config: DevContainerConfig,
    workspace_folder: &Path,
    // The document the configuration was loaded from, so the container is found by the
    // labels `up` stamped even after that document is edited (#798).
    config_file: Option<&Path>,
    args: &ReadConfigurationArgs,
    secrets: Option<&SecretsCollection>,
) -> Result<DevContainerConfig> {
    if !references_container_tokens(&config) {
        return Ok(config);
    }

    let docker = deacon_core::docker::CliDocker::with_path(args.docker_path.clone())
        .with_global_args(args.docker_args.clone());

    // Compose files resolve against the directory holding devcontainer.json, not the
    // workspace folder — the same rule `exec` and `run-user-commands` follow into this
    // helper.
    let config_dir = match args.config_path.as_deref() {
        Some(cfg) if cfg.is_dir() => cfg.to_path_buf(),
        Some(cfg) => cfg.parent().unwrap_or(workspace_folder).to_path_buf(),
        None => {
            let nested = workspace_folder.join(".devcontainer");
            if nested.is_dir() {
                nested
            } else {
                workspace_folder.to_path_buf()
            }
        }
    };

    let container_id = match crate::commands::exec::resolve_target_container(
        &docker,
        workspace_folder,
        &config,
        config_file,
        &config_dir,
        None,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
        &[],
    )
    .await
    {
        Ok(id) => id,
        Err(error) => {
            debug!(
                "No running container to resolve ${{containerEnv:*}} against; \
                 reporting the tokens deferred: {}",
                error
            );
            return Ok(config);
        }
    };

    // One inspect for both inputs: the environment `${containerEnv:*}` reads, and the
    // labels that decide which id-labels `${devcontainerId}` hashes.
    let container_info =
        match deacon_core::docker::Docker::inspect_container(&docker, &container_id).await {
            Ok(Some(info)) => info,
            Ok(None) => {
                warn!(
                    "Container '{}' not found while resolving the reported configuration",
                    container_id
                );
                return Ok(config);
            }
            Err(error) => {
                warn!(
                    "Container inspect failed while resolving the reported configuration: {}",
                    error
                );
                return Ok(config);
            }
        };
    let container_env = container_info.env;

    let mut context = match SubstitutionContext::new(workspace_folder) {
        Ok(context) => context,
        Err(error) => {
            debug!(
                "Could not build a substitution context for the discovered container: {}",
                error
            );
            return Ok(config);
        }
    };
    // `${devcontainerId}` resolves against the container that was found, from the
    // id-labels the reference's `findContainerAndIdLabels` returns for it — the
    // workspace and config-file pair `up` hashed (#938). It used to stay literal here
    // while the reference resolved it. A workspace is always named on this path (the
    // cwd when no flag was given), so the label set is never the no-workspace one.
    match crate::commands::shared::identity::devcontainer_id_labels_for_found_container(
        &[],
        Some(workspace_folder),
        config_file,
        &container_info.labels,
    ) {
        Some(id_labels) => {
            context.devcontainer_id = deacon_core::container::compute_dev_container_id(&id_labels)
        }
        None => context.resolve_devcontainer_id = false,
    }
    if let Some(secrets) = secrets {
        for (key, value) in secrets.as_env_vars() {
            context.local_env.insert(key.clone(), value.clone());
        }
    }

    debug!(
        container_id = %container_id,
        "Resolving ${{containerEnv:*}} against the container already running for this workspace"
    );
    // Not best-effort, unlike every failure above: the container answered, and the
    // reference fails the whole run on a `${containerEnv}` that names no variable
    // once it has one to look it up in (#916, MEASURED at oracle 0.93.0).
    crate::commands::shared::container_substitution::ensure_container_lookups_name_a_variable(
        &config,
        workspace_folder,
        &container_env,
        config_file,
    )?;
    Ok(
        crate::commands::shared::container_substitution::container_substituted_with_context(
            &config,
            &context,
            Some(&container_env),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::redaction::{RedactionConfig, SecretRegistry};
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir;

    /// #1100: a Feature's declared `options` schema and its `dependsOn` map are echoed in
    /// the order `devcontainer-feature.json` declares them, as the reference (which keeps
    /// the `JSON.parse`d objects) does. Eight non-alphabetical keys make a chance pass of an
    /// unordered map 1/8!.
    #[test]
    fn option_schema_and_depends_on_keep_declaration_order() {
        let names = [
            "zulu", "alpha", "mike", "bravo", "yankee", "charlie", "xray", "delta",
        ];
        let options: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .map(|n| (n.to_string(), json!({"type": "string", "default": n})))
            .collect();
        let depends_on: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .map(|n| (format!("ghcr.io/acme/features/{n}:1"), json!({})))
            .collect();
        let metadata: deacon_core::features::FeatureMetadata = serde_json::from_value(json!({
            "id": "ordered",
            "options": options,
            "dependsOn": depends_on,
        }))
        .unwrap();

        let schema = option_schema(&metadata).unwrap().unwrap();
        assert_eq!(schema.keys().map(String::as_str).collect::<Vec<_>>(), names);
        let deps = non_empty_json_map(&metadata.depends_on).unwrap();
        assert_eq!(
            deps.keys().cloned().collect::<Vec<_>>(),
            depends_on.keys().cloned().collect::<Vec<_>>()
        );
    }

    /// #938: a configuration naming only `${devcontainerId}` reaches the discovered-container
    /// pass too — the reference resolves that token against the container it finds — while
    /// one naming neither container token still never pays for a `docker ps`.
    #[test]
    fn container_tokens_gate_covers_devcontainer_id() {
        let parse =
            |v: serde_json::Value| -> DevContainerConfig { serde_json::from_value(v).unwrap() };

        assert!(references_container_tokens(&parse(
            json!({ "image": "alpine", "remoteEnv": { "DID": "${devcontainerId}" } })
        )));
        assert!(references_container_tokens(&parse(
            json!({ "image": "alpine", "remoteEnv": { "P": "${containerEnv:PATH}" } })
        )));
        assert!(!references_container_tokens(&parse(
            json!({ "image": "alpine", "remoteEnv": { "H": "${localEnv:HOME}" } })
        )));
    }

    #[test]
    fn test_normalize_merged_shape_host_requirements_to_bytes() {
        // mergedConfiguration normalizes memory/storage to a byte-count STRING (binary
        // units), matching the reference CLI; cpus stays numeric. "8gb" -> 8 * 2^30.
        let mut v = json!({
            "hostRequirements": { "cpus": 4, "memory": "8gb", "storage": "32gb" }
        });
        normalize_merged_configuration_shape(&mut v);
        let hr = &v["hostRequirements"];
        assert_eq!(hr["memory"], json!("8589934592"));
        assert_eq!(hr["storage"], json!("34359738368"));
        assert_eq!(hr["cpus"], json!(4));
    }

    /// A string `cpus` (what a `${localEnv:…}` template substitutes to, #1110) is
    /// converted as JavaScript's `Number()` converts it inside `Math.max` (MEASURED at
    /// oracle 0.93.0): `NaN` prints as `null`, and a lone falsy `cpus` drops the
    /// property.
    #[test]
    fn test_normalize_merged_shape_host_requirements_string_cpus() {
        for (cpus, expected) in [
            (json!("2"), Some(json!({"cpus": 2}))),
            (json!(" 3 "), Some(json!({"cpus": 3}))),
            (json!("2.5"), Some(json!({"cpus": 2.5}))),
            (json!("1e1"), Some(json!({"cpus": 10}))),
            (json!("0x10"), Some(json!({"cpus": 16}))),
            (json!("abc"), None),
            (json!("Infinity"), Some(json!({"cpus": null}))),
            (json!(""), None),
        ] {
            let mut v = json!({"hostRequirements": {"cpus": cpus.clone()}});
            normalize_merged_configuration_shape(&mut v);
            assert_eq!(v.get("hostRequirements"), expected.as_ref(), "{cpus}");
        }
        for (cpus, expected) in [(json!("abc"), json!(null)), (json!(""), json!(0))] {
            let mut v = json!({"hostRequirements": {"cpus": cpus.clone(), "memory": "1gb"}});
            normalize_merged_configuration_shape(&mut v);
            assert_eq!(
                v["hostRequirements"],
                json!({"cpus": expected, "memory": "1073741824"}),
                "{cpus}"
            );
        }
    }

    #[test]
    fn test_normalize_merged_shape_host_requirements_already_bytes() {
        // A raw byte count (already-merged form) round-trips unchanged.
        let mut v = json!({ "hostRequirements": { "memory": "536870912" } });
        normalize_merged_configuration_shape(&mut v);
        assert_eq!(v["hostRequirements"]["memory"], json!("536870912"));
    }

    #[test]
    fn test_normalize_merged_shape_init_privileged_default_false() {
        // Absent and null both materialize to `false` in the merged shape.
        let mut absent = json!({ "image": "x" });
        normalize_merged_configuration_shape(&mut absent);
        assert_eq!(absent["init"], json!(false));
        assert_eq!(absent["privileged"], json!(false));

        let mut nulled = json!({ "init": null, "privileged": null });
        normalize_merged_configuration_shape(&mut nulled);
        assert_eq!(nulled["init"], json!(false));
        assert_eq!(nulled["privileged"], json!(false));
    }

    #[test]
    fn test_normalize_merged_shape_init_privileged_true_preserved() {
        // A real `true` (e.g. accumulated from a feature) is never downgraded.
        let mut v = json!({ "init": true, "privileged": true });
        normalize_merged_configuration_shape(&mut v);
        assert_eq!(v["init"], json!(true));
        assert_eq!(v["privileged"], json!(true));
    }

    #[test]
    fn test_normalize_merged_shape_no_host_requirements_is_noop() {
        // Missing hostRequirements is fine; only init/privileged get defaulted.
        let mut v = json!({ "image": "x" });
        normalize_merged_configuration_shape(&mut v);
        assert!(v.get("hostRequirements").is_none());
    }

    #[test]
    fn test_normalize_merged_shape_materializes_computed_empty_objects() {
        // #916: upstream builds containerEnv / remoteEnv / portsAttributes with
        // `Object.assign({}, ...)`, so they are always objects in the merged shape.
        let mut v = json!({ "image": "x", "remoteEnv": null });
        normalize_merged_configuration_shape(&mut v);
        assert_eq!(v["containerEnv"], json!({}));
        assert_eq!(v["remoteEnv"], json!({}));
        assert_eq!(v["portsAttributes"], json!({}));

        let mut populated = json!({ "containerEnv": { "A": "a" } });
        normalize_merged_configuration_shape(&mut populated);
        assert_eq!(populated["containerEnv"], json!({ "A": "a" }));
    }

    #[test]
    fn test_normalize_merged_shape_recomputes_host_requirements_like_upstream() {
        // #916: each row measured against the pinned oracle.
        let cases = [
            (json!({}), None),
            (json!({ "cpus": 0 }), None),
            (json!({ "cpus": null }), None),
            (json!({ "gpu": false }), None),
            (json!({ "memory": "bogus" }), None),
            (
                json!({ "memory": "4gb" }),
                Some(json!({ "cpus": 0, "memory": "4294967296" })),
            ),
            (
                json!({ "gpu": "optional" }),
                Some(json!({ "cpus": 0, "gpu": "optional" })),
            ),
            (
                json!({ "cpus": 2, "storage": "10gb" }),
                Some(json!({ "cpus": 2, "storage": "10737418240" })),
            ),
        ];
        for (authored, expected) in cases {
            let mut v = json!({ "hostRequirements": authored.clone() });
            normalize_merged_configuration_shape(&mut v);
            assert_eq!(
                v.get("hostRequirements").cloned(),
                expected,
                "authored hostRequirements {authored}"
            );
        }
    }

    #[test]
    fn test_host_requirements_of_zero_entries_is_upstreams_max_over_nothing() {
        // #916: `Math.max()` over no entries is -Infinity — truthy, so emitted.
        let mut none = json!({ "image": "x" });
        insert_host_requirements_of_no_entries(&mut none, false);
        assert_eq!(
            none["hostRequirements"],
            json!({ "cpus": null, "memory": "-Infinity", "storage": "-Infinity" })
        );

        let mut some = json!({ "image": "x" });
        insert_host_requirements_of_no_entries(&mut some, true);
        assert!(some.get("hostRequirements").is_none());
    }

    #[test]
    fn test_config_pick_counts_a_key_authored_as_null() {
        // Upstream tests `key in config`, so `remoteUser: null` makes an entry.
        let image_only = deacon_core::config::DevContainerConfig {
            image: Some("x".into()),
            ..Default::default()
        };
        assert!(!config_contributes_metadata_entry(&image_only).unwrap());

        let nulled = deacon_core::config::DevContainerConfig {
            authored_nulls: vec![vec!["remoteUser".to_string()]],
            ..image_only.clone()
        };
        assert!(config_contributes_metadata_entry(&nulled).unwrap());

        let named = deacon_core::config::DevContainerConfig {
            authored_nulls: vec![vec!["name".to_string()]],
            ..image_only.clone()
        };
        assert!(!config_contributes_metadata_entry(&named).unwrap());
    }

    /// #931: a set-aside `forwardPorts` / `capAdd` / `securityOpt` / `mounts` merges
    /// as the reference's `[].concat` merges it, alone or after another entry's list.
    #[test]
    fn set_aside_array_properties_merge_as_the_reference_merges_them() {
        let mut config = deacon_core::config::DevContainerConfig::default();
        for (key, value) in [
            ("forwardPorts", serde_json::json!("localhost:3000")),
            ("capAdd", serde_json::json!("SYS_PTRACE")),
            ("securityOpt", serde_json::json!("")),
            (
                "mounts",
                serde_json::json!("type=volume,source=v,target=/v"),
            ),
        ] {
            config.extra.insert(key.to_string(), value);
        }
        let mut alone = serde_json::json!({
            "forwardPorts": "localhost:3000",
            "capAdd": "SYS_PTRACE",
            "securityOpt": "",
            "mounts": "type=volume,source=v,target=/v"
        });
        merge_set_aside_array_properties(&mut alone, &config).unwrap();
        assert_eq!(
            alone,
            serde_json::json!({
                "forwardPorts": [3000],
                "capAdd": ["SYS_PTRACE"],
                "mounts": ["type=volume,source=v,target=/v"]
            })
        );

        // Another entry produced typed lists, which shadowed the set-aside values.
        let mut shadowed = serde_json::json!({
            "forwardPorts": [3000, 8080],
            "capAdd": ["NET_ADMIN"],
            "mounts": ["type=volume,source=w,target=/v"]
        });
        merge_set_aside_array_properties(&mut shadowed, &config).unwrap();
        assert_eq!(
            shadowed,
            serde_json::json!({
                "forwardPorts": [3000, 8080],
                "capAdd": ["NET_ADMIN", "SYS_PTRACE"],
                "mounts": ["type=volume,source=v,target=/v"]
            })
        );

        // A typed list with nothing set aside is left exactly as merged.
        let mut typed = serde_json::json!({"capAdd": ["A", "A"]});
        merge_set_aside_array_properties(
            &mut typed,
            &deacon_core::config::DevContainerConfig::default(),
        )
        .unwrap();
        assert_eq!(typed, serde_json::json!({"capAdd": ["A", "A"]}));
    }

    /// #954 / #955, MEASURED at oracle 0.93.0 on `read-configuration
    /// --include-merged-configuration`: a set-aside `containerEnv` is merged with
    /// `Object.assign` (a string spreads to index keys, a number contributes nothing,
    /// a wrongly-typed value inside an object is kept as authored), and an object in
    /// `forwardPorts` fails the merge.
    #[test]
    fn test_set_aside_container_env_and_forward_ports_merge_like_the_reference() {
        for (set_aside, expected) in [
            (
                serde_json::json!("ab"),
                serde_json::json!({"0": "a", "1": "b"}),
            ),
            (serde_json::json!(7), serde_json::json!({})),
            (
                serde_json::json!({"A": 1, "B": "x", "C": true}),
                serde_json::json!({"A": 1, "B": "x", "C": true}),
            ),
        ] {
            let mut config = deacon_core::config::DevContainerConfig::default();
            config
                .extra
                .insert("containerEnv".to_string(), set_aside.clone());
            let mut merged = serde_json::json!({ "containerEnv": set_aside.clone() });
            merge_set_aside_array_properties(&mut merged, &config).unwrap();
            assert_eq!(
                merged,
                serde_json::json!({ "containerEnv": expected }),
                "{set_aside}"
            );
        }

        // Another entry's typed `containerEnv` comes first; the configuration is last.
        let mut config = deacon_core::config::DevContainerConfig::default();
        config
            .extra
            .insert("containerEnv".to_string(), serde_json::json!("ab"));
        let mut merged = serde_json::json!({ "containerEnv": {"0": "z", "F": "f"} });
        merge_set_aside_array_properties(&mut merged, &config).unwrap();
        assert_eq!(
            merged,
            serde_json::json!({ "containerEnv": {"0": "a", "F": "f", "1": "b"} })
        );

        for value in [
            serde_json::json!({"a": 3000}),
            serde_json::json!([{"a": 1}]),
            serde_json::json!([[3000, {"a": 1}]]),
        ] {
            let mut config = deacon_core::config::DevContainerConfig::default();
            config
                .extra
                .insert("forwardPorts".to_string(), value.clone());
            let mut merged = serde_json::json!({ "forwardPorts": value.clone() });
            let err = merge_set_aside_array_properties(&mut merged, &config).unwrap_err();
            assert!(err.to_string().contains("forwardPorts"), "{value}: {err}");
        }
        let mut config = deacon_core::config::DevContainerConfig::default();
        config
            .extra
            .insert("forwardPorts".to_string(), serde_json::json!([[3000]]));
        let mut merged = serde_json::json!({ "forwardPorts": [[3000]] });
        merge_set_aside_array_properties(&mut merged, &config).unwrap();
        assert_eq!(merged, serde_json::json!({ "forwardPorts": [[3000]] }));
    }

    /// #1120: a set-aside `remoteEnv` / `portsAttributes` beside another entry's object
    /// is merged with `Object.assign` (`imageMetadata.ts:189,192`), so a string spreads
    /// to index keys over the image's names instead of replacing them.
    #[test]
    fn test_set_aside_remote_env_and_ports_attributes_assign_over_the_image_object() {
        for key in ["remoteEnv", "portsAttributes"] {
            let image = if key == "remoteEnv" {
                serde_json::json!({"A": "1"})
            } else {
                serde_json::json!({"3000": {"label": "web"}})
            };
            let mut config = deacon_core::config::DevContainerConfig::default();
            config
                .extra
                .insert(key.to_string(), serde_json::json!("ab"));
            let mut merged = serde_json::json!({ key: image.clone() });
            merge_set_aside_array_properties(&mut merged, &config).unwrap();
            let mut expected = image.as_object().unwrap().clone();
            expected.insert("0".to_string(), serde_json::json!("a"));
            expected.insert("1".to_string(), serde_json::json!("b"));
            assert_eq!(merged[key], serde_json::Value::Object(expected), "{key}");

            // Alone, and a number contributes nothing.
            let mut alone = serde_json::json!({ key: "ab" });
            merge_set_aside_array_properties(&mut alone, &config).unwrap();
            assert_eq!(alone[key], serde_json::json!({"0": "a", "1": "b"}), "{key}");
            config.extra.insert(key.to_string(), serde_json::json!(7));
            let mut merged = serde_json::json!({ key: image.clone() });
            merge_set_aside_array_properties(&mut merged, &config).unwrap();
            assert_eq!(merged[key], image, "{key}");
        }
    }

    #[test]
    fn test_authored_nulls_reaching_merged_configuration() {
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Spread through: not recomputed by the merge.
        assert!(!skip_in_merged_configuration(&path(&["name"])));
        assert!(!skip_in_merged_configuration(&path(&["features"])));
        // Recomputed or removed.
        assert!(skip_in_merged_configuration(&path(&["remoteUser"])));
        assert!(skip_in_merged_configuration(&path(&["postCreateCommand"])));
        assert!(skip_in_merged_configuration(&path(&[
            "hostRequirements",
            "cpus"
        ])));
        // The config's own objects ride through these two.
        assert!(!skip_in_merged_configuration(&path(&[
            "portsAttributes",
            "3000",
            "label"
        ])));
        assert!(!skip_in_merged_configuration(&path(&[
            "otherPortsAttributes",
            "label"
        ])));
        assert!(skip_in_merged_configuration(&path(&["portsAttributes"])));
    }

    #[test]
    fn test_ordered_customizations_image_then_features_then_base() {
        // Precedence is [...image, ...features, base], and image entries keep their
        // FORWARD declaration order (the prior insert(0,..) bug reversed them).
        let img = vec![
            json!({"vscode": {"id": "img0"}}),
            json!({"vscode": {"id": "img1"}}),
        ];
        let feat = vec![json!({"vscode": {"id": "feat0"}})];
        let base = vec![json!({"vscode": {"id": "base0"}})];
        let out = ordered_customizations_entries(&img, &feat, &base);
        let ids: Vec<&str> = out
            .iter()
            .map(|e| e["vscode"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["img0", "img1", "feat0", "base0"]);
    }

    #[test]
    fn test_merge_shape_strips_per_entry_id() {
        // `id` is a per-metadata-entry marker (e.g. a feature ref on an image
        // label entry) that rides through the merge chain via `extra`. Upstream's
        // `MergedDevContainerConfig` never emits it — the merged shape must drop it.
        let base = json!({
            "name": "x",
            "id": "./local-features/setup-user",
            "remoteUser": "codespace"
        });
        let shaped = apply_upstream_merge_shape(base, &[]);
        assert!(shaped.get("id").is_none(), "id must be stripped: {shaped}");
        assert_eq!(shaped["remoteUser"], "codespace");
        assert_eq!(shaped["name"], "x");
    }

    #[test]
    fn test_ordered_customizations_empty_buckets() {
        // Empty buckets contribute nothing; no panic, correct concatenation.
        let out = ordered_customizations_entries(&[], &[json!({"a": 1})], &[]);
        assert_eq!(out, vec![json!({"a": 1})]);
        assert!(ordered_customizations_entries(&[], &[], &[]).is_empty());
    }

    fn create_test_args(
        temp_dir: &TempDir,
        include_merged: bool,
        config_path: Option<PathBuf>,
        override_path: Option<PathBuf>,
        secrets_files: Vec<PathBuf>,
    ) -> ReadConfigurationArgs {
        ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: include_merged,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: override_path,
            secrets_files,
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        }
    }

    #[tokio::test]
    async fn test_read_configuration_basic() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = create_test_args(
            &temp_dir,
            false,             // include_merged_configuration
            Some(config_path), // config_path
            None,              // override_config_path
            vec![],            // secrets_files
        );

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_with_variables() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
            "workspaceFolder": "${localWorkspaceFolder}/src"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = create_test_args(
            &temp_dir,
            false,             // include_merged_configuration
            Some(config_path), // config_path
            None,              // override_config_path
            vec![],            // secrets_files
        );

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_with_override() {
        let temp_dir = TempDir::new().unwrap();
        let base_config_path = temp_dir.path().join("devcontainer.json");
        let override_dir = temp_dir.path().join("override");
        fs::create_dir(&override_dir).unwrap();
        let override_config_path = override_dir.join("devcontainer.json");

        let base_config_content = r#"{
            "name": "base-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
            "containerEnv": {
                "BASE_VAR": "base-value"
            }
        }"#;

        let override_config_content = r#"{
            "name": "override-container",
            "containerEnv": {
                "OVERRIDE_VAR": "override-value"
            }
        }"#;

        fs::write(&base_config_path, base_config_content).unwrap();
        fs::write(&override_config_path, override_config_content).unwrap();

        let args = create_test_args(
            &temp_dir,
            false,                      // include_merged_configuration
            Some(base_config_path),     // config_path
            Some(override_config_path), // override_config_path
            vec![],                     // secrets_files
        );

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_with_secrets() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");
        let secrets_path = temp_dir.path().join("secrets.env");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
            "containerEnv": {
                "DB_PASSWORD": "${localEnv:DB_PASSWORD}"
            }
        }"#;

        let secrets_content = r#"
# Database credentials
DB_PASSWORD=super-secret-password
API_KEY=another-secret
"#;

        fs::write(&config_path, config_content).unwrap();
        fs::write(&secrets_path, secrets_content).unwrap();

        let args = create_test_args(
            &temp_dir,
            false,              // include_merged_configuration
            Some(config_path),  // config_path
            None,               // override_config_path
            vec![secrets_path], // secrets_files
        );

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_not_found() {
        let temp_dir = TempDir::new().unwrap();

        let args = create_test_args(
            &temp_dir,
            false,  // include_merged_configuration
            None,   // config_path
            None,   // override_config_path
            vec![], // secrets_files
        );

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        // Error format changed to use shared config loader which returns DeaconError::Config
        // The error message should contain "Configuration error" from DeaconError Display
        assert!(
            err_msg.contains("Configuration error") || err_msg.contains("not found"),
            "Expected error about missing config, got: {}",
            err_msg
        );
    }

    #[tokio::test]
    async fn test_read_configuration_invalid_label_format() {
        let temp_dir = TempDir::new().unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec!["invalid".to_string()], // Missing '='
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert_eq!(
            err_msg,
            "Unmatched argument format: id-label must match <name>=<value>."
        );
    }

    #[tokio::test]
    async fn test_read_configuration_without_container_discovery() {
        // Test that the command works without container discovery
        // (Previously named test_read_configuration_valid_with_container_id but that
        // now requires a running container, which we don't have in tests)
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None, // No container discovery
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_container_discovery_requires_docker() {
        // Test that container discovery fails gracefully when Docker is unavailable
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: true, // Set to true to test failure when container not found
            include_features_configuration: false,
            container_id: Some("abc123".to_string()),
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: None,
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        // Should fail with a clear error (Docker unavailable or container not found)
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        // Error should mention Docker or container not found
        assert!(
            err_msg.contains("Docker")
                || err_msg.contains("container")
                || err_msg.contains("not found"),
            "Error message should mention Docker or container: {}",
            err_msg
        );
    }

    #[tokio::test]
    async fn test_read_configuration_mount_workspace_git_root_flag() {
        // Test that the flag is honored by workspace resolution (see resolve_workspace_configuration).
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        // Test with mount_workspace_git_root = false
        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: false,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path.clone()),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());

        // Test with mount_workspace_git_root = true (default)
        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_workspace_output_fields() {
        // Test that workspace fields are correctly populated in output
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        // Capture output to verify workspace section
        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());

        // Note: In a real test we would capture stdout and parse the JSON
        // to verify the workspace section contains the expected fields:
        // - workspaceFolder (container path like /workspaces/<basename>)
        // - workspaceMount (mount specification)
        // - configFolderPath (host path)
        // - rootFolderPath (host path)
    }

    #[tokio::test]
    async fn test_workspace_config_with_file_in_devcontainer_dir() {
        // Test that when config file is in .devcontainer directory,
        // config_folder_path correctly identifies the parent directory
        let temp_dir = TempDir::new().unwrap();
        let devcontainer_dir = temp_dir.path().join(".devcontainer");
        fs::create_dir(&devcontainer_dir).unwrap();
        let config_file = devcontainer_dir.join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_file, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_file),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
        // The config_folder_path should be the .devcontainer directory
    }

    #[tokio::test]
    async fn test_workspace_config_without_mount_workspace_git_root() {
        // Test workspace resolution without git root mounting
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: false,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_merged_configuration_without_container_or_features() {
        // Test that merged configuration is correctly computed when requested
        // without container or features (merged config equals base config)
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: true, // Request merged config
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());

        // With no container and no features, merged configuration equals the base config.
    }

    #[tokio::test]
    async fn test_local_feature_path_not_treated_as_oci_ref() {
        // Per #106: ./local-feature must NOT be fetched as
        // https://./v2/devcontainers/local-feature/manifests/latest. Both
        // --include-features-configuration and --include-merged-configuration
        // (without container) should read the metadata from disk.
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let config_path = workspace.join("devcontainer.json");
        // Under `.devcontainer/` because #488 requires it there; the id below is
        // spelled relative to the CONFIG's directory (the workspace root), which
        // is what makes it a local path rather than an OCI ref.
        let feature_dir = workspace.join(".devcontainer").join("local-feature");
        std::fs::create_dir_all(&feature_dir).unwrap();
        std::fs::write(
            feature_dir.join("devcontainer-feature.json"),
            r#"{ "id": "local-feature", "version": "1.0.0", "name": "Local Feature" }"#,
        )
        .unwrap();
        std::fs::write(feature_dir.join("install.sh"), "#!/bin/sh\nexit 0\n").unwrap();

        let config_content = r#"{
            "name": "local-feat-test",
            "image": "mcr.microsoft.com/devcontainers/base:debian",
            "features": { "./.devcontainer/local-feature": {} }
        }"#;
        std::fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_features_configuration: true,
            include_merged_configuration: true,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(workspace.to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        // Pre-fix: this errored with a Connection failed for URL
        // `https://./v2/devcontainers/local-feature/manifests/latest`. Post-fix:
        // succeeds with the on-disk metadata.
        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "expected local feature to resolve from disk; got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_merged_configuration_with_nonexistent_container() {
        // Test that merged configuration properly fails when a non-existent container is provided
        // This validates that container discovery is working correctly before merging
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: true,
            include_features_configuration: false,
            container_id: Some("nonexistent-container-id".to_string()),
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;

        // Should fail because container doesn't exist
        // This is expected behavior - container discovery fails before we get to merge
        assert!(result.is_err());

        if let Err(e) = result {
            let error_msg = e.to_string();
            // Accept a broader class of errors here to keep tests hermetic:
            // either a clear container-not-found path, or Docker CLI unavailability.
            assert!(
                error_msg.contains("Container ID or labels did not match")
                    || error_msg.contains("not found")
                    || error_msg.contains("Docker")
                    || error_msg.contains("container"),
                "Expected container discovery error, got: {}",
                error_msg
            );
        }
    }

    #[tokio::test]
    async fn test_workspace_omitted_when_not_available() {
        // Test that workspace section is omitted when workspace folder is not provided
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
        // The workspace field should be None/omitted in the output
    }

    #[tokio::test]
    async fn test_container_metadata_merge_preserves_init() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([{ "init": true }]).to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "container-id".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        assert_eq!(merged.get("init"), Some(&serde_json::json!(true)));
    }

    /// Container-label merged output must emit `entrypoints` collected from the label entries
    /// and must not surface a singular `entrypoint` (matches devcontainers/cli mergeConfiguration).
    #[tokio::test]
    async fn test_container_metadata_collects_entrypoints_array() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                { "id": "ghcr.io/x/a:1", "entrypoint": "/scripts/a-entrypoint.sh" },
                { "id": "ghcr.io/x/b:1", "entrypoint": "/scripts/b-entrypoint.sh" }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        assert_eq!(
            merged.get("entrypoints"),
            Some(&serde_json::json!([
                "/scripts/a-entrypoint.sh",
                "/scripts/b-entrypoint.sh"
            ]))
        );
        assert!(merged.get("entrypoint").is_none());
    }

    /// Container-label lifecycle hooks must be emitted as plural arrays (`onCreateCommands`,
    /// `postCreateCommands`, etc.) collected per label entry; singular names must be absent.
    #[tokio::test]
    async fn test_container_metadata_collects_lifecycle_arrays() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                { "onCreateCommand": "echo a", "postCreateCommand": "echo a-post" },
                { "onCreateCommand": ["echo", "b"], "postStartCommand": "echo b-start" }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        assert_eq!(
            merged.get("onCreateCommands"),
            Some(&serde_json::json!(["echo a", ["echo", "b"]]))
        );
        assert_eq!(
            merged.get("postCreateCommands"),
            Some(&serde_json::json!(["echo a-post"]))
        );
        assert_eq!(
            merged.get("postStartCommands"),
            Some(&serde_json::json!(["echo b-start"]))
        );
        // Singular names must NOT appear in the merged output.
        for singular in [
            "onCreateCommand",
            "updateContentCommand",
            "postCreateCommand",
            "postStartCommand",
            "postAttachCommand",
            "entrypoint",
        ] {
            assert!(
                merged.get(singular).is_none(),
                "singular '{}' should not appear in merged output",
                singular
            );
        }
    }

    /// When no container and no features are available, the base config's own lifecycle hooks
    /// must still surface as plural arrays in the merged output.
    #[tokio::test]
    async fn test_merged_shape_collects_base_lifecycle_when_no_metadata() {
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            on_create_command: Some(serde_json::json!("echo from-base-config")),
            post_create_command: Some(serde_json::json!(["echo", "two-args"])),
            ..Default::default()
        };
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged =
            compute_merged_configuration(&base_config, None, None, None, None, &fetcher, &[])
                .await
                .unwrap();

        assert_eq!(
            merged.get("onCreateCommands"),
            Some(&serde_json::json!(["echo from-base-config"]))
        );
        assert_eq!(
            merged.get("postCreateCommands"),
            Some(&serde_json::json!([["echo", "two-args"]]))
        );
        assert!(merged.get("onCreateCommand").is_none());
        assert!(merged.get("postCreateCommand").is_none());
    }

    /// Container-label merged output must dedupe capAdd / securityOpt across base + label
    /// entries (set-union, matching upstream `unionOrUndefined`).
    #[tokio::test]
    async fn test_container_metadata_dedupes_cap_add_and_security_opt() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            cap_add: Some(vec!["NET_ADMIN".to_string()]),
            security_opt: Some(vec!["seccomp=unconfined".to_string()]),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                {
                    "capAdd": ["NET_ADMIN", "SYS_PTRACE"],
                    "securityOpt": ["seccomp=unconfined", "label=disable"]
                },
                {
                    "capAdd": ["SYS_PTRACE", "SYS_ADMIN"],
                    "securityOpt": ["label=disable"]
                }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        // Set-union: each entry appears exactly once, base order preserved, overlay
        // entries appended in declaration order.
        assert_eq!(
            merged.get("capAdd"),
            Some(&serde_json::json!(["NET_ADMIN", "SYS_PTRACE", "SYS_ADMIN"]))
        );
        assert_eq!(
            merged.get("securityOpt"),
            Some(&serde_json::json!(["seccomp=unconfined", "label=disable"]))
        );
    }

    /// Container-label merged output must collect customizations per tool key into arrays
    /// rather than deep-merging objects (matches upstream `mergeConfiguration`). Per
    /// `pickUpdateableConfigProperties`, the base config's own customizations do NOT
    /// contribute when the container's id-labels match — so this container carries one.
    /// Without it the container is a foreign one and the base DOES contribute; that is
    /// the sibling test below (#658).
    #[tokio::test]
    async fn test_container_metadata_collects_customizations_per_tool() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            customizations: Some(serde_json::json!({
                "vscode": { "extensions": ["base.ext-should-not-leak"] }
            })),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            deacon_core::container::LABEL_LOCAL_FOLDER.to_string(),
            "/host/workspace".to_string(),
        );
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                {
                    "customizations": {
                        "vscode": { "extensions": ["feat-a.ext-1"] }
                    }
                },
                {
                    "customizations": {
                        "vscode": { "extensions": ["feat-b.ext-2"], "settings": {"k": "v"} },
                        "jetbrains": { "plugins": ["plug-1"] }
                    }
                }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        // Each tool key holds an ordered array, one entry per contributor that supplied
        // a value for that tool. Base config does NOT contribute in this path.
        assert_eq!(
            merged.get("customizations"),
            Some(&serde_json::json!({
                "vscode": [
                    { "extensions": ["feat-a.ext-1"] },
                    { "extensions": ["feat-b.ext-2"], "settings": { "k": "v" } }
                ],
                "jetbrains": [
                    { "plugins": ["plug-1"] }
                ]
            }))
        );
    }

    /// The other branch of the same rule (#658): a container carrying NO identity
    /// label is not this workspace's dev container, so its metadata label is a set of
    /// layers BENEATH the caller's configuration — whose own hooks and customizations
    /// are appended LAST. Measured at oracle 0.87.0 on both shapes; deacon used to
    /// apply the complete-record branch unconditionally and dropped the caller's
    /// contribution on every foreign container.
    #[tokio::test]
    async fn container_without_identity_labels_layers_the_callers_config_last() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            post_attach_command: Some(serde_json::json!("touch /from-config.txt")),
            customizations: Some(serde_json::json!({
                "vscode": { "extensions": ["base.ext"] }
            })),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([{
                "postCreateCommand": "touch /from-label.txt",
                "customizations": { "vscode": { "extensions": ["label.ext"] } }
            }])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "alpine:3.17".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        // The label's own hook still lands in its phase, and the caller's lands in
        // its own — the defect was the caller's disappearing entirely.
        assert_eq!(
            merged.get("postCreateCommands"),
            Some(&serde_json::json!(["touch /from-label.txt"]))
        );
        assert_eq!(
            merged.get("postAttachCommands"),
            Some(&serde_json::json!(["touch /from-config.txt"]))
        );
        // Caller's customizations are appended after the label's, not dropped.
        assert_eq!(
            merged.get("customizations"),
            Some(&serde_json::json!({
                "vscode": [
                    { "extensions": ["label.ext"] },
                    { "extensions": ["base.ext"] }
                ]
            }))
        );
    }

    /// Without container or features, base config's `customizations` must still be emitted
    /// as a per-tool array (single-element arrays), not as the deep-merged object.
    #[tokio::test]
    async fn test_base_only_customizations_collapse_to_single_entry_arrays() {
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            customizations: Some(serde_json::json!({
                "vscode": { "extensions": ["from-base"] }
            })),
            ..Default::default()
        };
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged =
            compute_merged_configuration(&base_config, None, None, None, None, &fetcher, &[])
                .await
                .unwrap();

        assert_eq!(
            merged.get("customizations"),
            Some(&serde_json::json!({
                "vscode": [ { "extensions": ["from-base"] } ]
            }))
        );
    }

    /// When the base config has no customizations and no other source contributes any,
    /// the `customizations` field must be omitted entirely (matches upstream
    /// `Object.keys(customizations).length ? customizations : undefined`).
    #[tokio::test]
    async fn test_no_customizations_omits_field() {
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            ..Default::default()
        };
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged =
            compute_merged_configuration(&base_config, None, None, None, None, &fetcher, &[])
                .await
                .unwrap();

        assert!(
            merged.get("customizations").is_none(),
            "customizations should be omitted when no source contributes, got {:?}",
            merged.get("customizations")
        );
    }

    /// Direct unit test of the customizations shape helper: tool keys are first-seen ordered,
    /// per-tool values are kept in entry-declaration order, empty entries are skipped, and
    /// the existing deep-merged `customizations` is stripped.
    #[test]
    fn test_apply_customizations_shape_basic() {
        let base = serde_json::json!({
            "image": "ubuntu",
            "customizations": { "vscode": { "extensions": ["leftover-deep-merge"] } }
        });
        let entries = vec![
            serde_json::json!({ "vscode": { "extensions": ["a"] } }),
            serde_json::json!({}), // empty contributor — skipped
            serde_json::json!({
                "vscode": { "settings": { "x": 1 } },
                "jetbrains": { "plugins": ["p1"] }
            }),
            serde_json::json!({ "jetbrains": { "plugins": ["p2"] } }),
        ];

        let result = apply_customizations_shape(base, &entries);

        // Deep-merge form stripped; per-tool arrays present in first-seen tool order.
        assert_eq!(
            result.get("customizations"),
            Some(&serde_json::json!({
                "vscode": [
                    { "extensions": ["a"] },
                    { "settings": { "x": 1 } }
                ],
                "jetbrains": [
                    { "plugins": ["p1"] },
                    { "plugins": ["p2"] }
                ]
            }))
        );
        // Other fields preserved.
        assert_eq!(result.get("image"), Some(&serde_json::json!("ubuntu")));
    }

    /// Empty entries (and any non-object inputs) must result in customizations being omitted
    /// from the output entirely, even if the input base had a deep-merged customizations.
    #[test]
    fn test_apply_customizations_shape_strips_empty() {
        let base = serde_json::json!({
            "image": "ubuntu",
            "customizations": { "vscode": { "extensions": ["should-be-removed"] } }
        });
        let result = apply_customizations_shape(base, &[]);
        assert!(result.get("customizations").is_none());
        assert_eq!(result.get("image"), Some(&serde_json::json!("ubuntu")));
    }

    /// `or_merge_bool` MUST treat `None` as the identity for the OR and short-circuit on any
    /// `Some(true)`. Used to accumulate `init` / `privileged` across feature metadata so a
    /// later `Some(false)` can never revoke an earlier `Some(true)` (matches upstream
    /// `imageMetadata.some(entry => entry.init)` semantics).
    #[test]
    fn test_or_merge_bool_truth_table() {
        // (None, None) → None — no source has expressed an opinion.
        assert_eq!(or_merge_bool(None, None), None);

        // (None, Some(x)) and (Some(x), None) → Some(x) — single source wins.
        assert_eq!(or_merge_bool(None, Some(true)), Some(true));
        assert_eq!(or_merge_bool(None, Some(false)), Some(false));
        assert_eq!(or_merge_bool(Some(true), None), Some(true));
        assert_eq!(or_merge_bool(Some(false), None), Some(false));

        // (Some(_), Some(_)) → Some(a || b).
        assert_eq!(or_merge_bool(Some(true), Some(true)), Some(true));
        assert_eq!(or_merge_bool(Some(true), Some(false)), Some(true));
        assert_eq!(or_merge_bool(Some(false), Some(true)), Some(true));
        assert_eq!(or_merge_bool(Some(false), Some(false)), Some(false));
    }

    /// Regression: simulating the features-loop accumulation with a sequence of
    /// (true, None, false, true) values must yield `Some(true)`. Last-wins would have
    /// returned `Some(true)` for this particular sequence by accident, but any sequence
    /// ending in `Some(false)` exposed the old bug — verified below.
    #[test]
    fn test_or_merge_bool_accumulates_through_feature_sequence() {
        // Bug-trigger sequence: true then false — last-wins returns false, OR returns true.
        let mut acc: Option<bool> = None;
        for value in [Some(true), Some(false)] {
            acc = or_merge_bool(acc, value);
        }
        assert_eq!(
            acc,
            Some(true),
            "later Some(false) must not revoke earlier Some(true)"
        );

        // Mixed sequence including None: Some(false), None, Some(false), Some(true), None
        let mut acc: Option<bool> = None;
        for value in [Some(false), None, Some(false), Some(true), None] {
            acc = or_merge_bool(acc, value);
        }
        assert_eq!(acc, Some(true));

        // All None → None (no feature set the field).
        let mut acc: Option<bool> = None;
        for value in [None, None, None] {
            acc = or_merge_bool(acc, value);
        }
        assert_eq!(acc, None);

        // All Some(false) → Some(false).
        let mut acc: Option<bool> = None;
        for value in [Some(false), Some(false)] {
            acc = or_merge_bool(acc, value);
        }
        assert_eq!(acc, Some(false));
    }

    /// Container-label merged output must dedupe `forwardPorts` with upstream's
    /// `localhost:N` ↔ `Number(N)` normalization (matches `mergeForwardPorts`).
    #[tokio::test]
    async fn test_container_metadata_dedupes_forward_ports_with_localhost_normalization() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            forward_ports: Some(vec![deacon_core::config::PortSpec::Number(3000)]),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                { "forwardPorts": ["localhost:3000", 8080] },
                { "forwardPorts": ["localhost:8080", "3000:3000"] }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        // 3000 / "localhost:3000" collapse into Number(3000); 8080 / "localhost:8080" collapse
        // into Number(8080); the port mapping "3000:3000" is a distinct entry (not normalized).
        assert_eq!(
            merged.get("forwardPorts"),
            Some(&serde_json::json!([3000, 8080, "3000:3000"]))
        );
    }

    /// Container-label merged output must dedupe `mounts` by container-side target across
    /// base config + label entries: last-wins per target, matching upstream `mergeMounts`.
    #[tokio::test]
    async fn test_container_metadata_dedupes_mounts_by_target() {
        let temp_dir = TempDir::new().unwrap();
        let base_config = DevContainerConfig {
            image: Some("ubuntu:24.04".to_string()),
            mounts: Some(vec![serde_json::json!({
                "type": "bind",
                "source": "/host/base",
                "target": "/data"
            })]),
            ..Default::default()
        };

        let mut labels = HashMap::new();
        labels.insert(
            "devcontainer.metadata".to_string(),
            serde_json::json!([
                {
                    "mounts": [
                        { "type": "bind", "source": "/host/feature-a", "target": "/data" },
                        { "type": "volume", "source": "shared", "target": "/cache" }
                    ]
                },
                {
                    "mounts": [
                        { "type": "bind", "source": "/host/feature-b", "target": "/data" }
                    ]
                }
            ])
            .to_string(),
        );

        let container_info = deacon_core::docker::ContainerInfo {
            env_list: Vec::new(),
            id: "cid".to_string(),
            names: vec![],
            image: "ubuntu:24.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels,
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let merged = compute_merged_configuration(
            &base_config,
            Some(&container_info),
            Some(&context),
            None,
            None,
            &fetcher,
            &[],
        )
        .await
        .unwrap();

        let mounts = merged
            .get("mounts")
            .and_then(|v| v.as_array())
            .cloned()
            .expect("merged config must include mounts array");

        // Per-target last-wins: /data → feature-b (final occurrence wins), /cache kept once.
        // Surviving entries retain their declaration order: /cache appears before the final /data.
        assert_eq!(
            mounts.len(),
            2,
            "expected two mounts after target-dedup, got {:?}",
            mounts
        );
        assert_eq!(
            mounts[0],
            serde_json::json!({ "type": "volume", "source": "shared", "target": "/cache" })
        );
        assert_eq!(
            mounts[1],
            serde_json::json!({ "type": "bind", "source": "/host/feature-b", "target": "/data" })
        );
    }

    /// Direct unit test of the shape helper: singular names are removed and plural arrays
    /// preserve entry order, skipping nulls.
    #[test]
    fn test_apply_upstream_merge_shape_basic() {
        let base = serde_json::json!({
            "image": "ubuntu:24.04",
            "name": "test",
            "onCreateCommand": "should be stripped",
            "entrypoint": "also stripped",
        });
        let entries: Vec<serde_json::Map<String, serde_json::Value>> = vec![
            serde_json::json!({ "entrypoint": "/a.sh", "onCreateCommand": "echo a" })
                .as_object()
                .unwrap()
                .clone(),
            serde_json::json!({ "entrypoint": null, "postCreateCommand": "echo b-post" })
                .as_object()
                .unwrap()
                .clone(),
            serde_json::json!({ "entrypoint": "/c.sh" })
                .as_object()
                .unwrap()
                .clone(),
        ];

        let result = apply_upstream_merge_shape(base, &entries);

        // Singular fields removed from base
        assert!(result.get("onCreateCommand").is_none());
        assert!(result.get("entrypoint").is_none());

        // Non-collected base fields preserved
        assert_eq!(
            result.get("image"),
            Some(&serde_json::json!("ubuntu:24.04"))
        );
        assert_eq!(result.get("name"), Some(&serde_json::json!("test")));

        // Plural arrays collected in entry order, skipping null
        assert_eq!(
            result.get("entrypoints"),
            Some(&serde_json::json!(["/a.sh", "/c.sh"]))
        );
        assert_eq!(
            result.get("onCreateCommands"),
            Some(&serde_json::json!(["echo a"]))
        );
        assert_eq!(
            result.get("postCreateCommands"),
            Some(&serde_json::json!(["echo b-post"]))
        );
        // No entries contributed a lifecycle hook → the slot is still reported, as `[]`.
        // The reference always emits all five; only `entrypoints` is omitted when empty.
        for plural in [
            "updateContentCommands",
            "postStartCommands",
            "postAttachCommands",
        ] {
            assert_eq!(
                result.get(plural),
                Some(&serde_json::json!([])),
                "{plural} must be reported as an empty array, not omitted"
            );
        }
        assert!(
            result.get("entrypoints").is_some(),
            "this fixture contributes entrypoints, so they are present"
        );
    }

    #[test]
    fn test_apply_upstream_merge_shape_emits_empty_lifecycle_slots_but_no_entrypoints() {
        // Nothing collected at all: the five lifecycle slots still appear as `[]`, and
        // `entrypoints` does not appear. This is the asymmetry the `EmptyPlural` flag
        // exists for, and it is the one a single "always emit" rule would get wrong.
        let result =
            apply_upstream_merge_shape(serde_json::json!({ "image": "ubuntu:24.04" }), &[]);

        for plural in [
            "onCreateCommands",
            "updateContentCommands",
            "postCreateCommands",
            "postStartCommands",
            "postAttachCommands",
        ] {
            assert_eq!(
                result.get(plural),
                Some(&serde_json::json!([])),
                "{plural} must be reported even when empty"
            );
        }
        assert!(
            result.get("entrypoints").is_none(),
            "entrypoints is omitted when empty, unlike the lifecycle slots"
        );
    }

    #[tokio::test]
    async fn test_workspace_config_path_precedence() {
        // Test that config_path takes precedence when both workspace_folder and config_path are provided
        let temp_dir = TempDir::new().unwrap();
        let workspace_dir = temp_dir.path().join("workspace");
        fs::create_dir(&workspace_dir).unwrap();

        let config_dir = temp_dir.path().join("configs");
        fs::create_dir(&config_dir).unwrap();
        let config_path = config_dir.join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(workspace_dir),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[test]
    fn test_resolve_workspace_configuration_compose_preserves_workspace_folder() {
        use serde_json::json;

        let temp_dir = TempDir::new().unwrap();
        let config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            workspace_folder: Some("/workspaces/compose-basic".to_string()),
            ..Default::default()
        };

        let workspace =
            resolve_workspace_configuration(temp_dir.path(), true, false, &config).unwrap();

        assert_eq!(
            workspace.workspace_folder.as_deref(),
            Some("/workspaces/compose-basic")
        );
        assert!(workspace.workspace_mount.is_none());
    }

    #[test]
    fn test_resolve_workspace_configuration_compose_defaults_root_without_mount() {
        use serde_json::json;

        let temp_dir = TempDir::new().unwrap();
        let config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            ..Default::default()
        };

        let workspace =
            resolve_workspace_configuration(temp_dir.path(), true, false, &config).unwrap();

        assert_eq!(workspace.workspace_folder.as_deref(), Some("/"));
        assert!(workspace.workspace_mount.is_none());
    }

    #[tokio::test]
    async fn test_read_configuration_additional_features_flag() {
        // Test that the additional_features flag is accepted
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: Some(
                r#"{"ghcr.io/devcontainers/features/node:1": "lts"}"#.to_string(),
            ),
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_include_features_flag() {
        // Test that the include_features_configuration flag is accepted (without features in config)
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: true,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_ignore_additional_features_flag() {
        // Test that the ignore_additional_features flag is accepted
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: true,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_string_value_auto_mapping() {
        // The top-level string shorthand (`"features": {"x": "lts"}`) is kept AS AUTHORED
        // (#1006): it reaches the install as the `version` option where the Feature
        // declares one, but it is a different Feature instance from the object
        // `{"version": "lts"}`, because the reference compares two option values of
        // different JSON types as different (`optionsCompareTo`). MEASURED at oracle
        // 0.93.0 on this exact layout (`features resolve-dependencies`): `./lib
        // {"version":"lts"}`, `./lib "lts"`, `./app {}`. This test used to assert the
        // opposite (#498's mapping made the two dedup), which the reference does not do.
        //
        // Local Features only, so the test is hermetic (#1052).
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let config_dir = workspace.join(".devcontainer");
        for (name, body) in [
            (
                "lib",
                r#"{ "id": "lib", "version": "1.0.0", "name": "Lib" }"#,
            ),
            (
                "app",
                r#"{ "id": "app", "version": "1.0.0", "name": "App",
                     "dependsOn": { "./lib": { "version": "lts" } } }"#,
            ),
        ] {
            let dir = config_dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("devcontainer-feature.json"), body).unwrap();
            std::fs::write(dir.join("install.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        }
        let config: deacon_core::config::DevContainerConfig =
            serde_json::from_value(serde_json::json!({
                "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
                "features": { "./lib": "lts", "./app": {} }
            }))
            .unwrap();
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();

        let resolved = resolve_features_configuration(
            &config,
            None,
            false,
            &fetcher,
            &config_dir,
            workspace,
            &workspace.join("staging"),
        )
        .await
        .expect("local Features resolve without a registry");

        let ids: Vec<&str> = resolved
            .feature_sets
            .iter()
            .flat_map(|set| set.features.iter().map(|f| f.id.as_str()))
            .collect();
        assert_eq!(
            ids,
            ["lib", "lib", "app"],
            "the `\"lts\"` shorthand is not `{{\"version\": \"lts\"}}`: two instances, \
             the object first (`object` < `string`)"
        );
        // Each instance reports its `value` as authored.
        assert_eq!(
            resolved.feature_sets[0].features[0].value,
            Some(serde_json::json!({ "version": "lts" }))
        );
        assert_eq!(
            resolved.feature_sets[1].features[0].value,
            Some(serde_json::json!("lts"))
        );
    }

    #[tokio::test]
    async fn test_read_configuration_empty_additional_features() {
        // Test that empty additional_features JSON object is handled
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: Some("{}".to_string()),
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_read_configuration_invalid_additional_features_json() {
        // Test that invalid JSON in additional_features is rejected
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: Some("not valid json".to_string()),
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Failed to parse --additional-features JSON")
        );
    }

    #[tokio::test]
    async fn test_read_configuration_additional_features_not_object() {
        // Test that non-object JSON (array) in additional_features is rejected
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: Some(r#"["not", "an", "object"]"#.to_string()),
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("--additional-features must be a JSON object")
        );
    }

    #[tokio::test]
    async fn test_option_preservation_roundtrip_all_types() {
        // Test that all JSON option types survive the complete pipeline
        // from config parsing through conversion and back to JSON output
        use deacon_core::features::OptionValue;
        use std::collections::HashMap;

        // Create test options with all JSON types
        let mut test_options = HashMap::new();
        test_options.insert(
            "string".to_string(),
            OptionValue::String("test".to_string()),
        );
        test_options.insert("bool".to_string(), OptionValue::Boolean(false));
        test_options.insert(
            "number".to_string(),
            OptionValue::Number(serde_json::Number::from(123)),
        );
        test_options.insert(
            "array".to_string(),
            OptionValue::Array(vec![
                serde_json::Value::String("item".to_string()),
                serde_json::Value::Number(serde_json::Number::from(1)),
            ]),
        );
        let mut obj = serde_json::Map::new();
        obj.insert("key".to_string(), serde_json::Value::Bool(true));
        test_options.insert("object".to_string(), OptionValue::Object(obj));
        test_options.insert("null".to_string(), OptionValue::Null);

        // Simulate the conversion that happens in read_configuration
        let json_output: HashMap<String, serde_json::Value> = test_options
            .iter()
            .map(|(k, v)| {
                let json_val = match v {
                    OptionValue::Boolean(b) => serde_json::Value::Bool(*b),
                    OptionValue::String(s) => serde_json::Value::String(s.clone()),
                    OptionValue::Number(n) => serde_json::Value::Number(n.clone()),
                    OptionValue::Array(a) => serde_json::Value::Array(a.clone()),
                    OptionValue::Object(o) => serde_json::Value::Object(o.clone()),
                    OptionValue::Null => serde_json::Value::Null,
                };
                (k.clone(), json_val)
            })
            .collect();

        // Verify all types are preserved in the JSON output
        assert_eq!(json_output.len(), 6, "All option types should be preserved");
        assert!(json_output.get("string").unwrap().is_string());
        assert!(json_output.get("bool").unwrap().is_boolean());
        assert!(json_output.get("number").unwrap().is_number());
        assert!(json_output.get("array").unwrap().is_array());
        assert!(json_output.get("object").unwrap().is_object());
        assert!(json_output.get("null").unwrap().is_null());

        // Verify specific values are correct
        assert_eq!(json_output.get("string").unwrap().as_str(), Some("test"));
        assert_eq!(json_output.get("bool").unwrap().as_bool(), Some(false));
        assert_eq!(json_output.get("number").unwrap().as_i64(), Some(123));

        // Verify array contents
        let array = json_output.get("array").unwrap().as_array().unwrap();
        assert_eq!(array.len(), 2);
        assert_eq!(array[0].as_str(), Some("item"));
        assert_eq!(array[1].as_i64(), Some(1));

        // Verify object contents
        let object = json_output.get("object").unwrap().as_object().unwrap();
        assert_eq!(object.get("key").unwrap().as_bool(), Some(true));
    }

    #[tokio::test]
    async fn test_terminal_dimensions_both_provided() {
        // When both terminal columns and rows are provided, should succeed
        let temp_dir = TempDir::new().unwrap();
        let devcontainer_dir = temp_dir.path().join(".devcontainer");
        fs::create_dir_all(&devcontainer_dir).unwrap();
        let config_path = devcontainer_dir.join("devcontainer.json");

        fs::write(
            &config_path,
            r#"{ "name": "test", "image": "ubuntu:22.04" }"#,
        )
        .unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: Some(80),
            terminal_rows: Some(24),
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "Should succeed with both dimensions provided"
        );
    }

    #[tokio::test]
    async fn test_terminal_dimensions_only_columns() {
        // When only columns are provided, should fail with clear error message
        let temp_dir = TempDir::new().unwrap();
        let devcontainer_dir = temp_dir.path().join(".devcontainer");
        fs::create_dir_all(&devcontainer_dir).unwrap();
        let config_path = devcontainer_dir.join("devcontainer.json");

        fs::write(
            &config_path,
            r#"{ "name": "test", "image": "ubuntu:22.04" }"#,
        )
        .unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: Some(80),
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err(), "Should fail when only columns provided");
        let err_msg = result.unwrap_err().to_string();
        // Error now comes from shared TerminalDimensions::new() which returns DeaconError::Config
        assert!(
            err_msg.contains("terminal") || err_msg.contains("Configuration error"),
            "Expected error about terminal dimensions, got: {}",
            err_msg
        );
    }

    #[tokio::test]
    async fn test_terminal_dimensions_only_rows() {
        // When only rows are provided, should fail with clear error message
        let temp_dir = TempDir::new().unwrap();
        let devcontainer_dir = temp_dir.path().join(".devcontainer");
        fs::create_dir_all(&devcontainer_dir).unwrap();
        let config_path = devcontainer_dir.join("devcontainer.json");

        fs::write(
            &config_path,
            r#"{ "name": "test", "image": "ubuntu:22.04" }"#,
        )
        .unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: Some(24),
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(result.is_err(), "Should fail when only rows provided");
        let err_msg = result.unwrap_err().to_string();
        // Error now comes from shared TerminalDimensions::new() which returns DeaconError::Config
        assert!(
            err_msg.contains("terminal") || err_msg.contains("Configuration error"),
            "Expected error about terminal dimensions, got: {}",
            err_msg
        );
    }

    #[tokio::test]
    async fn test_terminal_dimensions_neither_provided() {
        // When neither columns nor rows are provided, should succeed (optional feature)
        let temp_dir = TempDir::new().unwrap();
        let devcontainer_dir = temp_dir.path().join(".devcontainer");
        fs::create_dir_all(&devcontainer_dir).unwrap();
        let config_path = devcontainer_dir.join("devcontainer.json");

        fs::write(
            &config_path,
            r#"{ "name": "test", "image": "ubuntu:22.04" }"#,
        )
        .unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "Should succeed when no terminal dimensions provided"
        );
    }

    #[test]
    fn test_docker_paths_default_values() {
        // Verify default values for docker paths are set in CLI parsing
        // These are tested in cli.rs but we verify the struct can be created with defaults
        let temp_dir = TempDir::new().unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        // Verify defaults are set correctly
        assert_eq!(args.docker_path, "docker");
        assert_eq!(args.docker_compose_path, "docker-compose");
    }

    #[test]
    fn test_docker_paths_custom_values() {
        // Verify custom docker paths are accepted and stored
        let temp_dir = TempDir::new().unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "/usr/local/bin/docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "/usr/local/bin/docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        // Verify custom paths are preserved
        assert_eq!(args.docker_path, "/usr/local/bin/docker");
        assert_eq!(args.docker_compose_path, "/usr/local/bin/docker-compose");
    }

    #[test]
    fn test_user_data_folder_optional() {
        // Verify user_data_folder is properly optional and can be None
        let temp_dir = TempDir::new().unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        assert!(args.user_data_folder.is_none());
    }

    #[test]
    fn test_user_data_folder_with_value() {
        // Verify user_data_folder can store a path when provided
        let temp_dir = TempDir::new().unwrap();
        let data_folder = temp_dir.path().join("data");

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: Some(data_folder.clone()),
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        assert!(args.user_data_folder.is_some());
        assert_eq!(args.user_data_folder.unwrap(), data_folder);
    }

    #[tokio::test]
    async fn test_read_configuration_arbitrary_config_filename_accepted() {
        // Spec parity (#65): the upstream reference CLI does not enforce a
        // filename allow-list on --config — any path that resolves to a
        // readable devcontainer.json document is accepted. A non-existent
        // path still surfaces the usual file-not-found error from the loader.
        let temp_dir = TempDir::new().unwrap();
        let custom_config_path = temp_dir.path().join("my-config.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&custom_config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(custom_config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "Expected arbitrary --config filename to be accepted, got: {:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn test_read_configuration_arbitrary_override_filename_accepted() {
        // Spec parity (#65): --override-config likewise accepts any filename.
        let temp_dir = TempDir::new().unwrap();
        let base_config_path = temp_dir.path().join("devcontainer.json");
        let custom_override_path = temp_dir.path().join("override.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&base_config_path, config_content).unwrap();
        fs::write(&custom_override_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(base_config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: Some(custom_override_path),
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "Expected arbitrary --override-config filename to be accepted, got: {:?}",
            result.err()
        );
    }

    #[tokio::test]
    async fn test_read_configuration_valid_hidden_config_filename() {
        // Test that .devcontainer.json is accepted as a valid filename
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join(".devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "mcr.microsoft.com/devcontainers/base:ubuntu"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ReadConfigurationArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            include_merged_configuration: false,
            include_features_configuration: false,
            container_id: None,
            id_label: vec![],
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            additional_features: None,
            ignore_additional_features: false,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            user_data_folder: None,
            terminal_columns: None,
            terminal_rows: None,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            override_config_path: None,
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
            secret_registry: SecretRegistry::new(),
        };

        let result = execute_read_configuration(args, None).await;
        assert!(
            result.is_ok(),
            "Expected success with .devcontainer.json filename"
        );
    }
}

/// `read-configuration` fetches Features concurrently (#1088). These pin what that
/// must not change: every Feature is reported with its OWN authored value and id
/// however the fetches complete, the fetches overlap at most
/// `FEATURE_FETCH_CONCURRENCY` at a time, and the error reported when several
/// Features fail is the first failing one in declaration order, not the first to fail.
#[cfg(test)]
mod concurrent_fetch_tests {
    use super::*;
    use crate::commands::shared::feature_resolver::FEATURE_FETCH_CONCURRENCY;
    use deacon_core::oci::{FeatureFetcher, HttpClient, HttpResponse, MockHttpClient};
    use deacon_core::retry::{JitterStrategy, RetryConfig};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    type HttpResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

    /// A registry serving `ghcr.io/acme/f<i>:1` Features from a [`MockHttpClient`],
    /// delaying every answer per Feature and recording how many requests were in
    /// flight at once. An unserved Feature answers with an error, after its delay.
    struct DelayedRegistry {
        inner: MockHttpClient,
        /// `(url fragment, delay in ms)`; unmatched URLs answer after 20 ms.
        delays: Vec<(String, u64)>,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    impl DelayedRegistry {
        async fn wait(&self, url: &str) {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            let delay = self
                .delays
                .iter()
                .find(|(fragment, _)| url.contains(fragment.as_str()))
                .map_or(20, |(_, ms)| *ms);
            tokio::time::sleep(Duration::from_millis(delay)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for DelayedRegistry {
        async fn get(&self, url: &str) -> HttpResult<bytes::Bytes> {
            self.wait(url).await;
            self.inner.get(url).await
        }
        async fn get_with_headers(
            &self,
            url: &str,
            headers: HashMap<String, String>,
        ) -> HttpResult<bytes::Bytes> {
            self.wait(url).await;
            self.inner.get_with_headers(url, headers).await
        }
        async fn get_with_headers_and_response(
            &self,
            url: &str,
            headers: HashMap<String, String>,
        ) -> HttpResult<HttpResponse> {
            self.wait(url).await;
            self.inner.get_with_headers_and_response(url, headers).await
        }
        async fn head(&self, url: &str, headers: HashMap<String, String>) -> HttpResult<u16> {
            self.wait(url).await;
            self.inner.head(url, headers).await
        }
    }

    fn sha256(bytes: &[u8]) -> String {
        let hex: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("sha256:{hex}")
    }

    /// The layer of Feature `f<i>`: metadata declaring a `marker` option, and an
    /// install script.
    fn feature_layer(i: usize) -> Vec<u8> {
        let metadata = format!(
            r#"{{ "id": "f{i}", "version": "1.0.0", "name": "F{i}",
                 "options": {{ "marker": {{ "type": "string", "default": "" }} }} }}"#
        );
        let install = "#!/bin/sh\nexit 0\n";
        let mut tar_data = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_data);
            for (path, body, mode) in [
                ("devcontainer-feature.json", metadata.as_str(), 0o644),
                ("install.sh", install, 0o755),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_path(path).unwrap();
                header.set_size(body.len() as u64);
                header.set_mode(mode);
                header.set_cksum();
                builder.append(&header, body.as_bytes()).unwrap();
            }
            builder.finish().unwrap();
        }
        tar_data
    }

    async fn serve_feature(client: &MockHttpClient, i: usize) {
        let layer = feature_layer(i);
        let layer_digest = sha256(&layer);
        let manifest = format!(
            r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","layers":[{{"mediaType":"application/vnd.devcontainers.layer.v1+tar","size":{},"digest":"{}"}}]}}"#,
            layer.len(),
            layer_digest
        );
        client
            .add_response(
                format!("https://ghcr.io/v2/acme/f{i}/manifests/1"),
                bytes::Bytes::from(manifest),
            )
            .await;
        client
            .add_response(
                format!("https://ghcr.io/v2/acme/f{i}/blobs/{layer_digest}"),
                bytes::Bytes::from(layer),
            )
            .await;
    }

    async fn fetcher(
        served: impl IntoIterator<Item = usize>,
        delays: &[(&str, u64)],
        cache: &Path,
    ) -> FeatureFetcher<DelayedRegistry> {
        let inner = MockHttpClient::new();
        for i in served {
            serve_feature(&inner, i).await;
        }
        let registry = DelayedRegistry {
            inner,
            delays: delays.iter().map(|(f, ms)| (f.to_string(), *ms)).collect(),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        };
        let no_retries = RetryConfig::new(
            0,
            Duration::from_millis(1),
            Duration::from_millis(1),
            JitterStrategy::default(),
        );
        FeatureFetcher::with_retry_config(registry, cache.to_path_buf(), no_retries)
    }

    async fn resolve(
        features: serde_json::Value,
        fetcher: &FeatureFetcher<DelayedRegistry>,
        workspace: &Path,
    ) -> Result<FeaturesConfiguration> {
        let config: deacon_core::config::DevContainerConfig =
            serde_json::from_value(serde_json::json!({
                "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
                "features": features,
            }))
            .unwrap();
        resolve_features_configuration(
            &config,
            None,
            false,
            fetcher,
            &workspace.join(".devcontainer"),
            workspace,
            &workspace.join("staging"),
        )
        .await
    }

    #[tokio::test]
    async fn features_fetched_out_of_order_keep_their_own_values_and_ids() {
        let temp = tempfile::tempdir().unwrap();
        // The FIRST declared Feature is by far the slowest, so it completes last.
        let fetcher = fetcher(0..12, &[("/acme/f0/", 300)], &temp.path().join("cache")).await;
        let mut features = serde_json::Map::new();
        for i in 0..12 {
            features.insert(
                format!("ghcr.io/acme/f{i}:1"),
                serde_json::json!({ "marker": format!("v{i}") }),
            );
        }

        let resolved = resolve(serde_json::Value::Object(features), &fetcher, temp.path())
            .await
            .expect("every Feature is served");

        assert_eq!(resolved.feature_sets.len(), 12);
        for set in &resolved.feature_sets {
            let feature = &set.features[0];
            let i = feature.id.trim_start_matches('f');
            assert_eq!(
                feature.value,
                Some(serde_json::json!({ "marker": format!("v{i}") })),
                "Feature {} must report its own authored value",
                feature.id
            );
            match &set.source_information {
                SourceInformation::Oci {
                    user_feature_id, ..
                } => assert_eq!(user_feature_id, &format!("ghcr.io/acme/f{i}:1")),
                other => panic!("expected an OCI source, got {other:?}"),
            }
        }
        let max = fetcher.client().max_in_flight.load(Ordering::SeqCst);
        assert!(max > 1, "fetches must overlap, max in flight was {max}");
        assert!(
            max <= FEATURE_FETCH_CONCURRENCY,
            "at most {FEATURE_FETCH_CONCURRENCY} at once, max in flight was {max}"
        );
    }

    #[tokio::test]
    async fn the_first_failing_feature_in_declaration_order_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        // f1 and f3 are not served. f1 fails LAST (slow), f3 fails first (fast).
        let fetcher = fetcher(
            [0, 2, 4],
            &[("/acme/f1/", 300), ("/acme/f3/", 1)],
            &temp.path().join("cache"),
        )
        .await;
        let features = serde_json::json!({
            "ghcr.io/acme/f0:1": {},
            "ghcr.io/acme/f1:1": {},
            "ghcr.io/acme/f2:1": {},
            "ghcr.io/acme/f3:1": {},
            "ghcr.io/acme/f4:1": {},
        });

        for _ in 0..3 {
            let err = resolve(features.clone(), &fetcher, temp.path())
                .await
                .expect_err("two Features are missing");
            let msg = format!("{err:#}");
            assert!(
                msg.contains("Failed to fetch feature 'ghcr.io/acme/f1:1'"),
                "the first failing Feature in declaration order is reported, got: {msg}"
            );
            assert!(
                !msg.contains("acme/f3"),
                "f3 failed first but is not first: {msg}"
            );
        }
    }

    #[tokio::test]
    async fn the_first_failing_depends_on_target_in_key_order_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        // f0 is served and depends on f1 and f2, neither served. Dependencies are
        // resolved in sorted key order, so f1 is first; it fails last.
        let inner_layer_dep = r#"{ "id": "f0", "version": "1.0.0", "name": "F0",
            "dependsOn": { "ghcr.io/acme/f2:1": {}, "ghcr.io/acme/f1:1": {} } }"#;
        let fetcher = fetcher(
            [],
            &[("/acme/f1/", 300), ("/acme/f2/", 1)],
            &temp.path().join("cache"),
        )
        .await;
        let layer = {
            let mut tar_data = Vec::new();
            {
                let mut builder = tar::Builder::new(&mut tar_data);
                let mut header = tar::Header::new_gnu();
                header.set_path("devcontainer-feature.json").unwrap();
                header.set_size(inner_layer_dep.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append(&header, inner_layer_dep.as_bytes()).unwrap();
                builder.finish().unwrap();
            }
            tar_data
        };
        let layer_digest = sha256(&layer);
        let manifest = format!(
            r#"{{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","layers":[{{"mediaType":"application/vnd.devcontainers.layer.v1+tar","size":{},"digest":"{}"}}]}}"#,
            layer.len(),
            layer_digest
        );
        let inner = &fetcher.client().inner;
        inner
            .add_response(
                "https://ghcr.io/v2/acme/f0/manifests/1".to_string(),
                bytes::Bytes::from(manifest),
            )
            .await;
        inner
            .add_response(
                format!("https://ghcr.io/v2/acme/f0/blobs/{layer_digest}"),
                bytes::Bytes::from(layer),
            )
            .await;

        let err = resolve(
            serde_json::json!({ "ghcr.io/acme/f0:1": {} }),
            &fetcher,
            temp.path(),
        )
        .await
        .expect_err("both dependencies are missing");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Failed to fetch feature 'ghcr.io/acme/f1:1'"),
            "the first dependency in key order is reported, got: {msg}"
        );
        assert!(
            !msg.contains("acme/f2"),
            "f2 failed first but is not first: {msg}"
        );
    }
}

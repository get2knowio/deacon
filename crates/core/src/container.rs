//! Container lifecycle management and hashing utilities
//!
//! This module provides container lifecycle operations including creation, starting,
//! reuse logic, identification labels, and container selection utilities according
//! to the DevContainer specification.

use crate::config::DevContainerConfig;
use crate::errors::{ContainerSelectorError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, instrument};

/// Container label schema for DevContainer identification
pub const LABEL_SOURCE: &str = "devcontainer.source";
pub const LABEL_WORKSPACE_HASH: &str = "devcontainer.workspaceHash";
pub const LABEL_CONFIG_HASH: &str = "devcontainer.configHash";
pub const LABEL_NAME: &str = "devcontainer.name";

/// Spec-mandated labels matching the upstream `@devcontainers/cli`
/// convention (`src/spec-node/singleContainer.ts`). These are what VS
/// Code's Dev Containers extension and parity tooling filter on when
/// finding an existing container for a workspace (#68).
pub const LABEL_LOCAL_FOLDER: &str = "devcontainer.local_folder";
pub const LABEL_CONFIG_FILE: &str = "devcontainer.config_file";

/// Informational labels recording where a corporate CA was injected (016) so
/// `exec`/`run-user-commands` can re-apply the CA env vars on reconnect without
/// re-discovering. These are deacon-specific and **MUST NOT** feed
/// `workspace_hash`/`config_hash` (they are post-identity metadata, like
/// `local_folder`).
pub const LABEL_HOST_CA_BUNDLE_PATH: &str = "devcontainer.deacon.hostCaBundlePath";
pub const LABEL_HOST_CA_SUBJECTS: &str = "devcontainer.deacon.hostCaSubjects";
/// The spec's `devcontainer.metadata` label carrying the merged config array
/// (#322). Written by deacon on container create; read back by
/// exec/read-configuration/set-up to recover config without the workspace.
pub const LABEL_DEVCONTAINER_METADATA: &str = "devcontainer.metadata";

/// deacon-only label on every image deacon BUILDS, naming the workspace folder it was
/// built for, in the same label form as [`LABEL_LOCAL_FOLDER`]
/// ([`crate::label_path::for_path`]).
///
/// The reference CLI puts no such label on an image (only `devcontainer.metadata` and the
/// user's `--label`s); it is deacon's handle on "which workspace is this image for", which
/// the image's tag cannot answer: `deacon-build:<hash>` is keyed on the configuration's
/// content or on the image's own ID, never on the workspace.
///
/// Deliberately NOT `devcontainer.local_folder`. A container inherits its image's labels,
/// and that key is what the reference and the VS Code extension look a workspace's
/// CONTAINER up by — an image built in one workspace and run from another would then
/// carry the wrong workspace's lookup key whenever the container-level label is absent.
/// The `org.deacon.*` namespace is the one deacon's other image label
/// (`org.deacon.configHash`) already uses.
pub const LABEL_IMAGE_LOCAL_FOLDER: &str = "org.deacon.localFolder";

/// The `key=value` form of [`LABEL_IMAGE_LOCAL_FOLDER`] for `workspace`, as a
/// `--label` argument takes it.
pub fn image_local_folder_label(workspace: &Path) -> String {
    format!(
        "{LABEL_IMAGE_LOCAL_FOLDER}={}",
        crate::label_path::for_path(workspace)
    )
}

/// Compose's own project label. Compose stamps it on **every** container it
/// creates — including dependency services that carry none of deacon's
/// `devcontainer.*` labels — so it is the only durable handle on a *whole*
/// compose project (see [`stop_superseded_containers`]).
pub const LABEL_COMPOSE_PROJECT: &str = "com.docker.compose.project";
/// Compose's own label naming the service a container was created for.
pub const LABEL_COMPOSE_SERVICE: &str = "com.docker.compose.service";

/// Source identifier for containers created by deacon
pub const DEACON_SOURCE: &str = "deacon";

/// Container identification and configuration
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerIdentity {
    /// Hash of the workspace path
    pub workspace_hash: String,
    /// Hash of the configuration content
    pub config_hash: String,
    /// Human-readable name
    pub name: Option<String>,
    /// Custom container name (overrides generated name)
    pub custom_name: Option<String>,
    /// Absolute host path to the workspace folder. Emitted as the
    /// `devcontainer.local_folder` label so VS Code's Dev Containers
    /// extension and `docker ps --filter` queries can match this
    /// container by workspace (#68).
    ///
    /// Holds the **label form** of the path — [`crate::label_path::for_path`] — not a path
    /// to open. Off Windows the two are the same string; on Windows the drive letter is
    /// folded to lowercase so this matches what the reference writes (#682).
    pub local_folder: Option<PathBuf>,
    /// Absolute host path to the resolved `devcontainer.json`. Emitted as
    /// the `devcontainer.config_file` label (#68). In the label form, like
    /// [`Self::local_folder`].
    pub config_file: Option<PathBuf>,
    /// In-container path of the injected corporate-CA bundle, when host-CA
    /// injection was enabled for this `up` (016). Emitted as the
    /// `devcontainer.deacon.hostCaBundlePath` label and read back on reconnect
    /// to re-apply the CA env vars. Informational only — never feeds the
    /// identity hashes.
    pub host_ca_bundle_path: Option<String>,
    /// Newline-joined subject DNs of the injected corporate CAs (016).
    /// Informational; emitted as `devcontainer.deacon.hostCaSubjects`.
    pub host_ca_subjects: Option<String>,
    /// User-provided identification labels (for example, from `--id-label`)
    /// that should be stamped onto created containers.
    pub additional_labels: HashMap<String, String>,
    /// The caller's `--id-label` pairs, when given, used as the identity set
    /// behind `${devcontainerId}` in place of the default
    /// `{local_folder, config_file}` pair — see [`Self::id_hash_labels`] (#670).
    /// `None` means "no override", which is not the same as an empty set.
    pub id_labels: Option<Vec<(String, String)>>,
    /// The merged `devcontainer.metadata` array (JSON string) to stamp on the
    /// created container, so config that lives only in `devcontainer.json`
    /// (notably `remoteEnv`) survives on the container and is recoverable by
    /// `exec`/`read-configuration`/`set-up` without the workspace — matching the
    /// reference CLI (#322). Informational only: like the host-CA labels it is
    /// written AFTER identity hashing and never feeds `devcontainerId`.
    pub metadata_label: Option<String>,
    /// Whether the images built for this identity carry
    /// [`LABEL_IMAGE_LOCAL_FOLDER`]. `true` unless the image is being published
    /// (`deacon build --push` / `--output`): a published image must not carry the
    /// developer's host path, and the label only serves local reclamation.
    pub label_built_images: bool,
}

/// Container creation result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerResult {
    /// Container ID
    #[serde(rename = "containerId")]
    pub container_id: String,
    /// Whether the container was reused
    pub reused: bool,
    /// Image ID used for the container
    #[serde(rename = "imageId")]
    pub image_id: String,
}

/// Container operations for lifecycle management
#[allow(async_fn_in_trait)]
pub trait ContainerOps {
    /// Create a new container with the specified identity and configuration
    #[allow(clippy::too_many_arguments)]
    async fn create_container(
        &self,
        identity: &ContainerIdentity,
        config: &DevContainerConfig,
        workspace_path: &Path,
        gpu_mode: crate::gpu::GpuMode,
        merged_security: &crate::features::MergedSecurityOptions,
        merged_mounts: &crate::mount::MergedMounts,
        entrypoint_chain: &crate::features::EntrypointChain,
    ) -> Result<String>;

    /// Start a container by ID
    async fn start_container(&self, container_id: &str) -> Result<()>;

    /// Remove a container by ID
    async fn remove_container(&self, container_id: &str) -> Result<()>;

    /// Get container image ID
    async fn get_container_image(&self, container_id: &str) -> Result<String>;

    /// Commit a container to create a new image
    async fn commit_container(&self, container_id: &str, image_tag: &str) -> Result<()>;
}

impl ContainerIdentity {
    /// Create a new container identity from workspace path and configuration
    #[instrument(skip(config))]
    pub fn new(workspace_path: &Path, config: &DevContainerConfig) -> Self {
        Self::new_with_custom_name(workspace_path, config, None)
    }

    /// Create a new container identity with optional custom container name
    #[instrument(skip(config))]
    pub fn new_with_custom_name(
        workspace_path: &Path,
        config: &DevContainerConfig,
        custom_name: Option<String>,
    ) -> Self {
        let workspace_hash = Self::hash_workspace_path(workspace_path);
        let config_hash = Self::hash_config(config);
        let name = config.name.clone();

        // Absolutize the workspace path for the `devcontainer.local_folder` label so
        // consumers can do `docker ps --filter label=...=<abs>` reliably (#68). NOT
        // canonicalized: the label is the identity, and the reference records the path the
        // user named — resolving a symlink here would make two spellings of the same
        // invocation disagree with the reference and with the reported workspace (#665).
        //
        // Then normalized into the reference's LABEL form (#682) — on Windows that folds the
        // drive letter to lowercase, which is what the reference and the VS Code extension
        // write. Off Windows it is the identity, so nothing here changes.
        let local_folder = Some(PathBuf::from(crate::label_path::for_path(workspace_path)));

        debug!(
            workspace_hash = %workspace_hash,
            config_hash = %config_hash,
            name = ?name,
            custom_name = ?custom_name,
            "Created container identity"
        );

        Self {
            workspace_hash,
            config_hash,
            name,
            custom_name,
            local_folder,
            config_file: None,
            host_ca_bundle_path: None,
            host_ca_subjects: None,
            additional_labels: HashMap::new(),
            id_labels: None,
            metadata_label: None,
            label_built_images: true,
        }
    }

    /// The [`LABEL_IMAGE_LOCAL_FOLDER`] `key=value` for an image built for this identity's
    /// workspace. `local_folder` is already in label form, so it is used verbatim.
    pub fn image_local_folder_label(&self) -> Option<String> {
        if !self.label_built_images {
            return None;
        }
        self.local_folder
            .as_ref()
            .map(|folder| format!("{LABEL_IMAGE_LOCAL_FOLDER}={}", folder.display()))
    }

    /// Attach the resolved `devcontainer.json` path to this identity so
    /// the `devcontainer.config_file` label can be emitted (#68).
    pub fn with_config_file(mut self, config_file: impl Into<PathBuf>) -> Self {
        let p = config_file.into();
        // Absolutized, not canonicalized, for the same reason as `local_folder` (#665): the
        // label records the path the caller named. Normalized into the label form for the
        // same reason as `local_folder` too (#682) — the reference normalizes BOTH labels,
        // and a pair that agreed on only one of them would still be a different identity.
        self.config_file = Some(PathBuf::from(crate::label_path::for_path(&p)));
        self
    }

    /// Attach corporate-CA injection metadata so the
    /// `devcontainer.deacon.hostCaBundlePath`/`hostCaSubjects` labels are
    /// emitted at create time (016). Set from the discovered `CorporateCaSet`
    /// *before* `create_container`; informational, never feeds the identity
    /// hashes (which were already computed in [`Self::new`]).
    pub fn with_host_ca(mut self, bundle_path: impl Into<String>, subjects: &[String]) -> Self {
        self.host_ca_bundle_path = Some(bundle_path.into());
        self.host_ca_subjects = Some(subjects.join("\n"));
        self
    }

    /// Attach the merged `devcontainer.metadata` JSON to stamp on the created
    /// container (#322). Set *before* `create_container`; informational, never
    /// feeds `devcontainerId` (see [`Self::id_hash_labels`]).
    pub fn with_metadata_label(mut self, metadata_json: impl Into<String>) -> Self {
        self.metadata_label = Some(metadata_json.into());
        self
    }

    /// Attach additional container labels.
    ///
    /// Keys are stored as-is and overwrite any existing key in this identity.
    pub fn with_additional_labels(mut self, labels: &[(String, String)]) -> Self {
        for (key, value) in labels {
            self.additional_labels.insert(key.clone(), value.clone());
        }
        self
    }

    /// Generate a deterministic hash from the workspace path.
    ///
    /// `pub(crate)` so other identity-adjacent naming (e.g. the compose
    /// project name, #265) can derive from the exact same hash as the
    /// container's own `workspace_hash` label, rather than recomputing a
    /// similar-but-different hash.
    pub(crate) fn hash_workspace_path(workspace_path: &Path) -> String {
        use crate::workspace::resolve_workspace_root;
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        // Use worktree-aware resolution to get the canonical workspace root. Since #665 that
        // resolution absolutizes without following symlinks, so two spellings of the same
        // directory are two identities — which is what the reference does, its
        // `devcontainer.local_folder` label carrying the path as given.
        let canonical_path = resolve_workspace_root(workspace_path)
            .unwrap_or_else(|_| crate::workspace::absolutize(workspace_path));

        let mut hasher = DefaultHasher::new();
        canonical_path.hash(&mut hasher);
        let hash = hasher.finish();

        // Use first 8 characters for short hash
        format!("{:016x}", hash)[..8].to_string()
    }

    /// Generate a deterministic hash from the configuration.
    ///
    /// `pub(crate)` so the compose project name (#265) can fold in the same
    /// config discriminator the container name uses, keeping two devcontainer
    /// folders under one git root from deriving an identical project name.
    pub(crate) fn hash_config(config: &DevContainerConfig) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        // Create a normalized representation with deterministic key ordering for hashing
        let mut value = serde_json::to_value(config).unwrap_or(Value::Null);
        canonicalize_json(&mut value);
        let normalized = serde_json::to_string(&value).unwrap_or_default();

        let mut hasher = DefaultHasher::new();
        normalized.hash(&mut hasher);
        let hash = hasher.finish();

        // Use first 8 characters for short hash
        format!("{:016x}", hash)[..8].to_string()
    }

    /// Generate a deterministic container name.
    ///
    /// `--container-name` wins. Otherwise, when the identity carries both id labels, the
    /// name is derived from exactly what `up`'s lookup matches on —
    /// `devcontainer.local_folder` + `devcontainer.config_file`, in their normalized label
    /// form ([`crate::label_path::normalize`]) — so the name is taken only when the lookup
    /// would have found (and reattached) the container holding it. Two documents with
    /// identical content in one workspace are two identities and get two names, as the
    /// reference gives them two containers (it runs `docker run` with no `--name` and
    /// tells them apart by those labels). Nothing finds a container by this name; reattach
    /// is label-based, so a name never needs to match the one an older deacon chose.
    ///
    /// Without both labels (identities built for hashing only, never by `up`), the name
    /// falls back to `workspaceHash` + `configHash`.
    pub fn container_name(&self) -> String {
        // Use custom name if provided
        if let Some(ref custom_name) = self.custom_name {
            return custom_name.clone();
        }

        if let (Some(local_folder), Some(config_file)) =
            (self.local_folder.as_ref(), self.config_file.as_ref())
        {
            use sha2::{Digest, Sha256};
            let platform = crate::label_path::Platform::HOST;
            let mut hasher = Sha256::new();
            hasher.update(
                crate::label_path::normalize(platform, &local_folder.display().to_string())
                    .as_bytes(),
            );
            // NUL cannot occur in a path, so the pair cannot be re-split differently.
            hasher.update([0u8]);
            hasher.update(
                crate::label_path::normalize(platform, &config_file.display().to_string())
                    .as_bytes(),
            );
            let digest = hasher.finalize();
            let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
            return format!("deacon-{hex}");
        }

        // Otherwise generate deterministic name
        let combined_hash = format!("{}{}", self.workspace_hash, self.config_hash);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        combined_hash.hash(&mut hasher);
        let short_hash = format!("{:x}", hasher.finish())[..8].to_string();
        format!("deacon-{}", short_hash)
    }

    /// Generate labels for the container
    pub fn labels(&self) -> HashMap<String, String> {
        let mut labels = HashMap::new();
        labels.insert(LABEL_SOURCE.to_string(), DEACON_SOURCE.to_string());
        labels.insert(
            LABEL_WORKSPACE_HASH.to_string(),
            self.workspace_hash.clone(),
        );
        labels.insert(LABEL_CONFIG_HASH.to_string(), self.config_hash.clone());

        if let Some(ref name) = self.name {
            labels.insert(LABEL_NAME.to_string(), name.clone());
        }

        // Spec-mandated upstream labels (#68). Emitted as absolute paths
        // so `docker ps --filter "label=devcontainer.local_folder=<abs>"`
        // and the VS Code Dev Containers extension reconnect path both
        // find this container by workspace.
        if let Some(ref local_folder) = self.local_folder {
            labels.insert(
                LABEL_LOCAL_FOLDER.to_string(),
                local_folder.display().to_string(),
            );
        }
        if let Some(ref config_file) = self.config_file {
            labels.insert(
                LABEL_CONFIG_FILE.to_string(),
                config_file.display().to_string(),
            );
        }

        // Host-CA injection metadata (016). Informational; written after
        // identity hashing, read back on reconnect to re-apply CA env vars.
        if let Some(ref bundle_path) = self.host_ca_bundle_path {
            labels.insert(LABEL_HOST_CA_BUNDLE_PATH.to_string(), bundle_path.clone());
        }
        if let Some(ref subjects) = self.host_ca_subjects {
            labels.insert(LABEL_HOST_CA_SUBJECTS.to_string(), subjects.clone());
        }

        for (key, value) in &self.additional_labels {
            labels.insert(key.clone(), value.clone());
        }

        // The merged `devcontainer.metadata` array (#322). Informational; written
        // after identity hashing so config living only in devcontainer.json (esp.
        // `remoteEnv`) survives on the container for exec/read-config/set-up.
        if let Some(ref metadata) = self.metadata_label {
            labels.insert(LABEL_DEVCONTAINER_METADATA.to_string(), metadata.clone());
        }

        labels
    }

    /// The labels that define container IDENTITY and therefore feed
    /// `${devcontainerId}` ([`compute_dev_container_id`]).
    ///
    /// This is the reference CLI's `idLabels` set, and matching it is half of
    /// matching the id ([#670]) — the algorithm alone would still produce a third
    /// value that agreed with nobody. `findContainerAndIdLabels`
    /// (`spec-node/utils.ts:682-726`) answers it in exactly two ways:
    ///
    /// - `--id-label` given → **those pairs, and only those**. They REPLACE the
    ///   default set rather than adding to it, which is why the override here is
    ///   whole-set rather than a merge.
    /// - otherwise → `{devcontainer.local_folder, devcontainer.config_file}`.
    ///
    /// Everything else deacon stamps stays out: `devcontainer.source`,
    /// `workspaceHash`, `configHash` and `devcontainer.name` are deacon's own
    /// bookkeeping, `host_ca*` and `devcontainer.metadata` are informational, and
    /// none of them exist on a container the reference created. Keeping them out
    /// is also what makes the id stable across the things that SHOULD not churn
    /// it — the spec requires stability across rebuilds, and `configHash` moves
    /// whenever the configuration is edited.
    ///
    /// [#670]: https://github.com/get2knowio/deacon/issues/670
    pub fn id_hash_labels(&self) -> Vec<(String, String)> {
        if let Some(ref provided) = self.id_labels {
            return provided.clone();
        }
        let mut out = Vec::with_capacity(2);
        if let Some(ref local_folder) = self.local_folder {
            out.push((
                LABEL_LOCAL_FOLDER.to_string(),
                local_folder.display().to_string(),
            ));
        }
        if let Some(ref config_file) = self.config_file {
            out.push((
                LABEL_CONFIG_FILE.to_string(),
                config_file.display().to_string(),
            ));
        }
        out
    }

    /// Use the caller's `--id-label` pairs as the identity set behind
    /// `${devcontainerId}`, replacing the default
    /// `{local_folder, config_file}` pair ([`Self::id_hash_labels`]).
    ///
    /// Separate from [`Self::with_additional_labels`] on purpose: that one
    /// decides what gets STAMPED on the container, this one decides what the id
    /// is computed FROM, and the reference treats them as one input only because
    /// it has a single list. Passing an empty slice leaves the default in place,
    /// so a caller can hand its parsed flag through unconditionally.
    pub fn with_id_labels(mut self, id_labels: &[(String, String)]) -> Self {
        if !id_labels.is_empty() {
            self.id_labels = Some(id_labels.to_vec());
        }
        self
    }

    /// Create a label selector string for finding matching containers
    pub fn label_selector(&self) -> String {
        format!(
            "{}={},{}={},{}={}",
            LABEL_SOURCE,
            DEACON_SOURCE,
            LABEL_WORKSPACE_HASH,
            self.workspace_hash,
            LABEL_CONFIG_HASH,
            self.config_hash
        )
    }

    /// Build a broad, workspace-scoped label selector for sweeping *all*
    /// containers belonging to this workspace — regardless of config drift.
    ///
    /// Unlike [`label_selector`](Self::label_selector) (which pins
    /// `source` + `workspace_hash` + `config_hash` to find the one container
    /// matching the *current* config), this matches purely on the
    /// spec-canonical `devcontainer.local_folder` label. That is the durable
    /// "which workspace does this container belong to" identity used by the
    /// VS Code Dev Containers extension and the reference CLI, so it also
    /// catches genuinely *stale* containers created under an older/different
    /// config (different `config_hash`). Used by `down --all`.
    ///
    /// Returns `None` when the workspace path could not be canonicalized at
    /// identity-construction time (so no reliable `local_folder` is known) —
    /// callers should fall back to [`label_selector`](Self::label_selector).
    pub fn workspace_label_selector(&self) -> Option<String> {
        self.local_folder
            .as_ref()
            .map(|p| format!("{}={}", LABEL_LOCAL_FOLDER, p.display()))
    }
}

fn canonicalize_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map
                .iter_mut()
                .map(|(k, v)| (k.clone(), std::mem::take(v)))
                .collect();
            map.clear();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, mut val) in entries {
                canonicalize_json(&mut val);
                map.insert(key, val);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                canonicalize_json(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_container_identity_creation() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test-container".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config);

        assert!(!identity.workspace_hash.is_empty());
        assert!(!identity.config_hash.is_empty());
        assert_eq!(identity.name, Some("test-container".to_string()));
        assert_eq!(identity.workspace_hash.len(), 8);
        assert_eq!(identity.config_hash.len(), 8);
        // The image label names the same folder, in the same label form, as the
        // container's `devcontainer.local_folder`, under deacon's own key.
        assert_eq!(
            identity.image_local_folder_label(),
            Some(image_local_folder_label(workspace_path))
        );
        assert_eq!(
            image_local_folder_label(workspace_path),
            format!(
                "org.deacon.localFolder={}",
                crate::label_path::for_path(workspace_path)
            )
        );
    }

    #[test]
    fn test_container_name_generation() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config);
        let name = identity.container_name();

        assert!(name.starts_with("deacon-"));
        assert_eq!(name.len(), 15); // "deacon-" + 8 char hash
    }

    #[test]
    fn test_container_name_deterministic() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity1 = ContainerIdentity::new(workspace_path, &config);
        let identity2 = ContainerIdentity::new(workspace_path, &config);

        assert_eq!(identity1.container_name(), identity2.container_name());
    }

    #[test]
    fn test_labels_generation() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test-container".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config);
        let labels = identity.labels();

        assert_eq!(labels.get(LABEL_SOURCE), Some(&DEACON_SOURCE.to_string()));
        assert_eq!(
            labels.get(LABEL_WORKSPACE_HASH),
            Some(&identity.workspace_hash)
        );
        assert_eq!(labels.get(LABEL_CONFIG_HASH), Some(&identity.config_hash));
        assert_eq!(labels.get(LABEL_NAME), Some(&"test-container".to_string()));

        // #68: devcontainer.local_folder is the absolute workspace path — absolutized, not
        // canonicalized (#665), so the expectation is the path AS GIVEN. Canonicalizing here
        // would pass on Linux and fail on macOS, where a temp dir lives under the `/var` →
        // `/private/var` symlink. devcontainer.config_file is only emitted once
        // `with_config_file` has been called (see test below).
        //
        // Built with `label_path::for_path`, not `absolutize`, because the label is the
        // NORMALIZED form (#682). Off Windows the two agree; on Windows they do not, and
        // spelling this expectation with `absolutize` is precisely how the old behavior went
        // unnoticed — a temp dir there is `C:\Users\RUNNER~1\…`, so this assertion was
        // pinning the un-normalized drive letter on the one platform where it mattered.
        let expected_local_folder = crate::label_path::for_path(workspace_path);
        assert_eq!(
            labels.get(LABEL_LOCAL_FOLDER),
            Some(&expected_local_folder),
            "devcontainer.local_folder must be the absolute workspace path as named"
        );
        assert!(
            !labels.contains_key(LABEL_CONFIG_FILE),
            "devcontainer.config_file is opt-in via with_config_file()"
        );
    }

    #[test]
    fn test_labels_include_config_file_when_set() {
        // #68: VS Code Dev Containers reconnect filters on
        // devcontainer.local_folder + devcontainer.config_file. Make sure
        // both labels are present once `with_config_file` is wired in.
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();
        let devcontainer_dir = workspace_path.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir).unwrap();
        let config_file = devcontainer_dir.join("devcontainer.json");
        std::fs::write(&config_file, r#"{"image":"alpine:3.18"}"#).unwrap();

        let config = DevContainerConfig {
            name: Some("with-cfg".to_string()),
            image: Some("alpine:3.18".to_string()),
            ..Default::default()
        };

        let identity =
            ContainerIdentity::new(workspace_path, &config).with_config_file(config_file.clone());
        let labels = identity.labels();

        let expected_config_file = crate::label_path::for_path(&config_file);
        assert_eq!(
            labels.get(LABEL_CONFIG_FILE),
            Some(&expected_config_file),
            "devcontainer.config_file must be the absolute path to the resolved devcontainer.json"
        );
        assert!(labels.contains_key(LABEL_LOCAL_FOLDER));
    }

    /// One folder, two spellings of its drive letter, one dev container (#682).
    ///
    /// This is the whole of the Windows divergence in one assertion: the reference
    /// lowercases the drive before writing either identity label, so `C:\ws` and `c:\ws`
    /// name the same container and hash to the same `${devcontainerId}`. Windows-only
    /// because the normalization is the identity everywhere else — there is no way to write
    /// two spellings of one path on Linux for it to disagree about. It runs on the
    /// `dev-fast` Windows lane.
    #[cfg(windows)]
    #[test]
    fn drive_letter_case_does_not_split_one_identity_on_windows() {
        let config = DevContainerConfig {
            image: Some("alpine:3.18".to_string()),
            ..Default::default()
        };

        let upper = ContainerIdentity::new(Path::new(r"C:\ws\proj"), &config)
            .with_config_file(Path::new(r"C:\ws\proj\.devcontainer\devcontainer.json"));
        let lower = ContainerIdentity::new(Path::new(r"c:\ws\proj"), &config)
            .with_config_file(Path::new(r"c:\ws\proj\.devcontainer\devcontainer.json"));

        assert_eq!(
            upper.labels().get(LABEL_LOCAL_FOLDER),
            Some(&r"c:\ws\proj".to_string()),
            "the drive letter must be folded to lowercase, as the reference writes it"
        );
        assert_eq!(
            upper.labels().get(LABEL_LOCAL_FOLDER),
            lower.labels().get(LABEL_LOCAL_FOLDER)
        );
        assert_eq!(
            upper.labels().get(LABEL_CONFIG_FILE),
            lower.labels().get(LABEL_CONFIG_FILE)
        );
        assert_eq!(
            compute_dev_container_id(&upper.id_hash_labels()),
            compute_dev_container_id(&lower.id_hash_labels()),
            "${{devcontainerId}} is a hash of those labels, so it must not split either"
        );
    }

    #[test]
    fn test_labels_include_additional_labels_when_set() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("extra-labels".to_string()),
            image: Some("alpine:3.18".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config).with_additional_labels(&[
            ("devcontainer.conformance".to_string(), "case01".to_string()),
            ("custom.scope".to_string(), "integration".to_string()),
        ]);
        let labels = identity.labels();

        assert_eq!(
            labels.get("devcontainer.conformance"),
            Some(&"case01".to_string())
        );
        assert_eq!(labels.get("custom.scope"), Some(&"integration".to_string()));
    }

    #[test]
    fn test_label_selector() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config);
        let selector = identity.label_selector();

        assert!(selector.contains(&format!("{}={}", LABEL_SOURCE, DEACON_SOURCE)));
        assert!(selector.contains(&format!(
            "{}={}",
            LABEL_WORKSPACE_HASH, identity.workspace_hash
        )));
        assert!(selector.contains(&format!("{}={}", LABEL_CONFIG_HASH, identity.config_hash)));
    }

    #[test]
    fn test_workspace_label_selector_matches_local_folder() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity = ContainerIdentity::new(workspace_path, &config);
        let selector = identity
            .workspace_label_selector()
            .expect("local_folder should be set for an existing temp dir");

        let expected_local_folder = crate::label_path::for_path(workspace_path);
        assert_eq!(
            selector,
            format!("{}={}", LABEL_LOCAL_FOLDER, expected_local_folder),
            "workspace_label_selector must pin only devcontainer.local_folder so it sweeps stale containers across config drift"
        );

        // It must NOT include the config-pinned hash labels — otherwise a
        // container created under an older config would never be swept.
        assert!(!selector.contains(LABEL_CONFIG_HASH));
        assert!(!selector.contains(LABEL_WORKSPACE_HASH));
    }

    #[test]
    fn test_config_hash_different_configs() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config1 = DevContainerConfig {
            name: Some("test1".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let config2 = DevContainerConfig {
            name: Some("test2".to_string()),
            image: Some("ubuntu:22.04".to_string()),
            ..Default::default()
        };

        let identity1 = ContainerIdentity::new(workspace_path, &config1);
        let identity2 = ContainerIdentity::new(workspace_path, &config2);

        assert_ne!(identity1.config_hash, identity2.config_hash);
    }

    #[test]
    fn test_workspace_hash_different_paths() {
        let temp_dir1 = TempDir::new().unwrap();
        let temp_dir2 = TempDir::new().unwrap();
        std::fs::create_dir(temp_dir1.path().join(".git")).unwrap();
        std::fs::create_dir(temp_dir2.path().join(".git")).unwrap();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let identity1 = ContainerIdentity::new(temp_dir1.path(), &config);
        let identity2 = ContainerIdentity::new(temp_dir2.path(), &config);

        assert_ne!(identity1.workspace_hash, identity2.workspace_hash);
    }

    #[test]
    fn identical_documents_at_two_paths_get_two_container_names() {
        // Two documents with the same bytes in one workspace are two identities to `up`'s
        // id-label lookup, so they must not compete for one name: the reference creates a
        // second container for the second document.
        let temp_dir = TempDir::new().unwrap();
        let ws = temp_dir.path();
        let config = DevContainerConfig {
            image: Some("alpine:3.19".to_string()),
            ..Default::default()
        };
        let a = ContainerIdentity::new(ws, &config)
            .with_config_file(ws.join(".devcontainer/a/devcontainer.json"));
        let b = ContainerIdentity::new(ws, &config)
            .with_config_file(ws.join(".devcontainer/b/devcontainer.json"));
        assert_eq!(a.workspace_hash, b.workspace_hash);
        assert_eq!(a.config_hash, b.config_hash);
        assert_ne!(a.container_name(), b.container_name());
        assert!(a.container_name().starts_with("deacon-"));
        assert_eq!(a.container_name().len(), 15);
    }

    #[test]
    fn container_name_follows_the_id_labels_not_the_config_content() {
        // The lookup reattaches an edited document's container, so the name it holds is
        // the one the same document must keep naming — content does not move it.
        let temp_dir = TempDir::new().unwrap();
        let ws = temp_dir.path();
        let doc = ws.join(".devcontainer/devcontainer.json");
        let one = DevContainerConfig {
            image: Some("alpine:3.19".to_string()),
            ..Default::default()
        };
        let two = DevContainerConfig {
            image: Some("alpine:3.20".to_string()),
            ..Default::default()
        };
        let a = ContainerIdentity::new(ws, &one).with_config_file(&doc);
        let b = ContainerIdentity::new(ws, &two).with_config_file(&doc);
        assert_ne!(a.config_hash, b.config_hash);
        assert_eq!(a.container_name(), b.container_name());

        // A different workspace naming the same document is a different identity too.
        let other = TempDir::new().unwrap();
        let c = ContainerIdentity::new(other.path(), &one).with_config_file(&doc);
        assert_ne!(a.container_name(), c.container_name());
    }

    #[test]
    fn test_custom_container_name() {
        let temp_dir = TempDir::new().unwrap();
        let workspace_path = temp_dir.path();

        let config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let custom_name = Some("my-custom-container".to_string());
        let identity =
            ContainerIdentity::new_with_custom_name(workspace_path, &config, custom_name.clone());

        // Verify custom name is used
        assert_eq!(identity.container_name(), "my-custom-container");
        assert_eq!(identity.custom_name, custom_name);

        // Verify without custom name, generated name is used
        let identity_no_custom = ContainerIdentity::new(workspace_path, &config);
        assert!(identity_no_custom.container_name().starts_with("deacon-"));
        assert_eq!(identity_no_custom.custom_name, None);
    }

    #[test]
    fn test_hash_config_deterministic_with_maps() {
        let mut config = DevContainerConfig {
            name: Some("test".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        config
            .remote_env
            .get_or_insert_default()
            .insert("ALPHA".to_string(), Some("1".to_string()));
        config
            .remote_env
            .get_or_insert_default()
            .insert("BETA".to_string(), Some("2".to_string()));

        let hash1 = ContainerIdentity::hash_config(&config);
        let hash2 = ContainerIdentity::hash_config(&config);

        assert_eq!(hash1, hash2);
    }

    // ContainerSelector tests

    #[test]
    fn test_label_parsing_valid() {
        let labels = vec!["key=value".to_string(), "foo=bar".to_string()];
        let result = ContainerSelector::parse_labels(&labels).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], ("key".to_string(), "value".to_string()));
        assert_eq!(result[1], ("foo".to_string(), "bar".to_string()));
    }

    #[test]
    fn test_label_parsing_with_equals_in_value() {
        let labels = vec!["key=value=with=equals".to_string()];
        let result = ContainerSelector::parse_labels(&labels).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0],
            ("key".to_string(), "value=with=equals".to_string())
        );
    }

    #[test]
    fn test_label_parsing_invalid_no_equals() {
        let labels = vec!["invalid".to_string()];
        let result = ContainerSelector::parse_labels(&labels);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Unmatched argument format: id-label must match <name>=<value>."
        );
    }

    #[test]
    fn test_label_parsing_invalid_empty_key() {
        let labels = vec!["=value".to_string()];
        let result = ContainerSelector::parse_labels(&labels);
        assert!(result.is_err());
    }

    #[test]
    fn test_label_parsing_invalid_empty_value() {
        let labels = vec!["key=".to_string()];
        let result = ContainerSelector::parse_labels(&labels);
        assert!(result.is_err());
    }

    #[test]
    fn test_selector_validation_empty() {
        let selector = ContainerSelector {
            container_id: None,
            id_labels: vec![],
            workspace_folder: None,
        };
        let result = selector.validate();
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Missing required argument: One of --container-id, --id-label or --workspace-folder is required."
        );
    }

    #[test]
    fn test_selector_validation_with_container_id() {
        let selector = ContainerSelector {
            container_id: Some("abc123".to_string()),
            id_labels: vec![],
            workspace_folder: None,
        };
        assert!(selector.validate().is_ok());
    }

    #[test]
    fn test_selector_validation_with_labels() {
        let selector = ContainerSelector {
            container_id: None,
            id_labels: vec![("app".to_string(), "web".to_string())],
            workspace_folder: None,
        };
        assert!(selector.validate().is_ok());
    }

    #[test]
    fn test_selector_validation_with_workspace() {
        let temp_dir = TempDir::new().unwrap();
        let selector = ContainerSelector {
            container_id: None,
            id_labels: vec![],
            workspace_folder: Some(temp_dir.path().to_path_buf()),
        };
        assert!(selector.validate().is_ok());
    }

    #[test]
    fn test_selector_new_with_valid_labels() {
        let selector = ContainerSelector::new(
            None,
            vec!["app=web".to_string(), "env=prod".to_string()],
            None,
            None,
        )
        .unwrap();
        assert_eq!(selector.id_labels.len(), 2);
        assert_eq!(
            selector.id_labels[0],
            ("app".to_string(), "web".to_string())
        );
        assert_eq!(
            selector.id_labels[1],
            ("env".to_string(), "prod".to_string())
        );
    }

    #[test]
    fn test_selector_new_with_invalid_labels() {
        let result = ContainerSelector::new(None, vec!["invalid".to_string()], None, None);
        assert!(result.is_err());
    }

    #[test]
    fn test_selector_uses_override_path_parent_when_workspace_missing() {
        let override_path =
            std::path::PathBuf::from("/workspace/.devcontainer/custom-override.json");

        let selector = ContainerSelector::new(None, vec![], None, Some(override_path)).unwrap();

        assert_eq!(
            selector.workspace_folder,
            Some(std::path::PathBuf::from("/workspace/.devcontainer"))
        );
    }

    #[test]
    fn test_id_hash_labels_excludes_informational_labels() {
        // devcontainerId must NOT change when purely-informational labels
        // (host-CA, --id-label additions, the devcontainer.metadata payload) are
        // attached — they are written after identity hashing (#322).
        let config: DevContainerConfig =
            serde_json::from_str(r#"{ "name": "demo", "image": "alpine:3.19" }"#).unwrap();
        let base = ContainerIdentity::new(Path::new("/ws/proj"), &config);
        let id_base = compute_dev_container_id(&base.id_hash_labels());

        let decorated = base
            .clone()
            .with_host_ca("/etc/ca/bundle.crt", &["CN=Corp".to_string()])
            .with_additional_labels(&[("custom.k".to_string(), "v".to_string())])
            .with_metadata_label(r#"[{"remoteEnv":{"X":"1"}}]"#);
        let id_decorated = compute_dev_container_id(&decorated.id_hash_labels());

        assert_eq!(
            id_base, id_decorated,
            "informational labels must not churn devcontainerId"
        );
        // But those labels ARE stamped on the container via `labels()`.
        let labels = decorated.labels();
        assert_eq!(
            labels.get(LABEL_DEVCONTAINER_METADATA).map(String::as_str),
            Some(r#"[{"remoteEnv":{"X":"1"}}]"#)
        );
        assert!(labels.contains_key(LABEL_HOST_CA_BUNDLE_PATH));
    }

    /// The other half of #670: the id-label SET is the reference's, not deacon's
    /// bookkeeping. `devcontainer.source`, `workspaceHash`, `configHash` and
    /// `devcontainer.name` are deacon-only labels that no reference-created
    /// container carries, so including them would produce a third value agreeing
    /// with neither CLI even with the right algorithm.
    ///
    /// The `name` + `configHash` arm is also the spec's one MUST on this
    /// surface — *"stable across rebuilds of dev containers"*
    /// (`devcontainer-id-variable.md:19`). `config_hash` moves whenever the
    /// configuration is edited, so a `${devcontainerId}`-named volume would be
    /// orphaned on every edit if it fed the id.
    #[test]
    fn the_id_labels_are_the_workspace_and_config_paths_alone() {
        let before: DevContainerConfig =
            serde_json::from_str(r#"{ "name": "demo", "image": "alpine:3.19" }"#).unwrap();
        let after: DevContainerConfig = serde_json::from_str(
            r#"{ "name": "renamed", "image": "alpine:3.20", "remoteUser": "root" }"#,
        )
        .unwrap();

        let identity_of = |config: &DevContainerConfig| {
            ContainerIdentity::new(Path::new("/ws/proj"), config)
                .with_config_file("/ws/proj/.devcontainer/devcontainer.json")
        };

        let before_labels = identity_of(&before).id_hash_labels();
        assert_eq!(
            before_labels
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            vec![LABEL_LOCAL_FOLDER, LABEL_CONFIG_FILE],
            "only the two labels the reference uses may feed the id"
        );

        assert_eq!(
            compute_dev_container_id(&before_labels),
            compute_dev_container_id(&identity_of(&after).id_hash_labels()),
            "editing the configuration must not change ${{devcontainerId}}"
        );
    }

    /// `--id-label` REPLACES the default pair rather than adding to it, which is
    /// what `findContainerAndIdLabels` does (`spec-node/utils.ts:682-687`).
    #[test]
    fn provided_id_labels_replace_the_default_pair() {
        let config: DevContainerConfig =
            serde_json::from_str(r#"{ "image": "alpine:3.19" }"#).unwrap();
        let identity = ContainerIdentity::new(Path::new("/ws/proj"), &config)
            .with_config_file("/ws/proj/.devcontainer/devcontainer.json");

        let overridden = identity
            .clone()
            .with_id_labels(&[("foo".to_string(), "bar".to_string())]);
        assert_eq!(
            overridden.id_hash_labels(),
            vec![("foo".to_string(), "bar".to_string())]
        );
        // And it lands on the value the reference produced for that same flag.
        assert_eq!(
            compute_dev_container_id(&overridden.id_hash_labels()),
            "0uhonu0v70vmigpqqrkg1kqr7ohoam9veqjrfaqt8darhei1toib"
        );

        // An empty slice is "no override", so a caller can pass its parsed flag
        // through unconditionally without erasing the default.
        assert_eq!(
            identity.clone().with_id_labels(&[]).id_hash_labels(),
            identity.id_hash_labels()
        );
    }

    #[test]
    fn test_compute_dev_container_id_basic() {
        let labels = vec![
            ("app".to_string(), "web".to_string()),
            ("env".to_string(), "prod".to_string()),
        ];
        let id = compute_dev_container_id(&labels);
        assert_eq!(id.len(), 52);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='v').contains(&c))
        );
    }

    /// The two vectors that pin the ALGORITHM, measured against the reference CLI
    /// rather than derived from deacon's own code ([#670]).
    ///
    /// Both were produced by running `devcontainer up --id-label …` at oracle
    /// 0.87.0 on a config whose `containerEnv` echoes `${devcontainerId}`, then
    /// reading the value back out of the running container. `--id-label` is what
    /// makes them SYNTHETIC and therefore portable: with it, the reference's id
    /// labels are exactly the pairs given, with no host paths in them, so the
    /// expected strings are constants on every machine.
    ///
    /// A test that recomputed the expectation from `compute_dev_container_id`
    /// would pass for any algorithm at all. These do not.
    ///
    /// [#670]: https://github.com/get2knowio/deacon/issues/670
    #[test]
    fn the_id_matches_the_reference_cli_byte_for_byte() {
        assert_eq!(
            compute_dev_container_id(&[("foo".to_string(), "bar".to_string())]),
            "0uhonu0v70vmigpqqrkg1kqr7ohoam9veqjrfaqt8darhei1toib",
            "measured at oracle 0.87.0: devcontainer up --id-label foo=bar"
        );
        assert_eq!(
            compute_dev_container_id(&[
                ("foo".to_string(), "bar".to_string()),
                ("baz".to_string(), "qux".to_string()),
            ]),
            "1og6o4ofpm4echrl8crv0sf9g2btg2i0hgiq83563kvr5k3cfn27",
            "measured at oracle 0.87.0: --id-label foo=bar --id-label baz=qux"
        );
    }

    /// The spec's three shape requirements, stated as assertions:
    /// base-32 over `0-9a-v`, exactly 52 characters, left-padded with `'0'`
    /// (`devcontainer-id-variable.md:44-68`).
    ///
    /// The padding half needs a digest whose leading byte is small, which is why
    /// this searches for one rather than asserting on a single hand-picked input:
    /// a 52-digit encoder that dropped leading zeros would still pass on most
    /// inputs and fail only on the rare short one.
    #[test]
    fn every_id_is_52_base32_digits_including_the_short_ones() {
        let mut saw_leading_zero = false;
        for n in 0..512 {
            let id = compute_dev_container_id(&[("k".to_string(), n.to_string())]);
            assert_eq!(id.len(), 52, "id for k={n} was {id:?}");
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b)),
                "id for k={n} left the base-32 alphabet: {id:?}"
            );
            saw_leading_zero |= id.starts_with('0');
        }
        assert!(
            saw_leading_zero,
            "no sampled input produced a leading zero, so the padding rule went untested"
        );
    }

    /// Upstream asserts that adding a label changes the id and that label ORDER
    /// does not (`src/test/variableSubstitution.test.ts:153` and `:162`). deacon's
    /// order-independence test below covers the second; this covers the first at
    /// the same granularity upstream uses, and pins that a duplicate key resolves
    /// to the last one — the JavaScript object semantics the reference inherits
    /// from building its labels out of a `key=value` list.
    #[test]
    fn the_label_set_is_the_input_and_duplicates_take_the_last() {
        let one = compute_dev_container_id(&[("a".to_string(), "b".to_string())]);
        let two = compute_dev_container_id(&[
            ("a".to_string(), "b".to_string()),
            ("c".to_string(), "d".to_string()),
        ]);
        assert_ne!(one, two, "an additional id-label must change the id");

        let duplicated = compute_dev_container_id(&[
            ("a".to_string(), "first".to_string()),
            ("a".to_string(), "b".to_string()),
        ]);
        assert_eq!(duplicated, one, "the last value for a repeated key wins");
    }

    #[test]
    fn test_compute_dev_container_id_deterministic() {
        let labels = vec![
            ("app".to_string(), "web".to_string()),
            ("env".to_string(), "prod".to_string()),
        ];
        let id1 = compute_dev_container_id(&labels);
        let id2 = compute_dev_container_id(&labels);
        assert_eq!(id1, id2);
    }

    #[test]
    fn test_compute_dev_container_id_order_independent() {
        let labels1 = vec![
            ("app".to_string(), "web".to_string()),
            ("env".to_string(), "prod".to_string()),
        ];
        let labels2 = vec![
            ("env".to_string(), "prod".to_string()),
            ("app".to_string(), "web".to_string()),
        ];
        let id1 = compute_dev_container_id(&labels1);
        let id2 = compute_dev_container_id(&labels2);
        assert_eq!(id1, id2);
    }

    #[test]
    fn test_compute_dev_container_id_changes_with_labels() {
        let labels1 = vec![
            ("app".to_string(), "web".to_string()),
            ("env".to_string(), "prod".to_string()),
        ];
        let labels2 = vec![
            ("app".to_string(), "web".to_string()),
            ("env".to_string(), "dev".to_string()),
        ];
        let labels3 = vec![("app".to_string(), "web".to_string())];

        let id1 = compute_dev_container_id(&labels1);
        let id2 = compute_dev_container_id(&labels2);
        let id3 = compute_dev_container_id(&labels3);

        // Changing label value should change ID
        assert_ne!(id1, id2);
        // Removing a label should change ID
        assert_ne!(id1, id3);
        assert_ne!(id2, id3);
    }

    #[test]
    fn test_compute_dev_container_id_empty_labels() {
        let labels = vec![];
        let id = compute_dev_container_id(&labels);
        assert_eq!(id.len(), 52);
        // Still a valid id — the SHA-256 of the empty JSON object `{}`.
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b))
        );
    }
}

/// Container selection criteria for targeting containers
///
/// Provides flexible container selection via direct ID, label filters, or workspace folder.
/// Used by commands like exec, read-configuration, run-user-commands, and set-up.
///
/// # Priority Order
///
/// When multiple selectors are provided, resolution follows this priority:
/// 1. Direct container ID (--container-id)
/// 2. Label-based lookup (--id-label)
/// 3. Workspace-based lookup (--workspace-folder)
///
/// # Examples
///
/// ```
/// use deacon_core::container::ContainerSelector;
/// use std::path::PathBuf;
///
/// // Create selector with container ID
/// let selector = ContainerSelector::new(
///     Some("abc123".to_string()),
///     vec![],
///     None,
///     None,
/// ).unwrap();
/// assert!(selector.validate().is_ok());
///
/// // Create selector with labels
/// let selector = ContainerSelector::new(
///     None,
///     vec!["app=myapp".to_string(), "env=prod".to_string()],
///     None,
///     None,
/// ).unwrap();
/// assert!(selector.validate().is_ok());
///
/// // Create selector from override config path when workspace isn't provided
/// let selector = ContainerSelector::new(
///     None,
///     vec!["app=myapp".to_string()],
///     None,
///     Some(PathBuf::from("/workspace/.devcontainer/override.json")),
/// ).unwrap();
/// assert!(selector.workspace_folder.is_some());
/// ```
#[derive(Debug, Clone)]
pub struct ContainerSelector {
    /// Direct container ID
    pub container_id: Option<String>,

    /// Label filters (key=value pairs)
    pub id_labels: Vec<(String, String)>,

    /// Workspace folder (for workspace-based lookup)
    pub workspace_folder: Option<std::path::PathBuf>,
}

impl ContainerSelector {
    /// Create a new ContainerSelector from CLI arguments
    ///
    /// Parses id-label strings into (key, value) tuples and validates their format.
    ///
    /// # Arguments
    ///
    /// * `container_id` - Optional direct container ID
    /// * `id_label_strings` - Label strings in "key=value" format
    /// * `workspace_folder` - Optional workspace folder path (or derived from override config)
    /// * `override_config_path` - Optional override config path used to infer workspace when none is provided
    ///
    /// # Errors
    ///
    /// Returns error if any label string doesn't match the "key=value" format with non-empty parts
    ///
    /// # Examples
    ///
    /// ```
    /// use deacon_core::container::ContainerSelector;
    ///
    /// let selector = ContainerSelector::new(
    ///     Some("abc123".to_string()),
    ///     vec!["app=web".to_string()],
    ///     None,
    ///     None,
    /// ).unwrap();
    /// ```
    pub fn new(
        container_id: Option<String>,
        id_label_strings: Vec<String>,
        workspace_folder: Option<std::path::PathBuf>,
        override_config_path: Option<std::path::PathBuf>,
    ) -> std::result::Result<Self, ContainerSelectorError> {
        let id_labels = Self::parse_labels(&id_label_strings)?;
        let workspace_folder = match (workspace_folder, override_config_path) {
            (Some(folder), _) => Some(folder),
            (None, Some(override_path)) => override_path.parent().map(|p| p.to_path_buf()),
            (None, None) => None,
        };
        Ok(Self {
            container_id,
            id_labels,
            workspace_folder,
        })
    }

    /// Validate that at least one selector is provided
    ///
    /// Ensures the selector can be used to identify a container by checking that
    /// at least one of container_id, id_labels, or workspace_folder is provided.
    ///
    /// # Errors
    ///
    /// Returns error if no selection criteria are provided
    ///
    /// # Examples
    ///
    /// ```
    /// use deacon_core::container::ContainerSelector;
    ///
    /// // Valid: has container_id
    /// let selector =
    ///     ContainerSelector::new(Some("abc123".to_string()), vec![], None, None).unwrap();
    /// assert!(selector.validate().is_ok());
    ///
    /// // Invalid: no selectors
    /// let selector = ContainerSelector::new(None, vec![], None, None).unwrap();
    /// assert!(selector.validate().is_err());
    /// ```
    pub fn validate(&self) -> std::result::Result<(), ContainerSelectorError> {
        if self.container_id.is_none()
            && self.id_labels.is_empty()
            && self.workspace_folder.is_none()
        {
            return Err(ContainerSelectorError::NoSelector);
        }
        Ok(())
    }

    /// Parse and validate label format
    ///
    /// Labels must be in "name=value" format with non-empty key and value parts.
    /// Uses regex pattern `^.+=.+$` to validate format.
    ///
    /// # Arguments
    ///
    /// * `labels` - Slice of label strings to parse
    ///
    /// # Returns
    ///
    /// Vector of (key, value) tuples
    ///
    /// # Errors
    ///
    /// Returns error if any label doesn't match the required format
    ///
    /// # Examples
    ///
    /// ```
    /// use deacon_core::container::ContainerSelector;
    ///
    /// // Valid labels
    /// let labels = vec!["key=value".to_string(), "app=web".to_string()];
    /// let parsed = ContainerSelector::parse_labels(&labels).unwrap();
    /// assert_eq!(parsed.len(), 2);
    /// assert_eq!(parsed[0], ("key".to_string(), "value".to_string()));
    ///
    /// // Invalid label (missing '=')
    /// let invalid = vec!["invalid".to_string()];
    /// assert!(ContainerSelector::parse_labels(&invalid).is_err());
    /// ```
    pub fn parse_labels(
        labels: &[String],
    ) -> std::result::Result<Vec<(String, String)>, ContainerSelectorError> {
        use regex::Regex;
        use std::sync::LazyLock;
        static LABEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^.+=.+$").expect("Valid regex pattern"));
        let mut result = Vec::new();
        for label in labels {
            if !LABEL.is_match(label) {
                return Err(ContainerSelectorError::InvalidLabelFormat);
            }
            let parts: Vec<&str> = label.splitn(2, '=').collect();
            result.push((parts[0].to_string(), parts[1].to_string()));
        }
        Ok(result)
    }
}

/// Base-32 alphabet produced by JavaScript's `BigInt.prototype.toString(32)`:
/// the digits `0-9` followed by the lowercase letters `a-v`. This is NOT RFC 4648
/// base32 (which is `A-Z2-7`), and the difference is the whole point — the spec's
/// reference implementation is JavaScript, so its alphabet is the contract.
const DEVCONTAINER_ID_ALPHABET: &[u8; 32] = b"0123456789abcdefghijklmnopqrstuv";

/// Number of base-32 digits in a `${devcontainerId}`: 52, left-padded with `'0'`.
const DEVCONTAINER_ID_LEN: usize = 52;

/// Compute the dev container ID from its id-labels, per the spec's own algorithm.
///
/// The spec spells this out step by step in `devcontainer-id-variable.md:44-68`:
///
/// 1. Take the labels as a JSON object, **keys sorted**, with all optional
///    whitespace removed.
/// 2. SHA-256 the UTF-8 encoded string.
/// 3. Render it base-32, left-padded with `'0'` to 52 characters.
///
/// # Why this exact shape
///
/// The spec permits an implementation to choose its own computation — it only
/// REQUIRES that the id be unique on the host, stable across rebuilds, and
/// alphanumeric. deacon used to take a 12-character BLAKE3 prefix, which met all
/// three. It was changed ([#670]) because the spec describes this computation
/// *"to ensure implementations get to the same result"*, and `${devcontainerId}`
/// names durable resources: the spec's own example is a `docker-in-docker`
/// volume, `dind-var-lib-docker-${devcontainerId}`. Two CLIs that disagree on
/// the id give the same workspace two volumes and silently split its state.
///
/// Step 1 is `JSON.stringify(idLabels, Object.keys(idLabels).sort())` in the
/// reference — the array argument is a key *filter and ordering*, and
/// `JSON.stringify` emits no whitespace, so a `BTreeMap` serialized by
/// `serde_json` produces the identical bytes.
///
/// Step 3 is `BigInt(...).toString(32).padStart(52, '0')` there. Because 32 is a
/// power of two this needs no bignum arithmetic: 52 digits × 5 bits is 260 bits,
/// so the 256-bit digest is simply read as 5-bit groups after four leading zero
/// bits. Leading zeros then fall out of the encoding rather than needing a pad
/// step, which is why a digest with a small leading byte still yields 52 digits.
///
/// # Arguments
///
/// * `id_labels` - Slice of (key, value) tuples. Duplicate keys resolve to the
///   last one, matching the JavaScript object the reference builds from its
///   `key=value` list.
///
/// # Examples
///
/// ```
/// use deacon_core::container::compute_dev_container_id;
///
/// let labels = vec![
///     ("app".to_string(), "web".to_string()),
///     ("env".to_string(), "prod".to_string()),
/// ];
/// let id1 = compute_dev_container_id(&labels);
/// assert_eq!(id1.len(), 52);
///
/// // Order doesn't matter: the keys are sorted before hashing.
/// let labels_reversed = vec![
///     ("env".to_string(), "prod".to_string()),
///     ("app".to_string(), "web".to_string()),
/// ];
/// assert_eq!(id1, compute_dev_container_id(&labels_reversed));
/// ```
///
/// [#670]: https://github.com/get2knowio/deacon/issues/670
pub fn compute_dev_container_id(id_labels: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};

    // A BTreeMap gives the spec's "keys must be sorted" for free, and
    // `serde_json` emits compact JSON, which is its "optional whitespace
    // removed". Last write wins on a duplicate key, as in JavaScript.
    let sorted: std::collections::BTreeMap<&str, &str> = id_labels
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let json = serde_json::to_string(&sorted).unwrap_or_else(|_| {
        // `BTreeMap<&str, &str>` cannot fail to serialize; keep the fallback
        // total rather than panicking on an impossible branch.
        String::new()
    });

    let digest = Sha256::digest(json.as_bytes());

    // 52 digits × 5 bits = 260 bits over a 256-bit digest, so the value is read
    // as if left-padded with four zero bits.
    let mut out = String::with_capacity(DEVCONTAINER_ID_LEN);
    for index in 0..DEVCONTAINER_ID_LEN {
        // Bit offset of this digit within the 260-bit, four-zero-prefixed value.
        let high_bit = index * 5;
        let mut digit = 0u8;
        for bit in 0..5 {
            let position = high_bit + bit;
            // The first four positions are the synthetic zero prefix.
            let value = match position.checked_sub(4) {
                Some(p) => (digest[p / 8] >> (7 - (p % 8))) & 1,
                None => 0,
            };
            digit = (digit << 1) | value;
        }
        out.push(DEVCONTAINER_ID_ALPHABET[digit as usize] as char);
    }
    out
}

/// Container lookup operations
///
/// These functions provide utilities for finding and inspecting containers
/// using various selection criteria.
/// Find container by exact ID match
///
/// Looks up a container by its exact ID using the Docker inspect API.
///
/// # Arguments
///
/// * `docker` - Docker client implementing the Docker trait
/// * `container_id` - Container ID to search for
///
/// # Returns
///
/// * `Ok(Some(ContainerInfo))` - Container found
/// * `Ok(None)` - Container not found (404)
/// * `Err(_)` - Docker API error
///
/// # Examples
///
/// ```no_run
/// use deacon_core::container::find_container_by_id;
/// use deacon_core::docker::CliDocker;
///
/// # async fn example() -> anyhow::Result<()> {
/// let docker = CliDocker::new();
/// let result = find_container_by_id(&docker, "abc123").await?;
/// match result {
///     Some(info) => println!("Found container: {}", info.id),
///     None => println!("Container not found"),
/// }
/// # Ok(())
/// # }
/// ```
#[instrument(skip(docker))]
pub async fn find_container_by_id<D>(
    docker: &D,
    container_id: &str,
) -> Result<Option<crate::docker::ContainerInfo>>
where
    D: crate::docker::Docker,
{
    debug!("Finding container by ID: {}", container_id);
    docker.inspect_container(container_id).await
}

/// Find containers matching all specified labels
///
/// Lists containers that match all provided label filters.
///
/// # Arguments
///
/// * `docker` - Docker client implementing the Docker trait
/// * `labels` - Slice of (key, value) tuples for label filters
///
/// # Returns
///
/// Vector of matching containers (may be empty)
///
/// # Examples
///
/// ```no_run
/// use deacon_core::container::find_containers_by_labels;
/// use deacon_core::docker::CliDocker;
///
/// # async fn example() -> anyhow::Result<()> {
/// let docker = CliDocker::new();
/// let labels = vec![
///     ("app".to_string(), "web".to_string()),
///     ("env".to_string(), "prod".to_string()),
/// ];
/// let containers = find_containers_by_labels(&docker, &labels).await?;
/// println!("Found {} matching containers", containers.len());
/// # Ok(())
/// # }
/// ```
#[instrument(skip(docker))]
pub async fn find_containers_by_labels<D>(
    docker: &D,
    labels: &[(String, String)],
) -> Result<Vec<crate::docker::ContainerInfo>>
where
    D: crate::docker::Docker,
{
    debug!("Finding containers by labels: {:?}", labels);

    if labels.is_empty() {
        return Ok(Vec::new());
    }

    // Build label selector string (comma-separated key=value pairs)
    let label_selector: Vec<String> = labels.iter().map(|(k, v)| format!("{}={}", k, v)).collect();
    let label_selector = label_selector.join(",");

    docker.list_containers(Some(&label_selector)).await
}

/// Resolve container using selector criteria
///
/// Resolves a container using the provided selector, following priority order:
/// 1. Direct container ID (highest priority)
/// 2. Label-based lookup
///
/// Workspace-based discovery is NOT done here. Every caller (`exec`,
/// `run-user-commands`, `read-configuration`) reaches this function only when
/// `--container-id` or `--id-label` was given, and otherwise finds the container
/// itself from the identity labels `up` stamps (`canonical_reconnect_identity`),
/// which need the loaded configuration this function does not have.
///
/// **Priority Order Details:**
/// - **Container ID**: If provided, performs direct lookup ignoring other selectors
/// - **Labels**: If no ID but labels provided, finds containers matching all specified labels
///
/// A selector carrying only a workspace folder therefore resolves to `Ok(None)`.
///
/// Returns the first matching container when using label-based lookup.
///
/// # Arguments
///
/// * `docker` - Docker client implementing the Docker trait
/// * `selector` - Container selection criteria
///
/// # Returns
///
/// * `Ok(Some(ContainerInfo))` - Container found and inspected
/// * `Ok(None)` - No matching container found
/// * `Err(_)` - Docker API error or invalid selector
///
/// # Examples
///
/// ```no_run
/// use deacon_core::container::{ContainerSelector, resolve_container};
/// use deacon_core::docker::CliDocker;
///
/// # async fn example() -> anyhow::Result<()> {
/// let docker = CliDocker::new();
/// let selector = ContainerSelector::new(
///     Some("abc123".to_string()),
///     vec![],
///     None,
///     None,
/// )?;
/// selector.validate()?;
///
/// match resolve_container(&docker, &selector).await? {
///     Some(info) => println!("Found container: {}", info.id),
///     None => eprintln!("Dev container not found."),
/// }
/// # Ok(())
/// # }
/// ```
#[instrument(skip(docker))]
pub async fn resolve_container<D>(
    docker: &D,
    selector: &ContainerSelector,
) -> Result<Option<crate::docker::ContainerInfo>>
where
    D: crate::docker::Docker,
{
    debug!("Resolving container with selector: {:?}", selector);

    // Priority 1: Direct container ID
    if let Some(ref container_id) = selector.container_id {
        debug!("Using container ID selector: {}", container_id);
        return find_container_by_id(docker, container_id).await;
    }

    // Priority 2: Label-based lookup
    if !selector.id_labels.is_empty() {
        debug!("Using label-based selector: {:?}", selector.id_labels);
        let containers = find_containers_by_labels(docker, &selector.id_labels).await?;
        if let Some(container) = containers.first() {
            debug!("Found container via labels: {}", container.id);
            return find_container_by_id(docker, &container.id).await;
        }
        return Ok(None);
    }

    // No ID and no labels: workspace discovery is the caller's job (see above).
    debug!("Selector names neither a container ID nor labels; nothing to resolve here");

    Ok(None)
}

/// Inspect container and return full metadata
///
/// Wrapper around Docker inspect that provides a more ergonomic API.
///
/// # Arguments
///
/// * `docker` - Docker client implementing the Docker trait
/// * `container_id` - Container ID to inspect
///
/// # Returns
///
/// Full container metadata
///
/// # Errors
///
/// Returns error if container doesn't exist or Docker API fails
///
/// # Examples
///
/// ```no_run
/// use deacon_core::container::inspect_container;
/// use deacon_core::docker::CliDocker;
///
/// # async fn example() -> anyhow::Result<()> {
/// let docker = CliDocker::new();
/// let info = inspect_container(&docker, "abc123").await?;
/// println!("Container state: {}", info.state);
/// # Ok(())
/// # }
/// ```
#[instrument(skip(docker))]
pub async fn inspect_container<D>(
    docker: &D,
    container_id: &str,
) -> Result<crate::docker::ContainerInfo>
where
    D: crate::docker::Docker,
{
    debug!("Inspecting container: {}", container_id);
    match docker.inspect_container(container_id).await? {
        Some(info) => Ok(info),
        None => Err(crate::errors::DockerError::ContainerNotFound {
            id: container_id.to_string(),
        }
        .into()),
    }
}

/// Which container the caller just brought up, so the supersede sweep can
/// exclude it. See [`stop_superseded_containers`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CurrentContainer<'a> {
    /// Id of the container `up` created (single-container path).
    pub container_id: Option<&'a str>,
    /// Compose project name `up` brought up (compose path). Every container in
    /// that project — including dependency services that carry none of deacon's
    /// own labels — is spared.
    pub compose_project: Option<&'a str>,
}

/// Stop the containers that a freshly created container superseded (#371).
///
/// Until #882 deacon's `up` provisioned a NEW container whenever `devcontainer.json`
/// changed, and this sweep kept the old one from staying **running**. `up` now
/// reattaches to the existing container as the reference does
/// (`bhv-up-changed-config-reattaches`), so the sweep mostly retires generations an
/// older deacon created and what `--remove-existing-container` or a container
/// without the id labels leaves behind.
///
/// Superseded containers are **stopped, not removed** (maintainer ruling,
/// 2026-08-07): stopping releases ports and memory while preserving
/// container-local state and volumes, so a developer can recover a generation
/// with `docker start`. `--remove-existing-container` remains the explicit
/// removal path.
///
/// # Why this query is safe
///
/// The candidate set is the intersection of two labels, both applied by the
/// daemon at create time and both required:
///
/// * `devcontainer.source=deacon` — deacon created it. Containers the reference
///   CLI or the VS Code Dev Containers extension created in the same folder also
///   carry `devcontainer.local_folder`, and this pins them out.
/// * `devcontainer.local_folder=<canonicalized absolute workspace path>` — the
///   spec-canonical "which workspace does this container belong to" label, the
///   same one [`down --all`](ContainerIdentity::workspace_label_selector)
///   already sweeps to stop *and remove*. Matching on it (rather than on
///   [`ContainerIdentity::label_selector`], which pins `configHash`) is the
///   whole point: a superseded container is by definition one whose
///   `configHash` drifted, so the config-pinned selector cannot see it.
///
/// Those two labels bound the query the daemon runs; they are not the whole test. Each surviving
/// candidate must also name the SAME `devcontainer.config_file` as the current
/// identity (#584). The workspace pair alone conflates two situations that look
/// identical to it and are not: a later generation of one document (superseded —
/// stop it) and a SECOND document brought up in the same workspace with
/// `--config` (a sibling — leave it alone). Every justification above is about
/// generations, and the reference CLI runs sibling configs concurrently, so
/// sweeping them was a divergence with no argument behind it. `config_file` is
/// the right discriminator precisely because it is coarser than `configHash`:
/// editing a document changes the hash and keeps the path, so generations still
/// match, while a sibling never does.
///
/// There is no wider scope (#978). `--override-config` used to sweep every deacon
/// container of the workspace whatever document it named, on the reading that an
/// override REPLACES the workspace's document. Since #884 an override keeps the
/// workspace's own document as `devcontainer.config_file`, so the document scope
/// already retires its generations, and the wider sweep stopped only containers the
/// reference leaves running: a sibling `--config` document's, and an override
/// container an older deacon labelled with the override file's path. The reference
/// stops no other container on `up` at all. Such an older container stays running
/// until the user removes it (`deacon down --all`, `docker rm`), as it would under
/// the reference.
///
/// Filtering happens daemon-side (`docker ps --filter label=…`, AND semantics),
/// so a container missing either label is never returned. From that set the
/// container the caller just brought up is excluded by id and/or by compose
/// project, and only containers actually `running` are touched.
///
/// When `local_folder` is `None` (the workspace path did not canonicalize) this
/// is a no-op: there is no reliable workspace identity to scope by, and falling
/// back to the config-pinned selector would either match nothing or match the
/// just-created container. Refusing to guess is the safe direction.
///
/// # Compose
///
/// A compose project under another name — one an older deacon derived, or one
/// a different `COMPOSE_PROJECT_NAME` or authored `name:` chose — leaks the same
/// way when this `up` brings a new project up beside it. deacon stamps its identity labels on the primary service and
/// every `runServices` entry, but NOT on dependency services compose starts on
/// its own — a label-only sweep would stop the primary and leave sidecars
/// running with the network still referenced. So when a candidate turns out to
/// belong to a different compose project, that project is expanded through
/// `com.docker.compose.project` (which compose stamps on *every* container it
/// creates) and swept whole.
///
/// That expansion is driven by what the CANDIDATES are, never by what this `up`
/// is (#551). A workspace's document can change SHAPE — compose one day, a plain
/// `image` the next — and the superseded generation is still a whole project.
/// Every candidate is therefore inspected for a project label; any project that
/// is not the one this `up` brought up (and when this `up` is single-container,
/// that is every project) is superseded and expanded.
///
/// # Errors
///
/// None. This is post-provisioning hygiene: a container that could not be
/// listed or stopped is logged and skipped, never surfaced as an `up` failure.
/// Returns the ids actually stopped, so callers and tests can observe the sweep.
/// Does a candidate container's `devcontainer.config_file` label name the same document the
/// current `up` resolved?
///
/// **Both sides are normalized, not just the candidate's** (#682). The candidate's label is a
/// foreign string — written by whatever tool created that container, possibly an older deacon
/// that did not normalize — and the reference compares normalized values for exactly that
/// reason (`findDevContainerByNormalizedLabels`). But `current` is not reliably normalized
/// either: it comes from `ContainerIdentity::config_file`, which `with_config_file` normalizes
/// and a field-by-field construction does not. Normalizing one side only makes this sweep
/// spare a container it should stop — invisibly off Windows, where the normalization is the
/// identity and the asymmetry cannot show. [`crate::label_path::normalize`] is idempotent, so
/// re-normalizing an already-normalized value costs nothing.
///
/// A missing label is NOT a match: a candidate predating the label is spared, the sweep's
/// standing safe direction.
fn names_the_same_config_document(
    platform: crate::label_path::Platform,
    current: &str,
    candidate: Option<&str>,
) -> bool {
    candidate.is_some_and(|candidate| {
        crate::label_path::normalize(platform, candidate)
            == crate::label_path::normalize(platform, current)
    })
}

/// Whether a container's `devcontainer.configHash` label shows it was created from a
/// different configuration than `current_config_hash` (#942).
///
/// Only a hash that is present AND differs counts. The label is deacon's own record;
/// a container the reference CLI (or another tool) created carries none, and its absence
/// says nothing about whether the configuration changed since — the reference itself
/// warns about nothing when it reattaches. Every "created from an earlier version of this
/// configuration" diagnostic asks this one question.
#[must_use]
pub fn config_hash_is_stale(label: Option<&str>, current_config_hash: &str) -> bool {
    label.is_some_and(|hash| hash != current_config_hash)
}

/// A running container found by the reference CLI's id labels ([`find_running_by_id_labels`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdLabelMatch {
    /// The container's id.
    pub id: String,
    /// Its `devcontainer.configHash` label, when it carries one: deacon's record of the
    /// configuration it was created from. Absent on a container another tool created.
    pub config_hash: Option<String>,
    /// Whether the daemon listed it as running.
    pub running: bool,
    /// Its `com.docker.compose.project` label: the Compose project it belongs to, when
    /// Compose created it (#883).
    pub compose_project: Option<String>,
    /// Its `com.docker.compose.service` label, when Compose created it (#883).
    pub compose_service: Option<String>,
    /// Its `com.docker.compose.project.config_files` label: the files Compose composed
    /// it from, comma-separated (#1080).
    pub compose_config_files: Option<String>,
}

/// The RUNNING containers this identity's id labels name: `devcontainer.local_folder` and
/// `devcontainer.config_file`, the pair the reference CLI finds an existing container by
/// (`findContainerAndIdLabels`, `spec-node/utils.ts:682-726`) (#798).
///
/// That pair is what an existing container IS, for the reference and the VS Code
/// extension alike, and editing the document changes neither. deacon's own
/// [`ContainerIdentity::label_selector`] pins `configHash` too, which every edit moves,
/// so resolving through it lost a running container the moment `devcontainer.json`
/// changed. Use this to find a container that already exists; `up`'s generation and
/// supersede logic (#584) keeps `configHash`, and is not about this.
///
/// Not pinned to `devcontainer.source=deacon`, unlike the supersede sweep: the sweep
/// STOPS what it finds and so must never reach another tool's container, while this only
/// attaches, and the reference attaches to whatever carries the labels.
///
/// The daemon filters on the workspace label; the document is then compared from each
/// candidate's inspected labels with both sides normalized
/// ([`names_the_same_config_document`]), because `list_containers` does not return
/// labels and a candidate's label is a foreign string.
///
/// `Ok(None)` when the identity lacks either label: there is nothing to look up by, and
/// the caller falls back to its own selector rather than guessing.
/// The Compose project a workspace's dev container already belongs to (#883).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeProjectMatch {
    /// The project name, read from the primary service container's
    /// `com.docker.compose.project` label.
    pub project: String,
    /// The primary service container's id.
    pub container_id: String,
    /// Whether that container is running.
    pub running: bool,
    /// Its `devcontainer.configHash` label, when it carries one.
    pub config_hash: Option<String>,
    /// Its `com.docker.compose.project.config_files` label, which names the override
    /// files it was created with (#1080); see
    /// [`crate::compose_overrides::persisted_overrides_for_reattach`].
    pub config_files: Option<String>,
}

/// Find this identity's dev container in the Compose project `project`, by the id labels
/// its primary service container carries (#883).
///
/// The id labels involve no configuration hash, so an edited configuration still finds
/// the container it already has and reattaches. Only containers in `project` count: the
/// reference looks a Compose dev container up by project name and service
/// (`findComposeContainer`), and since #997 deacon resolves the same name, so a container
/// this workspace left under another project name (an older deacon's, or one a different
/// `COMPOSE_PROJECT_NAME` chose) is not this project's. Only containers created for
/// `service` count: deacon stamps the same id labels on every `runServices` entry, and
/// those must not be mistaken for the primary.
///
/// Containers in any state but `removing` count, as for `up`'s single-container lookup;
/// among several, a running one wins, then one created from the current configuration,
/// then the newest.
pub async fn find_compose_project_by_id_labels<D>(
    docker: &D,
    identity: &ContainerIdentity,
    project: &str,
    service: &str,
) -> Result<Option<ComposeProjectMatch>>
where
    D: crate::docker::Docker + ?Sized,
{
    let Some(found) = find_by_id_labels(docker, identity, IdLabelStates::AnyButRemoving).await?
    else {
        return Ok(None);
    };
    Ok(pick_compose_project(
        found,
        project,
        service,
        &identity.config_hash,
    ))
}

/// The selection rule of [`find_compose_project_by_id_labels`], separated for testing.
pub fn pick_compose_project(
    found: Vec<IdLabelMatch>,
    project: &str,
    service: &str,
    current_config_hash: &str,
) -> Option<ComposeProjectMatch> {
    found
        .into_iter()
        .filter(|m| m.compose_service.as_deref() == Some(service))
        .filter(|m| m.compose_project.as_deref() == Some(project))
        .rev()
        .max_by_key(|m| {
            (
                m.running,
                m.config_hash.as_deref() == Some(current_config_hash),
            )
        })
        .and_then(|m| {
            Some(ComposeProjectMatch {
                project: m.compose_project?,
                container_id: m.id,
                running: m.running,
                config_hash: m.config_hash,
                config_files: m.compose_config_files,
            })
        })
}

#[instrument(skip(docker))]
pub async fn find_running_by_id_labels<D>(
    docker: &D,
    identity: &ContainerIdentity,
) -> Result<Option<Vec<IdLabelMatch>>>
where
    D: crate::docker::Docker + ?Sized,
{
    find_by_id_labels(docker, identity, IdLabelStates::RunningOnly).await
}

/// Which container states [`find_by_id_labels`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdLabelStates {
    /// Only running containers: what `exec` can attach to.
    RunningOnly,
    /// Any container the daemon still has, stopped ones included, except one it is already
    /// removing: what `up` starts again rather than recreating (#882). The reference's
    /// `findDevContainer` filters exactly `State.Status !== 'removing'`.
    AnyButRemoving,
}

/// The containers this identity's id labels name, in the daemon's listing order (newest
/// first), filtered by `states`. See [`find_running_by_id_labels`] for the lookup itself.
#[instrument(skip(docker))]
pub async fn find_by_id_labels<D>(
    docker: &D,
    identity: &ContainerIdentity,
    states: IdLabelStates,
) -> Result<Option<Vec<IdLabelMatch>>>
where
    D: crate::docker::Docker + ?Sized,
{
    Ok(lookup_by_id_labels(docker, identity, states)
        .await?
        .map(|lookup| lookup.matches))
}

/// Everything [`find_by_id_labels`] learned on the way to its answer, for a caller that
/// would otherwise ask the runtime again (`up`'s reattach: warm `up` used to inspect the
/// container it had just inspected five more times, and list the workspace twice).
#[derive(Debug, Clone)]
pub struct IdLabelLookup {
    /// What [`find_by_id_labels`] returns.
    pub matches: Vec<IdLabelMatch>,
    /// The inspect of every candidate the lookup inspected (each match, and each
    /// listed container it rejected for naming another document), by container id.
    pub inspected: HashMap<String, crate::docker::ContainerInfo>,
    /// The workspace listing the lookup filtered: every container carrying this
    /// workspace's `devcontainer.local_folder` label, in every state, as `docker ps`
    /// reported it (no labels). See [`stop_superseded_containers_in_listing`].
    pub workspace_listing: Vec<crate::docker::ContainerInfo>,
}

/// [`find_by_id_labels`], keeping the inspects and the listing it made (see
/// [`IdLabelLookup`]). The same runtime calls, in the same order.
#[instrument(skip(docker))]
pub async fn lookup_by_id_labels<D>(
    docker: &D,
    identity: &ContainerIdentity,
    states: IdLabelStates,
) -> Result<Option<IdLabelLookup>>
where
    D: crate::docker::Docker + ?Sized,
{
    let (Some(local_folder), Some(config_file)) = (
        identity.local_folder.as_ref(),
        identity.config_file.as_ref(),
    ) else {
        debug!("Identity lacks local_folder or config_file; no id-label lookup");
        return Ok(None);
    };
    let current_config = config_file.display().to_string();
    let selector = format!("{}={}", LABEL_LOCAL_FOLDER, local_folder.display());

    let workspace_listing = docker.list_containers(Some(&selector)).await?;
    let mut found = Vec::new();
    let mut inspected_candidates = HashMap::new();
    for candidate in &workspace_listing {
        let accepted = match states {
            IdLabelStates::RunningOnly => candidate.state == "running",
            IdLabelStates::AnyButRemoving => candidate.state != "removing",
        };
        if !accepted {
            continue;
        }
        let Some(inspected) = docker.inspect_container(&candidate.id).await? else {
            continue; // removed between the list and the inspect
        };
        let same_document = names_the_same_config_document(
            crate::label_path::Platform::HOST,
            &current_config,
            inspected.labels.get(LABEL_CONFIG_FILE).map(String::as_str),
        );
        if !same_document {
            inspected_candidates.insert(candidate.id.clone(), inspected);
            continue;
        }
        found.push(IdLabelMatch {
            running: candidate.state == "running",
            id: candidate.id.clone(),
            config_hash: inspected.labels.get(LABEL_CONFIG_HASH).cloned(),
            compose_project: inspected.labels.get(LABEL_COMPOSE_PROJECT).cloned(),
            compose_service: inspected.labels.get(LABEL_COMPOSE_SERVICE).cloned(),
            compose_config_files: inspected
                .labels
                .get(crate::compose_overrides::LABEL_COMPOSE_CONFIG_FILES)
                .cloned(),
        });
        inspected_candidates.insert(candidate.id.clone(), inspected);
    }
    debug!(
        matches = found.len(),
        "Resolved running containers by id labels"
    );
    Ok(Some(IdLabelLookup {
        matches: found,
        inspected: inspected_candidates,
        workspace_listing,
    }))
}

#[instrument(skip(docker))]
pub async fn stop_superseded_containers<D>(
    docker: &D,
    identity: &ContainerIdentity,
    current: CurrentContainer<'_>,
) -> Vec<String>
where
    D: crate::docker::Docker + ?Sized,
{
    sweep_superseded(docker, identity, current, None).await
}

/// [`stop_superseded_containers`], over a workspace listing the caller already holds
/// instead of a second `docker ps` (`up`'s reattach, which has just listed the
/// workspace to find its container: see [`lookup_by_id_labels`]).
///
/// The same decision for every container. The listing was filtered on the
/// workspace label alone, so the sweep's other daemon-side filter,
/// `devcontainer.source=deacon`, is applied to each candidate's inspected labels
/// instead, with the same exact-value test. A candidate the lookup already inspected
/// is not inspected again: labels are fixed at create time.
///
/// Use it only when nothing has been created since the listing was taken: a
/// container created after it is not in it.
pub async fn stop_superseded_containers_in_listing<D>(
    docker: &D,
    identity: &ContainerIdentity,
    current: CurrentContainer<'_>,
    lookup: &IdLabelLookup,
) -> Vec<String>
where
    D: crate::docker::Docker + ?Sized,
{
    sweep_superseded(docker, identity, current, Some(lookup)).await
}

async fn sweep_superseded<D>(
    docker: &D,
    identity: &ContainerIdentity,
    current: CurrentContainer<'_>,
    lookup: Option<&IdLabelLookup>,
) -> Vec<String>
where
    D: crate::docker::Docker + ?Sized,
{
    let Some(local_folder) = identity.local_folder.as_ref() else {
        debug!("No local_folder on identity; skipping superseded-container sweep");
        return Vec::new();
    };

    // A superseded container is a LATER GENERATION OF THE SAME DOCUMENT, so the
    // sweep is pinned to the config file this `up` used
    // (#584). Without this the candidate set is "every deacon container in this
    // workspace", which also catches SIBLINGS — a second document brought up in
    // the same workspace via `--config`, which the reference CLI supports and
    // leaves running. Stopping one is not hygiene; it discards running state the
    // user never asked to discard.
    //
    // When the identity has no config file there is nothing to compare against,
    // so the sweep is skipped for the same reason it is skipped without a
    // `local_folder`: refusing to guess is the safe direction — and skipped
    // BEFORE the query, since a candidate set that cannot be classified is not
    // worth asking the daemon for.
    let Some(current_config_file) = identity
        .config_file
        .as_ref()
        .map(|path| path.display().to_string())
    else {
        debug!("No config_file on identity; skipping superseded-container sweep");
        return Vec::new();
    };

    // Both labels are required; `list_containers` splits on `,` into one
    // `--filter label=…` per part and the daemon ANDs them.
    let selector = format!(
        "{}={},{}={}",
        LABEL_SOURCE,
        DEACON_SOURCE,
        LABEL_LOCAL_FOLDER,
        local_folder.display()
    );

    let candidates = match lookup {
        Some(lookup) => lookup.workspace_listing.clone(),
        None => match docker.list_containers(Some(&selector)).await {
            Ok(c) => c,
            Err(e) => {
                debug!("Could not list workspace containers for supersede sweep: {e}");
                return Vec::new();
            }
        },
    };

    let mut to_stop: Vec<String> = Vec::new();
    let mut superseded_projects: Vec<String> = Vec::new();

    for container in candidates {
        if current.container_id == Some(container.id.as_str()) {
            continue;
        }

        // `list_containers` does not populate labels (they need an inspect), and
        // the compose project is the one label that decides whether this
        // container belongs to the project we just brought up — and, when it
        // belongs to a DIFFERENT project, the only handle that reaches that
        // project's unlabelled sidecars.
        //
        // Inspected unconditionally, NOT only when this `up` was itself compose
        // (#551). A workspace can change SHAPE: a document that was compose and
        // is now a plain `image` supersedes a whole project, and gating the
        // inspect on `current.compose_project.is_some()` left that project's
        // dependency services running — the sweep stopped its primary (which
        // carries deacon's labels) and never learned there was a project to
        // expand. When this `up` is single-container, `current.compose_project`
        // is `None`, so every project a candidate names is by definition
        // superseded. The cost is one inspect per candidate on a path where
        // candidates are few (they are already pinned to this workspace).
        // The same inspect answers BOTH questions: which document this candidate
        // was created from (#584) and which compose project it belongs to (#551).
        let known = lookup.and_then(|lookup| lookup.inspected.get(&container.id).cloned());
        let inspected = match known {
            Some(info) => Ok(Some(info)),
            None => docker.inspect_container(&container.id).await,
        };
        let labels = match inspected {
            Ok(Some(info)) => info.labels,
            Ok(None) => continue, // vanished between list and inspect
            Err(e) => {
                debug!(
                    container_id = %container.id,
                    "Could not inspect candidate for supersede sweep: {e}"
                );
                // Without labels this candidate cannot be shown to be a later
                // generation of the current document, and stopping a container
                // on a guess is the one outcome worth avoiding here. Sparing it
                // costs a container that keeps running until the next `up`
                // inspects it successfully; the alternative costs a user's
                // running state. Before #584 the non-compose branch fell through
                // and stopped it by label alone, which is precisely the guess.
                continue;
            }
        };

        // A listing the caller supplied was filtered on the workspace label only; the
        // daemon-side `devcontainer.source=deacon` filter of the query above is applied
        // here instead, with the same exact-value test.
        if lookup.is_some() && labels.get(LABEL_SOURCE).map(String::as_str) != Some(DEACON_SOURCE) {
            continue;
        }

        // A different document is a SIBLING, not a generation — spared, and with
        // it any compose project it owns, which is why this precedes the project
        // expansion rather than filtering `to_stop` afterwards. A candidate
        // predating the label (older deacon) also lands here and is spared, the
        // same safe direction as the inspect failure above.
        if !names_the_same_config_document(
            crate::label_path::Platform::HOST,
            &current_config_file,
            labels.get(LABEL_CONFIG_FILE).map(String::as_str),
        ) {
            debug!(
                container_id = %container.id,
                "Candidate belongs to a different config file; not superseded"
            );
            continue;
        }

        let project = labels.get(LABEL_COMPOSE_PROJECT).cloned();
        match project.as_deref() {
            Some(p) if Some(p) == current.compose_project => continue,
            Some(p) => {
                if !superseded_projects.iter().any(|known| known == p) {
                    superseded_projects.push(p.to_string());
                }
                continue; // swept via the project expansion below
            }
            None => {}
        }

        if container.state == "running" {
            to_stop.push(container.id);
        }
    }

    // Expand each superseded compose project so dependency services — which
    // carry no `devcontainer.*` labels and would otherwise keep running, and
    // keep the project's network referenced — are stopped too.
    for project in superseded_projects {
        let project_selector = format!("{}={}", LABEL_COMPOSE_PROJECT, project);
        match docker.list_containers(Some(&project_selector)).await {
            Ok(members) => {
                for member in members {
                    if current.container_id == Some(member.id.as_str()) {
                        continue;
                    }
                    if member.state == "running" && !to_stop.contains(&member.id) {
                        to_stop.push(member.id);
                    }
                }
            }
            Err(e) => debug!("Could not expand superseded compose project {project}: {e}"),
        }
    }

    let mut stopped = Vec::new();
    for id in to_stop {
        match docker.stop_container(&id, None).await {
            Ok(()) => {
                debug!(container_id = %id, "Stopped superseded container");
                stopped.push(id);
            }
            // Best effort: a container that raced away (or a daemon hiccup)
            // must never fail the `up` that just succeeded.
            Err(e) => {
                tracing::warn!(container_id = %id, "Failed to stop superseded container: {e}")
            }
        }
    }

    if !stopped.is_empty() {
        tracing::info!(
            count = stopped.len(),
            "Stopped {} superseded container(s) for this workspace",
            stopped.len()
        );
    }

    stopped
}

#[cfg(test)]
mod supersede_tests {
    use super::*;
    use crate::docker::{ContainerInfo, Docker, ExecConfig, ExecResult, ImageInfo};
    use std::sync::Mutex;

    /// Records the label selectors it was asked for and the containers it was told to
    /// stop, so the tests can assert on the QUERY (the safety claim) and not only on the
    /// outcome.
    #[derive(Debug, Default)]
    struct RecordingDocker {
        /// `label_selector -> containers to return`.
        listings: Vec<(String, Vec<ContainerInfo>)>,
        selectors_seen: Mutex<Vec<String>>,
        stopped: Mutex<Vec<String>>,
    }

    /// A candidate created from THIS `up`'s document — the only kind the sweep may
    /// stop. Every test that expects a stop uses this, so a candidate that is
    /// superseded says so in the fixture rather than by omission.
    fn info(id: &str, state: &str, labels: &[(&str, &str)]) -> ContainerInfo {
        let mut with_config = vec![(LABEL_CONFIG_FILE, CONFIG)];
        with_config.extend_from_slice(labels);
        info_raw(id, state, &with_config)
    }

    /// A candidate with exactly the labels given and nothing implied — for the
    /// sibling and unlabelled cases, where the ABSENCE of a matching
    /// `devcontainer.config_file` is the whole point.
    fn info_raw(id: &str, state: &str, labels: &[(&str, &str)]) -> ContainerInfo {
        ContainerInfo {
            env_list: Vec::new(),
            id: id.to_string(),
            names: vec![id.to_string()],
            image: "alpine:3.19".to_string(),
            status: state.to_string(),
            state: state.to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        }
    }

    impl Docker for RecordingDocker {
        async fn ping(&self) -> Result<()> {
            Ok(())
        }

        async fn list_containers(
            &self,
            label_selector: Option<&str>,
        ) -> Result<Vec<ContainerInfo>> {
            let selector = label_selector.unwrap_or_default().to_string();
            self.selectors_seen.lock().unwrap().push(selector.clone());
            Ok(self
                .listings
                .iter()
                .find(|(s, _)| *s == selector)
                .map(|(_, c)| c.clone())
                .unwrap_or_default())
        }

        async fn inspect_container(&self, id: &str) -> Result<Option<ContainerInfo>> {
            Ok(self
                .listings
                .iter()
                .flat_map(|(_, c)| c.iter())
                .find(|c| c.id == id)
                .cloned())
        }

        async fn inspect_image(&self, _image_ref: &str) -> Result<Option<ImageInfo>> {
            Ok(None)
        }

        async fn exec(
            &self,
            _container_id: &str,
            _command: &[String],
            _config: ExecConfig,
        ) -> Result<ExecResult> {
            unreachable!("the supersede sweep never execs")
        }

        async fn stop_container(&self, container_id: &str, _timeout: Option<u32>) -> Result<()> {
            self.stopped.lock().unwrap().push(container_id.to_string());
            Ok(())
        }
    }

    const WS: &str = "/tmp/ws-supersede";
    const CONFIG: &str = "/tmp/ws-supersede/.devcontainer/devcontainer.json";
    const SIBLING_CONFIG: &str = "/tmp/ws-supersede/.devcontainer/subfolder/devcontainer.json";
    const OVERRIDE_CONFIG: &str = "/tmp/elsewhere/override.json";

    fn identity_for(local_folder: Option<&str>) -> ContainerIdentity {
        identity_with_config(local_folder, Some(CONFIG))
    }

    fn identity_with_config(
        local_folder: Option<&str>,
        config_file: Option<&str>,
    ) -> ContainerIdentity {
        ContainerIdentity {
            workspace_hash: "ws000000".to_string(),
            config_hash: "cfgnew00".to_string(),
            name: Some("demo".to_string()),
            custom_name: None,
            local_folder: local_folder.map(PathBuf::from),
            config_file: config_file.map(PathBuf::from),
            host_ca_bundle_path: None,
            host_ca_subjects: None,
            additional_labels: HashMap::new(),
            id_labels: None,
            metadata_label: None,
            label_built_images: true,
        }
    }

    /// The selector the id-label lookup asks the daemon for: the workspace label alone.
    fn id_label_selector() -> String {
        format!("{LABEL_LOCAL_FOLDER}={WS}")
    }

    fn compose_match(
        id: &str,
        project: Option<&str>,
        service: Option<&str>,
        hash: &str,
        running: bool,
    ) -> IdLabelMatch {
        IdLabelMatch {
            id: id.to_string(),
            config_hash: Some(hash.to_string()),
            running,
            compose_project: project.map(str::to_string),
            compose_service: service.map(str::to_string),
            compose_config_files: None,
        }
    }

    /// #883 + #997: the container is read off the PRIMARY service, in the project the
    /// name was resolved to. A `runServices` sidecar carries the same id labels and must
    /// not decide it, a container Compose did not create or one in another project is not
    /// this project's, and among the primaries a running one wins, then the current
    /// configuration's, then the newest (listed first).
    #[test]
    fn compose_project_lookup_reads_the_primary_service() {
        let picked = |found: Vec<IdLabelMatch>| {
            pick_compose_project(found, "p1", "app", "cur").map(|m| (m.project, m.container_id))
        };
        // A sidecar alone is not the dev container.
        assert_eq!(
            picked(vec![compose_match(
                "db",
                Some("p1"),
                Some("db"),
                "cur",
                true
            )]),
            None
        );
        // No Compose label: not in the project.
        assert_eq!(
            picked(vec![compose_match("x", None, Some("app"), "cur", true)]),
            None
        );
        // A container under another project name is not adopted, even running (#997).
        assert_eq!(
            picked(vec![compose_match(
                "old",
                Some("deacon_ws_1234_5678"),
                Some("app"),
                "cur",
                true
            )]),
            None
        );
        // An edited configuration still finds the container in the project.
        assert_eq!(
            picked(vec![
                compose_match("db", Some("p1"), Some("db"), "cur", true),
                compose_match("a", Some("p1"), Some("app"), "stale", false),
            ]),
            Some(("p1".to_string(), "a".to_string()))
        );
        // Running beats current configuration.
        assert_eq!(
            picked(vec![
                compose_match("a1", Some("p1"), Some("app"), "cur", false),
                compose_match("a2", Some("p1"), Some("app"), "stale", true),
            ]),
            Some(("p1".to_string(), "a2".to_string()))
        );
        // Ties go to the newest, which the daemon lists first.
        assert_eq!(
            picked(vec![
                compose_match("newest", Some("p1"), Some("app"), "cur", false),
                compose_match("older", Some("p1"), Some("app"), "cur", false),
            ]),
            Some(("p1".to_string(), "newest".to_string()))
        );
    }

    /// #882: `up` asks for every container the document names, stopped ones included, so
    /// it starts the existing container again instead of creating a new one — but never
    /// one the daemon is already removing, which is the reference's only exclusion.
    #[tokio::test]
    async fn id_label_lookup_for_up_includes_stopped_but_not_removing() {
        let docker = RecordingDocker {
            listings: vec![(
                id_label_selector(),
                vec![
                    info("stopped", "exited", &[(LABEL_CONFIG_HASH, "cfgold00")]),
                    info("going-away", "removing", &[]),
                    info("live", "running", &[(LABEL_CONFIG_HASH, "cfgnew00")]),
                    info_raw(
                        "sibling-document",
                        "exited",
                        &[(LABEL_CONFIG_FILE, SIBLING_CONFIG)],
                    ),
                ],
            )],
            ..Default::default()
        };

        let found = find_by_id_labels(
            &docker,
            &identity_for(Some(WS)),
            IdLabelStates::AnyButRemoving,
        )
        .await
        .unwrap()
        .expect("an identity with both labels is looked up");

        assert_eq!(
            found,
            vec![
                IdLabelMatch {
                    id: "stopped".to_string(),
                    config_hash: Some("cfgold00".to_string()),
                    running: false,
                    compose_project: None,
                    compose_service: None,
                    compose_config_files: None,
                },
                IdLabelMatch {
                    id: "live".to_string(),
                    config_hash: Some("cfgnew00".to_string()),
                    running: true,
                    compose_project: None,
                    compose_service: None,
                    compose_config_files: None,
                },
            ]
        );
    }

    /// #798: the lookup finds the running container for THIS document whatever
    /// configuration created it, asks the daemon by workspace alone (never `configHash`,
    /// which an edit moves, and never `source=deacon`, which another tool's container
    /// lacks), and leaves out a stopped container and a sibling document's.
    #[tokio::test]
    async fn id_label_lookup_finds_this_documents_running_containers_only() {
        let docker = RecordingDocker {
            listings: vec![(
                id_label_selector(),
                vec![
                    // Created before the document was edited: an older configHash.
                    info(
                        "edited-since",
                        "running",
                        &[
                            (LABEL_CONFIG_HASH, "cfgold00"),
                            (LABEL_SOURCE, DEACON_SOURCE),
                        ],
                    ),
                    // Created by another tool: the id labels and nothing of deacon's.
                    info("reference-made", "running", &[]),
                    info("stopped", "exited", &[(LABEL_CONFIG_HASH, "cfgnew00")]),
                    info_raw(
                        "sibling-document",
                        "running",
                        &[(LABEL_CONFIG_FILE, SIBLING_CONFIG)],
                    ),
                ],
            )],
            ..Default::default()
        };

        let found = find_running_by_id_labels(&docker, &identity_for(Some(WS)))
            .await
            .unwrap()
            .expect("an identity with both labels is looked up");

        assert_eq!(
            found,
            vec![
                IdLabelMatch {
                    id: "edited-since".to_string(),
                    config_hash: Some("cfgold00".to_string()),
                    running: true,
                    compose_project: None,
                    compose_service: None,
                    compose_config_files: None,
                },
                IdLabelMatch {
                    id: "reference-made".to_string(),
                    config_hash: None,
                    running: true,
                    compose_project: None,
                    compose_service: None,
                    compose_config_files: None,
                },
            ]
        );
        assert_eq!(
            *docker.selectors_seen.lock().unwrap(),
            vec![id_label_selector()]
        );
    }

    /// Without both labels there is nothing to look up by: `None`, and no query at all,
    /// so the caller falls back to its own selector instead of matching on half a key.
    #[tokio::test]
    async fn id_label_lookup_needs_both_labels() {
        let docker = RecordingDocker::default();

        for identity in [identity_with_config(Some(WS), None), identity_for(None)] {
            assert_eq!(
                find_running_by_id_labels(&docker, &identity).await.unwrap(),
                None
            );
        }
        assert!(docker.selectors_seen.lock().unwrap().is_empty());
    }

    /// The document test is symmetric under normalization, on a platform where
    /// normalization does something (#682).
    ///
    /// This runs everywhere by passing the platform explicitly, which is the point: the
    /// Windows lane caught a version of this comparison that normalized only the candidate's
    /// side, and no Linux test could have — off Windows both calls are the identity, so an
    /// asymmetric comparison and a symmetric one are indistinguishable.
    #[test]
    fn the_config_document_test_normalizes_both_sides() {
        use crate::label_path::Platform;

        // The identity's side un-normalized (a field-by-field construction), the candidate's
        // side spelled differently again. Same document.
        assert!(names_the_same_config_document(
            Platform::Windows,
            r"C:\ws\.devcontainer\devcontainer.json",
            Some("c:/ws/.devcontainer/devcontainer.json"),
        ));
        // Both already normalized — re-normalizing must not break the match.
        assert!(names_the_same_config_document(
            Platform::Windows,
            r"c:\ws\.devcontainer\devcontainer.json",
            Some(r"c:\ws\.devcontainer\devcontainer.json"),
        ));
        // A genuinely different document is still different.
        assert!(!names_the_same_config_document(
            Platform::Windows,
            r"C:\ws\.devcontainer\devcontainer.json",
            Some(r"C:\ws\.devcontainer\sub\devcontainer.json"),
        ));
        // A candidate predating the label is spared, not swept.
        assert!(!names_the_same_config_document(
            Platform::Windows,
            r"C:\ws\.devcontainer\devcontainer.json",
            None,
        ));
        // And the posix side is unaffected, including the shapes these tests use.
        assert!(names_the_same_config_document(
            Platform::Other,
            CONFIG,
            Some(CONFIG)
        ));
        assert!(!names_the_same_config_document(
            Platform::Other,
            CONFIG,
            Some(SIBLING_CONFIG)
        ));
    }

    fn workspace_selector() -> String {
        format!(
            "{}={},{}={}",
            LABEL_SOURCE, DEACON_SOURCE, LABEL_LOCAL_FOLDER, WS
        )
    }

    /// The reattach sweep reuses the id-label lookup's workspace listing instead of
    /// listing the workspace again, and decides every candidate as the querying sweep
    /// does: the daemon-side `devcontainer.source=deacon` filter becomes a label test,
    /// so another tool's container in the same folder is still never touched.
    #[tokio::test]
    async fn the_listing_sweep_decides_as_the_querying_sweep_without_a_second_query() {
        let deacon = (LABEL_SOURCE, DEACON_SOURCE);
        let current = info("current", "running", &[deacon]);
        let older = info("older", "running", &[deacon]);
        let stopped_older = info("stopped-older", "exited", &[deacon]);
        let foreign = info("foreign", "running", &[]);
        let sibling = info_raw(
            "sibling",
            "running",
            &[deacon, (LABEL_CONFIG_FILE, SIBLING_CONFIG)],
        );
        let everything = vec![
            current.clone(),
            older.clone(),
            stopped_older.clone(),
            foreign.clone(),
            sibling.clone(),
        ];
        let deacon_only = vec![current, older, stopped_older, sibling];
        let identity = identity_for(Some(WS));
        let this_up = CurrentContainer {
            container_id: Some("current"),
            compose_project: None,
        };

        let querying = RecordingDocker {
            listings: vec![(workspace_selector(), deacon_only)],
            ..Default::default()
        };
        let by_query = stop_superseded_containers(&querying, &identity, this_up).await;

        let reusing = RecordingDocker {
            listings: vec![(id_label_selector(), everything)],
            ..Default::default()
        };
        let lookup = lookup_by_id_labels(&reusing, &identity, IdLabelStates::AnyButRemoving)
            .await
            .unwrap()
            .expect("both id labels are set");
        let by_listing =
            stop_superseded_containers_in_listing(&reusing, &identity, this_up, &lookup).await;

        assert_eq!(by_query, vec!["older".to_string()]);
        assert_eq!(by_listing, by_query);
        assert_eq!(
            *reusing.selectors_seen.lock().unwrap(),
            vec![id_label_selector()],
            "the sweep must not list the workspace a second time"
        );
    }

    /// The core of #371: a workspace whose configuration changed holds the container the
    /// current `up` settled on plus older generations. Only the older RUNNING ones are
    /// stopped — the current one is spared, and an already-stopped generation is not
    /// pointlessly re-stopped.
    #[tokio::test]
    async fn stops_only_the_running_containers_this_up_superseded() {
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info("current", "running", &[]),
                    info("older-running", "running", &[]),
                    info("older-exited", "exited", &[]),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert_eq!(stopped, vec!["older-running".to_string()]);
        assert_eq!(*docker.stopped.lock().unwrap(), vec!["older-running"]);
    }

    /// The safety claim, asserted on the QUERY rather than inferred from an outcome: the
    /// sweep only ever considers containers carrying BOTH `devcontainer.source=deacon`
    /// (so a container the reference CLI or the VS Code extension created in the same
    /// folder is never touched) AND this workspace's `devcontainer.local_folder`.
    #[tokio::test]
    async fn the_candidate_query_pins_both_the_source_and_the_workspace() {
        let docker = RecordingDocker::default();
        stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer::default(),
        )
        .await;

        let seen = docker.selectors_seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "exactly one candidate query: {seen:?}");
        let selector = &seen[0];
        assert!(
            selector.contains(&format!("{LABEL_SOURCE}={DEACON_SOURCE}")),
            "the sweep must pin deacon as the creator: {selector}"
        );
        assert!(
            selector.contains(&format!("{LABEL_LOCAL_FOLDER}={WS}")),
            "the sweep must pin this workspace: {selector}"
        );
        assert!(
            !selector.contains(LABEL_CONFIG_HASH),
            "pinning the configHash would match only the CURRENT generation, which is \
             exactly the container that must be spared: {selector}"
        );
    }

    /// Without a canonicalized workspace path there is no reliable identity to scope by,
    /// and guessing risks stopping a container that is not ours. Refuse to look at all.
    #[tokio::test]
    async fn without_a_local_folder_nothing_is_queried_or_stopped() {
        let docker = RecordingDocker::default();
        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(None),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert!(stopped.is_empty());
        assert!(
            docker.selectors_seen.lock().unwrap().is_empty(),
            "no local_folder means no query at all"
        );
    }

    /// #584: a SECOND document brought up in the same workspace (`--config`) is a
    /// sibling, not a later generation, and the reference CLI runs the two
    /// concurrently. Before this, the workspace label pair matched it and `up`
    /// stopped a container the user never asked it to stop — reported as success,
    /// because stopping is post-provisioning hygiene that cannot fail the run.
    #[tokio::test]
    async fn a_sibling_config_in_the_same_workspace_is_spared() {
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info("current", "running", &[]),
                    info("older-generation", "running", &[]),
                    info_raw("sibling", "running", &[(LABEL_CONFIG_FILE, SIBLING_CONFIG)]),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert_eq!(
            stopped,
            vec!["older-generation".to_string()],
            "the generation of THIS document is superseded; the sibling document is not"
        );
    }

    /// #978: an `up --override-config` stamps the workspace's OWN document (#884), so
    /// it sweeps like any other `up` of that document. The containers the old
    /// workspace-wide scope stopped are spared, as the reference spares them: a
    /// sibling `--config` document's, and an override container an older deacon
    /// labelled with the override file's path.
    #[tokio::test]
    async fn an_override_config_up_spares_older_override_and_sibling_containers() {
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info("current", "running", &[]),
                    info_raw(
                        "old-override",
                        "running",
                        &[(LABEL_CONFIG_FILE, OVERRIDE_CONFIG)],
                    ),
                    info_raw("sibling", "running", &[(LABEL_CONFIG_FILE, SIBLING_CONFIG)]),
                    info("generation", "running", &[]),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_with_config(Some(WS), Some(CONFIG)),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert_eq!(
            stopped,
            vec!["generation".to_string()],
            "only an earlier generation of the workspace's own document is superseded"
        );
    }

    /// A container predating the `devcontainer.config_file` label cannot be shown to
    /// be a generation of the current document, and the sweep does not stop what it
    /// cannot identify. It stays running until an `up` that can classify it.
    #[tokio::test]
    async fn a_candidate_without_a_config_file_label_is_spared() {
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info("current", "running", &[]),
                    info_raw("unlabelled-old", "running", &[]),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert!(
            stopped.is_empty(),
            "an unidentifiable candidate is spared, not swept: {stopped:?}"
        );
    }

    /// The counterpart to `without_a_local_folder_…`: with no config file on the
    /// identity there is nothing to compare a candidate against, so the sweep
    /// declines to look rather than falling back to the workspace-wide selector.
    #[tokio::test]
    async fn without_a_config_file_nothing_is_queried_or_stopped() {
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![info("older-running", "running", &[])],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_with_config(Some(WS), None),
            CurrentContainer {
                container_id: Some("current"),
                compose_project: None,
            },
        )
        .await;

        assert!(stopped.is_empty());
        assert!(
            docker.selectors_seen.lock().unwrap().is_empty(),
            "no config_file means no query at all"
        );
    }

    /// Compose: the superseded generation is a whole PROJECT. deacon labels only its
    /// primary and `runServices` containers, so the project is expanded through compose's
    /// own label to reach dependency services — which carry none of deacon's labels and
    /// would otherwise stay up holding the project's network.
    #[tokio::test]
    async fn a_superseded_compose_project_is_swept_including_its_unlabelled_sidecars() {
        let old_project = "deacon_ws000000_cfgold0";
        let new_project = "deacon_ws000000_cfgnew0";
        let docker = RecordingDocker {
            listings: vec![
                (
                    workspace_selector(),
                    vec![
                        info(
                            "current-app",
                            "running",
                            &[(LABEL_COMPOSE_PROJECT, new_project)],
                        ),
                        info(
                            "old-app",
                            "running",
                            &[(LABEL_COMPOSE_PROJECT, old_project)],
                        ),
                    ],
                ),
                (
                    format!("{LABEL_COMPOSE_PROJECT}={old_project}"),
                    vec![
                        info("old-app", "running", &[]),
                        // A dependency service: compose stamps its project label, deacon
                        // stamps nothing, so only the project expansion reaches it.
                        info("old-db", "running", &[]),
                    ],
                ),
            ],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current-app"),
                compose_project: Some(new_project),
            },
        )
        .await;

        assert_eq!(
            stopped,
            vec!["old-app".to_string(), "old-db".to_string()],
            "the whole superseded project goes down, sidecars included"
        );
    }

    /// #551, the reported bug: the workspace's document changed SHAPE — it was compose,
    /// it is now a plain `image` — so this `up` has no compose project of its own. The
    /// superseded generation is still a whole project, and its dependency services still
    /// carry none of deacon's labels. Stopping only the primary (the one container the
    /// label query can see) leaves them running and the project network referenced, which
    /// is the accumulation #550 set out to end, reached by one more route.
    #[tokio::test]
    async fn a_compose_project_superseded_by_a_single_container_up_is_swept_whole() {
        let old_project = "deacon_ws000000_cfgold0";
        let docker = RecordingDocker {
            listings: vec![
                (
                    workspace_selector(),
                    vec![
                        // What this `up` settled on: a plain container, no project.
                        info("current-single", "running", &[]),
                        // The superseded compose generation's primary. deacon labelled
                        // it, so the workspace query finds it; compose labelled it too,
                        // which is the only handle on the rest of its project.
                        info(
                            "old-app",
                            "running",
                            &[(LABEL_COMPOSE_PROJECT, old_project)],
                        ),
                    ],
                ),
                (
                    format!("{LABEL_COMPOSE_PROJECT}={old_project}"),
                    vec![
                        info("old-app", "running", &[]),
                        info("old-db", "running", &[]),
                    ],
                ),
            ],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current-single"),
                compose_project: None,
            },
        )
        .await;

        assert_eq!(
            stopped,
            vec!["old-app".to_string(), "old-db".to_string()],
            "a single-container `up` must still expand the compose project it superseded"
        );
        assert!(
            docker
                .selectors_seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s == &format!("{LABEL_COMPOSE_PROJECT}={old_project}")),
            "the superseded project must be expanded through compose's own label, which is \
             the only label its sidecars carry"
        );
    }

    /// The other half of the shape change: compose now, plain `image` before. This already
    /// worked (the sweep inspected candidates whenever the CURRENT `up` was compose), and
    /// it must keep working — the widened inspect must not turn a project-less superseded
    /// container into something the sweep skips.
    #[tokio::test]
    async fn a_single_container_superseded_by_a_compose_up_is_stopped() {
        let current = "deacon_ws000000_cfgnew0";
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info(
                        "current-app",
                        "running",
                        &[(LABEL_COMPOSE_PROJECT, current)],
                    ),
                    info("old-single", "running", &[]),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current-app"),
                compose_project: Some(current),
            },
        )
        .await;

        assert_eq!(stopped, vec!["old-single".to_string()]);
    }

    /// A container belonging to the project this `up` just brought up is spared even
    /// though it is not the primary id the caller passed — a compose project is more than
    /// one container, and sweeping by id alone would take down its own siblings.
    #[tokio::test]
    async fn siblings_of_the_current_compose_project_are_spared() {
        let current = "deacon_ws000000_cfgnew0";
        let docker = RecordingDocker {
            listings: vec![(
                workspace_selector(),
                vec![
                    info(
                        "current-app",
                        "running",
                        &[(LABEL_COMPOSE_PROJECT, current)],
                    ),
                    info(
                        "current-web",
                        "running",
                        &[(LABEL_COMPOSE_PROJECT, current)],
                    ),
                ],
            )],
            ..Default::default()
        };

        let stopped = stop_superseded_containers(
            &docker,
            &identity_for(Some(WS)),
            CurrentContainer {
                container_id: Some("current-app"),
                compose_project: Some(current),
            },
        )
        .await;

        assert!(stopped.is_empty(), "nothing in the live project is stopped");
    }
}

#[cfg(test)]
mod config_hash_staleness_tests {
    use super::config_hash_is_stale;

    /// #942: only a present, differing `configHash` is stale. An absent one (a container
    /// the reference CLI created) is not.
    #[test]
    fn only_a_present_differing_hash_is_stale() {
        assert!(config_hash_is_stale(Some("old"), "new"));
        assert!(!config_hash_is_stale(Some("new"), "new"));
        assert!(!config_hash_is_stale(None, "new"));
    }
}

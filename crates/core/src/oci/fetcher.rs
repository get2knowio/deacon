//! Feature fetcher for OCI registries

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tar::Archive;
use tokio::sync::Mutex;
use tracing::{debug, info, instrument, warn};

use crate::errors::{FeatureError, Result};
use crate::features::parse_feature_metadata;
use crate::progress::{ProgressEvent, ProgressTracker};
use crate::retry::{RetryConfig, retry_async};

use super::auth_diagnostics::{OciAuthDiagnostics, OciAuthLookupKind};
use super::client::{HttpClient, ReqwestClient};
use super::github_release::{ReleaseHttp, ReqwestReleaseHttp, fetch_github_release_feature};
use super::types::{
    DownloadedFeature, DownloadedTemplate, FeatureRef, Manifest, TagList, TemplateRef,
};
use super::utils::{classify_network_error, get_features_cache_dir, verify_content_digest};
use crate::feature_ref::{DirectTarballFeatureRef, GithubReleaseFeatureRef, RemoteFeatureSource};

/// The metadata file that makes a cached FEATURE entry complete.
pub(crate) const FEATURE_METADATA_FILE: &str = "devcontainer-feature.json";

/// The metadata file that makes a cached TEMPLATE entry complete.
pub(crate) const TEMPLATE_METADATA_FILE: &str = "devcontainer-template.json";

/// The extracted tree inside a cached TEMPLATE entry.
const TEMPLATE_TREE_DIR: &str = "template";

/// The owners a template's archive records, stored beside its tree (#969).
const TEMPLATE_OWNERSHIP_FILE: &str = "ownership.json";

/// The file that makes a cached TEMPLATE entry complete.
const TEMPLATE_CACHE_MARKER: &str = "template/devcontainer-template.json";

/// Separates the template cache's keys from the bare-tree entries older versions wrote.
const TEMPLATE_CACHE_KEY_SUFFIX: &str = "#template+ownership";

/// Fill a template cache staging directory: the archive's tree under
/// [`TEMPLATE_TREE_DIR`] and its recorded owners in [`TEMPLATE_OWNERSHIP_FILE`] (#969).
fn unpack_template_layer(layer_data: &[u8], staging: &Path) -> Result<()> {
    let ownership = crate::templates::ownership::TemplateOwnership::from_tar(layer_data)?;
    unpack_oci_layer(layer_data, &staging.join(TEMPLATE_TREE_DIR))?;
    let json = serde_json::to_vec(&ownership).map_err(|e| FeatureError::Extraction {
        message: format!("Failed to serialize template ownership: {e}"),
    })?;
    std::fs::write(staging.join(TEMPLATE_OWNERSHIP_FILE), json).map_err(|e| {
        FeatureError::Extraction {
            message: format!("Failed to write template ownership: {e}"),
        }
    })?;
    Ok(())
}

/// Disambiguates staging directories created by the same process.
pub(crate) static EXTRACTION_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Is `dir` a COMPLETE cache entry?
///
/// The directory merely existing is not the question — that is exactly the
/// state a concurrent writer used to leave behind mid-unpack (#560). An entry
/// counts as a cache hit only once its metadata file is there, so a partial
/// entry left by an older deacon or a killed process is re-fetched instead of
/// being read and reported as `metadata file not found`.
pub(crate) fn is_complete_cache_entry(dir: &Path, marker: &str) -> bool {
    dir.join(marker).exists()
}

/// Move a fully extracted `staging` tree to `dest` atomically.
///
/// Concurrency is expected here, not exceptional: several processes may extract
/// the same layer at once and race to publish it. Whoever renames first wins and
/// everyone else discovers a destination that is already complete — a benign
/// outcome, since the entry is content-addressed by layer digest and every
/// racer extracted identical bytes.
pub(crate) fn publish_cache_entry(
    staging: &Path,
    dest: &Path,
    marker: &str,
    cache_dir: &Path,
) -> Result<()> {
    if std::fs::rename(staging, dest).is_ok() {
        return Ok(());
    }

    // A directory rename fails here only because something already occupies
    // `dest`. (Unix replaces an EMPTY `dest` atomically and fails ENOTEMPTY
    // otherwise; Windows refuses any existing directory. Either way the
    // recovery below is the same, so neither platform needs its own path.)
    if is_complete_cache_entry(dest, marker) {
        debug!(
            "Cache entry {} was published concurrently; discarding our copy",
            dest.display()
        );
        let _ = std::fs::remove_dir_all(staging);
        return Ok(());
    }

    // `dest` holds an INCOMPLETE tree. Nothing that follows this fix can create
    // one, so it is a leftover from an older version or an interrupted run.
    // Vacate it with a second rename rather than deleting in place: a
    // `remove_dir_all` on the live path would make a partial `dest` observable
    // all over again, which is the defect being fixed.
    warn!(
        "Replacing incomplete cache entry at {} (missing {})",
        dest.display(),
        marker
    );
    let discarded = cache_dir.join(format!(
        ".discarded-{}-{}",
        std::process::id(),
        EXTRACTION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    if std::fs::rename(dest, &discarded).is_ok() {
        let _ = std::fs::remove_dir_all(&discarded);
    }

    match std::fs::rename(staging, dest) {
        Ok(()) => Ok(()),
        // Lost a second race against a sibling doing the same repair: their
        // tree is complete, so the cache is in the state we wanted.
        Err(_) if is_complete_cache_entry(dest, marker) => {
            let _ = std::fs::remove_dir_all(staging);
            Ok(())
        }
        Err(e) => Err(FeatureError::Extraction {
            message: format!("Failed to publish cache entry to {}: {}", dest.display(), e),
        }
        .into()),
    }
}

/// True when an archive member name is absolute, root-relative, or contains `..`.
///
/// OCI layer entry names must stay inside the staging directory. `tar` 0.4
/// skips these rather than rejecting them; deacon refuses the layer instead
/// of installing a partial tree. `is_absolute` is not enough on Windows: a
/// root-relative `\Windows\...` path is not absolute there, and a symlink
/// target is not stripped the way a file name is.
fn entry_path_escapes(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn path_is_rooted(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::RootDir | Component::Prefix(_)))
}

/// Walk `target` starting at `depth` directories under the archive root.
/// A `..` that would climb past the root escapes.
fn relative_target_escapes(mut depth: usize, target: &Path) -> bool {
    if path_is_rooted(target) {
        return true;
    }
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// True when a `..` follows a named component of `target` (`x/../y`).
///
/// A named component can be a symlink, and the kernel then climbs from where
/// that link POINTS, not from where its name sits, so no lexical count of the
/// target can bound it. A leading run of `..` (`../../bin/tool`) is safe: it
/// climbs real directories, because no member is ever created beneath a link.
/// The reference CLI's node-tar refuses the same shape ("contains '..' after a
/// path portion").
fn climbs_after_a_name(target: &Path) -> bool {
    let mut named = false;
    for component in target.components() {
        match component {
            Component::Normal(_) => named = true,
            Component::ParentDir if named => return true,
            _ => {}
        }
    }
    false
}

/// Symlink targets are resolved against the link's parent directory.
///
/// `./bin/tool` and `lib/tool -> ../bin/tool` stay. `/etc/passwd`,
/// `\Windows\System32`, a `..` chain that climbs out of the archive, and a
/// `..` after a named component (see [`climbs_after_a_name`]) do not.
///
/// Counting the link's own path as its depth is exact only because
/// [`symlink_in_tree`] refuses every member created beneath a symlink: the
/// directories a link's name passes through are then real directories.
fn symlink_target_escapes(entry_path: &Path, target: &Path) -> bool {
    if entry_path_escapes(entry_path) || path_is_rooted(target) || climbs_after_a_name(target) {
        return true;
    }
    let mut depth = 0usize;
    for component in entry_path.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => return true,
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    // The link node is not part of the directory the kernel resolves against.
    depth = depth.saturating_sub(1);
    relative_target_escapes(depth, target)
}

/// Hard-link targets are joined onto the archive root, matching `tar`'s
/// `unpack_in`, not onto the link's directory. Any `..` is refused, as the
/// reference CLI's node-tar does: the target names an existing member, and a
/// member's own name never holds `..`.
fn hardlink_target_escapes(target: &Path) -> bool {
    entry_path_escapes(target) || relative_target_escapes(0, target)
}

/// The first prefix of `relative` that is a symlink already in the tree under
/// `dest`, without following any link. With `include_last` false the final
/// component itself is not examined.
///
/// A member created beneath an in-tree directory link lands at a different
/// physical depth than its name says, which is how `a/b/link -> ../..` followed
/// by `a/b/link/x -> ../../etc` would put a link at the root whose `../..`
/// climbs out of the destination. Refusing to extract through a symlink is what
/// the reference CLI's node-tar does (`TAR_SYMLINK_ERROR`).
fn symlink_in_tree(dest: &Path, relative: &Path, include_last: bool) -> Option<PathBuf> {
    let names: Vec<_> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let examined = if include_last {
        names.len()
    } else {
        names.len().saturating_sub(1)
    };
    let mut prefix = PathBuf::new();
    for name in &names[..examined] {
        prefix.push(name);
        match std::fs::symlink_metadata(dest.join(&prefix)) {
            Ok(meta) if meta.file_type().is_symlink() => return Some(prefix),
            Ok(_) => {}
            // Nothing beneath a missing component can exist yet.
            Err(_) => return None,
        }
    }
    None
}

/// Refuse a member whose parent path, or (for a hard link) whose target,
/// passes through a symlink the archive already created.
fn refuse_links_in_path(
    dest: &Path,
    path: &Path,
    kind: tar::EntryType,
    link_target: Option<&Path>,
) -> Result<()> {
    if let Some(link) = symlink_in_tree(dest, path, false) {
        return Err(FeatureError::Extraction {
            message: format!(
                "Refusing to extract OCI layer entry `{}`: its parent `{}` is a symbolic link in the archive",
                path.display(),
                link.display()
            ),
        }
        .into());
    }
    if kind.is_hard_link()
        && let Some(target) = link_target
        && let Some(link) = symlink_in_tree(dest, target, true)
    {
        return Err(FeatureError::Extraction {
            message: format!(
                "Refusing to extract OCI layer hard link `{}` -> `{}`: `{}` is a symbolic link in the archive",
                path.display(),
                target.display(),
                link.display()
            ),
        }
        .into());
    }
    Ok(())
}

/// Unpack one already-checked archive member into `dest`.
///
/// `unpack_in` returns `Ok(false)` when it skips a `..` member instead of
/// failing. A skip we did not already reject would install a partial tree.
fn unpack_member(entry: &mut tar::Entry<'_, impl std::io::Read>, dest: &Path) -> Result<()> {
    let display = entry
        .path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "<invalid path>".to_string());
    let unpacked = entry
        .unpack_in(dest)
        .map_err(|e| FeatureError::Extraction {
            message: format!("Failed to extract tar archive entry `{display}`: {e}"),
        })?;
    if !unpacked {
        return Err(FeatureError::Extraction {
            message: format!(
                "Refusing to extract OCI layer entry `{display}`: path escapes the destination"
            ),
        }
        .into());
    }
    Ok(())
}

/// Unpack an OCI layer tar into `dest`, refusing entries that escape it.
///
/// Covers feature and template layers (both go through [`FeatureFetcher::extract_layer`]).
/// Symlink targets that are absolute, root-relative, or climb out of the archive
/// with `..` are refused, as is any member created beneath a symlink and any
/// hard link to or through one. A relative target that stays inside
/// (`./bin/tool`, or `../bin/tool` from a nested directory) is kept.
///
/// Directory entries are buffered and unpacked after every other member,
/// children before parents — the same order as `tar::Archive::unpack`. Applying
/// a directory mode such as `0555` at the moment the directory header is seen
/// makes a later file create inside it fail for a non-root extractor.
fn unpack_oci_layer(layer_data: &[u8], dest: &Path) -> Result<()> {
    unpack_tar_filtered(layer_data, dest, |_| false)
}

/// Refuse a layer whose manifest declares it larger than deacon will download.
///
/// The download itself is bounded by the same limit
/// ([`super::client::MAX_RESPONSE_BODY_BYTES`]); checking the declared size first
/// fails before any byte is fetched, naming the layer.
fn check_declared_layer_size(layer: &super::types::Layer) -> std::result::Result<(), FeatureError> {
    if layer.size > super::client::MAX_RESPONSE_BODY_BYTES {
        return Err(FeatureError::Download {
            message: format!(
                "Layer {} declares {} bytes, more than the {}-byte download limit",
                layer.digest,
                layer.size,
                super::client::MAX_RESPONSE_BODY_BYTES
            ),
        });
    }
    Ok(())
}

/// [`unpack_oci_layer`] with a filter: a member whose RAW archive path (as
/// written in the header, `./` prefix and all) makes `skip` return `true` is
/// left out. Every member that is kept gets the same escape checks.
pub(crate) fn unpack_tar_filtered(
    layer_data: &[u8],
    dest: &Path,
    skip: impl Fn(&[u8]) -> bool,
) -> Result<()> {
    std::fs::create_dir_all(dest).map_err(|e| FeatureError::Extraction {
        message: format!("Failed to create extraction directory: {}", e),
    })?;

    let cursor = std::io::Cursor::new(layer_data);
    let mut archive = Archive::new(cursor);
    let entries = archive.entries().map_err(|e| FeatureError::Extraction {
        message: format!("Failed to read OCI layer archive: {e}"),
    })?;

    // Held until the iterator finishes so directory modes land after the files
    // that need to be created inside them.
    let mut directories = Vec::new();
    for entry in entries {
        let mut entry = entry.map_err(|e| FeatureError::Extraction {
            message: format!("Failed to read OCI layer entry: {e}"),
        })?;
        let path = entry
            .path()
            .map_err(|e| FeatureError::Extraction {
                message: format!("Invalid path in OCI layer entry: {e}"),
            })?
            .into_owned();
        let link_target = match entry.link_name() {
            Ok(Some(link)) => Some(link.into_owned()),
            Ok(None) => None,
            Err(e) => {
                return Err(FeatureError::Extraction {
                    message: format!(
                        "Invalid link target in OCI layer entry `{}`: {e}",
                        path.display()
                    ),
                }
                .into());
            }
        };
        if skip(&entry.path_bytes()) {
            continue;
        }
        let kind = entry.header().entry_type();
        if entry_path_escapes(&path) {
            return Err(FeatureError::Extraction {
                message: format!(
                    "Refusing to extract OCI layer entry `{}`: path escapes the destination",
                    path.display()
                ),
            }
            .into());
        }
        if let Some(link) = &link_target {
            let escapes = if kind.is_symlink() {
                symlink_target_escapes(&path, link)
            } else if kind.is_hard_link() {
                hardlink_target_escapes(link)
            } else {
                false
            };
            if escapes {
                return Err(FeatureError::Extraction {
                    message: format!(
                        "Refusing to extract OCI layer symlink `{}` -> `{}`: target escapes the destination",
                        path.display(),
                        link.display()
                    ),
                }
                .into());
            }
        }
        if kind.is_dir() {
            directories.push((entry, path));
            continue;
        }
        refuse_links_in_path(dest, &path, kind, link_target.as_deref())?;
        unpack_member(&mut entry, dest)?;
    }

    // Descending path order puts children before parents, matching tar-rs:
    // a parent mode of `0555` applied first would block creating the child.
    directories.sort_by(|(a, _), (b, _)| b.path_bytes().cmp(&a.path_bytes()));
    for (mut entry, path) in directories {
        refuse_links_in_path(dest, &path, entry.header().entry_type(), None)?;
        unpack_member(&mut entry, dest)?;
    }
    Ok(())
}

/// Where [`FeatureFetcher::new`] caches when the persistent cache directory
/// cannot be resolved: `<temp dir>/deacon-features-cache-<user>` on Unix.
///
/// Per user, and checked before use, because the extracted Features cached here
/// are executed as root by the Feature install stage: the fixed
/// `<temp dir>/deacon-features` it replaced was shared by every account, so
/// another user could pre-create it and plant content (#850).
pub fn fallback_features_cache_dir() -> PathBuf {
    crate::state::user_scoped_temp_dir("deacon-features-cache")
}

/// The note deacon prints (default mode) or the error it fails with
/// (`--strict`) for a deprecated GitHub Releases Feature (#1012).
pub fn github_release_deprecation(user_feature_id: &str) -> String {
    format!(
        "Feature '{user_feature_id}' is resolved from GitHub Releases, a Feature source the \
         specification deprecates and no longer supports (devcontainer-features.md:53, \
         devcontainer-lockfile.md:32). Its tarball has no digest, so its content cannot be \
         verified or pinned, and it is not recorded in the lockfile. Publish the Feature to an \
         OCI registry and reference it there instead."
    )
}

/// Parse a canonical OCI reference into a [`FeatureRef`].
fn oci_feature_ref(canonical: &str) -> Result<FeatureRef> {
    let (registry, namespace, name, tag) =
        crate::registry_parser::parse_registry_reference(canonical).map_err(|e| {
            FeatureError::Oci {
                message: format!("Invalid feature reference '{canonical}': {e}"),
            }
        })?;
    Ok(FeatureRef::new(registry, namespace, name, tag))
}

/// Feature fetcher for OCI registries
pub struct FeatureFetcher<C: HttpClient> {
    client: C,
    pub cache_dir: PathBuf,
    retry_config: RetryConfig,
    progress_tracker: Arc<Mutex<Option<ProgressTracker>>>,
    /// GitHub Releases transport (#1012); `None` builds the HTTPS client on demand.
    release_http: Option<Arc<dyn ReleaseHttp>>,
    /// `GITHUB_TOKEN`, read when the fetcher is built, as the reference reads it.
    github_token: Option<String>,
    /// Whether a deprecated GitHub Releases Feature is refused (`--strict`).
    strictness: crate::strict::Strictness,
}

/// `GITHUB_TOKEN` from the environment — an env-only knob the reference reads too.
fn github_token_from_env() -> Option<String> {
    std::env::var("GITHUB_TOKEN").ok().filter(|t| !t.is_empty())
}

impl<C: HttpClient> FeatureFetcher<C> {
    /// Create a new FeatureFetcher with custom HTTP client
    /// What OCI auth hardening would have blocked, as observed by this fetcher's
    /// client. Passthrough so a caller holding only the fetcher can report it.
    pub fn auth_diagnostics(&self) -> crate::oci::OciAuthDiagnosticsSnapshot {
        self.client.auth_diagnostics()
    }

    /// Create a fetcher caching under the persistent Features cache, or, when
    /// that cannot be resolved, under [`fallback_features_cache_dir`]. Fails if
    /// the fallback is not the current user's own private directory (#850).
    pub fn new(client: C) -> Result<Self> {
        let cache_dir = match get_features_cache_dir() {
            Ok(dir) => dir,
            Err(err) => {
                let fallback = fallback_features_cache_dir();
                warn!(
                    error = %err,
                    fallback = %fallback.display(),
                    "Persistent Features cache unavailable; caching under the temp dir"
                );
                crate::state::ensure_private_temp_dir(&fallback).map_err(|e| {
                    FeatureError::Oci {
                        message: format!("Failed to prepare the fallback Features cache: {e}"),
                    }
                })?;
                fallback
            }
        };
        Ok(Self {
            client,
            cache_dir,
            retry_config: RetryConfig::network(),
            progress_tracker: Arc::new(Mutex::new(None)),
            release_http: None,
            github_token: github_token_from_env(),
            strictness: crate::strict::Strictness::invocation(),
        })
    }

    /// Create a new FeatureFetcher with custom cache directory
    pub fn with_cache_dir(client: C, cache_dir: PathBuf) -> Self {
        Self {
            client,
            cache_dir,
            retry_config: RetryConfig::network(),
            progress_tracker: Arc::new(Mutex::new(None)),
            release_http: None,
            github_token: github_token_from_env(),
            strictness: crate::strict::Strictness::invocation(),
        }
    }

    /// Create a new FeatureFetcher with custom retry configuration
    pub fn with_retry_config(client: C, cache_dir: PathBuf, retry_config: RetryConfig) -> Self {
        Self {
            client,
            cache_dir,
            retry_config,
            progress_tracker: Arc::new(Mutex::new(None)),
            release_http: None,
            github_token: github_token_from_env(),
            strictness: crate::strict::Strictness::invocation(),
        }
    }

    /// Use `http` and `github_token` for GitHub Releases Features instead of the
    /// HTTPS client and the environment's `GITHUB_TOKEN` (tests).
    pub fn with_github_releases(
        mut self,
        http: Arc<dyn ReleaseHttp>,
        github_token: Option<String>,
    ) -> Self {
        self.release_http = Some(http);
        self.github_token = github_token;
        self
    }

    /// Override the strict mode read from the invocation.
    pub fn with_strictness(mut self, strictness: crate::strict::Strictness) -> Self {
        self.strictness = strictness;
        self
    }

    /// Fetch a non-local `features` key from wherever it lives: an OCI registry
    /// (optionally pinned to a lockfile digest), or — for the deprecated
    /// `owner/repo/feature[@tag]` form — GitHub Releases (#1012).
    ///
    /// Every Feature-resolving command goes through here, so they agree on the
    /// source, the warning and the `--strict` refusal.
    pub async fn fetch_remote_feature(
        &self,
        source: &RemoteFeatureSource,
        pin: Option<&str>,
    ) -> Result<DownloadedFeature> {
        match source {
            RemoteFeatureSource::Oci(canonical) => {
                let feature_ref = oci_feature_ref(canonical)?;
                self.fetch_feature_pinned(&feature_ref, pin).await
            }
            RemoteFeatureSource::GithubRelease(feature) => self.fetch_github_release(feature).await,
            RemoteFeatureSource::DirectTarball(feature) => {
                self.fetch_direct_tarball(feature, pin).await
            }
        }
    }

    /// Fetch a Feature from a direct `https://` tarball URL (#992), refusing a
    /// download whose `sha256` is not `integrity`, the lockfile's pin for the URL.
    pub async fn fetch_direct_tarball(
        &self,
        feature: &DirectTarballFeatureRef,
        integrity: Option<&str>,
    ) -> Result<DownloadedFeature> {
        let http: Arc<dyn ReleaseHttp> = match &self.release_http {
            Some(http) => http.clone(),
            None => Arc::new(ReqwestReleaseHttp::new()?),
        };
        super::direct_tarball::fetch_direct_tarball_feature(
            http.as_ref(),
            feature,
            integrity,
            self.github_token.as_deref(),
            &self.cache_dir,
        )
        .await
    }

    /// Fetch a deprecated GitHub Releases Feature, after the reference's warning
    /// and deacon's deprecation note — or refuse it under `--strict`.
    pub async fn fetch_github_release(
        &self,
        feature: &GithubReleaseFeatureRef,
    ) -> Result<DownloadedFeature> {
        self.acknowledge_github_release(feature)?;
        let http: Arc<dyn ReleaseHttp> = match &self.release_http {
            Some(http) => http.clone(),
            None => Arc::new(ReqwestReleaseHttp::new()?),
        };
        fetch_github_release_feature(
            http.as_ref(),
            feature,
            self.github_token.as_deref(),
            &self.cache_dir,
        )
        .await
    }

    /// The reference's warning and deacon's deprecation note for a GitHub
    /// Releases Feature, or the `--strict` refusal — without downloading it.
    ///
    /// For the paths where the reference classifies such a Feature but never
    /// fetches it (`features resolve-dependencies`, whose `Legacy` arm reads no
    /// metadata).
    pub fn acknowledge_github_release(&self, feature: &GithubReleaseFeatureRef) -> Result<()> {
        if !self.strictness.is_strict() {
            // The reference's own warning (`getFeatureIdType`), verbatim.
            warn!(
                "Could not resolve Feature manifest for '{}'.  If necessary, provide registry credentials with 'docker login <registry>'.",
                feature.user_feature_id
            );
        }
        self.strictness
            .tolerate(github_release_deprecation(&feature.user_feature_id))
            .map_err(|violation| FeatureError::Validation {
                message: violation.to_string(),
            })?;
        debug!("Falling back to legacy GitHub Releases mode to acquire Feature.");
        Ok(())
    }

    /// Set progress tracker for emitting events
    pub async fn set_progress_tracker(&self, tracker: ProgressTracker) {
        let mut progress = self.progress_tracker.lock().await;
        *progress = Some(tracker);
    }

    /// Emit a progress event if a tracker is configured
    async fn emit_progress_event(&self, event: ProgressEvent) {
        if let Some(ref mut tracker) = self.progress_tracker.lock().await.as_mut() {
            if let Err(e) = tracker.emit_event(event) {
                warn!("Failed to emit progress event: {}", e);
            }
        }
    }

    /// Get a reference to the HTTP client (for testing)
    pub fn client(&self) -> &C {
        &self.client
    }

    /// Fetch a feature from an OCI registry.
    ///
    /// Equivalent to [`fetch_feature_pinned`](Self::fetch_feature_pinned) with
    /// no pin: resolution follows the reference's tag.
    #[instrument(level = "info", skip(self))]
    pub async fn fetch_feature(&self, feature_ref: &FeatureRef) -> Result<DownloadedFeature> {
        self.fetch_feature_pinned(feature_ref, None).await
    }

    /// Fetch a feature from an OCI registry, optionally PINNED to a manifest
    /// digest recorded in a lockfile's `integrity` field.
    ///
    /// When `pin` is `Some`, the manifest is requested BY DIGEST instead of by
    /// tag and the digest that comes back is re-checked against the pin. That
    /// ordering is the reference's, transcribed from the 0.87.0 bundle rather
    /// than inferred (`ji`: `let r = e.version; t && (r = t)`, then `aQ`:
    /// `if (r && C !== r) throw`), and it is what makes a lockfile a content
    /// pin rather than a checksum recorded after the fact: a Feature whose
    /// content no longer matches cannot be resolved AT ALL, so there is no
    /// window in which it is downloaded, installed, or written back (#571).
    #[instrument(level = "info", skip(self))]
    pub async fn fetch_feature_pinned(
        &self,
        feature_ref: &FeatureRef,
        pin: Option<&str>,
    ) -> Result<DownloadedFeature> {
        self.client.set_auth_lookup_kind(OciAuthLookupKind::Feature);
        let start_time = Instant::now();
        let event_id =
            crate::progress::EVENT_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // Emit fetch begin event
        self.emit_progress_event(ProgressEvent::OciFetchBegin {
            id: event_id,
            timestamp,
            registry: feature_ref.registry.clone(),
            repository: feature_ref.repository(),
            tag: feature_ref.tag().to_string(),
        })
        .await;

        info!("Fetching feature: {}", feature_ref.reference());

        let result = async {
            // Get the raw manifest body once, then derive both the typed
            // `Manifest` and its `sha256:`-prefixed digest from it (the
            // digest the reference CLI records in lockfile `resolved`/
            // `integrity` fields — see #264).
            // The reference's `fetchOCIManifestIfExists` answers "no manifest" for
            // ANY failure (a 404, an anonymous token refused for a repository that
            // does not exist, a network error), warns, and then fails the Feature
            // with "Could not resolve Feature" (#991). deacon appends the
            // registry's answer to that error.
            let manifest_data = self
                .fetch_manifest_bytes(feature_ref, pin)
                .await
                .map_err(|e| unresolvable_feature(feature_ref, &e))?;
            let manifest_digest =
                Self::manifest_digest(feature_ref, &manifest_data, pin).map_err(|e| match e {
                    crate::errors::DeaconError::Feature(f) => f,
                    _ => FeatureError::Oci {
                        message: format!("Manifest digest error: {}", e),
                    },
                })?;
            let manifest: Manifest =
                serde_json::from_slice(&manifest_data).map_err(|e| FeatureError::Parsing {
                    message: format!("Failed to parse manifest: {}", e),
                })?;
            debug!("Got manifest with {} layers", manifest.layers.len());

            // For now, assume single tar layer (as per requirements)
            if manifest.layers.is_empty() {
                return Err(FeatureError::Oci {
                    message: "No layers found in manifest".to_string(),
                });
            }

            let layer = &manifest.layers[0];
            debug!("Using layer: digest={}, size={}", layer.digest, layer.size);
            check_declared_layer_size(layer)?;

            // Check cache first
            let cache_key = self.get_cache_key(&layer.digest);
            let cached_dir = self.cache_dir.join(&cache_key);

            let is_cached = is_complete_cache_entry(&cached_dir, FEATURE_METADATA_FILE);
            if is_cached {
                info!("Found cached feature at: {}", cached_dir.display());
                let feature = self
                    .load_cached_feature(cached_dir, layer.digest.clone(), manifest_digest.clone())
                    .await
                    .map_err(|e| match e {
                        crate::errors::DeaconError::Feature(f) => f,
                        _ => FeatureError::Oci {
                            message: format!("Cache error: {}", e),
                        },
                    })?;
                return Ok((feature, is_cached));
            }

            // Download and extract the layer
            let layer_data = self
                .download_layer(feature_ref, &layer.digest)
                .await
                .map_err(|e| match e {
                    crate::errors::DeaconError::Feature(f) => f,
                    _ => FeatureError::Oci {
                        message: format!("Download error: {}", e),
                    },
                })?;
            let extracted_dir = self
                .extract_layer(layer_data, &cache_key, FEATURE_METADATA_FILE)
                .await
                .map_err(|e| match e {
                    crate::errors::DeaconError::Feature(f) => f,
                    _ => FeatureError::Oci {
                        message: format!("Extract error: {}", e),
                    },
                })?;

            // Parse metadata. parse_feature_metadata is sync and does file IO;
            // offload to spawn_blocking so we don't block the runtime.
            let metadata_path = extracted_dir.join(FEATURE_METADATA_FILE);
            let parse_path = metadata_path.clone();
            let metadata = tokio::task::spawn_blocking(move || parse_feature_metadata(&parse_path))
                .await
                .map_err(|e| FeatureError::Oci {
                    message: format!("parse_feature_metadata join error: {}", e),
                })?
                .map_err(|e| match e {
                    crate::errors::DeaconError::Feature(f) => f,
                    _ => FeatureError::Oci {
                        message: format!("Metadata parse error: {}", e),
                    },
                })?;

            // Validate metadata before use
            metadata.validate()?;

            info!("Successfully fetched feature: {}", metadata.id);
            Ok((
                DownloadedFeature {
                    path: extracted_dir,
                    metadata,
                    digest: layer.digest.clone(),
                    manifest_digest,
                },
                is_cached,
            ))
        }
        .await;

        // Emit fetch end event
        let end_timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let duration_ms = start_time.elapsed().as_millis() as u64;

        self.emit_progress_event(ProgressEvent::OciFetchEnd {
            id: event_id,
            timestamp: end_timestamp,
            registry: feature_ref.registry.clone(),
            repository: feature_ref.repository(),
            tag: feature_ref.tag().to_string(),
            duration_ms,
            success: result.is_ok(),
            cached: result.as_ref().map(|(_, cached)| *cached).unwrap_or(false),
        })
        .await;

        result.map(|(feature, _)| feature).map_err(Into::into)
    }

    /// Install a downloaded feature by executing its install script
    #[instrument(level = "info", skip(self))]
    pub async fn install_feature(&self, feature: &DownloadedFeature) -> Result<()> {
        info!("Installing feature: {}", feature.metadata.id);

        let install_script = feature.path.join("install.sh");
        if !install_script.exists() {
            info!("No install.sh script found, skipping installation");
            return Ok(());
        }

        // Set up environment variables
        let mut env_vars = HashMap::new();
        env_vars.insert("FEATURE_ID".to_string(), feature.metadata.id.clone());
        if let Some(version) = &feature.metadata.version {
            env_vars.insert("FEATURE_VERSION".to_string(), version.clone());
        }

        // Execute the install script
        self.execute_install_script(&install_script, &env_vars)
            .await?;

        info!("Feature installation completed: {}", feature.metadata.id);
        Ok(())
    }

    /// Fetch the raw manifest body for a feature, retrying on transient errors.
    ///
    /// Shared by [`Self::get_manifest`], [`Self::get_manifest_with_digest`], and
    /// [`Self::fetch_feature`] so the manifest is only downloaded once per call site.
    async fn fetch_manifest_bytes(
        &self,
        feature_ref: &FeatureRef,
        pin: Option<&str>,
    ) -> Result<Bytes> {
        // A lockfile pin REPLACES the tag in the manifest reference — it does
        // not merely get compared afterwards. See `fetch_feature_pinned`.
        let manifest_url = feature_ref.api_url(&format!(
            "manifests/{}",
            pin.unwrap_or_else(|| feature_ref.tag())
        ));

        debug!("Fetching manifest from: {}", manifest_url);

        let mut headers = HashMap::new();
        headers.insert(
            "Accept".to_string(),
            "application/vnd.oci.image.manifest.v1+json".to_string(),
        );

        // Retry the manifest download with exponential backoff
        let manifest_data = retry_async(
            &self.retry_config,
            || {
                let client = &self.client;
                let url = &manifest_url;
                let headers = headers.clone();
                async move {
                    client.get_with_headers(url, headers).await.map_err(|e| {
                        let error_msg = e.to_string();
                        if error_msg.contains("Authentication failed") {
                            FeatureError::Authentication {
                                message: format!("Failed to authenticate for manifest: {}", e),
                            }
                        } else {
                            FeatureError::Download {
                                message: format!("Failed to download manifest: {}", e),
                            }
                        }
                    })
                }
            },
            classify_network_error,
        )
        .await?;

        Ok(manifest_data)
    }

    /// Compute the `sha256:`-prefixed digest of a raw manifest body, verifying
    /// it against a digest-pinned reference (e.g. `feature@sha256:...`) or an
    /// explicit lockfile `pin` if either was requested.
    fn manifest_digest(
        feature_ref: &FeatureRef,
        manifest_data: &[u8],
        pin: Option<&str>,
    ) -> Result<String> {
        let mut hasher = Sha256::new();
        hasher.update(manifest_data);
        let digest_hex = crate::hex::lower_hex(hasher.finalize());

        // A registry that ignores the digest we asked for, or serves a
        // different body than the one it names, must not be believed. Both
        // pin spellings — the caller's `feature@sha256:...` and the lockfile's
        // `integrity` — are re-checked against what actually arrived.
        let expected = pin
            .or_else(|| Some(feature_ref.tag()))
            .and_then(|r| r.strip_prefix("sha256:"));
        if let Some(expected_hex) = expected {
            if !digest_hex.eq_ignore_ascii_case(expected_hex) {
                let context = match pin {
                    Some(_) => format!(
                        "manifest for {} pinned by the lockfile's `integrity`",
                        feature_ref.reference()
                    ),
                    None => format!("manifest for {}", feature_ref.reference()),
                };
                return Err(FeatureError::IntegrityMismatch {
                    context,
                    expected: format!("sha256:{}", expected_hex),
                    actual: format!("sha256:{}", digest_hex),
                }
                .into());
            }
        }

        Ok(format!("sha256:{}", digest_hex))
    }

    /// Get the OCI manifest for a feature
    pub async fn get_manifest(&self, feature_ref: &FeatureRef) -> Result<Manifest> {
        let manifest_data = self.fetch_manifest_bytes(feature_ref, None).await?;

        let manifest: Manifest =
            serde_json::from_slice(&manifest_data).map_err(|e| FeatureError::Parsing {
                message: format!("Failed to parse manifest: {}", e),
            })?;

        Ok(manifest)
    }

    /// Get the OCI manifest for a feature with SHA256 digest of the raw body
    ///
    /// Returns both the parsed manifest JSON and the SHA256 hex digest of the raw manifest body.
    /// This is useful for computing canonical IDs and verifying manifest integrity.
    pub async fn get_manifest_with_digest(
        &self,
        feature_ref: &FeatureRef,
    ) -> Result<(serde_json::Value, String)> {
        let manifest_data = self.fetch_manifest_bytes(feature_ref, None).await?;

        // Historically this method returned the bare hex digest (no `sha256:`
        // prefix); preserve that for existing callers computing canonical IDs.
        let digest_with_prefix = Self::manifest_digest(feature_ref, &manifest_data, None)?;
        let digest = digest_with_prefix
            .strip_prefix("sha256:")
            .unwrap_or(&digest_with_prefix)
            .to_string();

        // Parse the manifest JSON
        let manifest: serde_json::Value =
            serde_json::from_slice(&manifest_data).map_err(|e| FeatureError::Parsing {
                message: format!("Failed to parse manifest: {}", e),
            })?;

        debug!("Manifest fetched with digest: {}", digest);
        Ok((manifest, digest))
    }

    /// Fetch a template from an OCI registry  
    #[instrument(level = "info", skip(self))]
    pub async fn fetch_template(&self, template_ref: &TemplateRef) -> Result<DownloadedTemplate> {
        self.client
            .set_auth_lookup_kind(OciAuthLookupKind::Template);
        info!("Fetching template: {}", template_ref.reference());

        // Get the manifest
        let manifest = self.get_manifest_template(template_ref).await?;
        debug!("Got manifest with {} layers", manifest.layers.len());

        // For now, assume single tar layer (as per requirements)
        if manifest.layers.is_empty() {
            return Err(FeatureError::Oci {
                message: "No layers found in manifest".to_string(),
            }
            .into());
        }

        let layer = &manifest.layers[0];
        debug!("Using layer: digest={}, size={}", layer.digest, layer.size);
        check_declared_layer_size(layer)?;

        // Check cache first. A template entry is laid out as `<key>/template/` (the
        // extracted tree) beside `<key>/ownership.json` (the owners its archive records,
        // #969), under a key of its own so an entry an older deacon wrote — a bare tree
        // with no owners — is never mistaken for one.
        let cache_key = self.get_cache_key(&format!("{}{TEMPLATE_CACHE_KEY_SUFFIX}", layer.digest));
        let cached_dir = self.cache_dir.join(&cache_key);

        if is_complete_cache_entry(&cached_dir, TEMPLATE_CACHE_MARKER) {
            info!("Found cached template at: {}", cached_dir.display());
            return self
                .load_cached_template(cached_dir, layer.digest.clone())
                .await;
        }

        // Download and extract the layer
        let layer_data = self
            .download_layer_template(template_ref, &layer.digest)
            .await?;
        let extracted_dir = self
            .extract_layer_with(
                layer_data,
                &cache_key,
                TEMPLATE_CACHE_MARKER,
                unpack_template_layer,
            )
            .await?;

        let downloaded = self
            .load_cached_template(extracted_dir, layer.digest.clone())
            .await?;
        info!("Successfully fetched template: {}", downloaded.metadata.id);
        Ok(downloaded)
    }

    /// Get the OCI manifest for a template
    async fn get_manifest_template(&self, template_ref: &TemplateRef) -> Result<Manifest> {
        let manifest_url = template_ref.api_url(&format!("manifests/{}", template_ref.tag()));

        debug!("Fetching manifest from: {}", manifest_url);

        let mut headers = HashMap::new();
        headers.insert(
            "Accept".to_string(),
            "application/vnd.oci.image.manifest.v1+json".to_string(),
        );

        // Retry the manifest download with exponential backoff
        let manifest_data = retry_async(
            &self.retry_config,
            || {
                let client = &self.client;
                let url = &manifest_url;
                let headers = headers.clone();
                async move {
                    client.get_with_headers(url, headers).await.map_err(|e| {
                        let error_msg = e.to_string();
                        if error_msg.contains("Authentication failed") {
                            FeatureError::Authentication {
                                message: format!("Failed to authenticate for manifest: {}", e),
                            }
                        } else {
                            FeatureError::Download {
                                message: format!("Failed to download manifest: {}", e),
                            }
                        }
                    })
                }
            },
            classify_network_error,
        )
        .await?;

        let manifest: Manifest =
            serde_json::from_slice(&manifest_data).map_err(|e| FeatureError::Parsing {
                message: format!("Failed to parse manifest: {}", e),
            })?;

        Ok(manifest)
    }

    /// Download a layer blob for templates
    async fn download_layer_template(
        &self,
        template_ref: &TemplateRef,
        digest: &str,
    ) -> Result<Bytes> {
        let blob_url = template_ref.api_url(&format!("blobs/{}", digest));

        debug!("Downloading layer from: {}", blob_url);

        // Retry the layer download with exponential backoff
        let layer_data = retry_async(
            &self.retry_config,
            || {
                let client = &self.client;
                let url = &blob_url;
                async move {
                    client.get(url).await.map_err(|e| {
                        let error_msg = e.to_string();
                        if error_msg.contains("Authentication failed") {
                            FeatureError::Authentication {
                                message: format!("Failed to authenticate for layer: {}", e),
                            }
                        } else {
                            FeatureError::Download {
                                message: format!("Failed to download layer: {}", e),
                            }
                        }
                    })
                }
            },
            classify_network_error,
        )
        .await?;

        // Verify the downloaded blob hashes to the manifest's declared digest
        // before extraction (see download_layer for rationale).
        verify_content_digest(&layer_data, digest, &format!("layer blob {}", blob_url))?;

        Ok(layer_data)
    }

    /// Load a cached template entry: `<entry>/template/` and `<entry>/ownership.json`.
    async fn load_cached_template(
        &self,
        cached_dir: PathBuf,
        digest: String,
    ) -> Result<DownloadedTemplate> {
        let template_dir = cached_dir.join(TEMPLATE_TREE_DIR);
        let metadata_path = template_dir.join(TEMPLATE_METADATA_FILE);
        let ownership_path = cached_dir.join(TEMPLATE_OWNERSHIP_FILE);
        tokio::task::spawn_blocking(move || -> Result<DownloadedTemplate> {
            let metadata = crate::templates::parse_template_metadata(&metadata_path)?;
            let raw = std::fs::read(&ownership_path).map_err(|e| FeatureError::Extraction {
                message: format!("Failed to read {}: {e}", ownership_path.display()),
            })?;
            let ownership = serde_json::from_slice(&raw).map_err(|e| FeatureError::Extraction {
                message: format!("Failed to parse {}: {e}", ownership_path.display()),
            })?;
            Ok(DownloadedTemplate {
                path: template_dir,
                metadata,
                digest,
                ownership,
            })
        })
        .await
        .map_err(|e| FeatureError::Extraction {
            message: format!("load_cached_template join error: {e}"),
        })?
    }

    /// Download a layer blob
    async fn download_layer(&self, feature_ref: &FeatureRef, digest: &str) -> Result<Bytes> {
        let blob_url = feature_ref.api_url(&format!("blobs/{}", digest));

        debug!("Downloading layer from: {}", blob_url);

        // Retry the layer download with exponential backoff
        let layer_data = retry_async(
            &self.retry_config,
            || {
                let client = &self.client;
                let url = &blob_url;
                async move {
                    client.get(url).await.map_err(|e| {
                        let error_msg = e.to_string();
                        if error_msg.contains("Authentication failed") {
                            FeatureError::Authentication {
                                message: format!("Failed to authenticate for layer: {}", e),
                            }
                        } else {
                            FeatureError::Download {
                                message: format!("Failed to download layer: {}", e),
                            }
                        }
                    })
                }
            },
            classify_network_error,
        )
        .await?;

        // Verify the downloaded blob hashes to the digest declared in the
        // manifest before we extract and execute its contents. The registry is
        // not trusted to return correct bytes for a digest-addressed URL.
        verify_content_digest(&layer_data, digest, &format!("layer blob {}", blob_url))?;

        Ok(layer_data)
    }

    /// Extract a tar layer into the cache and PUBLISH it atomically.
    ///
    /// The cache directory is shared by every concurrent `deacon` on the host —
    /// CI matrices, monorepo scripts and the parity lanes all run several
    /// invocations that resolve the same Feature at once. Unpacking straight
    /// into `cache_dir/<key>` made the half-populated directory observable, and
    /// both observations are real failures seen in the wild (#560):
    ///
    /// * a READER found `cache_dir/<key>` already present (the writer had done
    ///   its `create_dir_all`) and reported
    ///   `Feature metadata file not found: …/devcontainer-feature.json`;
    /// * two WRITERS both missed the cache and unpacked into the same directory,
    ///   colliding with `Failed to extract tar archive: failed to unpack …`.
    ///
    /// So we extract into a unique sibling temp directory and `rename` it into
    /// place. `rename(2)` is atomic, and the temp directory lives under
    /// `cache_dir` so the rename never crosses a filesystem. The destination is
    /// therefore only ever ABSENT or COMPLETE — never partial — which is the
    /// same publish-by-rename discipline `cache/disk.rs::save_index` uses for
    /// the disk-cache index.
    ///
    /// `marker` is the metadata file that makes an entry complete
    /// (`devcontainer-feature.json` / `devcontainer-template.json`); it is what
    /// distinguishes "a sibling published first" from "a stale partial entry an
    /// older version left behind".
    ///
    /// `tar::Archive::unpack` is synchronous and the `tar` crate has no async
    /// equivalent, so the whole create + unpack + publish block is offloaded to
    /// spawn_blocking instead of blocking the runtime threadpool.
    async fn extract_layer(
        &self,
        layer_data: Bytes,
        cache_key: &str,
        marker: &str,
    ) -> Result<PathBuf> {
        self.extract_layer_with(layer_data, cache_key, marker, unpack_oci_layer)
            .await
    }

    /// [`Self::extract_layer`] with the step that fills the staging directory supplied:
    /// `populate(layer, staging)` must leave `marker` in place on success.
    async fn extract_layer_with(
        &self,
        layer_data: Bytes,
        cache_key: &str,
        marker: &str,
        populate: fn(&[u8], &Path) -> Result<()>,
    ) -> Result<PathBuf> {
        let extraction_dir = self.cache_dir.join(cache_key);
        let cache_dir = self.cache_dir.clone();
        let dest = extraction_dir.clone();
        let marker = marker.to_string();

        debug!("Extracting layer to: {}", extraction_dir.display());

        tokio::task::spawn_blocking(move || -> Result<()> {
            std::fs::create_dir_all(&cache_dir).map_err(|e| FeatureError::Extraction {
                message: format!("Failed to create cache directory: {}", e),
            })?;

            // A name no concurrent extraction can pick: process id, a
            // process-local counter, and the nanosecond clock. The `.` prefix
            // keeps it out of the cache-key namespace (keys are 16 hex chars).
            let staging = cache_dir.join(format!(
                ".staging-{}-{}-{}",
                std::process::id(),
                EXTRACTION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
            ));

            let unpack = populate(&layer_data, &staging);

            if let Err(e) = unpack {
                // Publish nothing on a failed extraction: the destination must
                // never come into existence holding a truncated tree.
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }

            let published = publish_cache_entry(&staging, &dest, &marker, &cache_dir);
            if published.is_err() {
                let _ = std::fs::remove_dir_all(&staging);
            }
            published
        })
        .await
        .map_err(|e| FeatureError::Extraction {
            message: format!("extract_layer join error: {}", e),
        })??;

        Ok(extraction_dir)
    }

    /// Load a cached feature
    async fn load_cached_feature(
        &self,
        cached_dir: PathBuf,
        digest: String,
        manifest_digest: String,
    ) -> Result<DownloadedFeature> {
        let metadata_path = cached_dir.join(FEATURE_METADATA_FILE);
        // parse_feature_metadata is sync and does file IO; offload to spawn_blocking
        // so we don't block the runtime.
        let parse_path = metadata_path.clone();
        let metadata = tokio::task::spawn_blocking(move || parse_feature_metadata(&parse_path))
            .await
            .map_err(|e| FeatureError::Oci {
                message: format!("parse_feature_metadata join error: {}", e),
            })??;

        // Validate metadata before use
        metadata.validate()?;

        Ok(DownloadedFeature {
            path: cached_dir,
            metadata,
            digest,
            manifest_digest,
        })
    }

    /// Parse the Link header to extract the next URL for pagination
    /// Link headers typically look like: `<url>; rel="next"`
    fn parse_next_link_from_headers(headers: &HashMap<String, String>) -> Option<String> {
        let link_header = headers.get("Link").or_else(|| headers.get("link"))?;

        // Parse Link header format: <url>; rel="next", <url>; rel="last"
        for link_part in link_header.split(',') {
            let link_part = link_part.trim();

            // Check if this part contains rel="next"
            if link_part.contains("rel=\"next\"") {
                // Extract the URL from <url>
                if let Some(start) = link_part.find('<') {
                    if let Some(end) = link_part.find('>') {
                        if start < end {
                            let url = &link_part[start + 1..end];
                            return Some(url.to_string());
                        }
                    }
                }
            }
        }

        None
    }

    /// Generate a cache key from a digest
    fn get_cache_key(&self, digest: &str) -> String {
        // Use a shortened version of the digest as cache key
        let mut hasher = Sha256::new();
        hasher.update(digest.as_bytes());
        let hash = hasher.finalize();
        crate::hex::lower_hex(hash)[..16].to_string()
    }

    /// Execute the install script with environment variables
    async fn execute_install_script(
        &self,
        script_path: &Path,
        env_vars: &HashMap<String, String>,
    ) -> Result<()> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::process::Command;

        debug!("Executing install script: {}", script_path.display());

        let mut command = Command::new("bash");
        command.arg(script_path);

        // Set environment variables. Log only key names — values can contain user-supplied
        // secrets (e.g. tokens piped through feature options). The redaction layer is a
        // safety net but defense-in-depth means we never emit values here in the first
        // place.
        for (key, value) in env_vars {
            command.env(key, value);
            debug!("Set environment variable: {}", key);
        }

        // Capture stdout and stderr for streaming
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());

        // Spawn the child process
        let mut child = command.spawn().map_err(|e| FeatureError::Installation {
            message: format!("Failed to execute install script: {}", e),
        })?;

        // Get stdout and stderr handles
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| FeatureError::Installation {
                message: "Failed to capture stdout".to_string(),
            })?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| FeatureError::Installation {
                message: "Failed to capture stderr".to_string(),
            })?;

        // Stream stdout asynchronously
        let stdout_handle = tokio::spawn(async move {
            let reader = BufReader::new(stdout);
            let mut lines = reader.lines();
            while let Ok(Some(line)) = lines.next_line().await {
                info!("[install] stdout: {}", line);
            }
        });

        // Stream stderr asynchronously
        let stderr_handle = tokio::spawn(async move {
            let reader = BufReader::new(stderr);
            let mut lines = reader.lines();
            while let Ok(Some(line)) = lines.next_line().await {
                warn!("[install] stderr: {}", line);
            }
        });

        // Wait for the process to complete
        let status = child.wait().await.map_err(|e| FeatureError::Installation {
            message: format!("Failed to wait for install script: {}", e),
        })?;

        // Wait for output streaming tasks to complete
        let _ = tokio::try_join!(stdout_handle, stderr_handle);

        // Check exit status
        if !status.success() {
            return Err(FeatureError::Installation {
                message: format!(
                    "Install script failed with exit code: {}",
                    status.code().unwrap_or(-1)
                ),
            }
            .into());
        }

        debug!("Install script completed successfully");
        Ok(())
    }

    /// List tags for a repository with Link header pagination
    /// Implements OCI Distribution Spec `/v2/<name>/tags/list` endpoint
    /// Enforces: max 10 pages, max 1000 tags total
    #[instrument(level = "info", skip(self))]
    pub async fn list_tags(&self, feature_ref: &FeatureRef) -> Result<Vec<String>> {
        const MAX_PAGES: usize = 10;
        const MAX_TAGS: usize = 1000;

        let initial_url = feature_ref.api_url("tags/list");

        debug!("Fetching tags from: {}", initial_url);

        let mut headers = HashMap::new();
        headers.insert("Accept".to_string(), "application/json".to_string());

        let mut all_tags: Vec<String> = Vec::new();
        let mut page_count = 0;
        let mut current_url = initial_url.clone();

        loop {
            // Check if we've reached page limit
            if page_count >= MAX_PAGES {
                debug!("Reached maximum page limit ({} pages)", MAX_PAGES);
                break;
            }

            // Fetch current page
            let response = retry_async(
                &self.retry_config,
                || {
                    let client = &self.client;
                    let url = &current_url;
                    let headers = headers.clone();
                    async move {
                        client
                            .get_with_headers_and_response(url, headers)
                            .await
                            .map_err(|e| {
                                let error_msg = e.to_string();
                                if error_msg.contains("Authentication failed") {
                                    FeatureError::Authentication {
                                        message: format!(
                                            "Failed to authenticate for tags list: {}",
                                            e
                                        ),
                                    }
                                } else {
                                    FeatureError::Download {
                                        message: format!("Failed to download tags list: {}", e),
                                    }
                                }
                            })
                    }
                },
                classify_network_error,
            )
            .await?;

            // Parse tags from response
            let tag_list: TagList =
                serde_json::from_slice(&response.body).map_err(|e| FeatureError::Parsing {
                    message: format!("Failed to parse tags list: {}", e),
                })?;

            // Add tags to collection, but check for limit
            for tag in tag_list.tags {
                if all_tags.len() >= MAX_TAGS {
                    debug!("Reached maximum tag limit ({})", MAX_TAGS);
                    break;
                }
                all_tags.push(tag);
            }

            page_count += 1;

            // Check for Link header to get next page URL
            match Self::parse_next_link_from_headers(&response.headers) {
                Some(next_url) => {
                    debug!(
                        "Found next page link (page {}), fetching: {}",
                        page_count, next_url
                    );
                    current_url = next_url;
                }
                None => {
                    debug!(
                        "No more pages available (pagination ended at page {})",
                        page_count
                    );
                    break;
                }
            }

            // Stop if we've already hit the tag limit
            if all_tags.len() >= MAX_TAGS {
                break;
            }
        }

        // Remove duplicates while preserving insertion order
        let mut seen = std::collections::HashSet::new();
        all_tags.retain(|tag| seen.insert(tag.clone()));

        debug!(
            "Successfully fetched {} tags across {} pages",
            all_tags.len(),
            page_count
        );

        Ok(all_tags)
    }

    /// Get the OCI manifest for a feature by digest
    /// Allows fetching specific manifest versions using their digest
    #[instrument(level = "info", skip(self))]
    pub async fn get_manifest_by_digest(
        &self,
        feature_ref: &FeatureRef,
        digest: &str,
    ) -> Result<Manifest> {
        let manifest_url = feature_ref.api_url(&format!("manifests/{}", digest));

        debug!("Fetching manifest by digest from: {}", manifest_url);

        let mut headers = HashMap::new();
        headers.insert(
            "Accept".to_string(),
            "application/vnd.oci.image.manifest.v1+json".to_string(),
        );

        // Retry the manifest download with exponential backoff
        let manifest_data = retry_async(
            &self.retry_config,
            || {
                let client = &self.client;
                let url = &manifest_url;
                let headers = headers.clone();
                async move {
                    client.get_with_headers(url, headers).await.map_err(|e| {
                        let error_msg = e.to_string();
                        if error_msg.contains("Authentication failed") {
                            FeatureError::Authentication {
                                message: format!("Failed to authenticate for manifest: {}", e),
                            }
                        } else {
                            FeatureError::Download {
                                message: format!("Failed to download manifest: {}", e),
                            }
                        }
                    })
                }
            },
            classify_network_error,
        )
        .await?;

        let manifest: Manifest =
            serde_json::from_slice(&manifest_data).map_err(|e| FeatureError::Parsing {
                message: format!("Failed to parse manifest: {}", e),
            })?;

        Ok(manifest)
    }
}

/// Per-request timeout for feature manifest/blob fetches during configuration
/// resolution, per spec FR-023 ("30-second timeout for HTTPS feature downloads
/// with a single retry on transient network errors").
///
/// This bounds the *total* request; the connect phase is separately bounded by
/// [`ReqwestClient`]'s connect timeout, so an unreachable registry still fails
/// fast instead of burning the full budget. Only a registry that accepts the
/// connection and then responds slowly consumes it.
///
/// Do not tighten this to "make config resolution feel fast". A budget shorter
/// than a real registry round-trip turns ordinary registry latency into a hard
/// failure — a 2s cap here made `read-configuration` fail against `ghcr.io`
/// where the reference CLI (which sets no timeout at all) succeeded (#525).
pub const FEATURE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Retry policy for feature fetches during configuration resolution, per spec
/// FR-023: exactly one retry on a transient network error, with a small
/// jittered backoff. The reference CLI performs no transient retry at all, so a
/// single retry is strictly more forgiving while keeping the worst case bounded
/// at two attempts.
pub fn feature_fetch_retry_config() -> RetryConfig {
    RetryConfig::new(
        1,                                        // one retry after the initial attempt
        std::time::Duration::from_millis(100),    // base backoff
        std::time::Duration::from_secs(1),        // backoff cap
        crate::retry::JitterStrategy::FullJitter, // spread concurrent retries
    )
}

/// Convenience function to create a default feature fetcher
pub fn default_fetcher() -> Result<FeatureFetcher<ReqwestClient>> {
    let client = ReqwestClient::new()
        .map_err(|e| FeatureError::Authentication {
            message: format!("Failed to create HTTP client: {}", e),
        })?
        .with_auth_diagnostics(OciAuthDiagnostics::invocation());
    FeatureFetcher::new(client)
}

/// A default fetcher that downloads and extracts into `cache_dir` instead of the
/// persistent Features cache — `templates apply --tmp-dir` (#899).
///
/// Entries are still keyed by layer digest under `cache_dir` and published atomically, so a
/// directory reused across runs can only ever serve the content its key names.
pub fn default_fetcher_with_cache_dir(cache_dir: PathBuf) -> Result<FeatureFetcher<ReqwestClient>> {
    let client = ReqwestClient::new()
        .map_err(|e| FeatureError::Authentication {
            message: format!("Failed to create HTTP client: {}", e),
        })?
        .with_auth_diagnostics(OciAuthDiagnostics::invocation());
    Ok(FeatureFetcher::with_cache_dir(client, cache_dir))
}

/// Create a feature fetcher with custom timeout and retry configuration
///
/// Prefer [`FEATURE_FETCH_TIMEOUT`] + [`feature_fetch_retry_config`] for
/// configuration-resolution paths; they encode the FR-023 policy. Pass a custom
/// bound only when a caller genuinely needs a different one.
///
/// # Arguments
/// * `timeout` - Total timeout for each HTTP request
/// * `retry_config` - Retry configuration (max attempts, backoff delays)
///
/// # Examples
/// ```
/// use deacon_core::oci::{
///     FEATURE_FETCH_TIMEOUT, default_fetcher_with_config, feature_fetch_retry_config,
/// };
///
/// // The FR-023 policy: 30s per request, a single retry on transient errors.
/// let fetcher = default_fetcher_with_config(
///     Some(FEATURE_FETCH_TIMEOUT),
///     feature_fetch_retry_config(),
/// );
/// ```
pub fn default_fetcher_with_config(
    timeout: Option<std::time::Duration>,
    retry_config: RetryConfig,
) -> Result<FeatureFetcher<ReqwestClient>> {
    let client = ReqwestClient::with_timeout(timeout)
        .map_err(|e| FeatureError::Authentication {
            message: format!("Failed to create HTTP client with timeout: {}", e),
        })?
        .with_auth_diagnostics(OciAuthDiagnostics::invocation());

    let cache_dir = get_features_cache_dir()?;
    Ok(FeatureFetcher::with_retry_config(
        client,
        cache_dir,
        retry_config,
    ))
}

/// Regression coverage for the shared feature cache (#560).
///
/// The cache directory is shared by every concurrent `deacon` on a host. Before
/// the atomic publish, an extraction wrote straight into `cache_dir/<key>` and
/// two failure modes were observable there — both reproduced from `main` before
/// the fix, and both asserted here without any sleeping or timing.
#[cfg(test)]
mod cache_publish_tests {
    use super::*;
    use crate::oci::client::MockHttpClient;
    use tempfile::TempDir;

    const REGISTRY: &str = "registry.test";
    const NAMESPACE: &str = "acme";
    const NAME: &str = "demo";

    fn feature_ref() -> FeatureRef {
        FeatureRef::new(
            REGISTRY.to_string(),
            NAMESPACE.to_string(),
            NAME.to_string(),
            Some("1.0.0".to_string()),
        )
    }

    /// A layer tar holding a valid `devcontainer-feature.json`, padded so a
    /// concurrent racer has a realistic unpack window to fall into.
    fn feature_layer_tar() -> Vec<u8> {
        let metadata = br#"{"id":"demo","version":"1.0.0","name":"Demo"}"#;
        let mut builder = tar::Builder::new(Vec::new());

        // Padding first, metadata LAST. Real Feature tarballs order their
        // entries arbitrarily, and this is the worst case: under an in-place
        // extraction the destination directory exists for the whole unpack
        // while the file that makes it usable arrives at the very end. That is
        // the window a concurrent reader fell into, so the fixture opens it as
        // wide as the format allows rather than relying on a lucky schedule.
        let filler = vec![b'x'; 4096];
        for i in 0..400 {
            let mut h = tar::Header::new_gnu();
            h.set_size(filler.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            builder
                .append_data(&mut h, format!("pad/{i}.bin"), &filler[..])
                .expect("append filler");
        }

        let mut header = tar::Header::new_gnu();
        header.set_size(metadata.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, FEATURE_METADATA_FILE, &metadata[..])
            .expect("append metadata");
        builder.into_inner().expect("finish tar")
    }

    fn sha256_digest(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("sha256:{}", crate::hex::lower_hex(hasher.finalize()))
    }

    /// Wire a mock registry serving `layer` for the feature above, and return it
    /// alongside the cache key the fetcher will derive for that layer.
    async fn mock_registry(layer: Vec<u8>) -> (MockHttpClient, String) {
        let digest = sha256_digest(&layer);
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "layers": [{
                "mediaType": "application/vnd.devcontainers.layer.v1+tar",
                "size": layer.len(),
                "digest": digest,
            }],
        })
        .to_string();

        let client = MockHttpClient::new();
        client
            .add_response(
                format!(
                    "https://{}/v2/{}/{}/manifests/1.0.0",
                    REGISTRY, NAMESPACE, NAME
                ),
                Bytes::from(manifest),
            )
            .await;
        client
            .add_response(
                format!(
                    "https://{}/v2/{}/{}/blobs/{}",
                    REGISTRY, NAMESPACE, NAME, digest
                ),
                Bytes::from(layer),
            )
            .await;

        // Mirrors `FeatureFetcher::get_cache_key`.
        let mut hasher = Sha256::new();
        hasher.update(digest.as_bytes());
        let cache_key = crate::hex::lower_hex(hasher.finalize())[..16].to_string();
        (client, cache_key)
    }

    /// The CI symptom, deterministically.
    ///
    /// An empty `cache_dir/<key>` is EXACTLY the state a mid-unpack writer used
    /// to leave behind between its `create_dir_all` and the metadata file
    /// landing. A reader that treated the bare directory as a cache hit reported
    /// `Feature metadata file not found: …/devcontainer-feature.json` — the
    /// error that turned `Test (Podman)` red. A cache hit is now the metadata
    /// file, so the entry is re-fetched and published instead.
    #[tokio::test]
    async fn a_partial_cache_entry_is_not_a_cache_hit() {
        let cache = TempDir::new().unwrap();
        let (client, cache_key) = mock_registry(feature_layer_tar()).await;

        std::fs::create_dir_all(cache.path().join(&cache_key)).unwrap();

        let fetcher = FeatureFetcher::with_cache_dir(client, cache.path().to_path_buf());
        let feature = fetcher
            .fetch_feature(&feature_ref())
            .await
            .expect("a partial cache entry must be re-fetched, not read");

        assert_eq!(feature.metadata.id, "demo");
        assert!(
            cache
                .path()
                .join(&cache_key)
                .join(FEATURE_METADATA_FILE)
                .exists(),
            "the re-fetch must leave a complete entry behind"
        );
    }

    /// The atomic-publish invariant: the destination is only ever ABSENT or
    /// COMPLETE. A layer that fails to unpack must publish nothing at all —
    /// under the old in-place extraction it left the truncated tree at the
    /// destination, which is the state the previous test shows is poison.
    #[tokio::test]
    async fn a_failed_extraction_publishes_nothing() {
        let cache = TempDir::new().unwrap();
        // A valid tar header followed by a truncated body: digest verification
        // passes (the mock declares this blob's real digest) and `unpack` then
        // fails partway, which is the case that matters.
        let mut truncated = feature_layer_tar();
        truncated.truncate(600);
        let (client, cache_key) = mock_registry(truncated).await;

        let fetcher = FeatureFetcher::with_cache_dir(client, cache.path().to_path_buf());
        let err = fetcher
            .fetch_feature(&feature_ref())
            .await
            .expect_err("a truncated layer must not extract");
        assert!(
            format!("{}", err).contains("tar archive") || format!("{:?}", err).contains("tar"),
            "expected an extraction error, got: {:?}",
            err
        );

        assert!(
            !cache.path().join(&cache_key).exists(),
            "a failed extraction must publish nothing, but {} exists",
            cache_key
        );
        assert!(
            std::fs::read_dir(cache.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .all(|e| !e.file_name().to_string_lossy().starts_with(".staging-")),
            "the staging directory must be cleaned up on failure"
        );
    }

    /// The shape of the CI failure itself: many resolvers, one cold cache, one
    /// feature. Every racer must succeed and see the same metadata — the losers
    /// of the publish race included.
    ///
    /// This is a sensitive GUARD, not the proof. It cannot be made to fail on
    /// demand, because catching the old defect needs a reader to land inside
    /// another task's unpack; with the widened window above it failed on 4 of 6
    /// pre-fix runs. It never flakes in the other direction — post-fix the
    /// outcome does not depend on the interleaving at all — so the deterministic
    /// evidence lives in the two tests above and this one covers the whole path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_fetches_of_one_feature_all_succeed() {
        const RACERS: usize = 12;

        let cache = TempDir::new().unwrap();
        let (client, cache_key) = mock_registry(feature_layer_tar()).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(RACERS));

        let mut set = tokio::task::JoinSet::new();
        for _ in 0..RACERS {
            let fetcher =
                FeatureFetcher::with_cache_dir(client.clone(), cache.path().to_path_buf());
            let barrier = Arc::clone(&barrier);
            set.spawn(async move {
                barrier.wait().await;
                fetcher
                    .fetch_feature(&feature_ref())
                    .await
                    .map(|f| f.metadata.id)
            });
        }

        let mut ids = Vec::new();
        while let Some(joined) = set.join_next().await {
            ids.push(
                joined
                    .expect("task panicked")
                    .expect("every racer must succeed"),
            );
        }
        assert_eq!(ids.len(), RACERS);
        assert!(ids.iter().all(|id| id == "demo"));

        // Exactly one published entry, and no staging or discarded leftovers.
        let entries: Vec<String> = std::fs::read_dir(cache.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![cache_key], "cache should hold one entry");
    }

    /// `publish_cache_entry`'s benign race: a sibling got there first, so our
    /// copy is dropped and the winner's entry stands.
    #[test]
    fn publishing_over_a_complete_entry_keeps_the_winner() {
        let cache = TempDir::new().unwrap();
        let (staging, dest) = (cache.path().join(".staging-x"), cache.path().join("key"));
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join(FEATURE_METADATA_FILE), b"ours").unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join(FEATURE_METADATA_FILE), b"winner").unwrap();

        publish_cache_entry(&staging, &dest, FEATURE_METADATA_FILE, cache.path()).unwrap();

        assert!(!staging.exists(), "our staging copy must be cleaned up");
        assert_eq!(
            std::fs::read(dest.join(FEATURE_METADATA_FILE)).unwrap(),
            b"winner",
            "the entry that published first must survive"
        );
    }

    /// A non-empty but INCOMPLETE destination can only be a leftover from an
    /// interrupted run or a pre-fix deacon. It is replaced, not read.
    #[test]
    fn publishing_over_an_incomplete_entry_replaces_it() {
        let cache = TempDir::new().unwrap();
        let (staging, dest) = (cache.path().join(".staging-y"), cache.path().join("key"));
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join(FEATURE_METADATA_FILE), b"ours").unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("half-written.sh"), b"stale").unwrap();

        publish_cache_entry(&staging, &dest, FEATURE_METADATA_FILE, cache.path()).unwrap();

        assert_eq!(
            std::fs::read(dest.join(FEATURE_METADATA_FILE)).unwrap(),
            b"ours"
        );
        assert!(
            !dest.join("half-written.sh").exists(),
            "the stale tree must be gone, not merged with ours"
        );
    }

    /// A `..` entry and an absolute or escaping symlink target must fail the
    /// extract and must not write outside the staging directory. A normal file
    /// and a relative symlink that stays inside the archive still extract.
    #[test]
    fn oci_layer_rejects_path_traversal() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("stage");
        let outside = tmp.path().join("escaped.txt");

        let hostile = ustar_file("../escaped.txt", b"pwned");
        let err = unpack_oci_layer(&hostile, &dest).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("escapes"), "{msg}");
        assert!(
            !outside.exists(),
            "parent-dir entry wrote outside the staging directory"
        );

        let safe = ustar_file("ok.txt", b"fine");
        unpack_oci_layer(&safe, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join("ok.txt")).unwrap(), b"fine");

        let relative = ustar_symlink("tool", "./bin/helper");
        let rel_dest = tmp.path().join("stage-rel");
        unpack_oci_layer(&relative, &rel_dest).unwrap();
        assert_eq!(
            std::fs::read_link(rel_dest.join("tool")).unwrap(),
            std::path::Path::new("./bin/helper"),
            "a relative symlink that stays inside the archive must be kept"
        );

        // `lib/tool -> ../bin/tool` normalizes to `bin/tool` inside the archive.
        let nested = ustar_symlink("lib/tool", "../bin/tool");
        let nested_dest = tmp.path().join("stage-nested");
        unpack_oci_layer(&nested, &nested_dest).unwrap();
        assert_eq!(
            std::fs::read_link(nested_dest.join("lib/tool")).unwrap(),
            std::path::Path::new("../bin/tool")
        );

        let link = ustar_symlink("tool", "/etc/passwd");
        let err = unpack_oci_layer(&link, &tmp.path().join("stage-link")).unwrap_err();
        assert!(err.to_string().contains("escapes"), "{err}");
        assert!(!tmp.path().join("etc").exists());

        let climb = ustar_symlink("tool", "../escaped.txt");
        let err = unpack_oci_layer(&climb, &tmp.path().join("stage-climb")).unwrap_err();
        assert!(err.to_string().contains("escapes"), "{err}");
        assert!(!outside.exists(), "symlink .. wrote outside staging");

        let deep = ustar_symlink("sub/link", "../../escaped.txt");
        let err = unpack_oci_layer(&deep, &tmp.path().join("stage-deep")).unwrap_err();
        assert!(err.to_string().contains("escapes"), "{err}");
        assert!(!outside.exists());
    }

    /// A read-only directory header listed before the file inside it must not
    /// block extraction. `tar::Archive::unpack` defers directory modes for this
    /// reason; applying `0555` immediately makes the file create fail for a
    /// user that honors the directory write bit. The empty child directory is
    /// listed after its parent so the final pass has to apply children first.
    #[cfg(unix)]
    #[test]
    fn oci_layer_unpacks_file_inside_readonly_directory_listed_first() {
        use std::os::unix::fs::PermissionsExt;

        let probe = TempDir::new().unwrap();
        let probe_dir = probe.path().join("ro");
        std::fs::create_dir(&probe_dir).unwrap();
        let mut probe_perms = std::fs::metadata(&probe_dir).unwrap().permissions();
        probe_perms.set_mode(0o555);
        std::fs::set_permissions(&probe_dir, probe_perms).unwrap();
        let honors_write_bit = std::fs::File::create(probe_dir.join("child")).is_err();
        let mut restore = std::fs::metadata(&probe_dir).unwrap().permissions();
        restore.set_mode(0o755);
        std::fs::set_permissions(&probe_dir, restore).unwrap();
        assert!(
            honors_write_bit,
            "mode 0555 did not block file creation; this regression is invisible to a caller that bypasses directory write checks"
        );

        let mut builder = tar::Builder::new(Vec::new());
        append_tar_dir(&mut builder, "rodir", 0o555);
        append_tar_dir(&mut builder, "rodir/child", 0o700);
        let contents = b"inside-readonly-dir";
        let mut file = tar::Header::new_gnu();
        file.set_mode(0o644);
        file.set_size(contents.len() as u64);
        file.set_cksum();
        builder
            .append_data(&mut file, "rodir/file.txt", &contents[..])
            .unwrap();
        let archive = builder.into_inner().unwrap();

        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("stage");
        unpack_oci_layer(&archive, &dest).unwrap();

        assert_eq!(
            std::fs::read(dest.join("rodir/file.txt")).unwrap(),
            contents
        );
        assert_eq!(unix_mode(&dest.join("rodir")), 0o555);
        assert_eq!(unix_mode(&dest.join("rodir/child")), 0o700);
    }

    #[cfg(unix)]
    fn append_tar_dir(builder: &mut tar::Builder<Vec<u8>>, path: &str, mode: u32) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(mode);
        header.set_size(0);
        header.set_cksum();
        builder
            .append_data(&mut header, path, std::io::empty())
            .unwrap();
    }

    #[cfg(unix)]
    fn unix_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn ustar_file(name: &str, contents: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size = format!("{:011o}\0", contents.len());
        header[124..136].copy_from_slice(size.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        let checksum = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(checksum.as_bytes());
        let mut out = header.to_vec();
        out.extend_from_slice(contents);
        let pad = (512 - (contents.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0, pad));
        out.extend(std::iter::repeat_n(0, 1024));
        out
    }

    fn ustar_symlink(name: &str, target: &str) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000777\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(b"00000000000\0");
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'2';
        let target_bytes = target.as_bytes();
        header[157..157 + target_bytes.len()].copy_from_slice(target_bytes);
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        let checksum = format!("{sum:06o}\0 ");
        header[148..156].copy_from_slice(checksum.as_bytes());
        let mut out = header.to_vec();
        out.extend(std::iter::repeat_n(0, 1024));
        out
    }

    /// Archives that use an in-tree symlink to move a later member to a
    /// different physical depth than its name says.
    ///
    /// Every case is judged the same way: extraction either refuses the layer,
    /// or leaves a tree in which every symlink that resolves lands inside the
    /// destination, and nothing outside the destination was created or changed.
    #[cfg(unix)]
    mod symlink_containment {
        use super::*;

        enum Member<'a> {
            Dir(&'a str),
            File(&'a str, &'a [u8]),
            Symlink(&'a str, &'a str),
            Hardlink(&'a str, &'a str),
        }

        fn archive(members: &[Member<'_>]) -> Vec<u8> {
            let mut builder = tar::Builder::new(Vec::new());
            for member in members {
                let mut header = tar::Header::new_gnu();
                header.set_size(0);
                match member {
                    Member::Dir(path) => {
                        header.set_entry_type(tar::EntryType::Directory);
                        header.set_mode(0o755);
                        header.set_cksum();
                        builder
                            .append_data(&mut header, path, std::io::empty())
                            .unwrap();
                    }
                    Member::File(path, contents) => {
                        header.set_mode(0o644);
                        header.set_size(contents.len() as u64);
                        header.set_cksum();
                        builder.append_data(&mut header, path, *contents).unwrap();
                    }
                    Member::Symlink(path, target) => {
                        header.set_entry_type(tar::EntryType::Symlink);
                        header.set_mode(0o777);
                        builder.append_link(&mut header, path, target).unwrap();
                    }
                    Member::Hardlink(path, target) => {
                        header.set_entry_type(tar::EntryType::Link);
                        header.set_mode(0o644);
                        builder.append_link(&mut header, path, target).unwrap();
                    }
                }
            }
            builder.into_inner().unwrap()
        }

        /// `<tmp>/outside/secret.txt` is the host file an escape would reach;
        /// the destination is `<tmp>/x/stage`, so `../..` from it is `<tmp>`.
        struct Sandbox {
            tmp: TempDir,
            dest: PathBuf,
        }

        impl Sandbox {
            fn new() -> Self {
                let tmp = TempDir::new().unwrap();
                std::fs::create_dir_all(tmp.path().join("outside")).unwrap();
                std::fs::write(tmp.path().join("outside/secret.txt"), b"host secret").unwrap();
                std::fs::create_dir_all(tmp.path().join("x")).unwrap();
                let dest = tmp.path().join("x/stage");
                Self { tmp, dest }
            }

            fn outside_listing(&self) -> Vec<PathBuf> {
                let mut found = Vec::new();
                let mut stack = vec![self.tmp.path().to_path_buf()];
                while let Some(dir) = stack.pop() {
                    for entry in std::fs::read_dir(&dir).unwrap() {
                        let path = entry.unwrap().path();
                        if path == self.dest {
                            continue;
                        }
                        let meta = std::fs::symlink_metadata(&path).unwrap();
                        if meta.is_dir() {
                            stack.push(path.clone());
                        }
                        found.push(path);
                    }
                }
                found.sort();
                found
            }

            /// Extract, then return every symlink under `dest` whose resolved
            /// target is outside it, with that resolved target.
            fn extract(&self, members: &[Member<'_>]) -> (Result<()>, Vec<(PathBuf, PathBuf)>) {
                let before = self.outside_listing();
                let result = unpack_oci_layer(&archive(members), &self.dest);
                assert_eq!(
                    before,
                    self.outside_listing(),
                    "extraction created something outside the destination"
                );
                assert_eq!(
                    std::fs::read(self.tmp.path().join("outside/secret.txt")).unwrap(),
                    b"host secret"
                );
                let mut escapes = Vec::new();
                if self.dest.exists() {
                    let root = self.dest.canonicalize().unwrap();
                    let mut stack = vec![self.dest.clone()];
                    while let Some(dir) = stack.pop() {
                        for entry in std::fs::read_dir(&dir).unwrap() {
                            let path = entry.unwrap().path();
                            let meta = std::fs::symlink_metadata(&path).unwrap();
                            if meta.file_type().is_symlink() {
                                if let Ok(resolved) = path.canonicalize()
                                    && !resolved.starts_with(&root)
                                {
                                    escapes.push((path, resolved));
                                }
                            } else if meta.is_dir() {
                                stack.push(path);
                            }
                        }
                    }
                }
                (result, escapes)
            }
        }

        fn assert_contained(members: &[Member<'_>]) -> Result<()> {
            let sandbox = Sandbox::new();
            let (result, escapes) = sandbox.extract(members);
            assert!(
                escapes.is_empty(),
                "symlinks resolve outside the destination: {escapes:?} (extract result: {result:?})"
            );
            result
        }

        fn assert_refused(members: &[Member<'_>], member: &str) {
            let err = assert_contained(members).expect_err("the layer must be refused");
            let msg = err.to_string();
            assert!(msg.contains(member), "error must name `{member}`: {msg}");
        }

        /// `a/b/link -> ../..` is the archive root, so `a/b/link/x` is created
        /// at the root and its `../../outside` reaches the host, although the
        /// name says it is three directories deep.
        #[test]
        fn a_link_created_beneath_an_in_tree_directory_link_is_refused() {
            assert_refused(
                &[
                    Member::Dir("a/b"),
                    Member::Symlink("a/b/link", "../.."),
                    Member::Symlink("a/b/link/x", "../../outside/secret.txt"),
                ],
                "a/b/link/x",
            );
        }

        /// A regular file named through a directory link: tar keeps it inside,
        /// and deacon refuses it as the reference CLI's node-tar does.
        #[test]
        fn a_file_written_through_an_in_tree_directory_link_is_refused() {
            assert_refused(
                &[
                    Member::Dir("sub/sub"),
                    Member::Symlink("d", "sub/sub"),
                    Member::File("d/f", b"through"),
                ],
                "d/f",
            );
        }

        /// The target names a link and then climbs with `..`: the kernel
        /// climbs from where the link points, not from where its name sits.
        #[test]
        fn a_target_that_climbs_after_passing_through_a_link_is_refused() {
            assert_refused(
                &[
                    Member::Dir("a/b"),
                    Member::Dir("c"),
                    Member::Symlink("a/b/l", "../.."),
                    Member::Symlink("c/m", "../a/b/l/../../outside/secret.txt"),
                ],
                "c/m",
            );
        }

        /// Same chain with the link it climbs through listed AFTER it, so a
        /// check that only inspects the tree as it stands at creation time is
        /// not enough.
        #[test]
        fn a_climbing_target_is_refused_before_the_link_it_names_exists() {
            assert_refused(
                &[
                    Member::Dir("a/b"),
                    Member::Dir("c"),
                    Member::Symlink("c/m", "../a/b/l/../../outside/secret.txt"),
                    Member::Symlink("a/b/l", "../.."),
                ],
                "c/m",
            );
        }

        /// A chain of links that each stay inside extracts and resolves inside.
        #[test]
        fn an_in_tree_symlink_chain_extracts() {
            assert_contained(&[
                Member::File("bin/tool", b"tool"),
                Member::Dir("lib/x"),
                Member::Symlink("lib/x/one", "../../bin/tool"),
                Member::Symlink("lib/two", "x/one"),
                Member::Symlink("three", "lib/two"),
                Member::Symlink("lib/x/up", "../.."),
            ])
            .unwrap();
        }

        #[test]
        fn an_absolute_target_is_refused() {
            assert_refused(&[Member::Symlink("etc", "/etc")], "etc");
        }

        /// A hard link to a symlink is a second name for the LINK, whose
        /// relative target then resolves from the hard link's own directory.
        #[test]
        fn a_hard_link_to_a_symlink_is_refused() {
            assert_refused(
                &[
                    Member::File("a/outside/secret.txt", b"decoy"),
                    Member::Dir("a/b/c"),
                    Member::Symlink("a/b/c/s", "../../outside/secret.txt"),
                    Member::Hardlink("h", "a/b/c/s"),
                ],
                "`h`",
            );
        }

        /// A hard link whose target is named through a directory link.
        #[test]
        fn a_hard_link_through_a_symlinked_parent_is_refused() {
            assert_refused(
                &[
                    Member::File("f", b"data"),
                    Member::Dir("a/b"),
                    Member::Symlink("a/b/link", "../.."),
                    Member::Hardlink("h", "a/b/link/f"),
                ],
                "`h`",
            );
        }

        /// The ordinary shapes still extract.
        #[test]
        fn ordinary_links_still_extract() {
            assert_contained(&[
                Member::File("bin/tool", b"tool"),
                Member::Symlink("lib/tool", "../bin/tool"),
                Member::Symlink("tool", "./bin/tool"),
                Member::Hardlink("tool-copy", "bin/tool"),
                Member::Symlink("dangling", "missing/file"),
            ])
            .unwrap();
        }
    }
}

/// A registry on `localhost` is reached over plain HTTP, as the reference CLI does
/// (`getRegistryScheme`, oracle 0.92.0), for every distribution request.
///
/// Before this, every request URL was hard-coded `https://`, so a Feature served by a
/// plain-HTTP local registry failed with
/// `Connection failed for URL: https://localhost:5000/v2/…/manifests/1`.
///
/// Hermetic: a `wiremock` server on the loopback interface, addressed as
/// `localhost:<ephemeral port>`. That server speaks only plain HTTP, so a fetch that
/// succeeds at all has proven the scheme; the recorded requests prove which paths
/// were asked for.
#[cfg(test)]
mod localhost_scheme_tests {
    use super::*;
    use crate::oci::{CredentialEnv, ReqwestClient};
    use crate::retry::JitterStrategy;
    use std::time::Duration;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const NAMESPACE: &str = "feat";
    const NAME: &str = "fa";

    fn feature_layer_tar() -> Vec<u8> {
        let metadata = br#"{"id":"fa","version":"1.0.0","name":"Fa"}"#;
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(metadata.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, FEATURE_METADATA_FILE, &metadata[..])
            .expect("append metadata");
        builder.into_inner().expect("finish tar")
    }

    fn sha256_digest(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("sha256:{}", crate::hex::lower_hex(hasher.finalize()))
    }

    /// No retries: a wrong scheme must fail on the first attempt, not after backoff.
    fn fetcher(cache: &TempDir) -> FeatureFetcher<ReqwestClient> {
        let client = ReqwestClient::with_timeout_and_env(
            Some(Duration::from_secs(10)),
            CredentialEnv::empty(),
        )
        .expect("client");
        FeatureFetcher::with_retry_config(
            client,
            cache.path().to_path_buf(),
            RetryConfig::new(
                0,
                Duration::from_millis(1),
                Duration::from_millis(1),
                JitterStrategy::FullJitter,
            ),
        )
    }

    /// A plain-HTTP registry serving one Feature at tag `1`, plus its tag list.
    async fn plain_http_registry() -> MockServer {
        let layer = feature_layer_tar();
        let digest = sha256_digest(&layer);
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "layers": [{
                "mediaType": "application/vnd.devcontainers.layer.v1+tar",
                "size": layer.len(),
                "digest": digest,
            }],
        });
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v2/{NAMESPACE}/{NAME}/manifests/1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v2/{NAMESPACE}/{NAME}/blobs/{digest}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(layer))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v2/{NAMESPACE}/{NAME}/tags/list")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"name": "feat/fa", "tags": ["1"]})),
            )
            .mount(&server)
            .await;
        server
    }

    fn feature_ref(registry: String) -> FeatureRef {
        FeatureRef::new(
            registry,
            NAMESPACE.to_string(),
            NAME.to_string(),
            Some("1".to_string()),
        )
    }

    #[tokio::test]
    async fn a_localhost_feature_is_fetched_over_plain_http() {
        let server = plain_http_registry().await;
        let port = server.address().port();
        let cache = TempDir::new().unwrap();
        let fetcher = fetcher(&cache);

        // Upper case on purpose: the rule compares the hostname case-insensitively.
        let feature = fetcher
            .fetch_feature(&feature_ref(format!("LOCALHOST:{port}")))
            .await
            .expect("a Feature on a plain-HTTP localhost registry must be fetched over http");
        assert_eq!(feature.metadata.id, "fa");

        let tags = fetcher
            .list_tags(&feature_ref(format!("localhost:{port}")))
            .await
            .expect("tags/list must be fetched over http too");
        assert_eq!(tags, vec!["1".to_string()]);

        let paths: Vec<String> = server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .map(|request| request.url.path().to_string())
            .collect();
        assert!(
            paths.contains(&format!("/v2/{NAMESPACE}/{NAME}/manifests/1")),
            "manifest not fetched from the http registry: {paths:?}"
        );
        assert!(
            paths
                .iter()
                .any(|p| p.starts_with(&format!("/v2/{NAMESPACE}/{NAME}/blobs/sha256:"))),
            "blob not fetched from the http registry: {paths:?}"
        );
        assert!(
            paths.contains(&format!("/v2/{NAMESPACE}/{NAME}/tags/list")),
            "tags/list not fetched from the http registry: {paths:?}"
        );
    }

    /// Only the exact hostname `localhost` qualifies: the same plain-HTTP server
    /// addressed as `127.0.0.1` is spoken to over HTTPS — and so fails — exactly as
    /// the reference does. There is no fallback to `http`.
    #[tokio::test]
    async fn a_loopback_ip_registry_stays_https_with_no_fallback() {
        let server = plain_http_registry().await;
        let port = server.address().port();
        let cache = TempDir::new().unwrap();

        let error = fetcher(&cache)
            .fetch_feature(&feature_ref(format!("127.0.0.1:{port}")))
            .await
            .expect_err("a TLS client cannot talk to a plain-HTTP server");
        let message = error.to_string();
        assert!(
            message.contains(&format!(
                "https://127.0.0.1:{port}/v2/{NAMESPACE}/{NAME}/manifests/1"
            )),
            "the manifest must have been requested over https: {message}"
        );
    }
}

/// The error a registry Feature fails with when its manifest cannot be fetched
/// (#991): the reference's warning, then its error, which deacon follows with
/// the registry's answer.
fn unresolvable_feature(
    feature_ref: &FeatureRef,
    cause: &crate::errors::DeaconError,
) -> FeatureError {
    let feature = feature_ref.reference();
    warn!(
        "Could not resolve Feature manifest for '{feature}'.  If necessary, provide registry credentials with 'docker login <registry>'."
    );
    FeatureError::Unresolvable {
        feature,
        cause: cause.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    // Note: These tests execute bash scripts directly on the host.
    // DevContainer features are Linux-only (install.sh runs inside Linux containers).
    // See: https://containers.dev/implementors/features/
    // Integration tests with Docker test the full container flow.

    #[tokio::test]
    #[cfg(unix)] // Bash script execution - Linux container behavior
    async fn test_install_script_non_zero_exit() {
        // Create a temporary directory for the test
        let temp_dir = TempDir::new().unwrap();
        let script_path = temp_dir.path().join("install.sh");

        // Create a failing install script
        let mut script_file = std::fs::File::create(&script_path).unwrap();
        writeln!(script_file, "#!/bin/bash").unwrap();
        writeln!(script_file, "echo 'This script will fail'").unwrap();
        writeln!(script_file, "exit 1").unwrap();

        // Make the script executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms).unwrap();
        }

        // Create a feature fetcher with a mock client
        let client = crate::oci::client::ReqwestClient::with_timeout_and_env(
            Some(std::time::Duration::from_secs(300)),
            crate::oci::CredentialEnv::empty(),
        )
        .unwrap();
        let fetcher = FeatureFetcher::new(client).unwrap();

        // Execute the install script and verify it fails
        let env_vars = HashMap::new();
        let result = fetcher
            .execute_install_script(&script_path, &env_vars)
            .await;

        // Verify the error is properly returned
        assert!(result.is_err(), "Expected install script to fail");

        // Check the error details - use debug format to see the underlying error
        if let Err(ref e) = result {
            let debug_msg = format!("{:?}", e);

            // The error should be a Feature error containing Installation variant with exit code
            assert!(
                debug_msg.contains("Installation") && debug_msg.contains("exit code"),
                "Error should be Installation variant with exit code, got: {}",
                debug_msg
            );
        }
    }

    #[tokio::test]
    #[cfg(unix)] // Bash script execution - Linux container behavior
    async fn test_install_script_success() {
        // Create a temporary directory for the test
        let temp_dir = TempDir::new().unwrap();
        let script_path = temp_dir.path().join("install.sh");

        // Create a successful install script
        let mut script_file = std::fs::File::create(&script_path).unwrap();
        writeln!(script_file, "#!/bin/bash").unwrap();
        writeln!(script_file, "echo 'Installation successful'").unwrap();
        writeln!(script_file, "exit 0").unwrap();

        // Make the script executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms).unwrap();
        }

        // Create a feature fetcher with a mock client
        let client = crate::oci::client::ReqwestClient::with_timeout_and_env(
            Some(std::time::Duration::from_secs(300)),
            crate::oci::CredentialEnv::empty(),
        )
        .unwrap();
        let fetcher = FeatureFetcher::new(client).unwrap();

        // Execute the install script and verify it succeeds
        let env_vars = HashMap::new();
        let result = fetcher
            .execute_install_script(&script_path, &env_vars)
            .await;

        // Verify the script executed successfully
        assert!(
            result.is_ok(),
            "Expected install script to succeed, got error: {:?}",
            result.unwrap_err()
        );
    }

    #[tokio::test]
    #[cfg(unix)] // Bash script execution - Linux container behavior
    async fn test_install_script_with_env_vars() {
        // Create a temporary directory for the test
        let temp_dir = TempDir::new().unwrap();
        let script_path = temp_dir.path().join("install.sh");

        // Create a script that uses environment variables
        let mut script_file = std::fs::File::create(&script_path).unwrap();
        writeln!(script_file, "#!/bin/bash").unwrap();
        writeln!(script_file, "echo \"Feature ID: $FEATURE_ID\"").unwrap();
        writeln!(script_file, "echo \"Feature Version: $FEATURE_VERSION\"").unwrap();
        writeln!(script_file, "exit 0").unwrap();

        // Make the script executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms).unwrap();
        }

        // Create a feature fetcher with a mock client
        let client = crate::oci::client::ReqwestClient::with_timeout_and_env(
            Some(std::time::Duration::from_secs(300)),
            crate::oci::CredentialEnv::empty(),
        )
        .unwrap();
        let fetcher = FeatureFetcher::new(client).unwrap();

        // Execute the install script with environment variables
        let mut env_vars = HashMap::new();
        env_vars.insert("FEATURE_ID".to_string(), "test-feature".to_string());
        env_vars.insert("FEATURE_VERSION".to_string(), "1.0.0".to_string());

        let result = fetcher
            .execute_install_script(&script_path, &env_vars)
            .await;

        // Verify the script executed successfully
        assert!(
            result.is_ok(),
            "Expected install script to succeed with env vars, got error: {:?}",
            result.unwrap_err()
        );
    }

    // ---- lockfile `integrity` pins (#571) --------------------------------

    fn git_ref() -> FeatureRef {
        FeatureRef::new(
            "ghcr.io".to_string(),
            "devcontainers".to_string(),
            "features/git".to_string(),
            Some("1.3.2".to_string()),
        )
    }

    fn digest_of(body: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(body);
        format!("sha256:{}", crate::hex::lower_hex(hasher.finalize()))
    }

    #[test]
    fn a_matching_pin_is_accepted() {
        let body = br#"{"layers":[]}"#;
        let pin = digest_of(body);
        let computed = FeatureFetcher::<crate::oci::client::MockHttpClient>::manifest_digest(
            &git_ref(),
            body,
            Some(&pin),
        )
        .unwrap();
        assert_eq!(computed, pin);
    }

    #[test]
    fn a_mismatching_pin_is_refused_and_says_so() {
        let body = br#"{"layers":[]}"#;
        // The fixture's own corruption: one hex character.
        let mut wrong = digest_of(body);
        wrong.pop();
        wrong.push(if wrong.ends_with('a') { 'b' } else { 'a' });

        let err = FeatureFetcher::<crate::oci::client::MockHttpClient>::manifest_digest(
            &git_ref(),
            body,
            Some(&wrong),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("integrity"), "unexpected error: {err}");
    }

    /// The pin governs even when the reference itself carries a plain tag —
    /// which is the whole point, since a lockfile pins a TAGGED declaration.
    #[test]
    fn the_pin_is_checked_even_though_the_reference_is_a_tag() {
        let served = br#"{"layers":[{"digest":"sha256:aa","size":1}]}"#;
        let other = digest_of(br#"{"layers":[]}"#);
        assert!(git_ref().tag().starts_with("1."));
        assert!(
            FeatureFetcher::<crate::oci::client::MockHttpClient>::manifest_digest(
                &git_ref(),
                served,
                Some(&other),
            )
            .is_err()
        );
    }

    /// Without a pin nothing is verified for a tagged reference — the
    /// pre-#571 behaviour, still correct when no lockfile pins the Feature.
    #[test]
    fn an_unpinned_tagged_reference_verifies_nothing() {
        let body = br#"{"layers":[]}"#;
        assert_eq!(
            FeatureFetcher::<crate::oci::client::MockHttpClient>::manifest_digest(
                &git_ref(),
                body,
                None
            )
            .unwrap(),
            digest_of(body)
        );
    }

    /// The pin REPLACES the tag in the manifest URL rather than being compared
    /// after a tag fetch. Proven by mocking only the tag URL: a pinned fetch
    /// must not find it.
    #[tokio::test]
    async fn a_pinned_fetch_requests_the_digest_not_the_tag() {
        let client = crate::oci::client::MockHttpClient::new();
        let manifest = Bytes::from_static(br#"{"layers":[{"digest":"sha256:dead","size":1}]}"#);
        client
            .add_response(
                "https://ghcr.io/v2/devcontainers/features/git/manifests/1.3.2".to_string(),
                manifest,
            )
            .await;
        let temp = TempDir::new().unwrap();
        let fetcher = FeatureFetcher::with_retry_config(
            client,
            temp.path().to_path_buf(),
            RetryConfig {
                max_attempts: 1,
                ..RetryConfig::network()
            },
        );

        let pin = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
        let err = fetcher
            .fetch_feature_pinned(&git_ref(), Some(pin))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(pin),
            "the pinned URL should be the one requested; got: {err}"
        );

        // Control: the same fetcher DOES reach the mocked tag URL when unpinned.
        let unpinned = fetcher
            .fetch_feature(&git_ref())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            !unpinned.contains("No mock response"),
            "an unpinned fetch should have found the tag manifest; got: {unpinned}"
        );
    }

    /// A manifest the registry will not serve — a 404, or an anonymous token
    /// refused for a repository that does not exist, which is what ghcr.io answers
    /// for `ghcr.io/devcontainers/features/myfakefeature:1` — fails the Feature
    /// with the reference's "Could not resolve Feature" (#991), keeping the
    /// registry's answer after it.
    #[tokio::test]
    async fn an_unfetchable_manifest_fails_with_could_not_resolve_feature() {
        let temp = TempDir::new().unwrap();
        let fetcher = FeatureFetcher::with_retry_config(
            crate::oci::client::MockHttpClient::new(),
            temp.path().to_path_buf(),
            RetryConfig {
                max_attempts: 1,
                ..RetryConfig::network()
            },
        );
        let err = fetcher.fetch_feature(&git_ref()).await.unwrap_err();
        assert!(
            matches!(
                &err,
                crate::errors::DeaconError::Feature(FeatureError::Unresolvable { .. })
            ),
            "unexpected error kind: {err:?}"
        );
        let text = err.to_string();
        assert!(
            text.contains(&format!(
                "Could not resolve Feature '{}'.  Ensure the Feature is published and accessible from your current environment.",
                git_ref().reference()
            )),
            "unexpected error: {text}"
        );
        assert!(
            text.contains("No mock response"),
            "the registry's answer should follow: {text}"
        );
    }
}

#[cfg(test)]
mod declared_layer_size_tests {
    use super::*;

    fn layer(size: u64) -> super::super::types::Layer {
        super::super::types::Layer {
            media_type: "application/vnd.devcontainers.layer.v1+tar".to_string(),
            size,
            digest: "sha256:00".to_string(),
        }
    }

    #[test]
    fn a_layer_declared_over_the_download_limit_is_refused() {
        let err =
            check_declared_layer_size(&layer(super::super::client::MAX_RESPONSE_BODY_BYTES + 1))
                .unwrap_err();
        assert!(err.to_string().contains("download limit"), "{err}");
    }

    #[test]
    fn a_layer_at_the_limit_is_accepted() {
        assert!(
            check_declared_layer_size(&layer(super::super::client::MAX_RESPONSE_BODY_BYTES))
                .is_ok()
        );
    }
}

#[cfg(test)]
mod digest_known_answer_tests {
    use super::*;
    use crate::oci::client::MockHttpClient;

    #[test]
    fn cache_key_is_first_16_hex_chars_of_sha256_of_digest_string() {
        let fetcher = FeatureFetcher::new(MockHttpClient::new()).unwrap();
        // sha256("sha256:abc") = 67e9bc3cfd2163c2978358dfe00d2f912cd4ee0c...
        assert_eq!(fetcher.get_cache_key("sha256:abc"), "67e9bc3cfd2163c2");
    }
}

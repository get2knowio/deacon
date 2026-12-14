//! Inspect and delete deacon-owned machine and lifecycle state.
//!
//! `deacon clean` is the only caller. Nothing here talks to the container
//! runtime: caches, forwarder files, and lifecycle markers are host paths,
//! classified before any delete. `settings.json` and `trusted_workspaces.json`
//! are never targets (`settings reset` / `trust revoke` own those).

use crate::errors::{DeaconError, InternalError, Result};
use crate::lifecycle::LifecyclePhase;
use crate::port_forward::DaemonMarker;
use crate::port_forward::daemon::pid_alive;
use crate::port_forward::{RegistryEntry, log_path, registry_path};
use crate::state::{marker_path_for_phase, prebuild_marker_path_for_phase};
use serde::Serialize;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// What a cleanup target is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupKind {
    /// The disk cache deacon writes to: `DEACON_CACHE_DIR`, else
    /// `~/.deacon/cache` (`progress::cache_dir_path`).
    Cache,
    /// A row in `forwarded_ports.json` whose owner pid is dead.
    ForwarderRegistry,
    /// A `forward_daemon_<id>.pid` marker (and its log) whose pid is dead.
    ForwarderMarker,
    /// A lifecycle phase marker for one workspace.
    LifecycleMarker,
}

/// One classified path. `owned` is false only when the path failed the
/// containment check; those are reported and never deleted.
#[derive(Debug, Clone, Serialize)]
pub struct CleanupTarget {
    /// Classification.
    pub kind: CleanupKind,
    /// Absolute path.
    pub path: String,
    /// Whether deacon may delete it.
    pub owned: bool,
    /// Workspace the target belongs to, when it is a lifecycle marker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Forwarder container id, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// Human detail (pid, phase, skip cause).
    pub detail: String,
}

/// A path that was seen and left in place.
#[derive(Debug, Clone, Serialize)]
pub struct CleanupSkip {
    /// Absolute path.
    pub path: String,
    /// Why it was not deleted.
    pub reason: String,
}

/// Result of an inspect or a delete.
#[derive(Debug, Clone, Serialize)]
pub struct CleanupReport {
    /// `true` when nothing was deleted.
    pub dry_run: bool,
    /// Classified owned targets (what would be or was removed).
    pub targets: Vec<CleanupTarget>,
    /// Paths actually removed. Empty on a dry run.
    pub deleted: Vec<String>,
    /// Live forwarders, foreign paths, and unrecognized files.
    pub skipped: Vec<CleanupSkip>,
}

/// Which scopes a `clean` invocation asked about.
#[derive(Debug, Clone)]
pub struct CleanupRequest {
    /// Host user-data directory (`--user-data-folder`). Holds forwarder state
    /// and lifecycle markers; it does NOT locate the cache (see `cache_dir`).
    pub user_data_folder: PathBuf,
    /// The cache directory deacon writes to, as `progress::cache_dir_path`
    /// resolves it (`DEACON_CACHE_DIR`, else `~/.deacon/cache`). Required when
    /// `cache` is set.
    pub cache_dir: Option<PathBuf>,
    /// Workspace, required when lifecycle markers are in scope.
    pub workspace_folder: Option<PathBuf>,
    /// Include the disk cache.
    pub cache: bool,
    /// Include the forwarder registry and stale markers.
    pub forwarder_state: bool,
    /// Include lifecycle markers for `workspace_folder`.
    pub lifecycle_markers: bool,
    /// Report only.
    pub dry_run: bool,
}

/// Classify the requested scopes and, unless `dry_run`, delete owned targets.
///
/// A path that is not inside the user-data folder (or, for a legacy marker,
/// the named workspace) is a hard error and nothing is deleted.
pub fn execute(request: &CleanupRequest) -> Result<CleanupReport> {
    if request.lifecycle_markers && request.workspace_folder.is_none() {
        return Err(clean_error(
            "--lifecycle-markers requires --workspace-folder",
        ));
    }

    let mut targets = Vec::new();
    let mut skipped = Vec::new();

    let protected = protected_roots(request);
    if request.cache {
        let cache_dir = request
            .cache_dir
            .as_deref()
            .ok_or_else(|| clean_error("the cache directory was not resolved"))?;
        plan_cache(cache_dir, &protected, &mut targets, &mut skipped)?;
    }
    if request.forwarder_state {
        plan_forwarder(&request.user_data_folder, &mut targets, &mut skipped)?;
    }
    if request.lifecycle_markers {
        let workspace = request
            .workspace_folder
            .as_deref()
            .ok_or_else(|| clean_error("--lifecycle-markers requires --workspace-folder"))?;
        plan_lifecycle(
            &request.user_data_folder,
            workspace,
            &mut targets,
            &mut skipped,
        )?;
    }

    if targets.iter().any(|t| !t.owned) {
        let foreign: Vec<_> = targets
            .iter()
            .filter(|t| !t.owned)
            .map(|t| format!("{} ({})", t.path, t.detail))
            .collect();
        return Err(clean_error(format!(
            "refusing to delete paths outside deacon-owned roots: {}",
            foreign.join(", ")
        )));
    }

    let mut deleted = Vec::new();
    if !request.dry_run {
        deleted = apply(
            &request.user_data_folder,
            request.workspace_folder.as_deref(),
            request
                .cache_dir
                .as_deref()
                .map(|dir| (dir, protected.as_slice())),
            &targets,
        )?;
    }

    Ok(CleanupReport {
        dry_run: request.dry_run,
        targets,
        deleted,
        skipped,
    })
}

fn plan_cache(
    cache: &Path,
    protected: &[PathBuf],
    targets: &mut Vec<CleanupTarget>,
    skipped: &mut Vec<CleanupSkip>,
) -> Result<()> {
    match fs::symlink_metadata(cache) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            skipped.push(CleanupSkip {
                path: cache.display().to_string(),
                reason: "cache directory is absent".to_string(),
            });
            return Ok(());
        }
        Err(e) => return Err(clean_error(format!("stat {}: {e}", cache.display()))),
        Ok(_) => {}
    }
    let refusal = cache_root_refusal(cache, protected);
    targets.push(CleanupTarget {
        kind: CleanupKind::Cache,
        path: cache.display().to_string(),
        owned: refusal.is_none(),
        workspace: None,
        container_id: None,
        detail: refusal.unwrap_or_else(|| "OCI and feature disk cache".to_string()),
    });
    Ok(())
}

/// Directories a cache root must never be, or contain: the home directory,
/// both user-data roots (settings and the trust store live there), the
/// workspace, and the current directory. `DEACON_CACHE_DIR` is a free-form
/// path, and `--cache` removes the whole tree, so a mistaken value such as
/// `$HOME` must be refused rather than deleted.
fn protected_roots(request: &CleanupRequest) -> Vec<PathBuf> {
    let mut roots = vec![request.user_data_folder.clone()];
    if let Ok(default_root) = crate::trust::user_data_root(None) {
        roots.push(default_root);
    }
    if let Some(base) = directories_next::BaseDirs::new() {
        roots.push(base.home_dir().to_path_buf());
    }
    if let Some(workspace) = &request.workspace_folder {
        roots.push(workspace.clone());
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots
}

/// Why `cache` must not be removed wholesale, or `None` when it may be.
///
/// Checked on the path as given AND on its canonical form, so neither a
/// `..` spelling nor a symlinked parent can turn it into a broad delete.
fn cache_root_refusal(cache: &Path, protected: &[PathBuf]) -> Option<String> {
    if !cache.is_absolute() {
        return Some(
            "cache path is not absolute; set DEACON_CACHE_DIR to an absolute path".to_string(),
        );
    }
    match fs::symlink_metadata(cache) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Some("cache path is a symlink; not followed".to_string());
        }
        Ok(meta) if !meta.is_dir() => {
            return Some("cache path is not a directory".to_string());
        }
        _ => {}
    }
    let canonical = fs::canonicalize(cache).ok();
    for candidate in std::iter::once(cache).chain(canonical.as_deref()) {
        let components = lexical_components(candidate);
        let named = components
            .iter()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count();
        if named < 2 {
            return Some(format!(
                "{} is a filesystem root or top-level directory",
                candidate.display()
            ));
        }
        for root in protected {
            let root_forms = std::iter::once(root.clone()).chain(fs::canonicalize(root).ok());
            for root in root_forms {
                let root_components = lexical_components(&root);
                if root_components.starts_with(&components) {
                    return Some(format!(
                        "cache path is, or contains, {}; refusing a broad delete",
                        root.display()
                    ));
                }
            }
        }
    }
    None
}

fn plan_forwarder(
    user_data: &Path,
    targets: &mut Vec<CleanupTarget>,
    skipped: &mut Vec<CleanupSkip>,
) -> Result<()> {
    if !user_data.exists() {
        skipped.push(CleanupSkip {
            path: user_data.display().to_string(),
            reason: "user-data folder is absent".to_string(),
        });
        return Ok(());
    }

    let registry = registry_path(Some(user_data)).map_err(|e| clean_error(e.to_string()))?;
    if registry.exists() {
        let entries = read_registry_entries(&registry)?;
        if entries.is_empty() {
            skipped.push(CleanupSkip {
                path: registry.display().to_string(),
                reason: "forwarder registry has no entries".to_string(),
            });
        }
        for entry in entries {
            if pid_alive(entry.pid) {
                skipped.push(CleanupSkip {
                    path: registry.display().to_string(),
                    reason: format!(
                        "forwarder pid {} for container {} is alive; left in place",
                        entry.pid, entry.container_id
                    ),
                });
                continue;
            }
            targets.push(CleanupTarget {
                kind: CleanupKind::ForwarderRegistry,
                path: registry.display().to_string(),
                owned: path_within(user_data, &registry),
                workspace: Some(entry.workspace),
                container_id: Some(entry.container_id.clone()),
                detail: format!("dead pid {}", entry.pid),
            });
        }
    }

    let entries = fs::read_dir(user_data)
        .map_err(|e| clean_error(format!("read {}: {e}", user_data.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| clean_error(e.to_string()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(rest) = name.strip_prefix("forward_daemon_") else {
            continue;
        };
        let Some(container_id) = rest.strip_suffix(".pid") else {
            continue;
        };
        let path = entry.path();
        if !path_within(user_data, &path) {
            targets.push(CleanupTarget {
                kind: CleanupKind::ForwarderMarker,
                path: path.display().to_string(),
                owned: false,
                workspace: None,
                container_id: Some(container_id.to_string()),
                detail: "marker path escapes the user-data folder".to_string(),
            });
            continue;
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                skipped.push(CleanupSkip {
                    path: path.display().to_string(),
                    reason: format!("could not read marker: {e}"),
                });
                continue;
            }
        };
        let marker: DaemonMarker = match serde_json::from_str(&text) {
            Ok(marker) => marker,
            Err(e) => {
                skipped.push(CleanupSkip {
                    path: path.display().to_string(),
                    reason: format!("unrecognized marker (not deleted): {e}"),
                });
                continue;
            }
        };
        if pid_alive(marker.pid) {
            skipped.push(CleanupSkip {
                path: path.display().to_string(),
                reason: format!("marker pid {} is alive", marker.pid),
            });
            continue;
        }
        targets.push(CleanupTarget {
            kind: CleanupKind::ForwarderMarker,
            path: path.display().to_string(),
            owned: true,
            workspace: Some(marker.workspace),
            container_id: Some(container_id.to_string()),
            detail: format!("dead pid {}", marker.pid),
        });
        let log = marker_log(user_data, container_id);
        if log.exists() && path_within(user_data, &log) {
            targets.push(CleanupTarget {
                kind: CleanupKind::ForwarderMarker,
                path: log.display().to_string(),
                owned: true,
                workspace: None,
                container_id: Some(container_id.to_string()),
                detail: "log for a dead forwarder".to_string(),
            });
        }
    }
    Ok(())
}

fn plan_lifecycle(
    user_data: &Path,
    workspace: &Path,
    targets: &mut Vec<CleanupTarget>,
    skipped: &mut Vec<CleanupSkip>,
) -> Result<()> {
    for phase in LifecyclePhase::spec_order() {
        for path in [
            marker_path_for_phase(workspace, *phase, Some(user_data))
                .map_err(|e| clean_error(e.to_string()))?,
            prebuild_marker_path_for_phase(workspace, *phase, Some(user_data))
                .map_err(|e| clean_error(e.to_string()))?,
        ] {
            if !path.exists() {
                continue;
            }
            let owned = path_within(user_data, &path);
            targets.push(CleanupTarget {
                kind: CleanupKind::LifecycleMarker,
                path: path.display().to_string(),
                owned,
                workspace: Some(workspace.display().to_string()),
                container_id: None,
                detail: phase.as_str().to_string(),
            });
        }
    }

    let legacy = workspace.join(".devcontainer-state");
    match fs::symlink_metadata(&legacy) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            skipped.push(CleanupSkip {
                path: legacy.display().to_string(),
                reason: "no legacy .devcontainer-state directory".to_string(),
            });
        }
        Err(e) => return Err(clean_error(format!("stat {}: {e}", legacy.display()))),
        Ok(meta) if meta.file_type().is_symlink() => {
            // Never follow this link. A symlink to the workspace (or a parent)
            // makes `is_dir` true and the walk recurses forever, then treats
            // every project `*.json` as a marker. A link whose target leaves
            // the workspace is a refusal: nothing is deleted.
            if path_within(workspace, &legacy) {
                skipped.push(CleanupSkip {
                    path: legacy.display().to_string(),
                    reason: "legacy .devcontainer-state is a symlink; not followed".to_string(),
                });
            } else {
                targets.push(CleanupTarget {
                    kind: CleanupKind::LifecycleMarker,
                    path: legacy.display().to_string(),
                    owned: false,
                    workspace: Some(workspace.display().to_string()),
                    container_id: None,
                    detail: "legacy .devcontainer-state symlink escapes the workspace".to_string(),
                });
            }
        }
        Ok(meta) if meta.is_dir() => {
            collect_legacy_markers(workspace, &legacy, 0, targets, skipped)?;
        }
        Ok(_) => {
            skipped.push(CleanupSkip {
                path: legacy.display().to_string(),
                reason: "legacy .devcontainer-state is not a directory".to_string(),
            });
        }
    }
    Ok(())
}

/// Depth cap so a hard-link or mount cycle cannot recurse without bound.
/// Symlinks are not followed; this is the backstop for the rest.
const MAX_LEGACY_WALK_DEPTH: usize = 32;

fn collect_legacy_markers(
    workspace: &Path,
    dir: &Path,
    depth: usize,
    targets: &mut Vec<CleanupTarget>,
    skipped: &mut Vec<CleanupSkip>,
) -> Result<()> {
    if depth > MAX_LEGACY_WALK_DEPTH {
        skipped.push(CleanupSkip {
            path: dir.display().to_string(),
            reason: "legacy marker walk exceeded its depth limit".to_string(),
        });
        return Ok(());
    }
    let entries =
        fs::read_dir(dir).map_err(|e| clean_error(format!("read {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| clean_error(e.to_string()))?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(clean_error(format!("stat {}: {e}", path.display()))),
        };
        if meta.file_type().is_symlink() {
            // `remove_file` would unlink the symlink, which is safe, but
            // following it is not: the target may be any file in the workspace
            // or outside it. Leave the link in place unless it escapes, in
            // which case the whole clean is refused.
            if path_within(workspace, &path) {
                skipped.push(CleanupSkip {
                    path: path.display().to_string(),
                    reason: "symlink left in place".to_string(),
                });
            } else {
                targets.push(CleanupTarget {
                    kind: CleanupKind::LifecycleMarker,
                    path: path.display().to_string(),
                    owned: false,
                    workspace: Some(workspace.display().to_string()),
                    container_id: None,
                    detail: "legacy marker symlink escapes the workspace".to_string(),
                });
            }
            continue;
        }
        if meta.is_dir() {
            collect_legacy_markers(workspace, &path, depth + 1, targets, skipped)?;
            continue;
        }
        let is_marker = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext == "json");
        if !is_marker {
            skipped.push(CleanupSkip {
                path: path.display().to_string(),
                reason: "not a lifecycle marker".to_string(),
            });
            continue;
        }
        targets.push(CleanupTarget {
            kind: CleanupKind::LifecycleMarker,
            path: path.display().to_string(),
            owned: path_within(workspace, &path),
            workspace: Some(workspace.display().to_string()),
            container_id: None,
            detail: "legacy .devcontainer-state marker".to_string(),
        });
    }
    Ok(())
}

fn apply(
    user_data: &Path,
    workspace: Option<&Path>,
    cache: Option<(&Path, &[PathBuf])>,
    targets: &[CleanupTarget],
) -> Result<Vec<String>> {
    for target in targets {
        if !target.owned {
            continue;
        }
        let path = Path::new(&target.path);
        if target.kind == CleanupKind::Cache {
            // The cache is not under the user-data folder when DEACON_CACHE_DIR
            // moves it. It is deletable only as the resolved cache root, and
            // only if that root still passes the broad-delete guard.
            let allowed = cache.is_some_and(|(dir, protected)| {
                lexical_components(dir) == lexical_components(path)
                    && cache_root_refusal(path, protected).is_none()
            });
            if !allowed {
                return Err(clean_error(format!(
                    "refusing to delete cache {}: not the resolved cache directory, or it failed the broad-delete guard",
                    path.display()
                )));
            }
            continue;
        }
        if !deletion_path_allowed(user_data, workspace, path) {
            return Err(clean_error(format!(
                "refusing to delete {}: path is outside deacon-owned roots",
                path.display()
            )));
        }
    }

    let mut deleted = Vec::new();
    let mut registry_pruned = false;
    for target in targets {
        if !target.owned {
            continue;
        }
        match target.kind {
            CleanupKind::ForwarderRegistry => {
                if registry_pruned {
                    continue;
                }
                // Drop rows whose pid is dead. Live rows stay. Does not signal
                // any process — a live pid, including one reused by an unrelated
                // process, is left alone. `container_alive: true` keeps the
                // prune on pid liveness only.
                //
                // The registry file is rewritten in place. It is not a removed
                // path, including when the rewrite leaves an empty `entries`
                // array, so it is not reported in `deleted`.
                crate::port_forward::registry::prune(Some(user_data), |_| true)
                    .map_err(|e| clean_error(e.to_string()))?;
                registry_pruned = true;
            }
            CleanupKind::Cache => {
                let path = PathBuf::from(&target.path);
                if path.exists() {
                    fs::remove_dir_all(&path).map_err(|e| {
                        clean_error(format!("failed to remove cache {}: {e}", path.display()))
                    })?;
                    deleted.push(target.path.clone());
                }
            }
            CleanupKind::ForwarderMarker => {
                let path = PathBuf::from(&target.path);
                // Hold the shared forwarder-state lock and re-check ownership
                // so a concurrent `up` that replaced a dead marker with a live
                // one cannot have its marker (or log) wiped.
                let _guard = crate::port_forward::registry::lock_state(Some(user_data))
                    .map_err(|e| clean_error(e.to_string()))?;
                if !forwarder_marker_still_stale(user_data, target)? {
                    continue;
                }
                match fs::remove_file(&path) {
                    Ok(()) => deleted.push(target.path.clone()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(clean_error(format!(
                            "failed to remove {}: {e}",
                            path.display()
                        )));
                    }
                }
            }
            CleanupKind::LifecycleMarker => {
                let path = PathBuf::from(&target.path);
                match fs::remove_file(&path) {
                    Ok(()) => deleted.push(target.path.clone()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(clean_error(format!(
                            "failed to remove {}: {e}",
                            path.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(deleted)
}

fn read_registry_entries(path: &Path) -> Result<Vec<RegistryEntry>> {
    let text = fs::read_to_string(path)
        .map_err(|e| clean_error(format!("read {}: {e}", path.display())))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        clean_error(format!(
            "forwarder registry {} is not JSON: {e}",
            path.display()
        ))
    })?;
    let Some(entries) = value.get("entries") else {
        return Ok(Vec::new());
    };
    serde_json::from_value(entries.clone()).map_err(|e| {
        clean_error(format!(
            "forwarder registry {} has an unexpected entries shape: {e}",
            path.display()
        ))
    })
}

fn marker_log(user_data: &Path, container_id: &str) -> PathBuf {
    log_path(Some(user_data), container_id)
        .unwrap_or_else(|_| user_data.join(format!("forward_daemon_{container_id}.log")))
}

/// Re-read the marker (or its sibling for a log target) under the forwarder
/// lock and confirm the owning pid is still dead. Returns `false` when a
/// concurrent `up` has published a live marker — the delete must be skipped.
fn forwarder_marker_still_stale(user_data: &Path, target: &CleanupTarget) -> Result<bool> {
    let path = Path::new(&target.path);
    let is_log = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("log"));

    let marker_path = if is_log {
        let Some(container_id) = target.container_id.as_deref() else {
            // Log without a container id: refuse to delete rather than guess.
            return Ok(false);
        };
        crate::port_forward::marker_path(Some(user_data), container_id)
            .map_err(|e| clean_error(e.to_string()))?
    } else {
        path.to_path_buf()
    };

    match fs::read_to_string(&marker_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Marker already gone; deleting a sibling log (if any) is fine.
            Ok(true)
        }
        Err(e) => Err(clean_error(format!(
            "failed to revalidate marker {}: {e}",
            marker_path.display()
        ))),
        Ok(text) => {
            let marker: DaemonMarker = match serde_json::from_str(&text) {
                Ok(marker) => marker,
                Err(_) => {
                    // Unrecognized content was planned as owned only when it
                    // parsed at plan time; if it no longer parses, leave it.
                    return Ok(false);
                }
            };
            Ok(!pid_alive(marker.pid))
        }
    }
}

/// `candidate` is strictly inside `root` by path components, without
/// following symlinks. `..` is collapsed lexically. A path that only lands
/// inside `root` after symlink resolution is not allowed.
fn deletion_path_allowed(user_data: &Path, workspace: Option<&Path>, path: &Path) -> bool {
    if lexical_within(user_data, path) {
        return true;
    }
    workspace.is_some_and(|workspace| lexical_within(&workspace.join(".devcontainer-state"), path))
}

/// Strict lexical containment. `..` is collapsed without touching the
/// filesystem, so a symlink cannot move the path inside the root.
fn lexical_within(root: &Path, candidate: &Path) -> bool {
    let root = lexical_components(root);
    let candidate = lexical_components(candidate);
    candidate.len() > root.len() && candidate.starts_with(&root)
}

fn lexical_components(path: &Path) -> Vec<Component<'_>> {
    let mut out = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `candidate` is inside `root` after symlink resolution.
///
/// A missing candidate is not inside anything. A symlink whose target leaves
/// `root` is not owned.
fn path_within(root: &Path, candidate: &Path) -> bool {
    let Ok(root) = fs::canonicalize(root) else {
        return false;
    };
    let Ok(candidate) = fs::canonicalize(candidate) else {
        return false;
    };
    candidate.starts_with(root)
}

fn clean_error(message: impl Into<String>) -> DeaconError {
    DeaconError::Internal(InternalError::Generic {
        message: message.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn request(dir: &Path, dry_run: bool) -> CleanupRequest {
        CleanupRequest {
            user_data_folder: dir.to_path_buf(),
            cache_dir: Some(dir.join("cache")),
            workspace_folder: None,
            cache: true,
            forwarder_state: false,
            lifecycle_markers: false,
            dry_run,
        }
    }

    #[test]
    fn dry_run_reports_cache_and_deletes_nothing() {
        let tmp = TempDir::new().unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(cache.join("features")).unwrap();
        fs::write(cache.join("features").join("blob"), b"cached").unwrap();
        let report = execute(&request(tmp.path(), true)).unwrap();
        assert!(report.dry_run);
        assert!(report.deleted.is_empty());
        assert_eq!(report.targets.len(), 1);
        assert!(cache.join("features").join("blob").exists());
    }

    #[test]
    fn delete_removes_owned_cache_and_leaves_siblings() {
        let tmp = TempDir::new().unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("blob"), b"cached").unwrap();
        fs::write(tmp.path().join("settings.json"), b"{}").unwrap();
        fs::write(tmp.path().join("keep.txt"), b"foreign").unwrap();
        let mut req = request(tmp.path(), false);
        req.dry_run = false;
        let report = execute(&req).unwrap();
        assert!(!report.deleted.is_empty());
        assert!(!cache.exists());
        assert_eq!(fs::read(tmp.path().join("settings.json")).unwrap(), b"{}");
        assert_eq!(fs::read(tmp.path().join("keep.txt")).unwrap(), b"foreign");
    }

    fn lifecycle_request(user_data: &Path, workspace: &Path) -> CleanupRequest {
        CleanupRequest {
            user_data_folder: user_data.to_path_buf(),
            cache_dir: Some(user_data.join("cache")),
            workspace_folder: Some(workspace.to_path_buf()),
            cache: false,
            forwarder_state: false,
            lifecycle_markers: true,
            dry_run: false,
        }
    }

    #[test]
    fn legacy_nested_json_is_removed_and_other_files_stay() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        let legacy = workspace.join(".devcontainer-state");
        let nested = legacy.join("prebuild");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("onCreate.json"), b"{}\n").unwrap();
        fs::write(legacy.join("notes.txt"), b"keep").unwrap();
        fs::write(workspace.join("keep.json"), b"project").unwrap();
        let report = execute(&lifecycle_request(tmp.path(), &workspace)).unwrap();
        assert!(!nested.join("onCreate.json").exists());
        assert_eq!(fs::read(legacy.join("notes.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(workspace.join("keep.json")).unwrap(), b"project");
        assert!(
            report
                .deleted
                .iter()
                .any(|path| path.ends_with("onCreate.json"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn legacy_symlink_directory_is_not_followed() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("keep.json"), b"project").unwrap();
        std::os::unix::fs::symlink(&workspace, workspace.join(".devcontainer-state")).unwrap();
        let report = execute(&lifecycle_request(tmp.path(), &workspace)).unwrap();
        assert_eq!(fs::read(workspace.join("keep.json")).unwrap(), b"project");
        assert!(report.deleted.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_symlink_outside_the_workspace_refuses_the_whole_clean() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.json"), b"nope").unwrap();
        std::os::unix::fs::symlink(&outside, workspace.join(".devcontainer-state")).unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("blob"), b"cached").unwrap();
        let mut req = lifecycle_request(tmp.path(), &workspace);
        req.cache = true;
        let err = execute(&req).unwrap_err();
        assert!(err.to_string().contains("refusing"), "{err}");
        assert_eq!(fs::read(outside.join("secret.json")).unwrap(), b"nope");
        assert!(cache.join("blob").exists());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_symlink_file_is_not_followed_into_another_workspace_file() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        let legacy = workspace.join(".devcontainer-state");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(workspace.join("keep.json"), b"project").unwrap();
        std::os::unix::fs::symlink(workspace.join("keep.json"), legacy.join("onCreate.json"))
            .unwrap();
        let report = execute(&lifecycle_request(tmp.path(), &workspace)).unwrap();
        assert_eq!(fs::read(workspace.join("keep.json")).unwrap(), b"project");
        assert!(legacy.join("onCreate.json").symlink_metadata().is_ok());
        assert!(report.deleted.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn apply_skips_marker_replaced_by_a_live_pid_before_delete() {
        // Plan saw a dead pid; before delete a concurrent up publishes a live
        // marker at the same path. Revalidation under the lock must keep it.
        let tmp = TempDir::new().unwrap();
        let marker = tmp.path().join("forward_daemon_cid.pid");
        fs::write(
            &marker,
            r#"{"pid":2000000000,"container_id":"cid","workspace":"/ws","started_at":"2026-01-01T00:00:00Z","log_path":"/tmp/cid.log"}"#,
        )
        .unwrap();
        let targets = vec![CleanupTarget {
            kind: CleanupKind::ForwarderMarker,
            path: marker.display().to_string(),
            owned: true,
            workspace: Some("/ws".into()),
            container_id: Some("cid".into()),
            detail: "dead pid 2000000000".into(),
        }];
        fs::write(
            &marker,
            format!(
                r#"{{"pid":{},"container_id":"cid","workspace":"/ws","started_at":"2026-01-01T00:00:00Z","log_path":"/tmp/cid.log"}}"#,
                std::process::id()
            ),
        )
        .unwrap();
        let deleted = apply(tmp.path(), None, None, &targets).unwrap();
        assert!(
            deleted.is_empty(),
            "live replacement must not be deleted: {deleted:?}"
        );
        assert!(marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn forwarder_prune_keeps_a_live_row_and_does_not_report_the_file_deleted() {
        let tmp = TempDir::new().unwrap();
        let me = std::process::id();
        fs::write(
            tmp.path().join("forwarded_ports.json"),
            format!(
                r#"{{"version":1,"entries":[{{"host_port":18080,"container_id":"deadcid","container_port":8080,"workspace":"/ws","pid":2000000000,"label":null}},{{"host_port":18081,"container_id":"livecid","container_port":8081,"workspace":"/ws","pid":{me},"label":null}}]}}"#
            ),
        )
        .unwrap();
        let mut req = request(tmp.path(), false);
        req.cache = false;
        req.forwarder_state = true;
        let report = execute(&req).unwrap();
        assert!(
            report
                .deleted
                .iter()
                .all(|path| !path.contains("forwarded_ports.json")),
            "deleted={:?}",
            report.deleted
        );
        let registry: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(tmp.path().join("forwarded_ports.json")).unwrap(),
        )
        .unwrap();
        let entries = registry["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["container_id"], "livecid");
    }

    /// A cache root outside the user-data folder, as `DEACON_CACHE_DIR` makes it.
    fn moved_cache_request(user_data: &Path, cache: &Path) -> CleanupRequest {
        CleanupRequest {
            user_data_folder: user_data.to_path_buf(),
            cache_dir: Some(cache.to_path_buf()),
            workspace_folder: None,
            cache: true,
            forwarder_state: false,
            lifecycle_markers: false,
            dry_run: false,
        }
    }

    #[test]
    fn moved_cache_outside_user_data_is_the_one_deleted() {
        let tmp = TempDir::new().unwrap();
        let user_data = tmp.path().join("user-data");
        let stale = user_data.join("cache");
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("keep"), b"not the cache deacon writes").unwrap();
        let cache = tmp.path().join("elsewhere").join("cache");
        fs::create_dir_all(cache.join("features")).unwrap();
        fs::write(cache.join("features").join("blob"), b"cached").unwrap();

        let report = execute(&moved_cache_request(&user_data, &cache)).unwrap();
        assert_eq!(report.deleted, vec![cache.display().to_string()]);
        assert!(!cache.exists());
        assert!(stale.join("keep").exists());
    }

    #[test]
    fn absent_moved_cache_is_reported_at_its_real_path_and_not_created() {
        let tmp = TempDir::new().unwrap();
        let cache = tmp.path().join("elsewhere").join("cache");
        let mut req = moved_cache_request(tmp.path(), &cache);
        req.dry_run = true;
        let report = execute(&req).unwrap();
        assert!(report.targets.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].path, cache.display().to_string());
        assert!(!cache.exists());
    }

    #[test]
    fn cache_root_that_contains_a_protected_root_is_refused() {
        // `DEACON_CACHE_DIR=$HOME` (or `~/.deacon`, or a parent of the
        // workspace) would take settings, the trust store or the project with it.
        let tmp = TempDir::new().unwrap();
        let home_like = tmp.path().join("home");
        let user_data = home_like.join(".deacon");
        fs::create_dir_all(&user_data).unwrap();
        fs::write(user_data.join("settings.json"), b"{}").unwrap();
        for cache in [
            home_like.clone(),
            user_data.clone(),
            tmp.path().to_path_buf(),
        ] {
            let err = execute(&moved_cache_request(&user_data, &cache)).unwrap_err();
            assert!(err.to_string().contains("refusing"), "{err}");
            assert!(err.to_string().contains("broad delete"), "{err}");
            assert_eq!(fs::read(user_data.join("settings.json")).unwrap(), b"{}");
        }

        let workspace = tmp.path().join("projects").join("app");
        fs::create_dir_all(&workspace).unwrap();
        let mut req = moved_cache_request(&user_data, &tmp.path().join("projects"));
        req.workspace_folder = Some(workspace.clone());
        assert!(execute(&req).is_err());
        assert!(workspace.exists());
    }

    #[test]
    fn cache_root_that_is_a_filesystem_root_or_top_level_is_refused() {
        let root = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        assert!(cache_root_refusal(&root, &[]).is_some());
        let top = std::env::temp_dir()
            .ancestors()
            .filter(|p| p.parent().is_some())
            .last()
            .map(Path::to_path_buf)
            .unwrap();
        assert!(
            cache_root_refusal(&top, &[]).is_some(),
            "top-level {} must be refused",
            top.display()
        );
        // Lexical `..` cannot smuggle a top-level directory past the guard.
        let tmp = TempDir::new().unwrap();
        let mut sneaky = tmp.path().to_path_buf();
        for _ in tmp.path().components().skip(1) {
            sneaky.push("..");
        }
        assert!(cache_root_refusal(&sneaky, &[]).is_some());
    }

    #[test]
    fn relative_cache_root_is_refused() {
        let reason = cache_root_refusal(Path::new("cache"), &[]).unwrap();
        assert!(reason.contains("not absolute"), "{reason}");
    }

    #[test]
    fn cache_root_guard_is_rechecked_at_delete_time() {
        // A target planned for one path cannot be used to delete another.
        let tmp = TempDir::new().unwrap();
        let cache = tmp.path().join("cache");
        let other = tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        let targets = vec![CleanupTarget {
            kind: CleanupKind::Cache,
            path: other.display().to_string(),
            owned: true,
            workspace: None,
            container_id: None,
            detail: "planted".into(),
        }];
        let err = apply(tmp.path(), None, Some((&cache, &[])), &targets).unwrap_err();
        assert!(err.to_string().contains("refusing"), "{err}");
        assert!(other.exists());
        let err = apply(tmp.path(), None, None, &targets).unwrap_err();
        assert!(err.to_string().contains("refusing"), "{err}");
    }

    #[test]
    fn symlink_cache_outside_user_data_is_refused() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::create_dir_all(outside.path().join("secret")).unwrap();
        fs::write(outside.path().join("secret").join("keep"), b"nope").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), tmp.path().join("cache")).unwrap();
            let err = execute(&request(tmp.path(), false)).unwrap_err();
            assert!(err.to_string().contains("refusing"));
            assert!(outside.path().join("secret").join("keep").exists());
        }
    }
}

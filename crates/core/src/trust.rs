//! Workspace-trust policy and persistence.
//!
//! Host-side hooks (`initializeCommand`) execute arbitrary shell on the
//! developer's machine before any container sandboxing. A hostile
//! `devcontainer.json` cloned into a workspace would otherwise gain that
//! capability the moment a user runs `deacon up`. This module gates those
//! entry points behind an explicit trust decision.
//!
//! Production dotfiles installation runs **inside the container**. The library
//! still exposes a host-side dotfiles trust source for a future caller; the
//! CLI does not exec a workspace-sourced dotfiles install on the host.
//!
//! The trust set is persisted as a JSON file under the configured
//! `user_data_folder` (see [`trust_store_path`], default `~/.deacon/`). Entries
//! store the canonical (`fs::canonicalize`d) workspace path and a
//! last-trusted-at timestamp. Writes take an advisory lock and publish via a
//! unique temp file plus `rename`. On Windows, where `rename` does not replace
//! an existing file, the current file is moved to a unique `.bak` and restored
//! if the publish rename fails.
//!
//! The gate is **opt-in** (#892): with no configuration, [`resolve_policy`]
//! returns [`WorkspaceTrustPolicy::Off`] and host hooks run as they do in the
//! reference CLI. A machine owner enables it with `--workspace-trust` /
//! `DEACON_WORKSPACE_TRUST`, the `workspaceTrust` setting, or
//! `DEACON_NO_PROMPT=1` (which means `deny`). The containers.dev spec does not
//! mandate a workspace-trust check. See `SECURITY.md` and `CLAUDE.md` for the
//! rationale.

use crate::errors::{DeaconError, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use tracing::{debug, warn};

/// How long a trust-store writer waits for the advisory lock.
///
/// Bounded on purpose: these calls run from async command paths, and a plain
/// blocking `flock` on a tokio worker would stall every other future on that
/// thread. Mirrors the cache-index lock.
const TRUST_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Poll interval while the trust-store lock is contended.
const TRUST_LOCK_POLL: Duration = Duration::from_millis(20);

/// Process-local counter so concurrent writers in one process never share a temp path.
static TRUST_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// When set, the next Windows publish rename fails once so tests can observe
// that the previous store is restored. Consumed on the check.
#[cfg(test)]
thread_local! {
    static FAIL_TRUST_PUBLISH_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Which trust gate a machine owner asked for. Never read from the workspace.
///
/// `Off` is the default: host hooks run as they do in the reference CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceTrustMode {
    /// No gate; host hooks run, as in the reference CLI. The default.
    #[default]
    Off,
    /// Run host hooks only for workspaces in the trust store.
    Allowlist,
    /// Never run host hooks from a workspace.
    Deny,
}

impl WorkspaceTrustMode {
    /// Every accepted spelling, for error messages and `--help`.
    pub const VALUES: &'static [&'static str] = &["off", "allowlist", "deny"];

    /// The canonical spelling (`off`, `allowlist`, `deny`).
    pub fn as_str(self) -> &'static str {
        match self {
            WorkspaceTrustMode::Off => "off",
            WorkspaceTrustMode::Allowlist => "allowlist",
            WorkspaceTrustMode::Deny => "deny",
        }
    }
}

impl std::fmt::Display for WorkspaceTrustMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for WorkspaceTrustMode {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(WorkspaceTrustMode::Off),
            "allowlist" => Ok(WorkspaceTrustMode::Allowlist),
            "deny" => Ok(WorkspaceTrustMode::Deny),
            other => Err(format!(
                "invalid workspace trust mode `{other}`; expected one of: {}",
                WorkspaceTrustMode::VALUES.join(", ")
            )),
        }
    }
}

/// The machine-owner sources of a [`WorkspaceTrustMode`], below the one-shot
/// `--trust-workspace*` flags. [`resolve_policy`] applies them in field order.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrustModeSources {
    /// `--workspace-trust` or its `DEACON_WORKSPACE_TRUST` env (clap owns
    /// that precedence).
    pub explicit: Option<WorkspaceTrustMode>,
    /// `DEACON_NO_PROMPT=1`: the legacy spelling of `deny`.
    pub deacon_no_prompt: bool,
    /// The `workspaceTrust` key in the machine-owner `settings.json`.
    pub settings: Option<WorkspaceTrustMode>,
}

/// Policy governing how an untrusted workspace is handled at a host-side hook.
///
/// The default from [`resolve_policy`] is [`WorkspaceTrustPolicy::Off`].
/// [`WorkspaceTrustPolicy::AlwaysAllow`] is only selected by an explicit
/// `--trust-workspace` or `--trust-workspace-persist` flag.
#[derive(Debug, Clone)]
pub enum WorkspaceTrustPolicy {
    /// No gate was asked for: host hooks run, as in the reference CLI. The
    /// default (#892). Distinct from [`Self::AlwaysAllow`] so callers can say
    /// that the gate is off rather than that the workspace was trusted.
    Off,
    /// Skip the gate entirely. Selected only by `--trust-workspace` or
    /// `--trust-workspace-persist` (those flags also beat `DEACON_NO_PROMPT`).
    /// This is not the default.
    AlwaysAllow,
    /// Prompt the user interactively. In non-interactive contexts (no TTY) the
    /// caller should downgrade this to `Deny` — `DEACON_NO_PROMPT=1` makes
    /// that explicit.
    Prompt,
    /// Trust only if the workspace appears in the allowlist at this path.
    /// Adding entries is done via [`record_trusted_workspace`].
    Allowlist(PathBuf),
    /// Always deny. `--workspace-trust deny`, or `DEACON_NO_PROMPT=1`.
    Deny,
}

/// Outcome of a trust check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// Workspace is trusted; the host-side hook may run.
    Trusted,
    /// Workspace is not trusted; the caller MUST refuse to run the hook.
    Denied {
        /// Canonical workspace path that failed the check (best-effort: the
        /// original path is used if canonicalization fails).
        workspace: PathBuf,
        /// Short reason intended for logs / error messages.
        reason: String,
    },
}

/// Errors raised by the trust module itself (distinct from a `Denied` decision).
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// Failed to read or write the trust store.
    #[error("Failed to access workspace trust store at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Trust store on disk could not be parsed as JSON.
    #[error("Corrupt workspace trust store at {path}: {message}")]
    Corrupt { path: PathBuf, message: String },
    /// `revoke` was asked to forget a workspace that is not in the store.
    #[error("workspace `{path}` is not in the trust store")]
    NotFound { path: PathBuf },
}

impl From<TrustError> for DeaconError {
    fn from(err: TrustError) -> Self {
        DeaconError::Internal(crate::errors::InternalError::Generic {
            message: err.to_string(),
        })
    }
}

/// A single trusted-workspace record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustedWorkspace {
    /// Canonical (`fs::canonicalize`d) workspace path at the time it was
    /// added.
    pub path: PathBuf,
    /// Last-trusted-at timestamp in UTC.
    #[serde(rename = "lastTrustedAt", with = "time::serde::rfc3339")]
    pub last_trusted_at: OffsetDateTime,
}

impl TrustedWorkspace {
    /// RFC3339 rendering of [`Self::last_trusted_at`] for text CLI output.
    pub fn last_trusted_at_rfc3339(&self) -> String {
        self.last_trusted_at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| self.last_trusted_at.unix_timestamp().to_string())
    }
}

/// On-disk trust store. Serialized as `{ "workspaces": [...] }` for forward
/// compatibility with future top-level fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrustStore {
    #[serde(default)]
    pub workspaces: Vec<TrustedWorkspace>,
}

impl TrustStore {
    /// Returns true when an entry matches the given canonical path.
    pub fn contains(&self, canonical: &Path) -> bool {
        self.workspaces.iter().any(|w| w.path == canonical)
    }

    /// Insert-or-update an entry, refreshing the timestamp on existing matches.
    pub fn upsert(&mut self, canonical: PathBuf, now: OffsetDateTime) {
        if let Some(existing) = self.workspaces.iter_mut().find(|w| w.path == canonical) {
            existing.last_trusted_at = now;
        } else {
            self.workspaces.push(TrustedWorkspace {
                path: canonical,
                last_trusted_at: now,
            });
        }
    }

    /// Remove the entry whose canonical path matches. Returns whether an entry
    /// was removed. A miss leaves the store unchanged.
    pub fn remove(&mut self, canonical: &Path) -> bool {
        let before = self.workspaces.len();
        self.workspaces.retain(|w| w.path != canonical);
        self.workspaces.len() != before
    }
}

/// Resolve the host-side user-data root directory. When `user_data_folder` is
/// `None` we fall back to `~/.deacon/`. This is the single location all
/// machine-level deacon state lives under (the trust store, the read-only
/// `settings.json`, port-forward markers, …) so every consumer derives its
/// path from here rather than re-resolving the home directory.
pub fn user_data_root(user_data_folder: Option<&Path>) -> Result<PathBuf> {
    match user_data_folder {
        Some(p) => Ok(p.to_path_buf()),
        None => {
            let dirs = directories_next::BaseDirs::new().ok_or_else(|| {
                DeaconError::Internal(crate::errors::InternalError::Generic {
                    message: "Could not determine user home directory for user-data folder"
                        .to_string(),
                })
            })?;
            Ok(dirs.home_dir().join(".deacon"))
        }
    }
}

/// Derive the trust-store path under a `user_data_folder`. When
/// `user_data_folder` is `None` we fall back to `~/.deacon/` as the default
/// host-side user data root.
pub fn trust_store_path(user_data_folder: Option<&Path>) -> Result<PathBuf> {
    Ok(user_data_root(user_data_folder)?.join("trusted_workspaces.json"))
}

/// Best-effort canonicalization. When the path does not exist yet we fall back
/// to lexical normalization so callers can still compare/store the value.
///
/// This one deliberately still resolves symlinks, and must NOT be unified with
/// [`crate::workspace::absolutize`], which stopped doing so in #665. That change is about
/// what deacon *reports and mounts* — the path the user named. Trust is a security
/// boundary, and it has to key on the directory whose contents will actually be executed:
/// a trusted symlink that is later repointed at a different tree must not carry its trust
/// across, and an untrusted tree must not become trusted by being reached through a link.
pub fn canonicalize_workspace(workspace: &Path) -> PathBuf {
    match std::fs::canonicalize(workspace) {
        Ok(canon) => canon,
        Err(e) => {
            debug!(
                "canonicalize failed for {} ({}); using a lexical absolute path",
                workspace.display(),
                e
            );
            lexical_absolute(workspace)
        }
    }
}

/// Absolutize and collapse `.` / `..` without touching the filesystem.
///
/// Used when [`canonicalize_workspace`] cannot resolve the path because a
/// component does not exist (a revoked workspace that has been deleted).
/// Symlinks in the surviving prefix are not resolved; callers that need that
/// must use `fs::canonicalize` on a path that exists.
fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => return path.to_path_buf(),
        }
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        absolute
    } else {
        out
    }
}

/// Read the on-disk trust store, returning an empty store if the file is
/// missing. Uses `tokio::fs` so it is safe to call from async contexts.
pub async fn load_trust_store(path: &Path) -> std::result::Result<TrustStore, TrustError> {
    match tokio::fs::read(path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| TrustError::Corrupt {
            path: path.to_path_buf(),
            message: e.to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(TrustStore::default()),
        Err(e) => Err(TrustError::Io {
            path: path.to_path_buf(),
            source: e,
        }),
    }
}

/// Sibling lock file for `trusted_workspaces.json` (`trusted_workspaces.lock`).
fn trust_lock_path(store_path: &Path) -> PathBuf {
    store_path.with_extension("lock")
}

fn ensure_parent_dir(path: &Path) -> std::result::Result<(), TrustError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| TrustError::Io {
                path: parent.to_path_buf(),
                source: e,
            })?;
        }
    }
    Ok(())
}

/// Acquire the advisory lock guarding a trust-store read-modify-write.
///
/// The lock auto-releases when the returned file is dropped (or the holder
/// dies). `try_lock` plus a bounded poll keeps the wait off an indefinite
/// `flock` on an async worker; callers invoke this from `spawn_blocking`.
fn lock_trust_store(store_path: &Path) -> std::result::Result<std::fs::File, TrustError> {
    ensure_parent_dir(store_path)?;
    let lock_path = trust_lock_path(store_path);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| TrustError::Io {
            path: lock_path.clone(),
            source: e,
        })?;

    let deadline = std::time::Instant::now() + TRUST_LOCK_TIMEOUT;
    loop {
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(e) if e.kind() == fs2::lock_contended_error().kind() => {
                if std::time::Instant::now() >= deadline {
                    return Err(TrustError::Io {
                        path: lock_path,
                        source: std::io::Error::new(
                            ErrorKind::TimedOut,
                            "timed out waiting for the workspace trust store lock",
                        ),
                    });
                }
                std::thread::sleep(TRUST_LOCK_POLL);
            }
            Err(e) => {
                return Err(TrustError::Io {
                    path: lock_path,
                    source: e,
                });
            }
        }
    }
}

fn unique_sibling_path(store_path: &Path, kind: &str) -> PathBuf {
    let seq = TRUST_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = store_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("trusted_workspaces.json");
    let name = format!(".{file_name}.{kind}.{}.{}", std::process::id(), seq);
    match store_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

fn unique_temp_path(store_path: &Path) -> PathBuf {
    unique_sibling_path(store_path, "tmp")
}

/// Move `temp_path` onto `dest`.
///
/// Unix `rename` replaces `dest` atomically. Windows `rename` does not, so
/// that publish moves the current file aside to a unique `.bak` and restores
/// it if the new name fails to land.
fn publish_temp_over_dest(temp_path: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        publish_via_bak_swap(temp_path, dest)
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(temp_path, dest)
    }
}

/// Replace `dest` with `temp_path` without deleting `dest` first.
///
/// Windows `rename` fails when the destination exists. Deleting it first
/// would leave readers with no store and would drop the previous contents if
/// the process died before the new name landed. The sequence is:
///
/// 1. `rename(dest, bak)` — the previous bytes keep a name.
/// 2. `rename(temp, dest)` — the new file takes the store path.
/// 3. remove `bak`.
///
/// If step 2 fails, step 1 is undone (`rename(bak, dest)`), so the previous
/// store stays readable. A crash between steps 1 and 2 is the one window
/// where `dest` is absent: the previous bytes are the unique `.bak` sibling,
/// and a reader that finds no store fails closed. That window is two names
/// wide. The previous file is never deleted outright.
#[cfg(any(windows, test))]
fn publish_via_bak_swap(temp_path: &Path, dest: &Path) -> std::io::Result<()> {
    if !dest.exists() {
        return std::fs::rename(temp_path, dest);
    }
    let bak = unique_sibling_path(dest, "bak");
    std::fs::rename(dest, &bak)?;
    if let Err(e) = rename_publish_temp(temp_path, dest) {
        if let Err(restore_err) = std::fs::rename(&bak, dest) {
            return Err(std::io::Error::new(
                e.kind(),
                format!(
                    "{e}; failed to restore the previous trust store from {}: {restore_err}",
                    bak.display()
                ),
            ));
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(&bak);
    Ok(())
}

/// The temp → dest rename. Tests can force this to fail without touching the
/// aside or the restore rename.
#[cfg(any(windows, test))]
fn rename_publish_temp(temp_path: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_TRUST_PUBLISH_RENAME.with(|flag| flag.replace(false)) {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "injected trust-store publish failure",
        ));
    }
    std::fs::rename(temp_path, dest)
}

fn load_trust_store_sync(path: &Path) -> std::result::Result<TrustStore, TrustError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| TrustError::Corrupt {
            path: path.to_path_buf(),
            message: e.to_string(),
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(TrustStore::default()),
        Err(e) => Err(TrustError::Io {
            path: path.to_path_buf(),
            source: e,
        }),
    }
}

/// Publish `store` to `path` without taking the lock.
///
/// Callers that read-modify-write MUST already hold [`lock_trust_store`].
/// The publish writes a unique temp file in the same directory and moves it
/// onto `path`. On Unix that move is one replacing `rename`. On Windows the
/// current file is moved to a unique `.bak` first and restored if the publish
/// rename fails (see `publish_via_bak_swap`).
fn save_trust_store_unlocked(
    path: &Path,
    store: &TrustStore,
) -> std::result::Result<(), TrustError> {
    ensure_parent_dir(path)?;

    let mut json = serde_json::to_string_pretty(store).map_err(|e| TrustError::Corrupt {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    json.push('\n');

    let temp_path = unique_temp_path(path);
    if let Err(e) = std::fs::write(&temp_path, json.as_bytes()) {
        return Err(TrustError::Io {
            path: temp_path,
            source: e,
        });
    }

    if let Err(e) = publish_temp_over_dest(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(TrustError::Io {
            path: path.to_path_buf(),
            source: e,
        });
    }
    Ok(())
}

async fn with_trust_lock<T, F>(path: &Path, op: F) -> std::result::Result<T, TrustError>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, TrustError> + Send + 'static,
{
    let path_for_task = path.to_path_buf();
    let path_for_err = path_for_task.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = lock_trust_store(&path_for_task)?;
        op()
    })
    .await
    .map_err(|e| TrustError::Io {
        path: path_for_err,
        source: std::io::Error::other(format!("trust store task failed: {e}")),
    })?
}

/// Persist the trust store atomically under the advisory lock.
///
/// Writes to a unique sibling temp file and publishes it onto `path`. On Unix
/// `rename` replaces the existing file, so a crash leaves either the previous
/// file or the new file — never a partial one. On Windows the current file is
/// moved aside to a unique `.bak` and restored if the publish rename fails; a
/// crash in that short aside window leaves the previous bytes in the `.bak`
/// and no file at `path` (readers fail closed). Concurrent writers serialize
/// on the lock so two read-modify-write sequences cannot tear the file or
/// share a temp path.
pub async fn save_trust_store(
    path: &Path,
    store: &TrustStore,
) -> std::result::Result<(), TrustError> {
    let path_for_save = path.to_path_buf();
    let store = store.clone();
    with_trust_lock(path, move || {
        save_trust_store_unlocked(&path_for_save, &store)
    })
    .await
}

/// Persist `workspace` (canonicalized) into the store at
/// `trust_store_path(user_data_folder)`.
///
/// The load, upsert, and save run under one advisory lock.
pub async fn record_trusted_workspace(
    workspace: &Path,
    user_data_folder: Option<&Path>,
) -> Result<()> {
    let store_path = trust_store_path(user_data_folder)?;
    let workspace = workspace.to_path_buf();
    let store_path_for_op = store_path.clone();
    with_trust_lock(&store_path, move || {
        let mut store = load_trust_store_sync(&store_path_for_op)?;
        let canon = canonicalize_workspace(&workspace);
        store.upsert(canon, OffsetDateTime::now_utc());
        save_trust_store_unlocked(&store_path_for_op, &store)
    })
    .await?;
    Ok(())
}

/// Remove `workspace` (canonicalized) from the store at
/// `trust_store_path(user_data_folder)`.
///
/// Returns [`TrustError::NotFound`] when no entry matches. A corrupt store is
/// returned as [`TrustError::Corrupt`] and is not rewritten.
pub async fn revoke_trusted_workspace(
    workspace: &Path,
    user_data_folder: Option<&Path>,
) -> std::result::Result<(), TrustError> {
    let store_path = trust_store_path(user_data_folder).map_err(|e| TrustError::Io {
        path: PathBuf::from("trusted_workspaces.json"),
        source: std::io::Error::other(e.to_string()),
    })?;
    let workspace = workspace.to_path_buf();
    let store_path_for_op = store_path.clone();
    with_trust_lock(&store_path, move || {
        let mut store = load_trust_store_sync(&store_path_for_op)?;
        let canon = canonicalize_workspace(&workspace);
        if !store.remove(&canon) {
            return Err(TrustError::NotFound { path: canon });
        }
        save_trust_store_unlocked(&store_path_for_op, &store)
    })
    .await
}

/// Read `DEACON_NO_PROMPT`. `1`, `true`, and `yes` (case-insensitive) are
/// truthy; anything else, including unset, is false.
///
/// Env-only: there is no backing CLI flag. [`resolve_policy`] applies explicit
/// trust flags before this deny.
pub fn deacon_no_prompt_from_env() -> bool {
    std::env::var("DEACON_NO_PROMPT")
        .ok()
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            v == "1" || v == "true" || v == "yes"
        })
        .unwrap_or(false)
}

/// Apply the trust policy to a workspace path.
///
/// The host-facing CLI assembles a `WorkspaceTrustPolicy` per invocation (from
/// `--trust-workspace*` flags, the `DEACON_NO_PROMPT` env var, and the
/// default), then invokes this function before any host-side shell exec.
///
/// `Prompt` is conservatively treated as `Deny` in this synchronous core API —
/// the CLI is responsible for translating a `Prompt` decision into an actual
/// interactive prompt when stdin is a TTY. This keeps the core trust gate
/// async-safe and IO-free apart from the (already async) store load.
pub async fn check_workspace_trust(
    workspace: &Path,
    policy: WorkspaceTrustPolicy,
) -> Result<TrustDecision> {
    let canon = canonicalize_workspace(workspace);
    match policy {
        WorkspaceTrustPolicy::Off | WorkspaceTrustPolicy::AlwaysAllow => Ok(TrustDecision::Trusted),
        WorkspaceTrustPolicy::Deny => Ok(TrustDecision::Denied {
            workspace: canon,
            reason: "workspace trust mode is `deny` (--workspace-trust deny, \
                     DEACON_WORKSPACE_TRUST=deny, the workspaceTrust setting, or DEACON_NO_PROMPT=1)"
                .to_string(),
        }),
        WorkspaceTrustPolicy::Prompt => {
            // Core surface treats Prompt as Deny — caller should resolve
            // interactivity above this layer.
            Ok(TrustDecision::Denied {
                workspace: canon,
                reason: "interactive prompt required but not available in this context".to_string(),
            })
        }
        WorkspaceTrustPolicy::Allowlist(store_path) => {
            let store = match load_trust_store(&store_path).await {
                Ok(store) => store,
                Err(TrustError::Corrupt { path, message }) => {
                    // Fail closed on corrupt store.
                    warn!(
                        "Workspace trust store at {} is corrupt: {}",
                        path.display(),
                        message
                    );
                    return Ok(TrustDecision::Denied {
                        workspace: canon,
                        reason: format!("trust store corrupt at {}", path.display()),
                    });
                }
                Err(e) => return Err(e.into()),
            };
            if store.contains(&canon) {
                Ok(TrustDecision::Trusted)
            } else {
                Ok(TrustDecision::Denied {
                    workspace: canon,
                    reason: format!("workspace not in allowlist at {}", store_path.display()),
                })
            }
        }
    }
}

/// Resolve a [`WorkspaceTrustPolicy`] from machine-owner inputs.
///
/// Precedence, first match wins:
/// 1. `trust_one_shot` or `trust_persist` (`--trust-workspace[-persist]`) →
///    `AlwaysAllow`, in every mode.
/// 2. `sources.explicit` (`--workspace-trust` / `DEACON_WORKSPACE_TRUST`).
/// 3. `sources.deacon_no_prompt` (`DEACON_NO_PROMPT=1`) → `deny`.
/// 4. `sources.settings` (the `workspaceTrust` setting).
/// 5. `off`: no gate, as in the reference CLI (#892).
///
/// `allowlist` maps to `Allowlist(trust_store_path(user_data_folder))`. Never
/// pass a workspace-sourced value: a repository must not be able to switch
/// its own gate off.
pub fn resolve_policy(
    trust_one_shot: bool,
    trust_persist: bool,
    sources: TrustModeSources,
    user_data_folder: Option<&Path>,
) -> Result<WorkspaceTrustPolicy> {
    if trust_one_shot || trust_persist {
        return Ok(WorkspaceTrustPolicy::AlwaysAllow);
    }
    let mode = sources
        .explicit
        .or(sources.deacon_no_prompt.then_some(WorkspaceTrustMode::Deny))
        .or(sources.settings)
        .unwrap_or_default();
    Ok(match mode {
        WorkspaceTrustMode::Off => WorkspaceTrustPolicy::Off,
        WorkspaceTrustMode::Deny => WorkspaceTrustPolicy::Deny,
        WorkspaceTrustMode::Allowlist => {
            WorkspaceTrustPolicy::Allowlist(trust_store_path(user_data_folder)?)
        }
    })
}

/// [`resolve_policy`] with its machine-owner sources gathered: `explicit`
/// from the CLI tier (`--workspace-trust` / `DEACON_WORKSPACE_TRUST`),
/// `DEACON_NO_PROMPT` from the environment, and the `workspaceTrust` setting
/// from `{user_data_folder}/settings.json`. A bad setting is an error, so a
/// typo cannot silently leave the gate off.
pub fn resolve_host_policy(
    trust_one_shot: bool,
    trust_persist: bool,
    explicit: Option<WorkspaceTrustMode>,
    user_data_folder: Option<&Path>,
) -> Result<WorkspaceTrustPolicy> {
    let settings = crate::settings::Settings::load(user_data_folder)?
        .workspace_trust_mode()
        .map_err(DeaconError::from)?;
    resolve_policy(
        trust_one_shot,
        trust_persist,
        TrustModeSources {
            explicit,
            deacon_no_prompt: deacon_no_prompt_from_env(),
            settings,
        },
        user_data_folder,
    )
}

/// Convert a `Denied` [`TrustDecision`] into a [`DeaconError::WorkspaceUntrusted`].
///
/// `Trusted` decisions become `Ok(())` so call sites can write
/// `decision_to_result(check_workspace_trust(...).await?)?` and have the
/// gate behave like any other fallible step.
pub fn decision_to_result(decision: TrustDecision) -> Result<()> {
    match decision {
        TrustDecision::Trusted => Ok(()),
        TrustDecision::Denied { workspace, reason } => {
            let instructions = opt_in_instructions(&workspace);
            Err(DeaconError::WorkspaceUntrusted {
                workspace,
                reason,
                instructions,
            })
        }
    }
}

/// Render the user-facing opt-in instructions emitted when a host-side hook is
/// refused. Kept here so the wording is consistent between `up` (initialize)
/// and dotfiles call sites.
pub fn opt_in_instructions(workspace: &Path) -> String {
    format!(
        "Refusing to run host-side lifecycle hooks for workspace `{}`: workspace trust is \
         enabled on this machine and the workspace is not trusted.\n\
         Re-run with one of:\n  \
         --trust-workspace             (trust it for this invocation)\n  \
         --trust-workspace-persist     (trust it now and remember it; consulted only in \
         `allowlist` mode)\n  \
         --workspace-trust off         (no gate for this invocation, as in the reference CLI)\n\
         `deny` mode (DEACON_NO_PROMPT=1 or DEACON_WORKSPACE_TRUST=deny) ignores the trust \
         store; for automated runs pass --trust-workspace for the workspaces you mean to run, \
         or use `allowlist` mode with a pre-populated store.",
        workspace.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_workspace(tmp: &TempDir, name: &str) -> PathBuf {
        let p = tmp.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Stores written before the chrono → time migration must still load.
    /// chrono serialized `DateTime<Utc>` as RFC 3339 with a `Z` offset and
    /// as many fractional digits as the value needed.
    #[test]
    fn loads_store_written_by_chrono() {
        let json = r#"{"workspaces":[
            {"path":"/a","lastTrustedAt":"2026-06-08T14:03:22.123456789Z"},
            {"path":"/b","lastTrustedAt":"2026-06-08T14:03:22Z"}
        ]}"#;
        let store: TrustStore = serde_json::from_str(json).unwrap();
        assert_eq!(store.workspaces.len(), 2);
        assert_eq!(
            store.workspaces[0].last_trusted_at.nanosecond(),
            123_456_789
        );
        assert_eq!(
            store.workspaces[1].last_trusted_at.unix_timestamp(),
            1_780_927_402
        );
    }

    #[tokio::test]
    async fn always_allow_returns_trusted() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let decision = check_workspace_trust(&ws, WorkspaceTrustPolicy::AlwaysAllow)
            .await
            .unwrap();
        assert_eq!(decision, TrustDecision::Trusted);
    }

    #[tokio::test]
    async fn deny_returns_denied() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let decision = check_workspace_trust(&ws, WorkspaceTrustPolicy::Deny)
            .await
            .unwrap();
        assert!(matches!(decision, TrustDecision::Denied { .. }));
    }

    #[tokio::test]
    async fn prompt_is_denied_in_core_api() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let decision = check_workspace_trust(&ws, WorkspaceTrustPolicy::Prompt)
            .await
            .unwrap();
        assert!(matches!(decision, TrustDecision::Denied { .. }));
    }

    #[tokio::test]
    async fn allowlist_match_after_record() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "trusted");
        let store_path = tmp.path().join("trusted_workspaces.json");

        // Miss before recording.
        let miss = check_workspace_trust(&ws, WorkspaceTrustPolicy::Allowlist(store_path.clone()))
            .await
            .unwrap();
        assert!(matches!(miss, TrustDecision::Denied { .. }));

        // Record and re-check.
        let mut store = TrustStore::default();
        store.upsert(canonicalize_workspace(&ws), OffsetDateTime::now_utc());
        save_trust_store(&store_path, &store).await.unwrap();
        let hit = check_workspace_trust(&ws, WorkspaceTrustPolicy::Allowlist(store_path))
            .await
            .unwrap();
        assert_eq!(hit, TrustDecision::Trusted);
    }

    #[tokio::test]
    async fn allowlist_miss_for_sibling() {
        let tmp = TempDir::new().unwrap();
        let trusted = make_workspace(&tmp, "trusted");
        let untrusted = make_workspace(&tmp, "untrusted");
        let store_path = tmp.path().join("trusted_workspaces.json");

        let mut store = TrustStore::default();
        store.upsert(canonicalize_workspace(&trusted), OffsetDateTime::now_utc());
        save_trust_store(&store_path, &store).await.unwrap();

        let decision =
            check_workspace_trust(&untrusted, WorkspaceTrustPolicy::Allowlist(store_path))
                .await
                .unwrap();
        assert!(matches!(decision, TrustDecision::Denied { .. }));
    }

    #[tokio::test]
    async fn persistence_round_trip() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "round-trip");
        let store_path = tmp.path().join("trusted_workspaces.json");

        let now = OffsetDateTime::now_utc();
        let mut store = TrustStore::default();
        store.upsert(canonicalize_workspace(&ws), now);
        save_trust_store(&store_path, &store).await.unwrap();

        let loaded = load_trust_store(&store_path).await.unwrap();
        assert_eq!(loaded.workspaces.len(), 1);
        assert_eq!(loaded.workspaces[0].path, canonicalize_workspace(&ws));
        // Timestamp round-trips at second granularity at minimum.
        assert_eq!(loaded.workspaces[0].last_trusted_at, now);
    }

    #[tokio::test]
    async fn upsert_refreshes_timestamp_no_duplicates() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let store_path = tmp.path().join("store.json");

        record_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap();
        // Re-record the same workspace; must not duplicate.
        record_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap();

        let expected_path = trust_store_path(Some(tmp.path())).unwrap();
        assert_eq!(expected_path, tmp.path().join("trusted_workspaces.json"));
        let _ = store_path; // path constructed inline for symmetry above
        let loaded = load_trust_store(&expected_path).await.unwrap();
        assert_eq!(loaded.workspaces.len(), 1);
    }

    #[tokio::test]
    async fn atomic_write_no_partial_file_on_simulated_failure() {
        // Crash safety: a unique temp that is never renamed must not replace
        // the published file, and a successful save must leave no temp behind.
        let tmp = TempDir::new().unwrap();
        let store_path = tmp.path().join("trusted_workspaces.json");

        let mut store = TrustStore::default();
        store.upsert(PathBuf::from("/good/path"), OffsetDateTime::now_utc());
        save_trust_store(&store_path, &store).await.unwrap();
        let bytes_before = tokio::fs::read(&store_path).await.unwrap();

        // An abandoned unique temp (the crash-before-rename case) is not the
        // published file. A fixed sibling name is no longer reused, so a stale
        // `.tmp` from an older writer is left alone rather than clobbered.
        let abandoned = tmp.path().join("abandoned-partial.bin");
        tokio::fs::write(&abandoned, b"PARTIAL_GARBAGE")
            .await
            .unwrap();
        let stale_fixed = tmp.path().join(".trusted_workspaces.json.tmp");
        tokio::fs::write(&stale_fixed, b"OLD_FIXED_TEMP")
            .await
            .unwrap();

        store.upsert(PathBuf::from("/another/path"), OffsetDateTime::now_utc());
        save_trust_store(&store_path, &store).await.unwrap();

        let bytes_after = tokio::fs::read(&store_path).await.unwrap();
        assert_ne!(bytes_before, bytes_after);
        let loaded = load_trust_store(&store_path).await.unwrap();
        assert_eq!(loaded.workspaces.len(), 2);
        assert!(abandoned.exists(), "abandoned temp is not the publish path");
        assert!(
            stale_fixed.exists(),
            "a fixed temp name is no longer the publish path"
        );
        let our_temps: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".trusted_workspaces.json.tmp.")
            })
            .collect();
        assert!(
            our_temps.is_empty(),
            "successful save must not leave its unique temp behind: {our_temps:?}"
        );
    }

    #[test]
    fn remove_hit_and_miss() {
        let mut store = TrustStore::default();
        let now = OffsetDateTime::now_utc();
        store.upsert(PathBuf::from("/a"), now);
        store.upsert(PathBuf::from("/b"), now);
        assert!(!store.remove(Path::new("/missing")));
        assert_eq!(store.workspaces.len(), 2);
        assert!(store.remove(Path::new("/a")));
        assert_eq!(store.workspaces.len(), 1);
        assert!(!store.contains(Path::new("/a")));
        assert!(store.contains(Path::new("/b")));
    }

    #[tokio::test]
    async fn revoke_removes_canonical_entry() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "revoke-me");
        record_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap();
        revoke_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap();
        let loaded = load_trust_store(&trust_store_path(Some(tmp.path())).unwrap())
            .await
            .unwrap();
        assert!(loaded.workspaces.is_empty());
        let decision = check_workspace_trust(
            &ws,
            WorkspaceTrustPolicy::Allowlist(trust_store_path(Some(tmp.path())).unwrap()),
        )
        .await
        .unwrap();
        assert!(matches!(decision, TrustDecision::Denied { .. }));
    }

    #[tokio::test]
    async fn revoke_missing_is_not_found_and_preserves_store() {
        let tmp = TempDir::new().unwrap();
        let kept = make_workspace(&tmp, "kept");
        let missing = make_workspace(&tmp, "missing");
        record_trusted_workspace(&kept, Some(tmp.path()))
            .await
            .unwrap();
        let err = revoke_trusted_workspace(&missing, Some(tmp.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, TrustError::NotFound { .. }));
        let loaded = load_trust_store(&trust_store_path(Some(tmp.path())).unwrap())
            .await
            .unwrap();
        assert_eq!(loaded.workspaces.len(), 1);
    }

    #[tokio::test]
    async fn revoke_deleted_workspace_matches_lexical_spelling() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "revoke-gone");
        record_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap();
        let stored = canonicalize_workspace(&ws);
        std::fs::remove_dir_all(&ws).unwrap();
        let spelling = stored
            .parent()
            .unwrap()
            .join("missing-dir")
            .join("..")
            .join(stored.file_name().unwrap());
        assert!(
            std::fs::canonicalize(&spelling).is_err(),
            "the spelling must miss canonicalize so the lexical fallback is what matches"
        );
        revoke_trusted_workspace(&spelling, Some(tmp.path()))
            .await
            .unwrap();
        let loaded = load_trust_store(&trust_store_path(Some(tmp.path())).unwrap())
            .await
            .unwrap();
        assert!(loaded.workspaces.is_empty());
    }

    #[tokio::test]
    async fn revoke_corrupt_store_errors_without_rewriting() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let store_path = trust_store_path(Some(tmp.path())).unwrap();
        std::fs::create_dir_all(tmp.path()).unwrap();
        std::fs::write(&store_path, b"{not valid json").unwrap();
        let err = revoke_trusted_workspace(&ws, Some(tmp.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, TrustError::Corrupt { .. }));
        let bytes = std::fs::read(&store_path).unwrap();
        assert_eq!(bytes, b"{not valid json");
    }

    #[tokio::test]
    async fn concurrent_writers_leave_a_well_formed_store() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut workspaces = Vec::new();
        for i in 0..8 {
            workspaces.push(make_workspace(&tmp, &format!("ws{i}")));
        }

        let mut set = tokio::task::JoinSet::new();
        for ws in &workspaces {
            let dir = dir.clone();
            let ws = ws.clone();
            set.spawn(async move {
                record_trusted_workspace(&ws, Some(&dir)).await.unwrap();
            });
        }
        let victim = workspaces[0].clone();
        let dir_revoke = dir.clone();
        set.spawn(async move {
            let _ = revoke_trusted_workspace(&victim, Some(&dir_revoke)).await;
        });
        while let Some(joined) = set.join_next().await {
            joined.unwrap();
        }

        let loaded = load_trust_store(&trust_store_path(Some(&dir)).unwrap())
            .await
            .unwrap();
        let mut seen = std::collections::HashSet::new();
        for entry in &loaded.workspaces {
            assert!(
                seen.insert(entry.path.clone()),
                "duplicate path {}",
                entry.path.display()
            );
            assert!(
                workspaces
                    .iter()
                    .any(|ws| canonicalize_workspace(ws) == entry.path),
                "unexpected path {}",
                entry.path.display()
            );
        }
        assert!(
            loaded.workspaces.len() >= 7 && loaded.workspaces.len() <= 8,
            "expected 7 or 8 entries, got {}",
            loaded.workspaces.len()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_repoint_does_not_keep_trust() {
        let tmp = TempDir::new().unwrap();
        let target_a = make_workspace(&tmp, "target-a");
        let target_b = make_workspace(&tmp, "target-b");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target_a, &link).unwrap();

        record_trusted_workspace(&link, Some(tmp.path()))
            .await
            .unwrap();
        let store_path = trust_store_path(Some(tmp.path())).unwrap();
        let hit = check_workspace_trust(&link, WorkspaceTrustPolicy::Allowlist(store_path.clone()))
            .await
            .unwrap();
        assert_eq!(hit, TrustDecision::Trusted);

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target_b, &link).unwrap();
        let miss =
            check_workspace_trust(&link, WorkspaceTrustPolicy::Allowlist(store_path.clone()))
                .await
                .unwrap();
        assert!(matches!(miss, TrustDecision::Denied { .. }));

        let still = check_workspace_trust(&target_a, WorkspaceTrustPolicy::Allowlist(store_path))
            .await
            .unwrap();
        assert_eq!(still, TrustDecision::Trusted);
    }

    #[test]
    fn resolve_policy_trust_flags_beat_no_prompt() {
        let tmp = TempDir::new().unwrap();
        let deny = TrustModeSources {
            explicit: Some(WorkspaceTrustMode::Deny),
            deacon_no_prompt: true,
            settings: Some(WorkspaceTrustMode::Deny),
        };
        let one_shot = resolve_policy(true, false, deny, Some(tmp.path())).unwrap();
        assert!(matches!(one_shot, WorkspaceTrustPolicy::AlwaysAllow));
        let persist = resolve_policy(false, true, deny, Some(tmp.path())).unwrap();
        assert!(matches!(persist, WorkspaceTrustPolicy::AlwaysAllow));
    }

    #[tokio::test]
    async fn corrupt_store_yields_denied_decision() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let store_path = tmp.path().join("trusted_workspaces.json");
        tokio::fs::write(&store_path, b"{not valid json")
            .await
            .unwrap();

        let decision = check_workspace_trust(&ws, WorkspaceTrustPolicy::Allowlist(store_path))
            .await
            .unwrap();
        assert!(matches!(decision, TrustDecision::Denied { .. }));
    }

    #[test]
    fn opt_in_instructions_mentions_flags() {
        let msg = opt_in_instructions(Path::new("/repo"));
        assert!(msg.contains("--trust-workspace"));
        assert!(msg.contains("--trust-workspace-persist"));
        assert!(msg.contains("--workspace-trust off"));
        assert!(msg.contains("/repo"));
        // #892: it used to advise DEACON_NO_PROMPT=1 plus a pre-populated
        // store, which cannot work: `deny` never reads the store.
        assert!(msg.contains("ignores the trust store"));
        assert!(!msg.contains("to fail closed and pre-populate"));
    }

    #[test]
    fn resolve_policy_trust_one_shot_means_always_allow() {
        let tmp = TempDir::new().unwrap();
        let p = resolve_policy(true, false, TrustModeSources::default(), Some(tmp.path())).unwrap();
        assert!(matches!(p, WorkspaceTrustPolicy::AlwaysAllow));
    }

    #[test]
    fn resolve_policy_trust_persist_means_always_allow() {
        let tmp = TempDir::new().unwrap();
        let p = resolve_policy(false, true, TrustModeSources::default(), Some(tmp.path())).unwrap();
        assert!(matches!(p, WorkspaceTrustPolicy::AlwaysAllow));
    }

    fn sources(
        explicit: Option<WorkspaceTrustMode>,
        deacon_no_prompt: bool,
        settings: Option<WorkspaceTrustMode>,
    ) -> TrustModeSources {
        TrustModeSources {
            explicit,
            deacon_no_prompt,
            settings,
        }
    }

    #[test]
    fn resolve_policy_no_prompt_means_deny() {
        let tmp = TempDir::new().unwrap();
        let p = resolve_policy(false, false, sources(None, true, None), Some(tmp.path())).unwrap();
        assert!(matches!(p, WorkspaceTrustPolicy::Deny));
    }

    /// #892: with nothing configured there is no gate, as in the reference CLI.
    #[test]
    fn resolve_policy_default_is_off() {
        let tmp = TempDir::new().unwrap();
        let p =
            resolve_policy(false, false, TrustModeSources::default(), Some(tmp.path())).unwrap();
        assert!(matches!(p, WorkspaceTrustPolicy::Off), "got {p:?}");
    }

    #[test]
    fn resolve_policy_allowlist_names_the_store() {
        let tmp = TempDir::new().unwrap();
        for s in [
            sources(Some(WorkspaceTrustMode::Allowlist), false, None),
            sources(None, false, Some(WorkspaceTrustMode::Allowlist)),
        ] {
            match resolve_policy(false, false, s, Some(tmp.path())).unwrap() {
                WorkspaceTrustPolicy::Allowlist(path) => {
                    assert!(path.ends_with("trusted_workspaces.json"));
                }
                other => panic!("expected Allowlist, got {other:?}"),
            }
        }
    }

    /// Flag/env beats DEACON_NO_PROMPT, which beats the setting.
    #[test]
    fn resolve_policy_mode_precedence() {
        let tmp = TempDir::new().unwrap();
        let resolve = |s| resolve_policy(false, false, s, Some(tmp.path())).unwrap();
        assert!(matches!(
            resolve(sources(
                Some(WorkspaceTrustMode::Off),
                true,
                Some(WorkspaceTrustMode::Deny)
            )),
            WorkspaceTrustPolicy::Off
        ));
        assert!(matches!(
            resolve(sources(None, true, Some(WorkspaceTrustMode::Off))),
            WorkspaceTrustPolicy::Deny
        ));
        assert!(matches!(
            resolve(sources(None, false, Some(WorkspaceTrustMode::Deny))),
            WorkspaceTrustPolicy::Deny
        ));
        assert!(matches!(
            resolve(sources(None, false, Some(WorkspaceTrustMode::Off))),
            WorkspaceTrustPolicy::Off
        ));
    }

    #[test]
    fn workspace_trust_mode_parses_every_spelling() {
        for (raw, mode) in [
            ("off", WorkspaceTrustMode::Off),
            ("allowlist", WorkspaceTrustMode::Allowlist),
            ("DENY", WorkspaceTrustMode::Deny),
            (" Allowlist ", WorkspaceTrustMode::Allowlist),
        ] {
            assert_eq!(raw.parse::<WorkspaceTrustMode>().unwrap(), mode);
            assert_eq!(mode.as_str().parse::<WorkspaceTrustMode>().unwrap(), mode);
        }
        let err = "on".parse::<WorkspaceTrustMode>().unwrap_err();
        assert!(err.contains("off, allowlist, deny"), "{err}");
    }

    #[tokio::test]
    async fn off_policy_trusts_any_workspace() {
        let tmp = TempDir::new().unwrap();
        let ws = make_workspace(&tmp, "ws");
        let decision = check_workspace_trust(&ws, WorkspaceTrustPolicy::Off)
            .await
            .unwrap();
        assert_eq!(decision, TrustDecision::Trusted);
    }

    #[test]
    fn decision_to_result_trusted_is_ok() {
        assert!(decision_to_result(TrustDecision::Trusted).is_ok());
    }

    #[test]
    fn decision_to_result_denied_is_workspace_untrusted() {
        let err = decision_to_result(TrustDecision::Denied {
            workspace: PathBuf::from("/repo"),
            reason: "test".to_string(),
        })
        .unwrap_err();
        assert!(matches!(err, DeaconError::WorkspaceUntrusted { .. }));
        let msg = err.to_string();
        assert!(msg.contains("/repo"));
        assert!(msg.contains("--trust-workspace"));
    }

    #[test]
    fn bak_swap_replaces_destination_and_removes_bak() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("trusted_workspaces.json");
        std::fs::write(&dest, b"old-store").unwrap();
        let temp = unique_temp_path(&dest);
        std::fs::write(&temp, b"new-store").unwrap();

        publish_via_bak_swap(&temp, &dest).unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"new-store");
        assert!(!temp.exists(), "published temp must be renamed away");
        let names = sibling_names(tmp.path());
        assert!(
            names.iter().all(|name| !name.contains(".bak.")),
            "successful publish must remove the aside file: {names:?}"
        );
    }

    #[test]
    fn bak_swap_restores_destination_when_publish_rename_fails() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("trusted_workspaces.json");
        std::fs::write(&dest, b"old-store").unwrap();
        let temp = unique_temp_path(&dest);
        std::fs::write(&temp, b"new-store").unwrap();

        FAIL_TRUST_PUBLISH_RENAME.with(|flag| flag.set(true));
        let err = publish_via_bak_swap(&temp, &dest).unwrap_err();
        assert!(
            err.to_string()
                .contains("injected trust-store publish failure"),
            "{err}"
        );

        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"old-store",
            "the previous store must stay readable when publish fails"
        );
        assert_eq!(std::fs::read(&temp).unwrap(), b"new-store");
        let names = sibling_names(tmp.path());
        assert!(
            names.iter().all(|name| !name.contains(".bak.")),
            "failed publish must restore the aside file onto dest: {names:?}"
        );
    }

    /// The save path on Windows uses the bak-swap. Forcing the publish rename
    /// to fail must leave the original store readable.
    #[cfg(windows)]
    #[test]
    fn windows_save_failure_leaves_original_store_readable() {
        let tmp = TempDir::new().unwrap();
        let store_path = tmp.path().join("trusted_workspaces.json");
        let mut store = TrustStore::default();
        store.upsert(
            PathBuf::from("/original/workspace"),
            OffsetDateTime::now_utc(),
        );
        save_trust_store_unlocked(&store_path, &store).unwrap();
        let before = std::fs::read(&store_path).unwrap();

        store.upsert(
            PathBuf::from("/should/not/publish"),
            OffsetDateTime::now_utc(),
        );
        FAIL_TRUST_PUBLISH_RENAME.with(|flag| flag.set(true));
        let err = save_trust_store_unlocked(&store_path, &store).unwrap_err();
        assert!(
            err.to_string()
                .contains("injected trust-store publish failure"),
            "{err}"
        );

        let after = std::fs::read(&store_path).unwrap();
        assert_eq!(before, after);
        let loaded = load_trust_store_sync(&store_path).unwrap();
        assert!(loaded.contains(Path::new("/original/workspace")));
        assert!(!loaded.contains(Path::new("/should/not/publish")));
        let names = sibling_names(tmp.path());
        assert!(
            names.iter().all(|name| !name.contains(".bak.")),
            "restore must not leave the previous store only in the aside file: {names:?}"
        );
    }

    fn sibling_names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}

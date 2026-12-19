//! Host-global host-port allocation registry (`forwarded_ports.json`).
//!
//! Allocations live in `{user_data_folder}/forwarded_ports.json`, shared by
//! every forwarder on the host. The allocate-and-bind critical section is
//! serialized with an advisory `fs2` `flock` on a sibling lock file, and
//! writes use the atomic temp-file + `fs::rename` pattern (mirrors
//! `cache/disk.rs::save_index`). Every `host_port` is unique file-wide
//! (FR-008 / SC-004).

use std::fs::File;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use super::daemon::pid_alive;
use super::{PortForwardError, RegistryEntry, Result, registry_path};

/// Lowest unprivileged host port we will allocate (never require host root).
const MIN_HOST_PORT: u16 = 1024;

/// On-disk shape of `forwarded_ports.json` (binding contract —
/// `contracts/registry.schema.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    entries: Vec<RegistryEntry>,
}

impl Default for RegistryFile {
    fn default() -> Self {
        RegistryFile {
            version: 1,
            entries: Vec::new(),
        }
    }
}

/// The result of allocating (and binding) a host port for a forward.
#[derive(Debug)]
pub struct Allocation {
    /// The allocated loopback host port (always >= 1024).
    pub host_port: u16,
    /// The host port the allocator tried first: the explicitly requested host
    /// port of a `HOST:CONTAINER` spec, else the container port (#824).
    pub preferred_port: u16,
    /// `true` if `host_port != preferred_port` (drives the remap report).
    pub remapped: bool,
    /// The reserved listener, already bound to `127.0.0.1:host_port`.
    pub listener: TcpListener,
}

/// Acquire the advisory lock guarding forwarder state (registry + markers).
///
/// Shared by registry mutations, marker publish/remove, and `clean`'s marker
/// deletion so a concurrent `up` cannot have a freshly written live marker
/// wiped by a cleanup that planned against a prior dead pid.
///
/// The lock auto-releases when the returned `File` is dropped (or the process
/// dies), which is the crash-safety the multi-container requirement needs.
pub fn lock_state(user_data_folder: Option<&Path>) -> Result<File> {
    lock(user_data_folder)
}

/// Acquire the advisory lock guarding the allocate-and-bind critical section.
///
/// The lock auto-releases when `lock` is dropped (or the process dies), which
/// is the crash-safety the multi-container requirement needs.
fn lock(user_data_folder: Option<&Path>) -> Result<File> {
    let reg = registry_path(user_data_folder)?;
    if let Some(parent) = reg.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            PortForwardError::io(format!("create registry dir {}", parent.display()), e)
        })?;
    }
    let lock_path = reg.with_extension("lock");
    let file = File::create(&lock_path)
        .map_err(|e| PortForwardError::io(format!("create lock {}", lock_path.display()), e))?;
    FileExt::lock_exclusive(&file).map_err(|e| PortForwardError::io("acquire registry lock", e))?;
    Ok(file)
}

/// Load the registry file (empty default when absent).
fn load(user_data_folder: Option<&Path>) -> Result<RegistryFile> {
    let path = registry_path(user_data_folder)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| PortForwardError::serde(format!("parse {}", path.display()), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RegistryFile::default()),
        Err(e) => Err(PortForwardError::io(format!("read {}", path.display()), e)),
    }
}

/// Atomically persist the registry (temp file + `fs::rename`).
fn save(user_data_folder: Option<&Path>, registry: &RegistryFile) -> Result<()> {
    let path = registry_path(user_data_folder)?;
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let content = serde_json::to_string_pretty(registry)
        .map_err(|e| PortForwardError::serde("serialize registry", e))?;

    // Unique temp name (pid + counter) so concurrent writers don't clobber each
    // other's staging file before the rename.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(
        "forwarded_ports.json.tmp.{}.{}",
        std::process::id(),
        seq
    ));
    std::fs::write(&tmp, content)
        .map_err(|e| PortForwardError::io(format!("write temp {}", tmp.display()), e))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| PortForwardError::io(format!("publish {}", path.display()), e))?;
    Ok(())
}

/// Remove entries whose owning forwarder process is dead (FR-016).
///
/// Returns `true` if any entry was removed. Container-existence pruning is the
/// daemon's responsibility (it has the Docker handle); here we prune by pid so
/// a crashed forwarder's ports become reusable host-wide.
fn prune_dead(registry: &mut RegistryFile) -> bool {
    let before = registry.entries.len();
    registry.entries.retain(|e| pid_alive(e.pid));
    registry.entries.len() != before
}

/// The real bind probe: take `port` on loopback, or `None` if someone else has
/// it. Binding **is** the atomic check-and-take — the returned listener keeps
/// holding the port, so there is no check/use window inside the allocator.
fn bind_loopback(port: u16) -> Option<TcpListener> {
    TcpListener::bind((super::HOST_BIND_IP, port)).ok()
}

/// Try to reserve `port`: fail if already in the registry or `bind` refuses it.
/// On success returns the held listener.
fn try_reserve(
    registry: &RegistryFile,
    port: u16,
    bind: &impl Fn(u16) -> Option<TcpListener>,
) -> Option<TcpListener> {
    if registry.entries.iter().any(|e| e.host_port == port) {
        return None;
    }
    bind(port)
}

/// Allocate (and bind) a collision-free loopback host port for a forward.
///
/// The preferred host port is `requested_host_port` — the `HOST` half of an
/// explicit `HOST:CONTAINER` spec — when given, else the same number as
/// `container_port` (#824: an explicit host port used to be ignored, so
/// `8080:80` keyed off the privileged container port and landed on 1024).
/// The preferred port is taken when it is unprivileged and free in both the
/// registry and an actual bind probe; otherwise the allocator scans upward from
/// it (never below 1024) and the result is reported as remapped. Privileged
/// preferred ports (<1024) always remap to >= 1024 (FR-009a). The whole
/// allocate-and-bind sequence runs under the advisory lock so concurrent
/// forwarders never collide (FR-008, FR-011).
pub fn allocate(
    user_data_folder: Option<&Path>,
    container_id: &str,
    container_port: u16,
    requested_host_port: Option<u16>,
    workspace: &str,
    label: Option<&str>,
) -> Result<Allocation> {
    allocate_with(
        user_data_folder,
        container_id,
        container_port,
        requested_host_port,
        workspace,
        label,
        bind_loopback,
    )
}

/// [`allocate`] with the host-port bind probe injected.
///
/// Production always passes [`bind_loopback`], so behavior is identical to
/// `allocate`. The seam exists so the tests can drive the preference/scan logic
/// against a controlled availability oracle instead of the host-global OS port
/// space, which no test can hold still (#482).
fn allocate_with(
    user_data_folder: Option<&Path>,
    container_id: &str,
    container_port: u16,
    requested_host_port: Option<u16>,
    workspace: &str,
    label: Option<&str>,
    bind: impl Fn(u16) -> Option<TcpListener>,
) -> Result<Allocation> {
    let _guard = lock(user_data_folder)?;
    let mut registry = load(user_data_folder)?;
    let dirty = prune_dead(&mut registry);

    // Prefer the requested host port (else the container port's own number)
    // when unprivileged and free.
    let preferred_port = requested_host_port.unwrap_or(container_port);
    let mut chosen: Option<(u16, TcpListener)> = None;
    if preferred_port >= MIN_HOST_PORT {
        if let Some(listener) = try_reserve(&registry, preferred_port, &bind) {
            chosen = Some((preferred_port, listener));
        }
    }
    // Otherwise scan upward for the next free, bindable, unregistered port.
    if chosen.is_none() {
        let start = preferred_port.max(MIN_HOST_PORT);
        for candidate in start..=u16::MAX {
            if candidate < MIN_HOST_PORT {
                continue;
            }
            if let Some(listener) = try_reserve(&registry, candidate, &bind) {
                chosen = Some((candidate, listener));
                break;
            }
        }
    }

    let (host_port, listener) = chosen.ok_or_else(|| PortForwardError::Docker {
        context: "allocate".to_string(),
        message: format!("no free host port available for container port {container_port}"),
    })?;

    registry.entries.push(RegistryEntry {
        host_port,
        container_id: container_id.to_string(),
        container_port,
        workspace: workspace.to_string(),
        pid: std::process::id(),
        label: label.map(str::to_string),
    });
    let _ = dirty; // entries always change here, so we always save.
    save(user_data_folder, &registry)?;

    Ok(Allocation {
        host_port,
        preferred_port,
        remapped: host_port != preferred_port,
        listener,
    })
}

/// Release a single host-port entry (used when a forward is withdrawn).
pub fn release_port(user_data_folder: Option<&Path>, host_port: u16) -> Result<()> {
    let _guard = lock(user_data_folder)?;
    let mut registry = load(user_data_folder)?;
    let before = registry.entries.len();
    registry.entries.retain(|e| e.host_port != host_port);
    if registry.entries.len() != before {
        save(user_data_folder, &registry)?;
    }
    Ok(())
}

/// Release all of a container's entries (reap / self-exit, FR-013 / FR-015).
pub fn release_container(user_data_folder: Option<&Path>, container_id: &str) -> Result<()> {
    let _guard = lock(user_data_folder)?;
    let mut registry = load(user_data_folder)?;
    let before = registry.entries.len();
    registry.entries.retain(|e| e.container_id != container_id);
    if registry.entries.len() != before {
        save(user_data_folder, &registry)?;
    }
    Ok(())
}

/// Prune entries whose pid is dead **or** whose container is reported gone by
/// `container_alive` (FR-016). Runs under the lock.
pub fn prune(
    user_data_folder: Option<&Path>,
    container_alive: impl Fn(&str) -> bool,
) -> Result<()> {
    let _guard = lock(user_data_folder)?;
    let mut registry = load(user_data_folder)?;
    let before = registry.entries.len();
    registry
        .entries
        .retain(|e| pid_alive(e.pid) && container_alive(&e.container_id));
    if registry.entries.len() != before {
        save(user_data_folder, &registry)?;
    }
    Ok(())
}

/// Read the current entries (test/diagnostic helper; takes the lock briefly).
pub fn entries(user_data_folder: Option<&Path>) -> Result<Vec<RegistryEntry>> {
    let _guard = lock(user_data_folder)?;
    Ok(load(user_data_folder)?.entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn udf(dir: &TempDir) -> Option<&Path> {
        Some(dir.path())
    }

    /// A fixed, arbitrary unprivileged container port. Nothing is ever bound on
    /// the host at this number: every test below drives `allocate_with` through
    /// an injected availability oracle, so the host's real port space is not
    /// consulted and cannot change the answer.
    const PORT: u16 = 5000;

    /// Availability oracle: every port is bindable.
    ///
    /// The listener handed back is a throwaway ephemeral socket — these tests
    /// assert which host port *number* the allocator chooses, and the number is
    /// decided before any bind. The previous helper (`free_port`) instead
    /// bound 127.0.0.1:0, read the number, and **dropped** the listener, then
    /// expected `allocate` to re-bind it; between the drop and the re-bind the
    /// kernel is free to hand that ephemeral number to anyone else, which is
    /// exactly the flake in #482 (observed: probe got 41245, allocator had to
    /// take 41246).
    fn all_free(_port: u16) -> Option<TcpListener> {
        TcpListener::bind(("127.0.0.1", 0)).ok()
    }

    #[test]
    fn host_listener_binds_loopback_only() {
        let listener = bind_loopback(0).expect("ephemeral loopback bind");
        let addr = listener.local_addr().expect("local addr");
        assert!(addr.ip().is_loopback());
        assert_eq!(addr.ip().to_string(), crate::port_forward::HOST_BIND_IP);
    }

    #[test]
    fn prefers_same_number_when_free() {
        let dir = TempDir::new().unwrap();
        let alloc =
            allocate_with(udf(&dir), "c1", PORT, None, "/ws/a", Some("web"), all_free).unwrap();
        assert_eq!(alloc.host_port, PORT);
        assert!(!alloc.remapped);
        let entries = entries(udf(&dir)).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].host_port, PORT);
        assert_eq!(entries[0].label.as_deref(), Some("web"));
    }

    /// The preference is a real preference, not a coincidence: when the natural
    /// number is held by a process the registry knows nothing about, the
    /// allocator scans upward to the first port that binds.
    #[test]
    fn unbindable_same_number_scans_upward() {
        let dir = TempDir::new().unwrap();
        let taken = [PORT, PORT + 1];
        let alloc = allocate_with(udf(&dir), "c1", PORT, None, "/ws/a", None, |p| {
            if taken.contains(&p) {
                None
            } else {
                all_free(p)
            }
        })
        .unwrap();
        assert_eq!(alloc.host_port, PORT + 2);
        assert!(alloc.remapped);
    }

    // Unix-only: collision/remap depends on `pid_alive` to tell a live owner
    // from a stale one. On Windows `pid_alive` is always false (the port-forward
    // daemon is Unix-only), so a registered owner reads as dead and its port is
    // reused rather than remapped. Windows port-forwarding is out of scope.
    #[cfg(unix)]
    #[test]
    fn collision_triggers_next_free_remap() {
        let dir = TempDir::new().unwrap();
        // First container takes the natural port.
        let a = allocate_with(udf(&dir), "c1", PORT, None, "/ws/a", None, all_free).unwrap();
        assert_eq!(a.host_port, PORT);
        // Second container also wants it. Even though the oracle says every
        // port binds, the live registry entry owned by this (alive) pid forces
        // the remap to the next free number.
        let b = allocate_with(udf(&dir), "c2", PORT, None, "/ws/b", None, all_free).unwrap();
        assert_eq!(b.host_port, PORT + 1);
        assert!(b.remapped);
        assert!(b.host_port >= MIN_HOST_PORT);
        // Both registered, host ports unique.
        let entries = entries(udf(&dir)).unwrap();
        assert_eq!(entries.len(), 2);
        assert_ne!(entries[0].host_port, entries[1].host_port);
        // Keep listeners alive until here so the ports stay reserved.
        drop(a);
        drop(b);
    }

    #[test]
    fn privileged_port_is_remapped() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "c1", 80, None, "/ws/a", None, all_free).unwrap();
        assert!(a.host_port >= MIN_HOST_PORT); // FR-009a: never require host root
        assert_eq!(a.host_port, MIN_HOST_PORT); // scan starts at the floor
        assert!(a.remapped);
    }

    /// #824: an explicit `HOST:CONTAINER` host port is honored even when the
    /// container port is privileged — `8080:80` binds 8080, not 1024.
    #[test]
    fn requested_host_port_is_honored_for_privileged_container_port() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "c1", 80, Some(8080), "/ws/a", None, all_free).unwrap();
        assert_eq!(a.host_port, 8080);
        assert_eq!(a.preferred_port, 8080);
        assert!(!a.remapped);
        let entries = entries(udf(&dir)).unwrap();
        assert_eq!(entries[0].host_port, 8080);
        assert_eq!(entries[0].container_port, 80);
    }

    /// An explicit host port that differs from an unprivileged container port
    /// is honored too, rather than preferring the container port's number.
    #[test]
    fn requested_host_port_wins_over_container_port_number() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(
            udf(&dir),
            "c1",
            PORT,
            Some(PORT + 7),
            "/ws/a",
            None,
            all_free,
        )
        .unwrap();
        assert_eq!(a.host_port, PORT + 7);
        assert!(!a.remapped);
    }

    /// A requested host port that is taken remaps upward FROM the requested
    /// port (not from the container port) and is reported as remapped.
    #[test]
    fn unbindable_requested_host_port_scans_upward_from_it() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "c1", 80, Some(8080), "/ws/a", None, |p| {
            if p == 8080 { None } else { all_free(p) }
        })
        .unwrap();
        assert_eq!(a.host_port, 8081);
        assert_eq!(a.preferred_port, 8080);
        assert!(a.remapped);
    }

    /// A privileged requested host port still never requires host root: it
    /// remaps to the unprivileged floor and is reported as remapped (FR-009a).
    #[test]
    fn privileged_requested_host_port_is_remapped() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "c1", 8080, Some(443), "/ws/a", None, all_free).unwrap();
        assert_eq!(a.host_port, MIN_HOST_PORT);
        assert_eq!(a.preferred_port, 443);
        assert!(a.remapped);
    }

    #[test]
    fn release_removes_entries() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "c1", PORT, None, "/ws/a", None, all_free).unwrap();
        drop(a); // free the listener so the port is reusable
        release_container(udf(&dir), "c1").unwrap();
        assert!(entries(udf(&dir)).unwrap().is_empty());
    }

    #[test]
    fn stale_dead_pid_entries_are_pruned_on_allocate() {
        let dir = TempDir::new().unwrap();
        // Seed a registry with an entry owned by a definitely-dead pid, holding
        // the natural port.
        let stale = RegistryFile {
            version: 1,
            entries: vec![RegistryEntry {
                host_port: PORT,
                container_id: "ghost".to_string(),
                container_port: PORT,
                workspace: "/ws/ghost".to_string(),
                pid: 2_000_000_000, // not a live pid
                label: None,
            }],
        };
        save(udf(&dir), &stale).unwrap();
        // Allocating the same container port should prune the stale entry and
        // reuse the natural port.
        let a = allocate_with(udf(&dir), "c1", PORT, None, "/ws/a", None, all_free).unwrap();
        assert_eq!(a.host_port, PORT);
        let entries = entries(udf(&dir)).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].container_id, "c1");
    }

    #[test]
    fn prune_drops_missing_containers() {
        let dir = TempDir::new().unwrap();
        let a = allocate_with(udf(&dir), "alive", PORT, None, "/ws/a", None, all_free).unwrap();
        // Prune treating the container as gone → entry removed.
        prune(udf(&dir), |_| false).unwrap();
        assert!(entries(udf(&dir)).unwrap().is_empty());
        drop(a);
    }
}

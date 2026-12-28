//! Running `deacon` as a NON-ROOT host user, for the tests whose subject is the
//! `updateRemoteUserUID` remap (#1043).
//!
//! The remap targets the real uid and gid of the deacon process, exactly as the
//! reference's `process.getuid()` / `process.getgid()`; there is no environment
//! override and no hidden flag. So a test chooses the remap target by choosing who
//! deacon runs as:
//!
//! - **Non-root runner** (GitHub CI, most developers): the deacon child inherits the
//!   test's own ids, and [`remap_host`] reports them. Nothing is changed.
//! - **Root runner** (some developers, the maintainers' sandbox): as root the remap
//!   target would be uid 0, which is the reference's behaviour and the subject of its
//!   own case, not of these. The child is started through `setpriv(1)` as
//!   [`ROOT_RUNNER_DROP_ID`], with the Docker socket's group as its one supplementary
//!   group, and a `HOME` and temp dir it owns. `std`'s `CommandExt::groups` would do
//!   the same without a tool, but is not stable, and without a supplementary group the
//!   child cannot reach the daemon.
//!
//! What the child must read or write in a test's own workspace is the test's to grant
//! ([`hand_to_remap_host`], [`open_to_remap_host`]): it differs per case, and some
//! cases' subject is precisely that the workspace is NOT the remap target's.
//!
//! Unix-only, like its subject.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The uid and gid a ROOT runner runs the deacon child as. Clear of every id the
/// fixture images assign (2345, 1234 and the base images' system ranges) and of
/// [`DECOY_ID`].
pub const ROOT_RUNNER_DROP_ID: u32 = 4321;

/// An owner that is neither the runner nor the remap target, for host paths whose
/// owner must visibly NOT change (see [`DecoyOwned`]).
pub const DECOY_ID: u32 = 5432;

/// Whether the test process runs as uid 0.
pub fn runner_is_root() -> bool {
    nix::unistd::getuid().is_root()
}

/// The `(uid, gid)` a deacon child started by [`deacon`] runs as, which is the
/// `NEW_UID`/`NEW_GID` its remap builds with.
pub fn remap_host() -> (u32, u32) {
    if runner_is_root() {
        (ROOT_RUNNER_DROP_ID, ROOT_RUNNER_DROP_ID)
    } else {
        (
            nix::unistd::getuid().as_raw(),
            nix::unistd::getgid().as_raw(),
        )
    }
}

/// A `deacon` command that runs as [`remap_host`]: the runner itself when it is not
/// root, else [`ROOT_RUNNER_DROP_ID`] via `setpriv`. Its `TMPDIR` is the per-process
/// isolated temp home of [`super::deacon_command`] in both cases.
///
/// Every deacon invocation over a workspace that such a child brought `up` should go
/// through here too (`exec`, `down`), so the workspace state is read by the user who
/// wrote it.
pub fn deacon() -> Command {
    let deacon = env!("CARGO_BIN_EXE_deacon");
    let tmp = super::isolated_home_for_external_spawn();
    let mut cmd = if runner_is_root() {
        let home = dropped_home();
        let id = ROOT_RUNNER_DROP_ID.to_string();
        let mut cmd = Command::new("setpriv");
        cmd.args(["--reuid", &id, "--regid", &id, "--groups"])
            .arg(docker_socket_gid().to_string())
            .arg("--")
            .arg(deacon)
            .env("HOME", home)
            .env("USER", &id);
        cmd
    } else {
        Command::new(deacon)
    };
    cmd.env("TMPDIR", tmp).env("TMP", tmp).env("TEMP", tmp);
    cmd
}

/// Give `path` (not recursively) to the remap host, when the runner is root; a
/// non-root runner already is the remap host. For a workspace whose subject needs the
/// remapped user to write into it.
pub fn hand_to_remap_host(path: &Path) {
    if runner_is_root() {
        std::os::unix::fs::chown(path, Some(ROOT_RUNNER_DROP_ID), Some(ROOT_RUNNER_DROP_ID))
            .unwrap_or_else(|e| panic!("chown {} to the remap host: {e}", path.display()));
    }
}

/// Let the remap host read and traverse `path` (a `TempDir` is created `0700`)
/// without changing its owner. For a workspace whose owner is itself under test.
pub fn open_to_remap_host(path: &Path) {
    let mode = std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o755))
        .unwrap_or_else(|e| panic!("chmod {}: {e}", path.display()));
}

/// Host trees re-owned to [`DECOY_ID`] for the life of the guard, so that a change of
/// owner to the remap target is visible whoever the runner is. A non-root runner
/// cannot `chown` to another uid, so the re-own runs in a container over a bind mount
/// (the daemon is root); on drop the trees go back to the runner, which a `TempDir`
/// needs to delete them.
pub struct DecoyOwned {
    roots: Vec<PathBuf>,
}

impl DecoyOwned {
    /// Re-own every entry under each of `roots`, the roots included, to
    /// `DECOY_ID:DECOY_ID`, and open each root to the remap host
    /// ([`open_to_remap_host`]).
    pub fn new(roots: &[&Path]) -> Self {
        for root in roots {
            open_to_remap_host(root);
            chown_in_container(root, DECOY_ID, DECOY_ID);
        }
        Self {
            roots: roots.iter().map(|p| p.to_path_buf()).collect(),
        }
    }
}

impl Drop for DecoyOwned {
    fn drop(&mut self) {
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        for root in &self.roots {
            chown_in_container(root, uid, gid);
        }
    }
}

/// `chown -R uid:gid` over `root`, run by the daemon in a throwaway container.
fn chown_in_container(root: &Path, uid: u32, gid: u32) {
    let out = Command::new(super::runtime_bin())
        .args(["run", "--rm", "--network", "none", "-v"])
        .arg(format!("{}:/m", root.display()))
        .args(["alpine:3.20", "chown", "-R", &format!("{uid}:{gid}"), "/m"])
        .output()
        .expect("spawn the runtime for a chown");
    assert!(
        out.status.success(),
        "could not chown {} to the requested owner through the runtime: {}",
        root.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The group that owns the Docker socket the child must reach.
fn docker_socket_gid() -> u32 {
    assert_eq!(
        super::runtime_bin(),
        "docker",
        "a root runner hands the deacon child a non-root identity only for Docker: a \
         non-root Podman would use that user's own rootless store, not the runner's"
    );
    let socket = match std::env::var("DOCKER_HOST") {
        Ok(host) => PathBuf::from(host.strip_prefix("unix://").unwrap_or_else(|| {
            panic!(
                "DOCKER_HOST={host}: a root runner can hand the deacon child a non-root \
                 identity only over a unix socket"
            )
        })),
        Err(_) => PathBuf::from("/var/run/docker.sock"),
    };
    std::fs::metadata(&socket)
        .unwrap_or_else(|e| panic!("stat the Docker socket {}: {e}", socket.display()))
        .gid()
}

/// A `HOME` owned by [`ROOT_RUNNER_DROP_ID`], inside the per-process isolated temp
/// home (which is given to it as well, so its state dir can be created there). Checks
/// once that the dropped identity can reach the daemon and run the deacon binary, so a
/// root runner that cannot host these cases says why instead of failing inside `up`.
fn dropped_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let tmp = super::isolated_home_for_external_spawn();
        let home = tmp.join("home");
        std::fs::create_dir_all(&home).expect("create the dropped HOME");
        for dir in [tmp, home.as_path()] {
            std::os::unix::fs::chown(dir, Some(ROOT_RUNNER_DROP_ID), Some(ROOT_RUNNER_DROP_ID))
                .unwrap_or_else(|e| panic!("chown {}: {e}", dir.display()));
        }
        let mut ancestor = tmp.parent();
        while let Some(dir) = ancestor {
            let mode = std::fs::metadata(dir).map(|m| m.mode()).unwrap_or(0);
            assert!(
                mode & 0o001 != 0,
                "the temp dir {} is not traversable by uid {ROOT_RUNNER_DROP_ID} ({} is mode \
                 {:o}); run the tests with TMPDIR set to a world-traversable directory",
                tmp.display(),
                dir.display(),
                mode & 0o7777
            );
            ancestor = dir.parent();
        }
        let id = ROOT_RUNNER_DROP_ID.to_string();
        let probe = Command::new("setpriv")
            .args(["--reuid", &id, "--regid", &id, "--groups"])
            .arg(docker_socket_gid().to_string())
            .args(["--", "docker", "info", "--format", "{{.ServerVersion}}"])
            .env("HOME", &home)
            .stdout(Stdio::null())
            .output()
            .unwrap_or_else(|e| {
                panic!(
                    "a root runner runs the deacon child through setpriv(1) (util-linux), \
                     which could not be started: {e}"
                )
            });
        assert!(
            probe.status.success(),
            "uid {ROOT_RUNNER_DROP_ID} with the Docker socket's group cannot reach the \
             daemon, so a root runner cannot host this case: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        home
    })
}

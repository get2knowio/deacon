//! `updateRemoteUserUID` must not remap `remoteUser` onto a UID another user
//! already owns ([#618](https://github.com/get2knowio/deacon/issues/618)).
//!
//! The reference CLI's `scripts/updateUID.Dockerfile` has always carried the
//! guard:
//!
//! ```sh
//! elif [ "$OLD_UID" != "$NEW_UID" -a -n "$EXISTING_USER" ]; then \
//!     echo "User with UID exists ($EXISTING_USER=$NEW_UID)."; \
//! ```
//!
//! Without it the container ends up with two `/etc/passwd` entries sharing one
//! uid, and every name lookup for that uid resolves to the OTHER user: `id -un`
//! prints `decoy` for a configuration that named `target`, lifecycle markers get
//! the wrong owner, and even `exec --user target` lands on `decoy` — while the
//! `up` result document still reports `"remoteUser": "target"`. That last part
//! is why nothing reading the outcome could see this, and why this test asserts
//! the identity INSIDE the container and the result document TOGETHER.
//!
//! **The decoy is pinned to the host's own uid at runtime**, not to a literal.
//! The parity fixture this issue was found through used whatever uids the base
//! image handed out, which made the collision fire in a uid-1000 dev container
//! and silently not fire on a GitHub runner at uid 1001 — a case that reads
//! green while the defect is unfixed. Reading the uid deacon itself runs as
//! (`support::host_identity::remap_host`) removes the host from the claim entirely.
//!
//! Docker-gated: skips cleanly when Docker is unavailable. Unix-only — the
//! whole subject is `/etc/passwd` uid arithmetic, and `updateRemoteUserUID`
//! defaults to `false` off Linux.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use tempfile::TempDir;

/// The container runtime binary under test (honors `DEACON_CONTAINER_RUNTIME`,
/// the same env var deacon reads).
fn runtime_bin() -> String {
    std::env::var("DEACON_CONTAINER_RUNTIME").unwrap_or_else(|_| "docker".to_string())
}

fn is_docker_available() -> bool {
    StdCommand::new(runtime_bin())
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `deacon` as the remap host (`support::host_identity::deacon`), for every
/// invocation, so `exec` and `down` run as the user whose `up` made the container.
fn deacon() -> StdCommand {
    support::host_identity::deacon()
}

fn write(ws: &Path, rel: &str, body: &str) {
    let path = ws.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Removes the workspace's container (`down --remove`; a plain `down` only stops it)
/// and the `-uid` image it was created from, on drop, so a failed assertion leaks
/// nothing.
struct Teardown<'a> {
    ws: &'a Path,
    image: Option<String>,
}

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        let _ = deacon()
            .args(["down", "--remove", "--workspace-folder"])
            .arg(self.ws)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Some(image) = &self.image {
            let _ = StdCommand::new(runtime_bin())
                .args(["image", "rm", "-f", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// `deacon exec --workspace-folder <ws> -- sh -c '<script>'`, trimmed stdout.
fn exec_sh(ws: &Path, script: &str) -> String {
    let out = deacon()
        .args(["exec", "--workspace-folder"])
        .arg(ws)
        .args(["--", "sh", "-c", script])
        .stderr(Stdio::inherit())
        .output()
        .expect("spawn deacon exec");
    assert!(
        out.status.success(),
        "`deacon exec` failed for script {script:?}"
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn up_skips_the_uid_remap_when_the_host_uid_is_already_taken() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }

    // The runner's own uid, which owns the workspace.
    let runner_uid = nix::unistd::getuid().as_raw();
    // The uid `updateRemoteUserUID` will try to move the remote user to: deacon's own
    // real uid (#1043). On a root runner that would be 0, which is root's in every
    // image, so the collision would be with `root`, not with a decoy the case controls;
    // and on Alpine the reference script's uid-0 lookup is broken (it rewrites the
    // remote user to uid 0). So a root runner starts deacon as a non-root uid
    // (`support::host_identity`), and the case pins the #618 guard on every runner.
    let (uid, _) = support::host_identity::remap_host();
    // Well clear of the decoy and of anything the base image assigns.
    let target_uid = uid + 4000;

    let ws = TempDir::new().unwrap();
    support::host_identity::open_to_remap_host(ws.path());
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!(
            "FROM alpine:3.19\n\
             RUN adduser decoy --disabled-password --uid {uid}\n\
             RUN adduser target --disabled-password --uid {target_uid}\n"
        ),
    );
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        r#"{
  "build": { "dockerfile": "Dockerfile" },
  "remoteUser": "target",
  "updateRemoteUserUID": true,
  "overrideCommand": true
}
"#,
    );

    let mut teardown = Teardown {
        ws: ws.path(),
        image: None,
    };
    let mut up = deacon();
    up.args([
        "up",
        "--workspace-folder",
        ws.path().to_str().unwrap(),
        "--mount-workspace-git-root",
        "false",
    ]);
    let out = up
        .stderr(Stdio::inherit())
        .output()
        .expect("spawn deacon up");
    assert!(
        out.status.success(),
        "`deacon up` failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("up result document is JSON");
    if let Some(id) = result.get("containerId").and_then(|v| v.as_str()) {
        let image = StdCommand::new(runtime_bin())
            .args(["inspect", "-f", "{{.Config.Image}}", id])
            .output()
            .expect("spawn the runtime");
        let image = String::from_utf8_lossy(&image.stdout).trim().to_string();
        if image.ends_with("-uid") {
            teardown.image = Some(image);
        }
    }

    // The result document's claim about who the container runs as …
    assert_eq!(
        result.get("remoteUser").and_then(|v| v.as_str()),
        Some("target"),
        "up result document: {result}"
    );

    // … and the container's own answer, which is the half that used to lie.
    let identity = exec_sh(
        ws.path(),
        "id -un; id -u; awk -F: -v u=\"$(id -u)\" '$3==u' /etc/passwd | wc -l",
    );
    let lines: Vec<&str> = identity.lines().map(str::trim).collect();

    assert_eq!(
        lines.first().copied(),
        Some("target"),
        "the container resolved its uid to the wrong user — the remap stamped \
         `target` onto a uid `decoy` already owned (#618). Full output: {identity:?}"
    );
    assert_eq!(
        lines.get(1).copied(),
        Some(target_uid.to_string().as_str()),
        "`target` must keep its image-assigned uid {target_uid}: the host uid {uid} is \
         taken, so the reference refuses the remap outright. Full output: {identity:?}"
    );
    // A name check alone would pass for a passwd file that merely happens to
    // list `target` first; this asserts the uid is not shared at all.
    assert_eq!(
        lines.get(2).copied(),
        Some("1"),
        "exactly one passwd entry may own the effective uid — two entries sharing \
         one uid is the #618 defect itself. Full output: {identity:?}"
    );

    // The refused remap must not have taken the host's workspace with it: the
    // TempDir is still owned by the user running the test. (deacon no longer
    // chowns the workspace at all, #1014; this keeps the #618 claim pinned.)
    let meta = std::fs::metadata(ws.path()).expect("stat workspace");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            meta.uid(),
            runner_uid,
            "the workspace was chowned to a uid the host user does not own"
        );
    }

    drop(teardown);
}

// ---------------------------------------------------------------------------------------
// #1048: under `--strict`, a remap the image cannot honour fails `up` before anything is
// built. The default mode keeps the reference's behaviour: the script echoes its refusal
// and `up` succeeds.
// ---------------------------------------------------------------------------------------

/// Everything a case over `ws` may have left: the workspace's containers (by identity
/// label, so a failed `up` is covered too) and every image named after the workspace
/// (`vsc-<folder>-<sha256>…`, the `-uid` image included).
struct WorkspaceSweep<'a> {
    ws: &'a Path,
}

impl Drop for WorkspaceSweep<'_> {
    fn drop(&mut self) {
        let _ = deacon()
            .args(["down", "--remove", "--workspace-folder"])
            .arg(self.ws)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for id in workspace_containers(self.ws) {
            let _ = StdCommand::new(runtime_bin())
                .args(["rm", "-f", &id])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for image in workspace_images(self.ws)
            .into_iter()
            .chain(labelled_images(self.ws))
        {
            let _ = StdCommand::new(runtime_bin())
                .args(["image", "rm", "-f", &image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn workspace_containers(ws: &Path) -> Vec<String> {
    let out = StdCommand::new(runtime_bin())
        .args(["ps", "-aq", "--filter"])
        .arg(format!("label=devcontainer.local_folder={}", ws.display()))
        .output()
        .expect("spawn the runtime");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// The images named after `ws`, as `repository:tag`.
fn workspace_images(ws: &Path) -> Vec<String> {
    let folder = deacon_core::reference_image_name::workspace_image_name(ws);
    let out = StdCommand::new(runtime_bin())
        .args(["images", "--format", "{{.Repository}}:{{.Tag}}"])
        .output()
        .expect("spawn the runtime");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with(&folder))
        .map(str::to_string)
        .collect()
}

/// The label every image a case builds carries, unique to its workspace, so that the
/// case's own `deacon-build:<id>` base image (named after its content, not the
/// workspace) is distinct from every other case's and can be found to remove.
fn case_label(ws: &Path) -> String {
    format!(
        "deacon.test.workspace={}",
        ws.file_name().unwrap().to_string_lossy()
    )
}

/// The images carrying [`case_label`], by id.
fn labelled_images(ws: &Path) -> Vec<String> {
    let out = StdCommand::new(runtime_bin())
        .args(["images", "-q", "--filter"])
        .arg(format!("label={}", case_label(ws)))
        .output()
        .expect("spawn the runtime");
    let mut ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    ids.dedup();
    ids
}

/// The group alpine:3.19 already has at `gid`, if any, so a GID-only case names the
/// entry the image really has there.
fn alpine_group_at(gid: u32) -> Option<String> {
    let out = StdCommand::new(runtime_bin())
        .args([
            "run",
            "--rm",
            "--network",
            "none",
            "alpine:3.19",
            "getent",
            "group",
        ])
        .arg(gid.to_string())
        .output()
        .expect("spawn the runtime");
    let text = String::from_utf8_lossy(&out.stdout);
    text.split(':')
        .next()
        .filter(|n| !n.trim().is_empty())
        .map(|n| n.trim().to_string())
}

/// Which of the host's ids the fixture gives to another entry.
#[derive(Clone, Copy, Debug)]
enum Taken {
    Uid,
    Gid,
}

/// A workspace whose image has `target` at `uid + 4000` and gives the host's uid
/// (`Taken::Uid`) or only the host's gid (`Taken::Gid`) to another entry. Returns the
/// workspace, the target's image uid, and the name of the entry that owns the host id.
fn collision_workspace(taken: Taken) -> (TempDir, u32, String) {
    let (uid, gid) = support::host_identity::remap_host();
    let target_uid = uid + 4000;
    let ws = TempDir::new().unwrap();
    support::host_identity::open_to_remap_host(ws.path());
    let (decoy, owner) = match taken {
        Taken::Uid => (
            format!("RUN adduser decoy --disabled-password --uid {uid}\n"),
            "decoy".to_string(),
        ),
        Taken::Gid => match alpine_group_at(gid) {
            Some(existing) => (String::new(), existing),
            None => (
                format!("RUN addgroup -g {gid} hostgrp\n"),
                "hostgrp".to_string(),
            ),
        },
    };
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!(
            "FROM alpine:3.19\n\
             LABEL {label}\n\
             {decoy}\
             RUN addgroup -g {target_uid} target \
              && adduser target --disabled-password --uid {target_uid} -G target\n",
            label = case_label(ws.path()),
        ),
    );
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        r#"{
  "build": { "dockerfile": "Dockerfile" },
  "remoteUser": "target",
  "overrideCommand": true
}
"#,
    );
    (ws, target_uid, owner)
}

fn up_output(ws: &Path, strict: bool) -> std::process::Output {
    let mut up = deacon();
    up.args(["up", "--workspace-folder"])
        .arg(ws)
        .args(["--mount-workspace-git-root", "false"]);
    if strict {
        up.env("DEACON_STRICT", "1");
    } else {
        up.env_remove("DEACON_STRICT");
    }
    up.output().expect("spawn deacon up")
}

/// Default mode, either collision: `up` succeeds with the reference script's own
/// message, and the ids follow the script (UID taken: unchanged; GID taken: the uid
/// moves, the gid stays).
fn default_mode_keeps_the_references_outcome(taken: Taken) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let (ws, target_uid, _owner) = collision_workspace(taken);
    let _sweep = WorkspaceSweep { ws: ws.path() };
    let out = up_output(ws.path(), false);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "default-mode `up` must succeed on a {taken:?} collision: {stderr}"
    );
    let reference_message = match taken {
        Taken::Uid => "User with UID exists (",
        Taken::Gid => "Group with GID exists (",
    };
    assert!(
        stderr.contains(reference_message),
        "the reference script's message is reported: {stderr}"
    );
    let (host_uid, _) = support::host_identity::remap_host();
    let ids = exec_sh(ws.path(), "id -un; id -u; id -g");
    let lines: Vec<&str> = ids.lines().map(str::trim).collect();
    assert_eq!(lines.first().copied(), Some("target"));
    let want_uid = match taken {
        Taken::Uid => target_uid,
        Taken::Gid => host_uid,
    };
    assert!(
        lines.get(1).copied() == Some(want_uid.to_string().as_str()),
        "the remote user's uid is not the one the reference script leaves ({taken:?})"
    );
    assert!(
        lines.get(2).copied() == Some(target_uid.to_string().as_str()),
        "the remote user's gid must stay the image's on a {taken:?} collision"
    );
}

/// Strict mode, either collision: exit 1 before anything is built, with a message that
/// names the user, the owning entry and both remedies, and nothing left behind.
fn strict_mode_refuses_before_building(taken: Taken) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let (ws, _target_uid, owner) = collision_workspace(taken);
    let _sweep = WorkspaceSweep { ws: ws.path() };
    let out = up_output(ws.path(), true);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "strict `up` must exit 1 on a {taken:?} collision: {stderr}"
    );
    let (file, id_word) = match taken {
        Taken::Uid => ("/etc/passwd", "uid"),
        Taken::Gid => ("/etc/group", "gid"),
    };
    for part in [
        "updateRemoteUserUID cannot give 'target' the host's",
        file,
        &format!("to '{owner}'"),
        &format!("Use a base image in which {id_word}"),
        "\"updateRemoteUserUID\": false",
        "strict mode is on",
    ] {
        assert!(
            stderr.contains(part),
            "the refusal must contain {part:?}: {stderr}"
        );
    }
    assert!(
        !stderr.contains("User with UID exists") && !stderr.contains("Group with GID exists"),
        "the refusal comes before the remap build, so the script never ran: {stderr}"
    );
    let containers = workspace_containers(ws.path());
    assert!(
        containers.is_empty(),
        "a strict refusal must leave no container, found {containers:?}"
    );
    let uid_images: Vec<String> = workspace_images(ws.path())
        .into_iter()
        .filter(|i| i.split(':').next().is_some_and(|r| r.ends_with("-uid")))
        .collect();
    assert!(
        uid_images.is_empty(),
        "a strict refusal must build no -uid image, found {}",
        uid_images.len()
    );
}

#[test]
fn default_mode_leaves_a_user_whose_host_uid_is_taken_unchanged() {
    default_mode_keeps_the_references_outcome(Taken::Uid);
}

#[test]
fn default_mode_remaps_the_uid_only_when_the_host_gid_is_taken() {
    default_mode_keeps_the_references_outcome(Taken::Gid);
}

#[test]
fn strict_mode_refuses_a_remap_onto_a_taken_uid() {
    strict_mode_refuses_before_building(Taken::Uid);
}

#[test]
fn strict_mode_refuses_a_remap_onto_a_taken_gid() {
    strict_mode_refuses_before_building(Taken::Gid);
}

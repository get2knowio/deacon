//! A UID remap re-owns the remote user's home folder and NEVER the workspace
//! ([#1014](https://github.com/get2knowio/deacon/issues/1014)).
//!
//! The reference CLI's `scripts/updateUID.Dockerfile` makes exactly one
//! ownership change, inside the branch that actually remaps:
//!
//! ```sh
//! chown -R $NEW_UID:$NEW_GID $HOME_FOLDER;
//! ```
//!
//! deacon used to chown the container workspace as well. The workspace is a bind
//! mount of the developer's host project, so that chown rewrote the owner of the
//! developer's own directory ON THE HOST. These tests bind-mount a temp
//! workspace owned by the test runner, have `up` remap the remote user to a
//! DIFFERENT uid, and assert that the host directory is untouched while the home
//! folder — recursively, group included — follows the remap.
//!
//! **The remap target is forced through deacon's `UID`/`GID` host-identity
//! override** rather than taken from the runner, for two reasons. If the remap
//! target equalled the workspace owner, a workspace chown would be a no-op and
//! the test could not see it. And a root runner gets no remap at all (deacon
//! skips `updateRemoteUserUID` for a root host user), which would make the case
//! vacuous on the most common local substrate.
//!
//! Both routes `update_user_uid` takes are covered: shadow-utils `usermod`
//! (Debian) and the `/etc/passwd` rewrite fallback (BusyBox/Alpine). The Debian
//! case also pins the home chown's GROUP: `usermod -u` re-owns home files the
//! old uid owned but never their group, so without the reference's recursive
//! `chown -R uid:gid` a file in the home folder kept the image's old gid.
//!
//! Docker-gated: skips cleanly when Docker is unavailable. Unix-only — the
//! subject is uid arithmetic on a bind mount.

#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use tempfile::TempDir;

/// The ids `up` is told the host user has, and so remaps `remoteUser` to.
/// Chosen to collide with nothing the base images assign.
const REMAP_UID: u32 = 4321;
const REMAP_GID: u32 = 4321;
/// The uid:gid the remote user is created with in the image.
const IMAGE_ID: u32 = 2345;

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

fn deacon() -> StdCommand {
    StdCommand::new(env!("CARGO_BIN_EXE_deacon"))
}

fn write(ws: &Path, rel: &str, body: &str) {
    let path = ws.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// Tears the container down on drop, so a failed assertion leaks nothing.
struct Down<'a>(&'a Path);

impl Drop for Down<'_> {
    fn drop(&mut self) {
        let _ = deacon()
            .args(["down", "--remove", "--workspace-folder"])
            .arg(self.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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

fn remap_leaves_the_host_workspace_alone(dockerfile: &str) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }

    let ws = TempDir::new().unwrap();
    write(ws.path(), ".devcontainer/Dockerfile", dockerfile);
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
    write(ws.path(), "project-file.txt", "the developer's own file\n");

    let before = std::fs::metadata(ws.path()).expect("stat workspace");
    let file_before = std::fs::metadata(ws.path().join("project-file.txt")).expect("stat file");
    assert_ne!(
        before.uid(),
        REMAP_UID,
        "the workspace owner must differ from the remap target, or a workspace \
         chown would be invisible"
    );

    let _down = Down(ws.path());
    let out = deacon()
        .args(["up", "--workspace-folder"])
        .arg(ws.path())
        .args(["--mount-workspace-git-root", "false"])
        .env("UID", REMAP_UID.to_string())
        .env("GID", REMAP_GID.to_string())
        .stderr(Stdio::inherit())
        .output()
        .expect("spawn deacon up");
    assert!(
        out.status.success(),
        "`deacon up` failed: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // The remap happened — otherwise nothing below means anything.
    let identity = exec_sh(ws.path(), "id -un; id -u; id -g");
    assert_eq!(
        identity.lines().map(str::trim).collect::<Vec<_>>(),
        vec![
            "target".to_string(),
            REMAP_UID.to_string(),
            REMAP_GID.to_string()
        ],
        "the remote user was not remapped"
    );

    // The home folder follows the remap, recursively and group included —
    // the reference's `chown -R $NEW_UID:$NEW_GID $HOME_FOLDER`.
    let home = exec_sh(
        ws.path(),
        "stat -c %u:%g /home/target /home/target/.image-file /home/target/nested/deep",
    );
    let want = format!("{REMAP_UID}:{REMAP_GID}");
    assert_eq!(
        home.lines().map(str::trim).collect::<Vec<_>>(),
        vec![want.as_str(); 3],
        "every entry in the home folder must be owned by the remapped uid:gid"
    );

    // The host workspace, seen from the host: untouched (#1014).
    let after = std::fs::metadata(ws.path()).expect("stat workspace");
    let file_after = std::fs::metadata(ws.path().join("project-file.txt")).expect("stat file");
    assert_eq!(
        (after.uid(), after.gid()),
        (before.uid(), before.gid()),
        "`up` chowned the bind-mounted host workspace (#1014)"
    );
    assert_eq!(
        (file_after.uid(), file_after.gid()),
        (file_before.uid(), file_before.gid()),
        "`up` changed the owner of a file in the host workspace"
    );
}

/// shadow-utils route: `groupmod` + `usermod`.
#[test]
fn a_usermod_remap_reowns_home_and_leaves_the_workspace() {
    remap_leaves_the_host_workspace_alone(&format!(
        "FROM debian:bookworm-slim\n\
         RUN groupadd -g {IMAGE_ID} target \
          && useradd -m -u {IMAGE_ID} -g {IMAGE_ID} -s /bin/sh target \
          && touch /home/target/.image-file \
          && mkdir -p /home/target/nested/deep \
          && chown -R {IMAGE_ID}:{IMAGE_ID} /home/target\n"
    ));
}

/// BusyBox route: no `usermod`, so `/etc/passwd` is rewritten directly.
#[test]
fn a_busybox_remap_reowns_home_and_leaves_the_workspace() {
    remap_leaves_the_host_workspace_alone(&format!(
        "FROM alpine:3.19\n\
         RUN adduser target --disabled-password --uid {IMAGE_ID} \
          && touch /home/target/.image-file \
          && mkdir -p /home/target/nested/deep \
          && chown -R {IMAGE_ID}:{IMAGE_ID} /home/target\n"
    ));
}

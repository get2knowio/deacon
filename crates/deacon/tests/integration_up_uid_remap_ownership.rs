//! `updateRemoteUserUID` remaps in an IMAGE built before the container is created, and
//! never touches what the container mounts
//! ([#1044](https://github.com/get2knowio/deacon/issues/1044),
//! [#1014](https://github.com/get2knowio/deacon/issues/1014)).
//!
//! The reference CLI builds `<image>-uid` from its `scripts/updateUID.Dockerfile`, whose
//! one ownership change is `chown -R $NEW_UID:$NEW_GID $HOME_FOLDER`, and creates the
//! container from that image. deacon used to run the equivalent in the RUNNING container,
//! where `chown -R` crosses mount points: a host directory bind-mounted under the remote
//! user's home (`~/.ssh`, `~/.aws`) was re-owned ON THE HOST. These tests bind-mount such
//! a directory and a temp workspace, both owned by the test runner, have `up` remap the
//! remote user to a DIFFERENT uid, and assert that neither host directory moved while
//! the image's own home content did.
//!
//! **The remap target is forced through deacon's `UID`/`GID` host-identity override**
//! (#1043 tracks replacing it) rather than taken from the runner. If the target equalled
//! the mounts' owner a chown would be invisible, and on a root runner the target would
//! be uid 0, which the script refuses on Debian ("User with UID exists (root=0)"), so the
//! cases would be vacuous on the most common local substrate. The same override forces
//! `0:0` in the one case whose subject is a root host user, so that case runs on any
//! runner.
//!
//! Docker-gated: skips cleanly when Docker is unavailable. Unix-only — the subject is uid
//! arithmetic on bind mounts.

#![cfg(unix)]

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command as StdCommand, Output, Stdio};
use tempfile::TempDir;

/// The ids `up` is told the host user has, and so remaps the remote user to.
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

/// Tears the container down, and removes the `-uid` image the case built, on drop, so
/// a failed assertion leaks nothing.
struct Cleanup<'a> {
    ws: &'a Path,
    images: std::cell::RefCell<Vec<String>>,
}

impl<'a> Cleanup<'a> {
    fn new(ws: &'a Path) -> Self {
        Self {
            ws,
            images: Default::default(),
        }
    }
    fn image(&self, name: &str) {
        self.images.borrow_mut().push(name.to_string());
    }
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = deacon()
            .args(["down", "--remove", "--workspace-folder"])
            .arg(self.ws)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // Containers this workspace left behind without `down` reaching them (a failed
        // `up`), found by their identity label.
        if let Ok(out) = StdCommand::new(runtime_bin())
            .args(["ps", "-aq", "--filter"])
            .arg(format!(
                "label=devcontainer.local_folder={}",
                self.ws.display()
            ))
            .output()
        {
            for id in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                let _ = StdCommand::new(runtime_bin())
                    .args(["rm", "-f", id])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        for image in self.images.borrow().iter() {
            let _ = StdCommand::new(runtime_bin())
                .args(["image", "rm", "-f", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// `deacon up` over `ws` with the remap target forced to `REMAP_UID:REMAP_GID`.
fn up(ws: &Path, extra: &[&str]) -> Output {
    up_as_host(ws, extra, REMAP_UID, REMAP_GID)
}

/// `deacon up` over `ws`, told the host user is `uid:gid`.
fn up_as_host(ws: &Path, extra: &[&str], uid: u32, gid: u32) -> Output {
    deacon()
        .args(["up", "--workspace-folder"])
        .arg(ws)
        .args(["--mount-workspace-git-root", "false"])
        .args(extra)
        .env("UID", uid.to_string())
        .env("GID", gid.to_string())
        .output()
        .expect("spawn deacon up")
}

fn container_id(out: &Output) -> String {
    let doc: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("`up` prints one JSON document");
    doc["containerId"]
        .as_str()
        .expect("`up` reports a containerId")
        .to_string()
}

/// `<runtime> <args>`, trimmed stdout, asserting success.
fn runtime(args: &[&str]) -> String {
    let out = StdCommand::new(runtime_bin())
        .args(args)
        .output()
        .expect("spawn the runtime");
    assert!(
        out.status.success(),
        "`{} {}` failed: {}",
        runtime_bin(),
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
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

fn owner(path: &Path) -> (u32, u32) {
    let meta = std::fs::metadata(path).unwrap_or_else(|e| panic!("stat {}: {e}", path.display()));
    (meta.uid(), meta.gid())
}

fn workspace_containers(ws: &Path) -> String {
    runtime(&[
        "ps",
        "-aq",
        "--filter",
        &format!("label=devcontainer.local_folder={}", ws.display()),
    ])
}

fn remap_leaves_every_mount_alone(dockerfile: &str) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }

    let ws = TempDir::new().unwrap();
    // A host folder the configuration mounts under the remote user's home, as a
    // `~/.ssh` mount does. Owned by the test runner, like the developer's own.
    let host_ssh = TempDir::new().unwrap();
    std::fs::write(host_ssh.path().join("id_ed25519"), "not a real key\n").unwrap();
    std::fs::create_dir(host_ssh.path().join("nested")).unwrap();

    write(ws.path(), ".devcontainer/Dockerfile", dockerfile);
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!(
            r#"{{
  "build": {{ "dockerfile": "Dockerfile" }},
  "remoteUser": "target",
  "updateRemoteUserUID": true,
  "overrideCommand": true,
  "mounts": ["source={},target=/home/target/.ssh,type=bind"]
}}
"#,
            host_ssh.path().display()
        ),
    );
    write(ws.path(), "project-file.txt", "the developer's own file\n");

    let watched = [
        ws.path().to_path_buf(),
        ws.path().join("project-file.txt"),
        host_ssh.path().to_path_buf(),
        host_ssh.path().join("id_ed25519"),
        host_ssh.path().join("nested"),
    ];
    let before: Vec<_> = watched.iter().map(|p| owner(p)).collect();
    for (path, (uid, _)) in watched.iter().zip(&before) {
        assert_ne!(
            *uid,
            REMAP_UID,
            "{} must not be owned by the remap target, or a chown of it would be invisible",
            path.display()
        );
    }

    let cleanup = Cleanup::new(ws.path());
    let out = up(ws.path(), &[]);
    assert!(
        out.status.success(),
        "`deacon up` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id = container_id(&out);

    // The host folders, seen from the host: untouched. The bind mount under the home
    // folder is the #1044 hazard; the workspace is #1014's.
    let after: Vec<_> = watched.iter().map(|p| owner(p)).collect();
    for ((path, b), a) in watched.iter().zip(&before).zip(&after) {
        assert_eq!(
            a,
            b,
            "`up` changed the owner of the host path {} (#1044/#1014)",
            path.display()
        );
    }

    // The remap happened — otherwise the above means nothing.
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

    // The image's home content follows the remap, recursively and group included —
    // the reference's `chown -R $NEW_UID:$NEW_GID $HOME_FOLDER`.
    let home = exec_sh(
        ws.path(),
        "stat -c %u:%g /home/target /home/target/.image-file /home/target/nested/deep",
    );
    let want = format!("{REMAP_UID}:{REMAP_GID}");
    assert_eq!(
        home.lines().map(str::trim).collect::<Vec<_>>(),
        vec![want.as_str(); 3],
        "every image entry in the home folder must be owned by the remapped uid:gid"
    );

    // ... because the container was created from the reference-named `-uid` image, and
    // the remap is in that image, not in the container.
    let image = runtime(&["inspect", "-f", "{{.Config.Image}}", &id]);
    cleanup.image(&image);
    assert!(
        image.starts_with("vsc-") && image.ends_with("-uid"),
        "the container must be created from the `vsc-<folder>-<hash>-uid` image, got {image:?}"
    );
    // Only the uid and gid fields are read, so nothing else from the account entry is
    // printed on failure.
    let ids = runtime(&[
        "run",
        "--rm",
        "--entrypoint",
        "sh",
        &image,
        "-c",
        "awk -F: '$1 == \"target\" { print $3 \":\" $4 }' /etc/passwd",
    ]);
    assert_eq!(
        ids.trim(),
        format!("{REMAP_UID}:{REMAP_GID}"),
        "the remap must be a layer of the image (target's uid:gid in /etc/passwd)"
    );

    // A second `up` reattaches: same container, still remapped, nothing rebuilt onto it.
    let again = up(ws.path(), &[]);
    assert!(
        again.status.success(),
        "the reattaching `up` failed: {}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(container_id(&again), id, "the second `up` must reattach");
    assert_eq!(exec_sh(ws.path(), "id -u"), REMAP_UID.to_string());
}

/// A Debian image.
#[test]
fn a_debian_remap_reowns_image_home_content_and_no_mount() {
    remap_leaves_every_mount_alone(&format!(
        "FROM debian:bookworm-slim\n\
         RUN groupadd -g {IMAGE_ID} target \
          && useradd -m -u {IMAGE_ID} -g {IMAGE_ID} -s /bin/sh target \
          && touch /home/target/.image-file \
          && mkdir -p /home/target/nested/deep \
          && chown -R {IMAGE_ID}:{IMAGE_ID} /home/target\n"
    ));
}

/// A BusyBox/Alpine image.
#[test]
fn an_alpine_remap_reowns_image_home_content_and_no_mount() {
    remap_leaves_every_mount_alone(&format!(
        "FROM alpine:3.20\n\
         RUN adduser target --disabled-password --uid {IMAGE_ID} \
          && touch /home/target/.image-file \
          && mkdir -p /home/target/nested/deep \
          && chown -R {IMAGE_ID}:{IMAGE_ID} /home/target\n"
    ));
}

/// #1040: a `remoteUser` the image does not have is NOT created. The remap reports the
/// reference's "Remote user not found" and changes nothing; with `updateRemoteUserUID:
/// false` nothing runs at all. Either way `/etc/passwd` is the image's.
fn a_missing_remote_user_is_not_created(update_remote_user_uid: bool) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!(
            r#"{{
  "image": "alpine:3.20",
  "remoteUser": "ghost",
  "updateRemoteUserUID": {update_remote_user_uid},
  "overrideCommand": true
}}
"#
        ),
    );
    let cleanup = Cleanup::new(ws.path());
    let out = up(ws.path(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    let message = "Remote user not found in /etc/passwd (ghost).";
    assert_eq!(
        stderr.contains(message),
        update_remote_user_uid,
        "the remap reports the missing user exactly when it runs: {stderr}"
    );

    // Whatever `up` made of the missing user afterwards, the container exists and its
    // passwd has no `ghost`.
    let ids = workspace_containers(ws.path());
    let id = ids
        .split_whitespace()
        .next()
        .unwrap_or_else(|| panic!("`up` created no container: {stderr}"))
        .to_string();
    let image = runtime(&["inspect", "-f", "{{.Config.Image}}", &id]);
    cleanup.image(&image);
    assert_eq!(
        image.ends_with("-uid"),
        update_remote_user_uid,
        "the `-uid` image is built exactly when the remap runs, got {image:?}"
    );
    let _ = runtime(&["start", &id]);
    let ghosts = runtime(&[
        "exec",
        "-u",
        "root",
        &id,
        "sh",
        "-c",
        "grep -c '^ghost:' /etc/passwd || true",
    ]);
    assert_eq!(ghosts, "0", "`up` created the missing remoteUser (#1040)");
}

#[test]
fn a_missing_remote_user_is_reported_and_not_created() {
    a_missing_remote_user_is_not_created(true);
}

#[test]
fn a_missing_remote_user_is_not_created_without_the_remap() {
    a_missing_remote_user_is_not_created(false);
}

/// #1041: a remap that fails fails `up`, before any container exists. The fixture's
/// user has a home folder that is not there, so the script's `chown -R` fails.
#[test]
fn a_failed_remap_build_fails_up_and_creates_nothing() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!(
            "FROM alpine:3.20\n\
             RUN adduser target --disabled-password --uid {IMAGE_ID} -h /home/gone \
              && rm -rf /home/gone\n"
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
    let _cleanup = Cleanup::new(ws.path());
    let out = up(ws.path(), &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "`up` must fail when the remap fails");
    assert!(
        stderr.contains("updateRemoteUserUID failed for 'target'"),
        "the failure must name the remap: {stderr}"
    );
    let ids = workspace_containers(ws.path());
    assert!(
        ids.is_empty(),
        "a failed remap must leave no container behind, found {ids:?}"
    );
}

/// #1046: `--update-remote-user-uid-default never` wins over an authored
/// `updateRemoteUserUID: true`, where `off` would not.
#[test]
fn never_overrides_an_authored_true() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!("FROM alpine:3.20\nRUN adduser target --disabled-password --uid {IMAGE_ID}\n"),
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
    let cleanup = Cleanup::new(ws.path());
    let out = up(ws.path(), &["--update-remote-user-uid-default", "never"]);
    assert!(
        out.status.success(),
        "`deacon up` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let image = runtime(&["inspect", "-f", "{{.Config.Image}}", &container_id(&out)]);
    cleanup.image(&image);
    assert!(
        !image.ends_with("-uid"),
        "`never` must build no `-uid` image"
    );
    assert_eq!(exec_sh(ws.path(), "id -u"), IMAGE_ID.to_string());
}

/// A root host user builds the `-uid` image too, with `NEW_UID=0`, as the reference does
/// (it passes the process's real uid unconditionally). On a Debian `/etc/passwd` the
/// script's guard then sees uid 0 is root's and changes nothing, so the remote user keeps
/// its image-assigned ids. The host is forced to `0:0`, so this runs on any runner.
#[test]
fn a_root_host_builds_the_uid_image_with_new_uid_0() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!(
            "FROM debian:bookworm-slim\n\
             RUN groupadd -g {IMAGE_ID} target \
              && useradd -m -u {IMAGE_ID} -g {IMAGE_ID} -s /bin/sh target\n"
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
    let cleanup = Cleanup::new(ws.path());
    let out = up_as_host(ws.path(), &[], 0, 0);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "`deacon up` failed: {stderr}");
    let image = runtime(&["inspect", "-f", "{{.Config.Image}}", &container_id(&out)]);
    cleanup.image(&image);
    assert!(
        image.starts_with("vsc-") && image.ends_with("-uid"),
        "a root host must build the `-uid` image, as the reference does, got {image:?}"
    );
    assert!(
        stderr.contains("User with UID exists (root=0)."),
        "the build must have run the script with NEW_UID=0: {stderr}"
    );
    let identity = exec_sh(ws.path(), "id -un; id -u; id -g");
    assert_eq!(
        identity.lines().map(str::trim).collect::<Vec<_>>(),
        vec![
            "target".to_string(),
            IMAGE_ID.to_string(),
            IMAGE_ID.to_string()
        ],
        "on Debian the script refuses uid 0, so the remote user keeps its own ids"
    );
}

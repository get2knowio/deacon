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
//! a directory and a temp workspace, both owned by a decoy uid that is neither the
//! runner nor the remap target, have `up` remap the remote user to the host's uid, and
//! assert that neither host directory moved while the image's own home content did.
//!
//! **The remap target is the deacon process's real uid**, as in the reference (#1043);
//! there is no override. [`support::host_identity`] picks it: a non-root runner's own
//! ids, or, on a root runner, a non-root uid the deacon child is started as, since as
//! root the target would be uid 0, which the script refuses on Debian ("User with UID
//! exists (root=0)") and the cases would be vacuous. The watched host paths are
//! re-owned to a decoy so that a chown to the target is visible on either runner.
//!
//! The one case whose subject IS a root host user needs a root runner, and is ignored
//! with that reason (a non-root process cannot be root); its hermetic halves are
//! `plan_uid_image`'s unit test and `the_script_refuses_a_root_host_uid_on_a_debian_passwd`.
//!
//! Docker-gated: skips cleanly when Docker is unavailable. Unix-only — the subject is uid
//! arithmetic on bind mounts.

#![cfg(unix)]

mod support;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command as StdCommand, Output, Stdio};
use support::host_identity::{self, DecoyOwned};
use tempfile::TempDir;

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

/// `deacon` as the remap host ([`host_identity::deacon`]), for every invocation over a
/// workspace, so `exec` and `down` run as the user whose `up` made the container.
fn deacon() -> StdCommand {
    host_identity::deacon()
}

/// The host's uid:gid, which the remap moves the remote user to. Asserted clear of
/// the image's own ids, or the remap would be a no-op.
fn remap_target() -> (u32, u32) {
    let (uid, gid) = host_identity::remap_host();
    assert!(
        uid != IMAGE_ID && gid != IMAGE_ID,
        "the host ids collide with the fixture's {IMAGE_ID}; the remap would be invisible"
    );
    (uid, gid)
}

/// A temp workspace the remap host can read.
fn workspace() -> TempDir {
    let ws = TempDir::new().unwrap();
    host_identity::open_to_remap_host(ws.path());
    ws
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
    labels: std::cell::RefCell<Vec<String>>,
}

impl<'a> Cleanup<'a> {
    fn new(ws: &'a Path) -> Self {
        Self {
            ws,
            images: Default::default(),
            labels: Default::default(),
        }
    }
    fn image(&self, name: &str) {
        self.images.borrow_mut().push(name.to_string());
    }
    /// Also remove, on drop, every image carrying `label` (see [`case_label`]).
    fn label(&self, label: &str) {
        self.labels.borrow_mut().push(label.to_string());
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
        let mut images = self.images.borrow().clone();
        for label in self.labels.borrow().iter() {
            if let Ok(out) = StdCommand::new(runtime_bin())
                .args(["images", "-q", "--filter"])
                .arg(format!("label={label}"))
                .output()
            {
                images.extend(
                    String::from_utf8_lossy(&out.stdout)
                        .split_whitespace()
                        .map(str::to_string),
                );
            }
        }
        for image in images.iter() {
            let _ = StdCommand::new(runtime_bin())
                .args(["image", "rm", "-f", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// `deacon up` over `ws`, as the remap host ([`host_identity::remap_host`]).
fn up(ws: &Path, extra: &[&str]) -> Output {
    deacon()
        .args(["up", "--workspace-folder"])
        .arg(ws)
        .args(["--mount-workspace-git-root", "false"])
        .args(extra)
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
    exec_sh_with(deacon(), ws, script)
}

/// [`exec_sh`] through the given `deacon` command.
fn exec_sh_with(mut deacon: StdCommand, ws: &Path, script: &str) -> String {
    let out = deacon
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

    let (remap_uid, remap_gid) = remap_target();
    let ws = TempDir::new().unwrap();
    // A host folder the configuration mounts under the remote user's home, as a
    // `~/.ssh` mount does. Re-owned below to a decoy that is neither the runner nor the
    // remap target, so a chown to the target cannot hide behind an unchanged owner.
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
    let _decoy = DecoyOwned::new(&[ws.path(), host_ssh.path()]);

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
            remap_uid,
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
            remap_uid.to_string(),
            remap_gid.to_string()
        ],
        "the remote user was not remapped"
    );

    // The image's home content follows the remap, recursively and group included —
    // the reference's `chown -R $NEW_UID:$NEW_GID $HOME_FOLDER`.
    let home = exec_sh(
        ws.path(),
        "stat -c %u:%g /home/target /home/target/.image-file /home/target/nested/deep",
    );
    let want = format!("{remap_uid}:{remap_gid}");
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
        format!("{remap_uid}:{remap_gid}"),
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
    assert_eq!(exec_sh(ws.path(), "id -u"), remap_uid.to_string());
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
    let ws = workspace();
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
    let ws = workspace();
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
    let ws = workspace();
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
/// its image-assigned ids.
///
/// The host identity is the process's own (#1043), so this needs a ROOT runner: a
/// non-root one cannot start deacon as root. Ignored with that reason, so it is a
/// visible non-selection everywhere rather than a pass on a runner that could not
/// test it; a root host runs it with `--run-ignored`, and a non-root one that does
/// fails with the reason. The hermetic halves run everywhere: `plan_uid_image`'s
/// `a_root_host_builds_the_uid_image_with_new_uid_0` unit test (the build gets
/// `NEW_UID=0`) and `the_script_refuses_a_root_host_uid_on_a_debian_passwd` (the
/// script's answer to it).
#[test]
#[ignore = "needs a root runner (the remap's host identity is the process's own uid, #1043); run with --run-ignored as root"]
fn a_root_host_builds_the_uid_image_with_new_uid_0() {
    assert!(
        host_identity::runner_is_root(),
        "this case's subject is a root host user, and deacon runs as the test process: \
         run it as root"
    );
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    // As root, and NOT through `host_identity`, which would drop to a non-root uid.
    let as_root = || {
        let mut cmd = StdCommand::new(env!("CARGO_BIN_EXE_deacon"));
        cmd.env("TMPDIR", support::isolated_home_for_external_spawn());
        cmd
    };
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
    let out = as_root()
        .args(["up", "--workspace-folder"])
        .arg(ws.path())
        .args(["--mount-workspace-git-root", "false"])
        .output()
        .expect("spawn deacon up");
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
    let identity = exec_sh_with(as_root(), ws.path(), "id -un; id -u; id -g");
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

/// A label unique to `ws`, for a case whose `deacon-build:<id>` base image (named after
/// its content) must be its own and be removed with it.
fn case_label(ws: &Path) -> String {
    format!(
        "deacon.test.workspace={}",
        ws.file_name().unwrap().to_string_lossy()
    )
}

/// #1049: an image whose `USER` is the only user anywhere — no `containerUser`, no
/// `remoteUser`. The default mode remaps that user, as the reference does
/// (`remoteUser || runArgsUser || imageUser`); `--strict` follows the spec's gate ("if
/// `containerUser` or `remoteUser` is specified"), remaps nothing and says so on stderr.
fn image_user_only(strict: bool) {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let (uid, _gid) = remap_target();
    let ws = workspace();
    write(
        ws.path(),
        ".devcontainer/Dockerfile",
        &format!(
            "FROM alpine:3.20\n\
             LABEL {label}\n\
             RUN adduser node --disabled-password --uid {IMAGE_ID}\n\
             USER node\n",
            label = case_label(ws.path()),
        ),
    );
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        r#"{
  "build": { "dockerfile": "Dockerfile" },
  "overrideCommand": true
}
"#,
    );
    let cleanup = Cleanup::new(ws.path());
    cleanup.label(&case_label(ws.path()));
    let mut cmd = deacon();
    cmd.args(["up", "--workspace-folder"])
        .arg(ws.path())
        .args(["--mount-workspace-git-root", "false"]);
    if strict {
        cmd.env("DEACON_STRICT", "1");
    } else {
        cmd.env_remove("DEACON_STRICT");
    }
    let out = cmd.output().expect("spawn deacon up");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "`deacon up` failed: {stderr}");
    let image = runtime(&["inspect", "-f", "{{.Config.Image}}", &container_id(&out)]);
    cleanup.image(&image);
    let note = "updateRemoteUserUID: no containerUser or remoteUser is configured; not \
                remapping the image user 'node' (--strict)";
    let id = exec_sh(ws.path(), "id -un; id -u");
    let lines: Vec<&str> = id.lines().map(str::trim).collect();
    assert_eq!(lines.first().copied(), Some("node"));
    if strict {
        assert!(
            stderr.contains(note),
            "the strict note is missing: {stderr}"
        );
        assert!(
            !image.ends_with("-uid"),
            "strict mode must build no -uid image without a configured user"
        );
        assert!(
            lines.get(1).copied() == Some(IMAGE_ID.to_string().as_str()),
            "strict mode must leave the image user's uid as the image set it"
        );
    } else {
        assert!(
            !stderr.contains(note),
            "the default mode must not print the strict note: {stderr}"
        );
        assert!(
            image.ends_with("-uid"),
            "the default mode remaps the image user, as the reference does"
        );
        assert!(
            lines.get(1).copied() == Some(uid.to_string().as_str()),
            "the default mode must give the image user the host's uid"
        );
    }
}

#[test]
fn the_default_mode_remaps_the_image_user_with_no_user_configured() {
    image_user_only(false);
}

#[test]
fn strict_mode_remaps_no_image_user_without_a_configured_user() {
    image_user_only(true);
}

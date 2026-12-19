//! `up` patches the container's `/etc/profile` ONCE, the way the reference does (#844).
//!
//! Debian's `/etc/profile` assigns `PATH` outright, so a login shell — which is what the
//! user-env probe runs — throws away the `PATH` the container was started with. The
//! reference rewrites each literal assignment into `PATH=${PATH:-<literal>}` the first time
//! it sets a container up, guarded by `<containerSystemDataFolder>/.patchEtcProfileMarker`;
//! deacon now does the same (`commands::shared::etc_profile`).
//!
//! What this pins is the MARKER, not the edit: the edit is idempotent on its own (a patched
//! line contains `$` and no longer matches), so "the file looks the same after a second
//! `up`" would pass with no marker at all. The test therefore restores the pristine file
//! between the two `up`s. Only the marker can then stop the second `up` from patching it
//! again, and the reference behaves exactly so: once marked, a container is never edited
//! again, whatever its `/etc/profile` says.
//!
//! Requires Docker; self-skips otherwise, like its siblings.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const PATCHED_LINE: &str =
    r#"PATH=${PATH:-"/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games"}"#;
const PRISTINE_LINE: &str = r#"PATH="/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games""#;

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

struct ContainerGuard(String);
impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", "-v", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn write_config(root: &Path, name: &str) {
    fs::create_dir_all(root.join(".devcontainer")).expect("create .devcontainer");
    fs::write(
        root.join(".devcontainer/devcontainer.json"),
        format!(
            r#"{{
  "name": "{name}",
  "image": "debian:bookworm-slim",
  "remoteUser": "root"
}}"#
        ),
    )
    .expect("write devcontainer.json");
}

/// Run `deacon up` and return the container id from its result document.
fn up(root: &Path, extra: &[&str]) -> String {
    let output = Command::cargo_bin("deacon")
        .expect("deacon binary")
        .current_dir(root)
        .arg("up")
        .arg("--workspace-folder")
        .arg(root)
        .args(extra)
        .env("DEACON_LOG", "warn")
        .output()
        .expect("spawn deacon up");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "deacon up failed\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("up prints one JSON document");
    doc["containerId"]
        .as_str()
        .expect("containerId in the up result")
        .to_string()
}

fn in_container(container: &str, script: &str) -> String {
    let output = std::process::Command::new("docker")
        .args(["exec", "-u", "root", container, "sh", "-c", script])
        .output()
        .expect("docker exec");
    assert!(
        output.status.success(),
        "`{script}` failed in the container: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_marker_makes_the_etc_profile_patch_run_once_per_container() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    write_config(root, "Deacon etc-profile patch once");

    let first = up(root, &["--remove-existing-container"]);
    let _guard = ContainerGuard(first.clone());

    let profile = in_container(&first, "cat /etc/profile");
    assert!(
        profile.contains(PATCHED_LINE),
        "the first up must patch Debian's non-root PATH assignment, got:\n{profile}"
    );
    assert!(
        !profile.contains(PRISTINE_LINE),
        "no literal assignment may survive the patch, got:\n{profile}"
    );
    in_container(&first, "test -f /var/devcontainer/.patchEtcProfileMarker");

    // Undo the edit but keep the marker. From here, only the marker can stop a re-patch.
    in_container(
        &first,
        r#"sed -i -E 's/PATH=\$\{PATH:-(.*)\}$/PATH=\1/' /etc/profile"#,
    );
    let restored = in_container(&first, "cat /etc/profile");
    assert!(
        restored.contains(PRISTINE_LINE),
        "the test's own restore must have worked, got:\n{restored}"
    );

    let second = up(root, &[]);
    assert_eq!(
        second, first,
        "the second up must reattach to the same container"
    );
    let after = in_container(&second, "cat /etc/profile");
    assert_eq!(
        after, restored,
        "a marked container must not be patched again"
    );

    // And the converse, so the assertion above cannot pass because the second `up` simply
    // never reached the patch: with the marker gone, the next `up` patches again.
    in_container(&second, "rm /var/devcontainer/.patchEtcProfileMarker");
    let third = up(root, &[]);
    assert_eq!(third, first);
    let repatched = in_container(&third, "cat /etc/profile");
    assert!(
        repatched.contains(PATCHED_LINE),
        "without the marker the patch must run again, got:\n{repatched}"
    );
}

#[test]
fn the_marker_lives_in_the_configured_container_system_data_folder() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    write_config(root, "Deacon etc-profile patch custom folder");

    let container = up(
        root,
        &[
            "--remove-existing-container",
            "--container-system-data-folder",
            "/opt/deacon-sysdata",
        ],
    );
    let _guard = ContainerGuard(container.clone());

    in_container(
        &container,
        "test -f /opt/deacon-sysdata/.patchEtcProfileMarker",
    );
    in_container(
        &container,
        "test ! -e /var/devcontainer/.patchEtcProfileMarker",
    );
    let profile = in_container(&container, "cat /etc/profile");
    assert!(profile.contains(PATCHED_LINE), "got:\n{profile}");
}

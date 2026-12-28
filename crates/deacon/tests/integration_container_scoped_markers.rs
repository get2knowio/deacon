//! Create-time lifecycle hooks and the dotfiles install run once per CONTAINER, not
//! once per workspace (#944).
//!
//! The reference CLI gates `onCreateCommand`, `updateContentCommand` and
//! `postCreateCommand` on markers kept INSIDE the container that record its `Created`
//! time (`injectHeadless.ts`, `runPostCreateCommand` / `updateMarkerFile`), and the
//! dotfiles install on a `.dotfilesMarker` in the container (`dotfiles.ts`). A new
//! container has neither, so after `docker rm -f` or `down --remove` the next `up`
//! runs everything again; a second `up` on the SAME container skips it.
//!
//! deacon also gated on host-side phase records under
//! `<user-data>/state/<workspace hash>/`, keyed by workspace, so they outlived the
//! container: a brand-new container skipped its create-time hooks and its dotfiles.
//! MEASURED at oracle 0.93.0 before the fix with the counter fixture below: the
//! reference reads `2` after `docker rm -f` and `up`, deacon read `1`.
//!
//! Every hook appends a line to a file in a NAMED VOLUME, which outlives the
//! container, so the line count is the number of times the hook ran across
//! containers. Each test points `--user-data-folder` at its own directory and checks
//! that the host record exists after the first `up` — that record is exactly what the
//! old code skipped on, so these tests fail without the fix.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

mod support;

const IMAGE: &str = "alpine:3.20";
/// Has `git`, which the dotfiles installer needs; already used across this suite.
const GIT_IMAGE: &str = "mcr.microsoft.com/devcontainers/base:ubuntu";

fn is_docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A temp workspace and user-data folder, a named volume unique to the test, and the
/// removal of every container labelled with the workspace and of the volume — even
/// when an assertion panics.
struct Fixture {
    _temp: TempDir,
    workspace: PathBuf,
    user_data: PathBuf,
    volume: String,
}

impl Fixture {
    fn new(config: impl FnOnce(&str) -> String) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let temp = TempDir::new().expect("temp dir");
        // Lowercase basename: name sweeps match case-insensitively (#442).
        let workspace = temp.path().join("ws");
        let user_data = temp.path().join("udf");
        fs::create_dir_all(workspace.join(".devcontainer")).expect("workspace dirs");
        fs::create_dir_all(&user_data).expect("user data dir");
        let volume = format!(
            "deacon-944-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        );
        fs::write(
            workspace.join(".devcontainer").join("devcontainer.json"),
            config(&volume),
        )
        .expect("write devcontainer.json");
        Self {
            _temp: temp,
            workspace,
            user_data,
            volume,
        }
    }

    fn label_filter(&self) -> String {
        format!(
            "label=devcontainer.local_folder={}",
            deacon_core::workspace::absolutize(&self.workspace).display()
        )
    }

    fn containers(&self) -> Vec<String> {
        Command::new("docker")
            .args(["ps", "-aq", "--filter", &self.label_filter()])
            .output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn up(&self, extra: &[&str]) -> String {
        let out = support::deacon_command()
            .arg("--user-data-folder")
            .arg(&self.user_data)
            .args(["up", "--workspace-folder"])
            .arg(&self.workspace)
            .args(["--mount-workspace-git-root", "false"])
            .args(extra)
            .timeout(std::time::Duration::from_secs(600))
            .output()
            .expect("deacon up runs");
        assert!(
            out.status.success(),
            "deacon up failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc = support::extract_json_from_output(&String::from_utf8_lossy(&out.stdout))
            .expect("a result document on stdout");
        doc["containerId"]
            .as_str()
            .expect("containerId in the result document")
            .to_string()
    }

    fn down_remove(&self) {
        let out = support::deacon_command()
            .arg("--user-data-folder")
            .arg(&self.user_data)
            .args(["down", "--remove", "--workspace-folder"])
            .arg(&self.workspace)
            .timeout(std::time::Duration::from_secs(300))
            .output()
            .expect("deacon down runs");
        assert!(
            out.status.success(),
            "deacon down --remove failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// How many times `hook` ran, across every container the volume has seen.
    fn count(&self, hook: &str) -> usize {
        let out = Command::new("docker")
            .args([
                "run",
                "--rm",
                "-v",
                &format!("{}:/data", self.volume),
                IMAGE,
            ])
            .args(["sh", "-c", &format!("cat /data/{hook} 2>/dev/null || true")])
            .output()
            .expect("docker run");
        assert!(out.status.success(), "reading the counter volume failed");
        String::from_utf8_lossy(&out.stdout).lines().count()
    }

    /// The host-side record of `phase` that the old code gated on.
    fn host_record(&self, phase: &str) -> Option<PathBuf> {
        let state = self.user_data.join("state");
        fs::read_dir(state)
            .ok()?
            .flatten()
            .map(|e| e.path().join(format!("{phase}.json")))
            .find(|p| p.is_file())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for id in self.containers() {
            let _ = Command::new("docker")
                .args(["rm", "-f", "-v", &id])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = Command::new("docker")
            .args(["volume", "rm", "-f", &self.volume])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn counter_config(volume: &str) -> String {
    let hook = |name: &str| format!("echo {name} >> /data/{name}");
    format!(
        r#"{{
  "image": "{IMAGE}",
  "mounts": ["source={volume},target=/data,type=volume"],
  "onCreateCommand": "{}",
  "updateContentCommand": "{}",
  "postCreateCommand": "{}",
  "postStartCommand": "{}"
}}"#,
        hook("onCreate"),
        hook("updateContent"),
        hook("postCreate"),
        hook("postStart"),
    )
}

fn assert_counts(fixture: &Fixture, expected: usize, when: &str) {
    for hook in ["onCreate", "updateContent", "postCreate"] {
        assert_eq!(fixture.count(hook), expected, "{hook} {when}");
    }
}

fn remove_container(id: &str) {
    let out = Command::new("docker")
        .args(["rm", "-f", id])
        .output()
        .expect("docker rm");
    assert!(out.status.success(), "docker rm -f {id} failed");
}

#[test]
fn a_new_container_after_docker_rm_reruns_the_create_time_hooks() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let fixture = Fixture::new(counter_config);

    let first = fixture.up(&[]);
    assert_counts(&fixture, 1, "runs once on the first container");
    assert!(
        fixture.host_record("postCreate").is_some(),
        "the host-side record the old code skipped on is written"
    );

    remove_container(&first);
    let second = fixture.up(&[]);
    assert_ne!(first, second, "the second up created a new container");
    assert_counts(
        &fixture,
        2,
        "runs again on a new container after docker rm -f, as in the reference (#944)",
    );
    assert_eq!(
        fixture.count("postStart"),
        2,
        "postStart runs on every start"
    );
}

#[test]
fn a_new_container_after_down_remove_reruns_the_create_time_hooks() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let fixture = Fixture::new(counter_config);

    let first = fixture.up(&[]);
    assert_counts(&fixture, 1, "runs once on the first container");

    fixture.down_remove();
    assert!(
        fixture.containers().is_empty(),
        "down --remove removed the container"
    );
    let second = fixture.up(&[]);
    assert_ne!(first, second, "the second up created a new container");
    assert_counts(
        &fixture,
        2,
        "runs again on a new container after down --remove, as in the reference (#944)",
    );
}

/// The other half of the reference's rule, and what the host records used to provide:
/// re-running `up` against the SAME container skips the create-time hooks. The
/// in-container markers now decide it alone.
#[test]
fn a_second_up_on_the_same_container_skips_the_create_time_hooks() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let fixture = Fixture::new(counter_config);

    let first = fixture.up(&[]);
    // Remove the host records, so only the container's own markers can skip anything.
    fs::remove_dir_all(fixture.user_data.join("state")).expect("remove host records");
    let second = fixture.up(&[]);
    assert_eq!(
        first, second,
        "the second up reattached to the same container"
    );
    assert_counts(
        &fixture,
        1,
        "is skipped on the same container, by its in-container markers",
    );
    assert_eq!(
        fixture.count("postStart"),
        1,
        "postStart is skipped too: the running container was not restarted"
    );
}

/// Dotfiles follow the container as well: the reference's install script opens with
/// a `.dotfilesMarker` check in the container, so a new container installs them again
/// and the same one does not. deacon skipped them on a new container because of the
/// host record (#944's comment; the cause of five of the seven failures in the
/// reference suite's `dotfiles.test.ts`).
#[test]
fn dotfiles_install_again_on_a_new_container_and_once_per_container() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    // The repository is created INSIDE each container by `onCreateCommand`, which
    // runs before the dotfiles, so git's `safe.directory` check sees a root-owned
    // tree whatever uid runs the test, and no network is needed.
    let fixture = Fixture::new(|volume| {
        format!(
            r#"{{
  "image": "{GIT_IMAGE}",
  "remoteUser": "root",
  "mounts": ["source={volume},target=/data,type=volume"],
  "onCreateCommand": "mkdir -p /dots-src && cd /dots-src && git init -q && printf '#!/bin/sh\\necho dotfiles >> /data/dotfiles\\n' > install.sh && chmod +x install.sh && git add install.sh && git -c user.email=t@t -c user.name=t commit -qm init"
}}"#
        )
    });
    let dotfiles = ["--dotfiles-repository", "/dots-src"];

    let first = fixture.up(&dotfiles);
    assert_eq!(fixture.count("dotfiles"), 1, "the first up installs them");
    assert!(
        fixture.host_record("dotfiles").is_some(),
        "the host-side record the old code skipped on is written"
    );

    let same = fixture.up(&dotfiles);
    assert_eq!(
        first, same,
        "the second up reattached to the same container"
    );
    assert_eq!(
        fixture.count("dotfiles"),
        1,
        "the same container does not install them twice (.dotfilesMarker)"
    );

    remove_container(&first);
    let second = fixture.up(&dotfiles);
    assert_ne!(first, second, "the third up created a new container");
    assert_eq!(
        fixture.count("dotfiles"),
        2,
        "a new container installs them again, as in the reference (#944)"
    );
}

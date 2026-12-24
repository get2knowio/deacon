//! `run-user-commands` skips the lifecycle hooks a container has already completed,
//! keyed on the reference CLI's own IN-CONTAINER markers (#895).
//!
//! Measured against the reference CLI 0.93.0 before any of this was written: after
//! `devcontainer up`, `devcontainer run-user-commands` re-runs ONLY
//! `postAttachCommand`; after a `docker restart` it runs `postStartCommand` and
//! `postAttachCommand`. The record lives in the remote user's
//! `~/.devcontainer/.<hook>Marker` files — the container's `Created` for the three
//! create-time hooks, `State.StartedAt` for `postStartCommand` — and `postAttachCommand`
//! has none. deacon used to re-run all five on every invocation.
//!
//! Because both CLIs now read and write the same files, they agree about one
//! container whichever created it, which the interop test pins in both of the ways
//! available: markers written byte-for-byte as the reference writes them (runs
//! wherever Docker does), and a container created by the real `devcontainer up` (runs
//! where the reference CLI is installed, as on the parity lane's hosts).
//!
//! Every hook appends its own name to `/tmp/phases` inside the container, so the file
//! IS the record of what ran — the exit code alone is 0 whether or not a hook was
//! skipped.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

mod support;

const IMAGE: &str = "alpine:3.19";

const ALL_FIVE: &str = "onCreate\nupdateContent\npostCreate\npostStart\npostAttach\n";

fn hooks_config() -> String {
    format!(
        r#"{{
  "image": "{IMAGE}",
  "onCreateCommand": "echo onCreate >> /tmp/phases",
  "updateContentCommand": "echo updateContent >> /tmp/phases",
  "postCreateCommand": "echo postCreate >> /tmp/phases",
  "postStartCommand": "echo postStart >> /tmp/phases",
  "postAttachCommand": "echo postAttach >> /tmp/phases"
}}"#
    )
}

fn is_docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A temp workspace with the five-hook configuration, and removal of every container
/// labelled with it — whichever CLI created it — even when an assertion panics.
struct Workspace {
    _temp: TempDir,
    path: PathBuf,
    extra_containers: Vec<String>,
}

impl Workspace {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        // Lowercase basename: Compose-style name sweeps match case-insensitively (#442).
        let path = temp.path().join("ws");
        fs::create_dir_all(path.join(".devcontainer")).expect("workspace dirs");
        fs::write(
            path.join(".devcontainer").join("devcontainer.json"),
            hooks_config(),
        )
        .expect("write devcontainer.json");
        Self {
            _temp: temp,
            path,
            extra_containers: Vec::new(),
        }
    }

    fn config_path(&self) -> PathBuf {
        self.path.join(".devcontainer").join("devcontainer.json")
    }

    fn label_filter(&self) -> String {
        format!(
            "label=devcontainer.local_folder={}",
            deacon_core::workspace::absolutize(&self.path).display()
        )
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let mut ids = self.extra_containers.clone();
        if let Ok(out) = Command::new("docker")
            .args(["ps", "-aq", "--filter", &self.label_filter()])
            .output()
        {
            ids.extend(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string),
            );
        }
        for id in ids {
            let _ = Command::new("docker")
                .args(["rm", "-f", "-v", &id])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

fn deacon_up(workspace: &Path) -> String {
    let out = support::deacon_command()
        .args(["up", "--workspace-folder"])
        .arg(workspace)
        .timeout(std::time::Duration::from_secs(300))
        .output()
        .expect("deacon up runs");
    assert!(
        out.status.success(),
        "deacon up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    container_id_from(&out.stdout)
}

fn container_id_from(stdout: &[u8]) -> String {
    let doc = support::extract_json_from_output(&String::from_utf8_lossy(stdout))
        .expect("a result document on stdout");
    doc["containerId"]
        .as_str()
        .expect("containerId in the result document")
        .to_string()
}

fn deacon_run_user_commands(args: &[&str]) {
    let out = support::deacon_command()
        .arg("run-user-commands")
        .args(args)
        .timeout(std::time::Duration::from_secs(300))
        .output()
        .expect("deacon run-user-commands runs");
    assert!(
        out.status.success(),
        "deacon run-user-commands failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .expect("docker runs");
    assert!(
        out.status.success(),
        "docker {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn phases(container: &str) -> String {
    docker(&["exec", container, "cat", "/tmp/phases"])
}

fn inspect(container: &str, format: &str) -> String {
    docker(&["inspect", "-f", format, container])
        .trim()
        .to_string()
}

#[test]
fn a_second_invocation_reruns_only_post_attach() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let ws = Workspace::new();
    let container = deacon_up(&ws.path);
    assert_eq!(phases(&container), ALL_FIVE, "up runs every hook once");

    // `up` wrote the reference's markers, holding the container's own timestamps.
    let created = inspect(&container, "{{.Created}}");
    let started = inspect(&container, "{{.State.StartedAt}}");
    let markers = docker(&[
        "exec",
        &container,
        "sh",
        "-c",
        "cd /root/.devcontainer && cat .onCreateCommandMarker .updateContentCommandMarker \
         .postCreateCommandMarker .postStartCommandMarker",
    ]);
    assert_eq!(
        markers,
        format!("{created}\n{created}\n{created}\n{started}\n"),
        "the markers hold Created (create hooks) and StartedAt (postStart) verbatim"
    );

    deacon_run_user_commands(&["--workspace-folder", ws.path.to_str().expect("utf-8")]);
    assert_eq!(
        phases(&container),
        format!("{ALL_FIVE}postAttach\n"),
        "a container that already completed its hooks re-runs only postAttach (#895)"
    );
}

#[test]
fn a_restart_rearms_post_start() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let ws = Workspace::new();
    let container = deacon_up(&ws.path);
    assert_eq!(phases(&container), ALL_FIVE);

    docker(&["restart", &container]);
    deacon_run_user_commands(&["--workspace-folder", ws.path.to_str().expect("utf-8")]);
    assert_eq!(
        phases(&container),
        format!("{ALL_FIVE}postStart\npostAttach\n"),
        "a restart changes StartedAt, so postStart runs again — and nothing earlier does"
    );
}

/// A container whose markers were written the way the reference writes them —
/// `echo '<value>' > <file>` as the remote user, before each hook — is treated as
/// having completed those hooks. Needs only Docker.
#[test]
fn markers_in_the_references_format_are_honoured() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let mut ws = Workspace::new();
    let container = docker(&["run", "-d", IMAGE, "sleep", "infinity"])
        .trim()
        .to_string();
    ws.extra_containers.push(container.clone());
    let created = inspect(&container, "{{.Created}}");
    let started = inspect(&container, "{{.State.StartedAt}}");
    docker(&[
        "exec",
        &container,
        "sh",
        "-c",
        &format!(
            "mkdir -p /root/.devcontainer && cd /root/.devcontainer \
             && echo '{created}' > .onCreateCommandMarker \
             && echo '{created}' > .updateContentCommandMarker \
             && echo '{created}' > .postCreateCommandMarker \
             && echo '{started}' > .postStartCommandMarker \
             && printf '{ALL_FIVE}' > /tmp/phases"
        ),
    ]);

    deacon_run_user_commands(&[
        "--container-id",
        &container,
        "--config",
        ws.config_path().to_str().expect("utf-8"),
    ]);
    assert_eq!(
        phases(&container),
        format!("{ALL_FIVE}postAttach\n"),
        "hooks the reference's markers record as completed are not re-run"
    );
}

/// The real thing: `devcontainer up`, then `deacon run-user-commands`. The reference
/// CLI is not a dependency of this suite, so this half runs only where it is installed.
#[test]
fn a_container_the_reference_created_reruns_only_post_attach() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let reference = Command::new("devcontainer")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !reference {
        eprintln!(
            "Skipping: the reference CLI (`devcontainer`) is not installed; \
             markers_in_the_references_format_are_honoured covers its marker format"
        );
        return;
    }
    let ws = Workspace::new();
    let out = Command::new("devcontainer")
        .args(["up", "--workspace-folder"])
        .arg(&ws.path)
        .output()
        .expect("devcontainer up runs");
    assert!(
        out.status.success(),
        "devcontainer up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let container = container_id_from(&out.stdout);
    assert_eq!(phases(&container), ALL_FIVE);

    deacon_run_user_commands(&["--workspace-folder", ws.path.to_str().expect("utf-8")]);
    assert_eq!(
        phases(&container),
        format!("{ALL_FIVE}postAttach\n"),
        "deacon honours the markers the reference wrote"
    );
}

/// Dotfiles install at most once per container: the reference claims a
/// `~/.devcontainer/.dotfilesMarker` before the install and, finding it, exits 0
/// without cloning or running anything. deacon's `run-user-commands` used to re-run
/// the installer on every invocation (#894's note, owed to #895).
#[test]
fn dotfiles_install_once_per_container() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    // Has `git`, which the dotfiles installer needs; already used across this suite.
    const GIT_IMAGE: &str = "mcr.microsoft.com/devcontainers/base:ubuntu";
    let mut ws = Workspace::new();
    fs::write(
        ws.config_path(),
        format!(
            r#"{{
  "image": "{GIT_IMAGE}",
  "remoteUser": "root",
  "postCreateCommand": "echo postCreate >> /tmp/order.log",
  "postAttachCommand": "echo postAttach >> /tmp/order.log"
}}"#
        ),
    )
    .expect("write devcontainer.json");
    let container = docker(&["run", "-d", GIT_IMAGE, "sleep", "infinity"])
        .trim()
        .to_string();
    ws.extra_containers.push(container.clone());
    // The repository is created INSIDE the container, so git's `safe.directory`
    // check sees a root-owned tree whatever uid runs the test.
    docker(&[
        "exec",
        &container,
        "sh",
        "-c",
        "mkdir -p /dots-src && cd /dots-src && git init -q \
         && printf '#!/bin/sh\\necho dotfiles >> /tmp/order.log\\n' > install.sh \
         && chmod +x install.sh && git add install.sh \
         && git -c user.email=t@t -c user.name=t commit -qm init",
    ]);

    let run = || {
        deacon_run_user_commands(&[
            "--container-id",
            &container,
            "--config",
            ws.config_path().to_str().expect("utf-8"),
            "--dotfiles-repository",
            "/dots-src",
        ])
    };
    run();
    assert_eq!(
        docker(&["exec", &container, "cat", "/tmp/order.log"]),
        "postCreate\ndotfiles\npostAttach\n"
    );
    docker(&[
        "exec",
        &container,
        "test",
        "-f",
        "/root/.devcontainer/.dotfilesMarker",
    ]);

    run();
    assert_eq!(
        docker(&["exec", &container, "cat", "/tmp/order.log"]),
        "postCreate\ndotfiles\npostAttach\npostAttach\n",
        "a second invocation installs no dotfiles and re-runs only postAttach"
    );
}

//! The container keep-alive is the reference CLI's, and it ends promptly on `docker stop`.
//!
//! `up` starts every container with the reference's `/bin/sh` script (`deacon_core::keepalive`,
//! `singleContainer.ts` / `dockerCompose.ts` 0.93.0): `echo Container started`, `trap "exit 0"
//! 15`, the Feature entrypoints, `exec "$@"`, then `while sleep 1 & wait $!; do :; done`. These
//! tests check what Docker holds for the container (`Config.Entrypoint` / `Config.Cmd`), that
//! `docker logs` starts with `Container started`, and that `docker stop` exits 0 well inside the
//! 10 s grace period — on BusyBox (`alpine`) and on coreutils (`debian`), since the loop's `sleep
//! 1` and `wait` must work under both.
//!
//! #1084 reversed what this file used to test. deacon's own script prepended a standard `PATH`
//! so a `containerEnv` that clobbered `PATH` could not break `sleep`; the reference's does not,
//! and with `"containerEnv": {"PATH": "/nonexistent/bin"}` its container exits at once
//! (`-: 5: sleep: not found`, measured with 0.93.0). deacon now behaves the same.
//!
//! Requires Docker; self-skips otherwise.
#![cfg(unix)]

use std::fs;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use tempfile::TempDir;

/// The reference's single-container command, `singleContainer.ts` 0.93.0 :386-390.
const REFERENCE_SINGLE_CMD: &str = r#"["-c","echo Container started\ntrap \"exit 0\" 15\n\nexec \"$@\"\nwhile sleep 1 & wait $!; do :; done","-"]"#;

/// The entrypoint Compose holds for the reference's override, `dockerCompose.ts` 0.93.0
/// :558-562 (YAML folds each line break of the scalar to a space; `$$` is Compose's `$`).
const REFERENCE_COMPOSE_ENTRYPOINT: &str = r#"["/bin/sh","-c","echo Container started\n trap \"exit 0\" 15\n \n exec \"$@\"\n while sleep 1 & wait $!; do :; done","-"]"#;

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn docker(args: &[&str]) -> String {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .expect("spawn docker");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string()
}

struct ContainerGuard(String);
impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// `docker compose down` for the project, whatever the test's outcome.
struct ComposeGuard(String);
impl Drop for ComposeGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["compose", "-p", &self.0, "down", "-v", "--remove-orphans"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn deacon_up(root: &std::path::Path) -> std::process::Output {
    Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root)
        .arg("up")
        .arg("--workspace-folder")
        .arg(root)
        .arg("--remove-existing-container")
        .arg("--skip-post-create")
        .env("DEACON_LOG", "warn")
        .output()
        .expect("spawn deacon up")
}

/// The container `up` started, its logs, and how `docker stop` ended it.
fn assert_keepalive_and_prompt_stop(cid: &str, entrypoint: &str, cmd: &str) {
    assert_eq!(
        docker(&["inspect", "-f", "{{.State.Status}}", cid]),
        "running"
    );
    assert_eq!(
        docker(&["inspect", "-f", "{{json .Config.Entrypoint}}", cid]),
        entrypoint
    );
    assert_eq!(docker(&["inspect", "-f", "{{json .Config.Cmd}}", cid]), cmd);
    let logs = docker(&["logs", cid]);
    assert!(
        logs.starts_with("Container started"),
        "the reference's script prints `Container started` first: {logs:?}"
    );

    let started = Instant::now();
    docker(&["stop", cid]);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "`docker stop` must end the keep-alive through its SIGTERM trap, not the 10 s \
         SIGKILL: took {elapsed:?}"
    );
    assert_eq!(
        docker(&["inspect", "-f", "{{.State.ExitCode}}", cid]),
        "0",
        "`trap \"exit 0\" 15` must make the stop a clean exit"
    );
}

fn single_container_keepalive(image: &str, name: &str) {
    if !is_docker_available() {
        eprintln!("Skipping {name}: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let root = temp_dir.path();
    fs::create_dir_all(root.join(".devcontainer")).unwrap();
    fs::write(
        root.join(".devcontainer/devcontainer.json"),
        format!(r#"{{ "name": "{name}", "image": "{image}", "workspaceFolder": "/workspace" }}"#),
    )
    .unwrap();

    let output = deacon_up(root);
    let cid = docker(&[
        "ps",
        "-aq",
        "--filter",
        &format!("label=devcontainer.name={name}"),
    ]);
    let _guard = (!cid.is_empty()).then(|| ContainerGuard(cid.clone()));
    assert!(
        output.status.success(),
        "up failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!cid.is_empty(), "container should have been created");
    assert_keepalive_and_prompt_stop(&cid, r#"["/bin/sh"]"#, REFERENCE_SINGLE_CMD);
}

fn compose_keepalive(image: &str, name: &str) {
    if !is_docker_available() {
        eprintln!("Skipping {name}: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    // Compose lowercases the project name it derives from this directory.
    let root = temp_dir.path().join(name);
    fs::create_dir_all(root.join(".devcontainer")).unwrap();
    fs::write(
        root.join(".devcontainer/docker-compose.yml"),
        format!("services:\n  app:\n    image: {image}\n    volumes:\n      - ..:/workspace\n"),
    )
    .unwrap();
    // `overrideCommand: true` clears the service's command, so the keep-alive loop is
    // what keeps the container up.
    fs::write(
        root.join(".devcontainer/devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app",
             "workspaceFolder": "/workspace", "overrideCommand": true }"#,
    )
    .unwrap();

    let output = deacon_up(&root);
    let cid = docker(&[
        "ps",
        "-aq",
        "--filter",
        &format!(
            "label=com.docker.compose.project.working_dir={}",
            root.join(".devcontainer").display()
        ),
    ]);
    let project = if cid.is_empty() {
        String::new()
    } else {
        docker(&[
            "inspect",
            "-f",
            "{{index .Config.Labels \"com.docker.compose.project\"}}",
            &cid,
        ])
    };
    let _guard = (!project.is_empty()).then(|| ComposeGuard(project.clone()));
    assert!(
        output.status.success(),
        "up failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!cid.is_empty(), "container should have been created");
    assert_keepalive_and_prompt_stop(&cid, REFERENCE_COMPOSE_ENTRYPOINT, "[]");
}

#[test]
fn single_container_keepalive_is_the_references_and_stops_promptly_on_alpine() {
    single_container_keepalive("alpine:3.18", "deacon-keepalive-alpine");
}

#[test]
fn single_container_keepalive_is_the_references_and_stops_promptly_on_debian() {
    single_container_keepalive("debian:bookworm-slim", "deacon-keepalive-debian");
}

#[test]
fn compose_keepalive_is_the_references_and_stops_promptly_on_alpine() {
    compose_keepalive("alpine:3.18", "deacon-keepalive-compose-alpine");
}

#[test]
fn compose_keepalive_is_the_references_and_stops_promptly_on_debian() {
    compose_keepalive("debian:bookworm-slim", "deacon-keepalive-compose-debian");
}

//! `up` on a Compose `build:` service whose build fails must show WHY (#1094).
//!
//! The reference runs `docker compose build` with its output sent to the log at
//! Info level (`print: 'continuous'`, `buildAndExtendDockerCompose` in
//! `dockerCompose.ts`), so the builder's own failing-step lines reach the terminal
//! ahead of the generic "An error occurred building the Docker Compose images."
//! deacon captured that output without a sink and reported only the generic
//! description.
//!
//! The contract asserted: the failing step is on stderr, the error document keeps
//! the reference's description (#1062), and stdout is exactly one JSON document.
//!
//! Requires a container runtime; self-skips when unavailable.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

/// The container runtime binary under test (honors `DEACON_CONTAINER_RUNTIME`,
/// as the podman lane sets it), so cleanup talks to the same engine deacon did.
fn runtime_bin() -> String {
    std::env::var("DEACON_CONTAINER_RUNTIME").unwrap_or_else(|_| "docker".to_string())
}

fn runtime(args: &[&str]) -> String {
    std::process::Command::new(runtime_bin())
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn is_runtime_available() -> bool {
    std::process::Command::new(runtime_bin())
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Removes whatever the failed `up` may have left for `project`: containers
/// (none are expected), the default network and the service image.
struct ComposeProject(String);

impl Drop for ComposeProject {
    fn drop(&mut self) {
        let filter = format!("label=com.docker.compose.project={}", self.0);
        for id in runtime(&["ps", "-aq", "--filter", &filter]).lines() {
            let _ = runtime(&["rm", "-f", id]);
        }
        let _ = runtime(&["network", "rm", &format!("{}_default", self.0)]);
        let _ = runtime(&["image", "rm", "-f", &format!("{}-app", self.0)]);
    }
}

#[test]
fn up_compose_build_failure_streams_the_builder_output_to_stderr() {
    if !is_runtime_available() {
        eprintln!("Skipping: no container runtime is available");
        return;
    }

    let root = TempDir::new().unwrap();
    // Lowercase basename: Compose derives the project name from it (#442).
    let workspace: PathBuf = root.path().join("ws1094");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("Dockerfile"),
        "FROM alpine:3.19\nRUN echo deacon-1094-marker && false\n",
    )
    .unwrap();
    fs::write(
        config_dir.join("docker-compose.yml"),
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n    \
         command: sleep infinity\n",
    )
    .unwrap();
    fs::write(
        config_dir.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/" }"#,
    )
    .unwrap();
    // deacon names the project `<workspace basename>_devcontainer`.
    let _cleanup = ComposeProject("ws1094_devcontainer".to_string());

    let output = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root.path())
        .args(["up", "--workspace-folder", workspace.to_str().unwrap()])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "a failing Compose build fails `up`\nstdout: {stdout}\nstderr: {stderr}"
    );

    // stdout is exactly one JSON document: it parses whole, and nothing else
    // shares the stream.
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("stdout must be exactly one JSON document ({e})\nstdout: {stdout}\nstderr: {stderr}")
    });
    assert_eq!(
        stdout.trim().lines().count(),
        1,
        "stdout carries one single-line document\nstdout: {stdout}"
    );
    assert_eq!(result["outcome"], "error", "stdout: {stdout}");
    assert_eq!(
        result["description"], "An error occurred building the Docker Compose images.",
        "the error document keeps the reference's description (#1062)\nstdout: {stdout}"
    );
    assert!(
        !stdout.contains("deacon-1094-marker"),
        "the builder's output belongs on stderr, not in the result\nstdout: {stdout}"
    );

    // The builder's own account of the failing step reaches stderr (#1094).
    assert!(
        stderr
            .lines()
            .any(|line| line.contains("RUN echo deacon-1094-marker && false")),
        "the failing build step is streamed to stderr\nstderr: {stderr}"
    );
}

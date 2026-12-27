//! `up` on a Compose configuration: CLI inputs that must reach `docker compose`
//! as the user meant them.
//!
//! - A RELATIVE `--env-file` is resolved against the directory deacon was run
//!   from (#934). `docker compose` runs with its working directory set to the
//!   workspace folder, so the path used to name a different file there.
//! - `--build-no-cache` rebuilds a `build:` service without cache (#933).
//!   `compose up` builds an image only when it is missing, so the flag never
//!   reached the builder on a Features-free service.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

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
    std::process::Command::new("docker")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Tears down whatever Compose project ran from `config_dir`: its containers, its
/// default network and the service image it built. Keyed on Compose's own
/// `working_dir` label, so it finds the project however deacon named it.
struct ComposeProject(PathBuf);

impl Drop for ComposeProject {
    fn drop(&mut self) {
        let filter = format!(
            "label=com.docker.compose.project.working_dir={}",
            self.0.display()
        );
        let project = docker(&[
            "ps",
            "-a",
            "--filter",
            &filter,
            "--format",
            "{{.Label \"com.docker.compose.project\"}}",
        ]);
        for id in docker(&["ps", "-aq", "--filter", &filter]).lines() {
            let _ = docker(&["rm", "-f", id]);
        }
        if let Some(project) = project.lines().next().filter(|p| !p.is_empty()) {
            let _ = docker(&["network", "rm", &format!("{project}_default")]);
            let _ = docker(&["image", "rm", "-f", &format!("{project}-app")]);
        }
    }
}

/// Run `deacon up` from `cwd` with `args` and return its result document,
/// panicking with stderr unless the outcome is `success`.
fn up(cwd: &Path, args: &[&str]) -> serde_json::Value {
    let output = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(cwd)
        .arg("up")
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let result: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "up did not print a result document ({e})\nstdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(
        result["outcome"],
        "success",
        "up {args:?} failed\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    result
}

fn container_id(result: &serde_json::Value) -> String {
    result["containerId"].as_str().unwrap().to_string()
}

#[test]
fn up_compose_resolves_a_relative_env_file_from_the_cwd() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    // Three files of the same name: beside the user, at the workspace root (the
    // directory `docker compose` runs from) and beside the configuration. Only the
    // first is the one the user typed.
    let root = TempDir::new().unwrap();
    let cwd = root.path().join("cwd");
    // Lowercase basename: Compose derives the project name from it (#442).
    let workspace = root.path().join("ws934");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("docker-compose.yml"),
        "services:\n  app:\n    image: alpine:3.19\n    command: sleep infinity\n    \
         environment:\n      FOO: ${FOO:-unset}\n",
    )
    .unwrap();
    fs::write(
        config_dir.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/" }"#,
    )
    .unwrap();
    fs::write(cwd.join("t934.env"), "FOO=from-cwd\n").unwrap();
    fs::write(workspace.join("t934.env"), "FOO=from-workspace\n").unwrap();
    fs::write(config_dir.join("t934.env"), "FOO=from-configdir\n").unwrap();
    let _cleanup = ComposeProject(config_dir.clone());

    let result = up(
        &cwd,
        &[
            "--workspace-folder",
            workspace.to_str().unwrap(),
            "--env-file",
            "t934.env",
        ],
    );
    assert_eq!(
        docker(&["exec", &container_id(&result), "printenv", "FOO"]),
        "from-cwd",
        "a relative --env-file names the file beside the user, not one in the \
         workspace folder `docker compose` runs from (#934)"
    );
}

#[test]
fn up_compose_build_no_cache_rebuilds_the_service_image() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let root = TempDir::new().unwrap();
    let workspace = root.path().join("ws933");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("Dockerfile"),
        format!("FROM alpine:3.19\nLABEL nonce={nonce}\nRUN date +%s%N > /stamp\n"),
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
    let _cleanup = ComposeProject(config_dir.clone());
    let ws = workspace.to_str().unwrap();

    let first = up(root.path(), &["--workspace-folder", ws]);
    let first_stamp = docker(&["exec", &container_id(&first), "cat", "/stamp"]);

    let second = up(
        root.path(),
        &[
            "--workspace-folder",
            ws,
            "--remove-existing-container",
            "--build-no-cache",
        ],
    );
    let second_stamp = docker(&["exec", &container_id(&second), "cat", "/stamp"]);

    assert!(!first_stamp.is_empty(), "the first container has a /stamp");
    assert_ne!(
        first_stamp, second_stamp,
        "`up --build-no-cache` must rebuild the Compose service's image without cache \
         (#933); `compose up` reused the existing image"
    );
}

//! `up` with a RELATIVE `--config`, run from outside the workspace (#847).
//!
//! The Compose route is where `up` broke: `dockerComposeFile` resolves against the
//! config's directory, and with the config path kept as typed that directory was
//! relative to deacon's own cwd — while `docker compose` runs from the workspace.
//! `--workspace-folder relc --config relc/.devcontainer/sub/devcontainer.json` then
//! asked Compose for `relc/relc/.devcontainer/sub/docker-compose.yml`, and `up`
//! failed. The config path is now absolutized at the CLI's ingress, so every
//! consumer sees the path the user meant.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::PathBuf;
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

#[test]
fn up_compose_with_relative_config_from_outside_the_workspace() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let root = TempDir::new().unwrap();
    // Lowercase basename: Compose derives the project name from it (#442).
    let sub = root.path().join("relc/.devcontainer/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
    fs::write(
        sub.join("docker-compose.yml"),
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n    command: sleep infinity\n",
    )
    .unwrap();
    fs::write(
        sub.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/" }"#,
    )
    .unwrap();
    let _cleanup = ComposeProject(sub.clone());

    let output = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root.path())
        .args(["up", "--workspace-folder", "relc"])
        .args(["--config", "relc/.devcontainer/sub/devcontainer.json"])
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
        "a relative --config must bring the Compose project up like its absolute form \
         (#847)\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let container_id = result["containerId"].as_str().unwrap();
    assert_eq!(
        docker(&[
            "inspect",
            "--format",
            "{{index .Config.Labels \"com.docker.compose.project.working_dir\"}}",
            container_id,
        ]),
        sub.display().to_string(),
        "the project must run from the config's own directory"
    );
}

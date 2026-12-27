//! `--gpu-mode all` adds no GPU to a configuration that does not ask for one.
//!
//! As in the reference CLI, `all` only says a GPU is available: the GPU decision is
//! gated on `hostRequirements.gpu`. This creates a real Linux container, so it lives in
//! an `integration_up_*` binary, which every profile treats as Docker-only (the fast
//! lane, Windows included, never selects it).

use assert_cmd::Command;
use std::fs;
use tempfile::TempDir;

mod test_utils;
use test_utils::DeaconGuard;

/// Check if Docker is available for integration tests
fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `--gpu-mode all` adds no GPU to a configuration that does not ask for one
/// (reference `GU`: the GPU decision is gated on `hostRequirements.gpu`), so the
/// container is created, and starts, on a host without a GPU.
#[test]
fn test_gpu_mode_all_requests_nothing_for_a_configuration_that_does_not_ask() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }

    let tmp = TempDir::new().unwrap();
    let _guard = DeaconGuard::new(tmp.path());
    fs::create_dir(tmp.path().join(".devcontainer")).unwrap();
    fs::write(
        tmp.path().join(".devcontainer/devcontainer.json"),
        r#"{ "image": "alpine:3.19" }"#,
    )
    .unwrap();

    let output = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(tmp.path())
        .args(["up", "--gpu-mode", "all"])
        .output()
        .expect("Failed to execute command");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "up failed. stderr: {stderr}");

    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("up prints one JSON document");
    let container_id = result["containerId"].as_str().expect("containerId");
    let inspect = std::process::Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{json .HostConfig.DeviceRequests}}",
            container_id,
        ])
        .output()
        .expect("docker inspect");
    let device_requests = String::from_utf8_lossy(&inspect.stdout);
    assert!(
        matches!(device_requests.trim(), "null" | "[]"),
        "no GPU may be requested for a configuration that does not ask: {device_requests}"
    );
}

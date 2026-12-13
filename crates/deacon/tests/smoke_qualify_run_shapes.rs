//! Smoke test: `scripts/qualify/run-shapes.sh` against the cargo-built deacon binary.
//!
//! Guards workspace mounts, up JSON validation, feature marker checks, and
//! helper-owned image cleanup on a real Docker daemon.

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn is_docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn smoke_qualify_run_shapes_all_pass_on_docker() {
    if !is_docker_available() {
        eprintln!("Skipping smoke_qualify_run_shapes_all_pass_on_docker: Docker not available");
        return;
    }

    let deacon_bin = env!("CARGO_BIN_EXE_deacon");
    let script = repo_root().join("scripts/qualify/run-shapes.sh");
    assert!(
        script.is_file(),
        "qualify helper missing at {}",
        script.display()
    );

    let output = Command::new("bash")
        .arg(&script)
        .arg("--runtime")
        .arg("docker")
        .arg("--bin")
        .arg(deacon_bin)
        .output()
        .expect("run run-shapes.sh");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "run-shapes.sh failed (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    let doc: Value = serde_json::from_str(stdout.trim()).expect("stdout JSON");
    assert_eq!(doc["result"], "pass");
    let shapes = doc["shapes"].as_array().expect("shapes array");
    assert_eq!(shapes.len(), 3);
    for shape in shapes {
        assert_eq!(
            shape["result"], "pass",
            "shape {:?} did not pass: {:?}",
            shape["id"], shape
        );
    }
    let binary_version = doc["binary_version"]
        .as_str()
        .expect("binary_version string");
    assert!(
        binary_version.contains("deacon"),
        "unexpected binary_version: {binary_version}"
    );
}

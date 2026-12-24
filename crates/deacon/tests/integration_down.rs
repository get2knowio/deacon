//! Integration tests for the down command

mod support;

use predicates::prelude::*;
use tempfile::TempDir;

/// Test that down command works with basic arguments
#[test]
fn test_down_command_basic() {
    let mut cmd = support::deacon_command();

    // Create a temp directory for testing
    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    // Default log level is now `warn`; the "nothing to tear down" outcome is
    // emitted at INFO, so opt into it via the global `-v` flag.
    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected stdout, failed var.contains(No running containers or compose projects found for workspace)\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command accepts remove flag
#[test]
fn test_down_command_with_remove() {
    let mut cmd = support::deacon_command();

    // Create a temp directory for testing
    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--remove")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected stdout, failed var.contains(No running containers or compose projects found for workspace)\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command shows help when run with --help
#[test]
fn test_down_command_help() {
    let mut cmd = support::deacon_command();

    cmd.arg("down")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Stop and optionally remove development container or compose project",
        ));
}

/// Test that up command accepts shutdown flag
#[test]
fn test_up_command_with_shutdown() {
    let mut cmd = support::deacon_command();

    // Create a temp directory without devcontainer.json (will fail but should accept the flag)
    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    cmd.arg("up")
        .arg("--shutdown")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .failure() // Will fail because no devcontainer.json
        .stderr(predicate::str::contains(
            "No devcontainer.json found in workspace",
        ));
}

/// Test that down command accepts --all flag
#[test]
fn test_down_command_with_all() {
    let mut cmd = support::deacon_command();

    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--all")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected output\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command accepts --volumes flag
#[test]
fn test_down_command_with_volumes() {
    let mut cmd = support::deacon_command();

    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--volumes")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected output\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command accepts --force flag
#[test]
fn test_down_command_with_force() {
    let mut cmd = support::deacon_command();

    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--force")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected output\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command accepts --timeout flag
#[test]
fn test_down_command_with_timeout() {
    let mut cmd = support::deacon_command();

    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--timeout")
        .arg("60")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected output\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

/// Test that down command accepts combined flags
#[test]
fn test_down_command_with_combined_flags() {
    let mut cmd = support::deacon_command();

    let temp_dir = TempDir::new().unwrap();
    // A config-less `down` asks the runtime for labelled containers (#854); give
    // it one that has none, so these run on hosts without Docker too.
    cmd.env(
        "DEACON_DOCKER_PATH",
        support::empty_runtime(temp_dir.path()),
    );

    let assert = cmd
        .arg("-v")
        .arg("down")
        .arg("--remove")
        .arg("--volumes")
        .arg("--force")
        .arg("--timeout")
        .arg("45")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .assert()
        .success();

    let output = assert.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stdout.contains("No running containers or compose projects found for workspace")
            || stderr.contains("No running containers or compose projects found for workspace"),
        "Unexpected output\n--- stdout ---\n{}\n--- stderr ---\n{}",
        stdout,
        stderr
    );
}

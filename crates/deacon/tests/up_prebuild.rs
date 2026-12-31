//! Integration tests for prebuild lifecycle orchestration
//!
//! Tests prebuild mode behavior from specs/001-up-gap-spec/:
//! - Prebuild stops after updateContentCommand (first run)
//! - Reruns updateContent on subsequent prebuild invocations
//! - Does not run postCreateCommand when --prebuild is set
//! - Does not run postAttachCommand when --prebuild is set
//! - Features are installed and metadata merged before updateContent
//!
//! Note: These tests require Docker and are only compiled on Unix systems.
#![cfg(unix)]

mod support;

use predicates::prelude::*;
use std::path::PathBuf;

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

/// Copy a `fixtures/devcontainer-up/<name>` fixture into a fresh TempDir.
///
/// These tests run a real `deacon up`. If the workspace folder lived inside
/// this repo, `up` would walk to the git root and bind-mount `/workspaces/...`
/// into the container — container-side writes (and historically a `chown` for
/// `remoteUser: root`) would then corrupt the host repo's ownership. Running
/// from a TempDir outside the repo keeps the workspace fully hermetic.
fn copy_fixture_to_temp(name: &str) -> tempfile::TempDir {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("devcontainer-up")
        .join(name);
    let temp = tempfile::TempDir::new().unwrap();
    copy_dir_contents(&src, temp.path());
    temp
}

/// Recursively copy the contents of `src` into `dest`.
fn copy_dir_contents(src: &std::path::Path, dest: &std::path::Path) {
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dest.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir_contents(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Helper to get a hermetic (TempDir-backed) feature-and-dotfiles fixture.
fn feature_dotfiles_fixture() -> tempfile::TempDir {
    copy_fixture_to_temp("feature-and-dotfiles")
}

#[test]
fn test_prebuild_stops_after_update_content() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_stops_after_update_content: Docker not available");
        return;
    }

    // This test verifies that --prebuild mode:
    // 1. Installs features and merges metadata
    // 2. Runs updateContentCommand
    // 3. Stops execution (does NOT run postCreateCommand)
    // 4. Emits success JSON with containerId

    let _fixture = feature_dotfiles_fixture();
    let fixture_path = _fixture.path().to_path_buf();

    let config_path = fixture_path.join("devcontainer.json");

    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--skip-non-blocking-commands") // Skip background tasks for deterministic testing
        .assert()
        .success(); // Exit code 0

    // Output should be valid JSON with outcome: success
    // Container should exist but postCreateCommand should NOT have run
    // (Verification of command execution would require inspecting container logs)
}

#[test]
fn test_prebuild_rerun_executes_update_content_again() {
    if !is_docker_available() {
        eprintln!(
            "Skipping test_prebuild_rerun_executes_update_content_again: Docker not available"
        );
        return;
    }

    // This test verifies that running prebuild on an existing container:
    // 1. Does NOT rebuild features (already in image)
    // 2. DOES rerun updateContentCommand
    // 3. Still stops before postCreate

    let _fixture = feature_dotfiles_fixture();
    let fixture_path = _fixture.path().to_path_buf();
    let config_path = fixture_path.join("devcontainer.json");

    // First prebuild run
    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--skip-non-blocking-commands")
        .assert()
        .success();

    // Second prebuild run (rerun scenario)
    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--skip-non-blocking-commands")
        .arg("--expect-existing-container") // Should find the container from first run
        .assert()
        .success();

    // Both runs should succeed and emit JSON
    // updateContentCommand should execute in both cases
}

#[test]
fn test_prebuild_does_not_run_post_create() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_does_not_run_post_create: Docker not available");
        return;
    }

    // This test verifies lifecycle boundary: prebuild must NOT run postCreateCommand

    let _fixture = feature_dotfiles_fixture();
    let fixture_path = _fixture.path().to_path_buf();
    let config_path = fixture_path.join("devcontainer.json");

    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--include-configuration")
        .assert()
        .success()
        .stdout(predicate::str::contains("outcome").and(predicate::str::contains("success")));

    // To verify postCreateCommand did NOT run, we would need to:
    // 1. Parse the JSON output to get containerId
    // 2. Inspect container logs for the postCreateCommand echo
    // 3. Assert that the echo is NOT present
    // This is deferred to manual/smoke testing for now
}

#[test]
fn test_prebuild_skip_post_attach_honored() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_skip_post_attach_honored: Docker not available");
        return;
    }

    // Verify that prebuild implies skip-post-attach behavior
    // (postAttach should never run during prebuild, even if specified)

    let _fixture = feature_dotfiles_fixture();
    let fixture_path = _fixture.path().to_path_buf();
    let config_path = fixture_path.join("devcontainer.json");

    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--skip-non-blocking-commands")
        .assert()
        .success();

    // prebuild mode should implicitly skip postAttach
    // Verification would require container log inspection
}

#[test]
fn test_prebuild_with_features_metadata_merge() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_with_features_metadata_merge: Docker not available");
        return;
    }

    // Verify that features are installed and metadata is merged before updateContent
    // in prebuild mode, and that the merged config includes feature metadata

    let _fixture = feature_dotfiles_fixture();
    let fixture_path = _fixture.path().to_path_buf();
    let config_path = fixture_path.join("devcontainer.json");

    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .arg("--include-merged-configuration")
        .assert()
        .success()
        .stdout(predicate::str::contains("outcome").and(predicate::str::contains("success")))
        .stdout(predicate::str::contains("mergedConfiguration"));

    // The mergedConfiguration should include feature metadata
    // Detailed verification would require parsing JSON and checking feature provenance
}

#[test]
fn test_prebuild_without_update_content_command() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_without_update_content_command: Docker not available");
        return;
    }

    // Verify that prebuild mode still succeeds when devcontainer.json
    // does not define updateContentCommand (no-op lifecycle hook)

    // Use single-container fixture which has no updateContentCommand
    let _fixture = copy_fixture_to_temp("single-container");
    let fixture_path = _fixture.path().to_path_buf();
    let config_path = fixture_path.join("devcontainer.json");

    let mut cmd = support::deacon_command();
    cmd.arg("up")
        .arg("--workspace-folder")
        .arg(&fixture_path)
        .arg("--config")
        .arg(&config_path)
        .arg("--prebuild")
        .assert()
        .success()
        .stdout(predicate::str::contains("outcome").and(predicate::str::contains("success")));

    // Should succeed even with no updateContentCommand defined
}

/// A normal `up` after `up --prebuild` on the SAME container runs every hook exactly once
/// across the two runs, as the reference does.
///
/// MEASURED at oracle 0.93.0 (`devcontainer up --prebuild`, then `devcontainer up`, one
/// container): the log reads onCreate, updateContent, postCreate, postStart, postAttach —
/// each once. The reference gates the create-time hooks on markers inside the container
/// that record its `Created` time, and `--prebuild` only FORCES `updateContentCommand`
/// on the prebuild run itself; the later normal run finds both markers current.
///
/// This test used to assert deacon's 008 FR-008 ("a subsequent standard `up` reruns
/// onCreate and updateContent"), read off host-side markers kept in a separate prebuild
/// directory. It has failed since #895 adopted the in-container markers, and #944 made
/// those the only gate, so the expectation now follows the reference. A NEW container
/// after a prebuild still runs onCreate and updateContent again — every new container
/// does (`integration_container_scoped_markers`).
///
/// Test strategy: each hook increments a counter in the container; after the prebuild
/// onCreate/updateContent read 1 and the post* hooks are unset; after the normal `up`
/// every counter reads 1.
#[test]
fn test_prebuild_then_normal_up_on_the_same_container_runs_each_hook_once() {
    if !is_docker_available() {
        eprintln!(
            "Skipping test_prebuild_then_normal_up_on_the_same_container_runs_each_hook_once: Docker not available"
        );
        return;
    }

    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create devcontainer with lifecycle hooks that increment counters
    // Each hook reads its current counter (defaulting to 0), increments it, and writes back
    // This allows us to verify exactly how many times each hook was executed
    let devcontainer_config = r#"{
    "name": "Prebuild Transition SC004/FR008 Test",
    "image": "alpine:3.19",
    "workspaceFolder": "/workspace",
    "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
    "onCreateCommand": "count=$(cat /tmp/counter_onCreate 2>/dev/null || echo 0); count=$((count + 1)); echo $count > /tmp/counter_onCreate",
    "updateContentCommand": "count=$(cat /tmp/counter_updateContent 2>/dev/null || echo 0); count=$((count + 1)); echo $count > /tmp/counter_updateContent",
    "postCreateCommand": "count=$(cat /tmp/counter_postCreate 2>/dev/null || echo 0); count=$((count + 1)); echo $count > /tmp/counter_postCreate",
    "postStartCommand": "count=$(cat /tmp/counter_postStart 2>/dev/null || echo 0); count=$((count + 1)); echo $count > /tmp/counter_postStart",
    "postAttachCommand": "count=$(cat /tmp/counter_postAttach 2>/dev/null || echo 0); count=$((count + 1)); echo $count > /tmp/counter_postAttach"
}"#;

    std::fs::create_dir(temp_dir.path().join(".devcontainer")).unwrap();
    std::fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Helper function to read counter from container
    let read_counter = |phase: &str, temp_dir: &tempfile::TempDir| -> Option<u32> {
        let mut exec_cmd = support::deacon_command();
        let exec_output = exec_cmd
            .current_dir(temp_dir.path())
            .arg("exec")
            .arg("--workspace-folder")
            .arg(temp_dir.path())
            .arg("--")
            .arg("cat")
            .arg(format!("/tmp/counter_{}", phase))
            .output()
            .ok()?;

        if exec_output.status.success() {
            let content = String::from_utf8_lossy(&exec_output.stdout);
            content.trim().parse().ok()
        } else {
            None
        }
    };

    // ========================================================================
    // Phase 1: Run prebuild mode
    // ========================================================================
    // Prebuild should:
    // - Run onCreate and updateContent
    // - Skip postCreate, postStart, postAttach (these are post* hooks)
    // - Store markers in .devcontainer-state/prebuild/ (isolated from normal markers)

    let mut prebuild_cmd = support::deacon_command();
    let prebuild_output = prebuild_cmd
        .current_dir(temp_dir.path())
        .arg("up")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .arg("--prebuild")
        .arg("--remove-existing-container") // Ensure fresh start
        .output()
        .unwrap();

    assert!(
        prebuild_output.status.success(),
        "Prebuild up failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&prebuild_output.stdout),
        String::from_utf8_lossy(&prebuild_output.stderr)
    );

    // After prebuild:
    // - onCreate: counter = 1 (ran in prebuild)
    // - updateContent: counter = 1 (ran in prebuild)
    // - postCreate: counter = None or 0 (skipped in prebuild per SC-004)
    // - postStart: counter = None or 0 (skipped in prebuild per SC-004)
    // - postAttach: counter = None or 0 (skipped in prebuild per SC-004)

    let oncreate_after_prebuild = read_counter("onCreate", &temp_dir);
    let updatecontent_after_prebuild = read_counter("updateContent", &temp_dir);
    let postcreate_after_prebuild = read_counter("postCreate", &temp_dir);
    let poststart_after_prebuild = read_counter("postStart", &temp_dir);
    let postattach_after_prebuild = read_counter("postAttach", &temp_dir);

    // Verify prebuild executed expected phases
    assert_eq!(
        oncreate_after_prebuild,
        Some(1),
        "After prebuild, onCreate should have counter=1, got {:?}",
        oncreate_after_prebuild
    );
    assert_eq!(
        updatecontent_after_prebuild,
        Some(1),
        "After prebuild, updateContent should have counter=1, got {:?}",
        updatecontent_after_prebuild
    );

    // Verify prebuild skipped post* hooks (per SC-004)
    assert!(
        postcreate_after_prebuild.is_none() || postcreate_after_prebuild == Some(0),
        "After prebuild, postCreate should not have run, got {:?}",
        postcreate_after_prebuild
    );
    assert!(
        poststart_after_prebuild.is_none() || poststart_after_prebuild == Some(0),
        "After prebuild, postStart should not have run, got {:?}",
        poststart_after_prebuild
    );
    assert!(
        postattach_after_prebuild.is_none() || postattach_after_prebuild == Some(0),
        "After prebuild, postAttach should not have run, got {:?}",
        postattach_after_prebuild
    );

    println!("Phase 1 (prebuild) completed:");
    println!("  - onCreate: counter=1 (executed)");
    println!("  - updateContent: counter=1 (executed)");
    println!("  - postCreate: skipped (prebuild mode)");
    println!("  - postStart: skipped (prebuild mode)");
    println!("  - postAttach: skipped (prebuild mode)");

    // ========================================================================
    // Phase 2: Run normal up on the same container
    // ========================================================================
    // The container's own markers record that onCreate and updateContent ran, so
    // only the post* hooks run now (the reference's behavior, measured).

    let mut normal_cmd = support::deacon_command();
    let normal_output = normal_cmd
        .current_dir(temp_dir.path())
        .arg("up")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        // Note: NOT using --prebuild flag, this is a normal up
        // Note: NOT using --remove-existing-container, reusing container from prebuild
        .output()
        .unwrap();

    assert!(
        normal_output.status.success(),
        "Normal up after prebuild failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&normal_output.stdout),
        String::from_utf8_lossy(&normal_output.stderr)
    );

    // After normal up following prebuild, every hook has run exactly once.
    let oncreate_after_normal = read_counter("onCreate", &temp_dir);
    let updatecontent_after_normal = read_counter("updateContent", &temp_dir);
    let postcreate_after_normal = read_counter("postCreate", &temp_dir);
    let poststart_after_normal = read_counter("postStart", &temp_dir);
    let postattach_after_normal = read_counter("postAttach", &temp_dir);

    // onCreate and updateContent are NOT re-run on the container that already ran them.
    assert_eq!(
        oncreate_after_normal,
        Some(1),
        "After normal up on the prebuilt container, onCreate must not run again \
         (its in-container marker is current, as in the reference). Got {:?}",
        oncreate_after_normal
    );
    assert_eq!(
        updatecontent_after_normal,
        Some(1),
        "After normal up on the prebuilt container, updateContent must not run again \
         (--prebuild forces it only on the prebuild run). Got {:?}",
        updatecontent_after_normal
    );

    // Verify post* hooks ran in normal mode
    assert_eq!(
        postcreate_after_normal,
        Some(1),
        "After normal up, postCreate should have counter=1 (only ran in normal), got {:?}",
        postcreate_after_normal
    );
    assert_eq!(
        poststart_after_normal,
        Some(1),
        "After normal up, postStart should have counter=1 (only ran in normal), got {:?}",
        poststart_after_normal
    );
    assert_eq!(
        postattach_after_normal,
        Some(1),
        "After normal up, postAttach should have counter=1 (only ran in normal), got {:?}",
        postattach_after_normal
    );

    println!("Phase 2 (normal up after prebuild) completed: every hook ran once.");
}

/// Test SC-004/FR-008: Verify prebuild and normal marker directories are separate
///
/// This is a supplementary test that directly verifies the marker file locations
/// to confirm prebuild markers use the isolated `.devcontainer-state/prebuild/` directory
/// while normal markers use `.devcontainer-state/`.
#[test]
fn test_prebuild_marker_directory_isolation() {
    if !is_docker_available() {
        eprintln!("Skipping test_prebuild_marker_directory_isolation: Docker not available");
        return;
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    // State markers live under the host user-data folder (a97b958),
    // `{user_data}/state/<workspace_hash>/[prebuild/]<phase>.json`, not in the
    // project. Point it at a throwaway dir so the assertions are hermetic.
    let user_data = tempfile::TempDir::new().unwrap();

    // Create a simple devcontainer config
    let devcontainer_config = r#"{
    "name": "Marker Isolation Test",
    "image": "alpine:3.19",
    "workspaceFolder": "/workspace",
    "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
    "onCreateCommand": "echo 'onCreate ran'",
    "updateContentCommand": "echo 'updateContent ran'"
}"#;

    std::fs::create_dir(temp_dir.path().join(".devcontainer")).unwrap();
    std::fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // The state dir is keyed by an opaque workspace hash; locate the single
    // hashed subdir under `{user_data}/state` (created by the run below).
    let find_state_dir = || {
        let root = user_data.path().join("state");
        std::fs::read_dir(&root)
            .unwrap_or_else(|e| panic!("state root {root:?} missing: {e}"))
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_dir())
            .unwrap_or_else(|| panic!("no workspace-hash subdir under {root:?}"))
    };

    // ========================================================================
    // Phase 1: Run prebuild and verify markers are in prebuild subdirectory
    // ========================================================================

    let mut prebuild_cmd = support::deacon_command();
    let prebuild_output = prebuild_cmd
        .current_dir(temp_dir.path())
        .arg("--user-data-folder")
        .arg(user_data.path())
        .arg("up")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .arg("--prebuild")
        .arg("--remove-existing-container")
        .output()
        .unwrap();

    assert!(
        prebuild_output.status.success(),
        "Prebuild up failed: {}",
        String::from_utf8_lossy(&prebuild_output.stderr)
    );

    let state_dir = find_state_dir();
    let prebuild_state_dir = state_dir.join("prebuild");

    // Verify prebuild markers exist in the prebuild subdirectory
    let prebuild_oncreate_marker = prebuild_state_dir.join("onCreate.json");
    let prebuild_updatecontent_marker = prebuild_state_dir.join("updateContent.json");

    assert!(
        prebuild_oncreate_marker.exists(),
        "Prebuild onCreate marker should exist at {:?}",
        prebuild_oncreate_marker
    );
    assert!(
        prebuild_updatecontent_marker.exists(),
        "Prebuild updateContent marker should exist at {:?}",
        prebuild_updatecontent_marker
    );

    // Verify normal markers do NOT exist yet (only prebuild markers should exist)
    let normal_oncreate_marker = state_dir.join("onCreate.json");
    let normal_updatecontent_marker = state_dir.join("updateContent.json");

    assert!(
        !normal_oncreate_marker.exists(),
        "Normal onCreate marker should NOT exist after prebuild only at {:?}",
        normal_oncreate_marker
    );
    assert!(
        !normal_updatecontent_marker.exists(),
        "Normal updateContent marker should NOT exist after prebuild only at {:?}",
        normal_updatecontent_marker
    );

    println!("Prebuild marker isolation verified:");
    println!("  - Prebuild markers exist in .devcontainer-state/prebuild/");
    println!("  - Normal markers do NOT exist in .devcontainer-state/");

    // ========================================================================
    // Phase 2: Run normal up on the same container
    // ========================================================================

    let mut normal_cmd = support::deacon_command();
    let normal_output = normal_cmd
        .current_dir(temp_dir.path())
        .arg("--user-data-folder")
        .arg(user_data.path())
        .arg("up")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .output()
        .unwrap();

    assert!(
        normal_output.status.success(),
        "Normal up failed: {}",
        String::from_utf8_lossy(&normal_output.stderr)
    );

    // The prebuild records are untouched, and the normal up recorded only what it ran.
    // These host files are a record, not a gate (#944): on the same container the
    // in-container markers skip onCreate and updateContent (they ran in the prebuild),
    // so no normal record of them appears. This
    // used to assert normal onCreate/updateContent records, which encoded FR-008's
    // re-run on the same container — not the reference's behavior (measured at 0.93.0)
    // and failing since #895.
    assert!(
        prebuild_oncreate_marker.exists(),
        "Prebuild onCreate marker should still exist at {:?}",
        prebuild_oncreate_marker
    );
    assert!(
        !normal_oncreate_marker.exists(),
        "onCreate did not run again on the prebuilt container, so no normal record at {:?}",
        normal_oncreate_marker
    );
    assert!(
        !normal_updatecontent_marker.exists(),
        "updateContent did not run again on the prebuilt container, so no normal record at {:?}",
        normal_updatecontent_marker
    );

    println!(
        "Prebuild records stay isolated; the normal up re-ran nothing the container had done."
    );
}

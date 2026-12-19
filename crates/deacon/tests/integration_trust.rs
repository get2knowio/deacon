//! Integration tests for the workspace-trust gate on host-side lifecycle hooks.
//!
//! Coverage matrix (per issue #52 Task 2 acceptance criteria):
//! - `deacon up` on a workspace with `initializeCommand` and no trust → fails
//!   with the WorkspaceUntrusted error (and the host shell never runs).
//! - `--trust-workspace` → host shell runs, side effects appear.
//! - `DEACON_NO_PROMPT=1` without trust → fails (fail-closed).
//!
//! These tests do not require Docker: they assert behavior at the point where
//! the trust gate fires, BEFORE any container operations. The host-side
//! initializeCommand either runs (and leaves a marker on disk) or doesn't.

use assert_cmd::Command;
use std::fs;
use tempfile::TempDir;

/// A container runtime that does not exist. Every `up` here asserts on a decision made
/// BEFORE the runtime is reached (the trust gate and the host-side `initializeCommand`); naming an unusable one stops `up` at
/// its runtime check, so no test starts a container it never removes. Pointing at the
/// default `docker` instead leaked one container per test on every machine with a daemon.
const NO_RUNTIME: &str = "/nonexistent/deacon-test-runtime/docker";

fn write_devcontainer_with_init(workspace: &std::path::Path, init_cmd: &str) {
    let dc_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&dc_dir).unwrap();
    let config = format!(
        r#"{{
  "name": "trust-gate-test",
  "image": "alpine:3.19",
  "workspaceFolder": "/workspace",
  "initializeCommand": "{}"
}}"#,
        init_cmd
    );
    fs::write(dc_dir.join("devcontainer.json"), config).unwrap();
}

/// Default policy (no flag, no DEACON_NO_PROMPT) refuses to run the host hook.
///
/// The marker file MUST NOT exist after the run; the run MUST fail with a
/// message naming the workspace and `--trust-workspace`.
// Unix-only: verifies host `initializeCommand` execution via a POSIX shell
// command (`echo … > marker`). Windows host-hook execution is a separate
// concern; the trust-policy resolution itself is covered by unit tests in
// `deacon_core::trust`.
#[cfg(unix)]
#[test]
fn untrusted_workspace_refuses_initialize_command() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let marker = workspace.join("should-not-exist.txt");
    write_devcontainer_with_init(workspace, &format!("echo trusted > {}", marker.display()));

    // Point user_data_folder at a fresh dir so we don't read the host's
    // real allowlist (which might have any path in it on a developer's box).
    let user_data = tmp.path().join("user-data");

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let output = cmd
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "deacon up MUST fail on an untrusted workspace; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !marker.exists(),
        "initializeCommand MUST NOT have run; marker exists at {}",
        marker.display()
    );

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        combined.contains("not trusted") || combined.contains("WorkspaceUntrusted"),
        "error output should mention trust refusal: {}",
        combined
    );
    assert!(
        combined.contains("--trust-workspace"),
        "error output should advertise --trust-workspace opt-in: {}",
        combined
    );
}

/// `--trust-workspace` (one-shot) allows the host-side hook to run.
///
/// The marker file MUST exist after the run, even when the downstream
/// container creation fails (we don't have Docker in this hermetic test).
// Unix-only: see `untrusted_workspace_refuses_initialize_command` — exercises
// host `initializeCommand` execution via a POSIX shell.
#[cfg(unix)]
#[test]
fn trust_workspace_flag_allows_initialize_command() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let marker = workspace.join("ran.txt");
    write_devcontainer_with_init(workspace, &format!("echo trusted > {}", marker.display()));

    let user_data = tmp.path().join("user-data");

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let _ = cmd
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("--trust-workspace")
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    assert!(
        marker.exists(),
        "initializeCommand should have run with --trust-workspace; marker missing at {}",
        marker.display()
    );
}

/// `DEACON_NO_PROMPT=1` without an explicit `--trust-workspace*` flag forces
/// Deny (fail-closed in CI).
#[test]
fn deacon_no_prompt_denies_without_explicit_trust() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let marker = workspace.join("should-not-exist.txt");
    write_devcontainer_with_init(workspace, &format!("echo trusted > {}", marker.display()));

    let user_data = tmp.path().join("user-data");

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let output = cmd
        .env("DEACON_NO_PROMPT", "1")
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "DEACON_NO_PROMPT=1 MUST cause untrusted workspaces to fail closed"
    );
    assert!(
        !marker.exists(),
        "initializeCommand MUST NOT have run with DEACON_NO_PROMPT=1; marker exists at {}",
        marker.display()
    );
}

/// `--trust-workspace-persist` records the workspace into the trust store so
/// subsequent runs without any flag are also allowed.
// Unix-only: see `untrusted_workspace_refuses_initialize_command` — exercises
// host `initializeCommand` execution via a POSIX shell.
#[cfg(unix)]
#[test]
fn trust_workspace_persist_remembers_for_next_run() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let marker1 = workspace.join("first.txt");
    let marker2 = workspace.join("second.txt");

    // Two devcontainers can't coexist, so we rewrite for each run.
    let user_data = tmp.path().join("user-data");

    // Run 1: persist trust + verify marker1.
    write_devcontainer_with_init(&workspace, &format!("echo first > {}", marker1.display()));
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let _ = cmd
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("--trust-workspace-persist")
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(marker1.exists(), "first run should have created marker1");

    // Run 2: NO flag, NO DEACON_NO_PROMPT — the store should have remembered.
    write_devcontainer_with_init(&workspace, &format!("echo second > {}", marker2.display()));
    let mut cmd2 = Command::cargo_bin("deacon").unwrap();
    let _ = cmd2
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        marker2.exists(),
        "second run (no flag) should still trust persisted workspace; marker missing"
    );

    // Sanity check the on-disk store.
    let store_path = user_data.join("trusted_workspaces.json");
    assert!(
        store_path.exists(),
        "trust store should exist at {}",
        store_path.display()
    );
}

fn deacon() -> Command {
    Command::cargo_bin("deacon").unwrap()
}

#[test]
fn trust_list_empty_store_exits_zero_with_empty_stdout() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let output = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "list"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "empty trust list must succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "empty store stdout must stay parse-friendly, got {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn trust_list_and_revoke_round_trip() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let canon = fs::canonicalize(&workspace).unwrap();

    let store = serde_json::json!({
        "workspaces": [{
            "path": canon,
            "lastTrustedAt": "2026-12-12T21:00:00Z"
        }]
    });
    fs::write(
        user_data.join("trusted_workspaces.json"),
        serde_json::to_string_pretty(&store).unwrap() + "\n",
    )
    .unwrap();

    let listed = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "list", "--output", "json"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_str(std::str::from_utf8(&listed.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        json["workspaces"][0]["path"],
        canon.to_string_lossy().as_ref()
    );

    let text = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "list"])
        .output()
        .unwrap();
    let text_out = String::from_utf8_lossy(&text.stdout);
    assert!(
        text_out.contains(&canon.to_string_lossy().to_string()),
        "{text_out}"
    );
    assert!(text_out.contains("2026-12-12T21:00:00Z"), "{text_out}");

    let revoked = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "revoke"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        revoked.status.success(),
        "revoke should succeed: {}",
        String::from_utf8_lossy(&revoked.stderr)
    );

    let after = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "list", "--output", "json"])
        .output()
        .unwrap();
    let after_json: serde_json::Value =
        serde_json::from_str(std::str::from_utf8(&after.stdout).unwrap().trim()).unwrap();
    assert_eq!(after_json["workspaces"].as_array().unwrap().len(), 0);
}

#[test]
fn trust_revoke_missing_is_nonzero_and_preserves_store() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let kept = tmp.path().join("kept");
    fs::create_dir_all(&kept).unwrap();
    let canon = fs::canonicalize(&kept).unwrap();
    let store = serde_json::json!({
        "workspaces": [{
            "path": canon,
            "lastTrustedAt": "2026-12-12T21:00:00Z"
        }]
    });
    let store_path = user_data.join("trusted_workspaces.json");
    fs::write(&store_path, serde_json::to_string(&store).unwrap()).unwrap();
    let before = fs::read(&store_path).unwrap();

    let missing = tmp.path().join("not-trusted");
    let output = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "revoke"])
        .arg(&missing)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "revoke of an unknown path must be non-zero"
    );
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("not in the trust store"), "{err}");
    assert_eq!(fs::read(&store_path).unwrap(), before);
}

#[test]
fn trust_check_honors_allowlist_and_no_prompt() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let canon = fs::canonicalize(&workspace).unwrap();
    fs::write(
        user_data.join("trusted_workspaces.json"),
        serde_json::to_string(&serde_json::json!({
            "workspaces": [{
                "path": canon,
                "lastTrustedAt": "2026-12-12T21:00:00Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let allowed = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "check", "--output", "json"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    let body: serde_json::Value =
        serde_json::from_str(std::str::from_utf8(&allowed.stdout).unwrap().trim()).unwrap();
    assert_eq!(body["trusted"], true);

    let denied = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "check"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        !denied.status.success(),
        "DEACON_NO_PROMPT must deny even a persisted workspace"
    );

    let flagged = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("--trust-workspace")
        .args(["trust", "check"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        flagged.status.success(),
        "--trust-workspace must override DEACON_NO_PROMPT: {}",
        String::from_utf8_lossy(&flagged.stderr)
    );
}

/// After `trust revoke`, a later `up` without a trust flag must not run
/// `initializeCommand`.
#[cfg(unix)]
#[test]
fn trust_revoke_then_up_denies_initialize_command() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    let marker = workspace.join("ran.txt");
    write_devcontainer_with_init(&workspace, &format!("echo x > {}", marker.display()));

    let _ = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("--trust-workspace-persist")
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(marker.exists(), "persist run should have executed the hook");
    fs::remove_file(&marker).unwrap();

    let revoked = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["trust", "revoke"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        revoked.status.success(),
        "revoke should succeed: {}",
        String::from_utf8_lossy(&revoked.stderr)
    );

    let output = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(!output.status.success(), "up after revoke must be denied");
    assert!(
        !marker.exists(),
        "initializeCommand must not run after revoke"
    );
}

/// Repointing a trusted symlink at a different tree must not carry the trust.
///
/// FR-020a (owner-authored profile fragments) bypasses the gate entirely, so
/// `DEACON_NO_PROMPT` does not deny those hooks. Explicit `--trust-workspace*`
/// flags also beat `DEACON_NO_PROMPT` (`resolve_policy`). This test covers the
/// symlink half; the flag-vs-env order is `trust_check_honors_allowlist_and_no_prompt`.
#[cfg(unix)]
#[test]
fn symlink_repoint_does_not_keep_persisted_trust() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let target_a = tmp.path().join("target-a");
    let target_b = tmp.path().join("target-b");
    fs::create_dir_all(&target_a).unwrap();
    fs::create_dir_all(&target_b).unwrap();
    let marker_b = target_b.join("ran.txt");
    write_devcontainer_with_init(&target_a, "true");
    write_devcontainer_with_init(&target_b, &format!("echo x > {}", marker_b.display()));

    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&target_a, &link).unwrap();

    let _ = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("--trust-workspace-persist")
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&link)
        .output()
        .unwrap();

    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&target_b, &link).unwrap();

    let output = deacon()
        .arg("--user-data-folder")
        .arg(&user_data)
        .arg("up")
        .args(["--docker-path", NO_RUNTIME])
        .arg("--workspace-folder")
        .arg(&link)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "repointed symlink must be denied: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !marker_b.exists(),
        "initializeCommand on the new target must not have run"
    );
}

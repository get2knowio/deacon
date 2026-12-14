//! Hermetic CLI tests for `deacon clean`.
//!
//! No container runtime is required. Targets are planted under a temp
//! user-data folder and a temp workspace.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

fn deacon() -> Command {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.env_remove("DEACON_WORKSPACE_FOLDER");
    cmd.env_remove("DEACON_CACHE_DIR");
    cmd
}

#[test]
fn dry_run_reports_cache_without_deleting() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let cache = user_data.join("cache").join("features");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("blob"), b"cached").unwrap();

    let output = deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--dry-run",
            "--cache",
            "--output",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["dry_run"], true);
    assert!(report["deleted"].as_array().unwrap().is_empty());
    assert!(!report["targets"].as_array().unwrap().is_empty());
    assert!(cache.join("blob").exists());
}

#[test]
fn dry_run_with_empty_home_creates_no_cache_or_audit() {
    // Progress init used to mkdir `~/.deacon/cache` and write `audit.jsonl`
    // before clean ran — a dry-run must leave an empty home untouched.
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("empty-home");
    fs::create_dir_all(&home).unwrap();
    let user_data = home.join(".deacon");

    deacon()
        .env("HOME", &home)
        .env_remove("DEACON_CACHE_DIR")
        .env_remove("XDG_DATA_HOME")
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--dry-run",
            "--cache",
            "--output",
            "json",
        ])
        .assert()
        .success();

    assert!(
        !user_data.exists(),
        "clean --dry-run must not create {}",
        user_data.display()
    );
    assert!(
        !home.join(".deacon").join("cache").exists(),
        "clean --dry-run must not create a cache under HOME"
    );
}

#[test]
fn deletes_owned_cache_and_refuses_to_touch_foreign_files() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let cache = user_data.join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("blob"), b"cached").unwrap();
    fs::write(user_data.join("settings.json"), b"{}\n").unwrap();
    fs::write(user_data.join("trusted_workspaces.json"), b"{}\n").unwrap();
    fs::write(user_data.join("keep.txt"), b"foreign").unwrap();
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, b"leave-me").unwrap();

    deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--cache",
        ])
        .assert()
        .success();

    assert!(!cache.exists());
    assert_eq!(fs::read(user_data.join("settings.json")).unwrap(), b"{}\n");
    assert_eq!(
        fs::read(user_data.join("trusted_workspaces.json")).unwrap(),
        b"{}\n"
    );
    assert_eq!(fs::read(user_data.join("keep.txt")).unwrap(), b"foreign");
    assert_eq!(fs::read(&outside).unwrap(), b"leave-me");
}

#[test]
fn lifecycle_markers_json_refusal_is_one_document() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let output = deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--lifecycle-markers",
            "--output",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!("stdout was not one JSON document ({err}): {stdout}");
    });
    assert_eq!(parsed["outcome"], "error");
    assert!(
        parsed["message"]
            .as_str()
            .unwrap_or("")
            .contains("--workspace-folder"),
        "{parsed}"
    );
}

#[test]
fn lifecycle_markers_require_a_workspace_and_only_remove_markers() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("keep.txt"), b"project").unwrap();

    deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--lifecycle-markers",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--workspace-folder"));

    let legacy = workspace.join(".devcontainer-state");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("onCreate.json"), b"{}\n").unwrap();
    fs::write(legacy.join("notes.txt"), b"not-a-marker").unwrap();

    deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "--workspace-folder",
            workspace.to_str().unwrap(),
            "clean",
            "--lifecycle-markers",
            "--output",
            "json",
        ])
        .assert()
        .success();

    assert!(!legacy.join("onCreate.json").exists());
    assert_eq!(fs::read(legacy.join("notes.txt")).unwrap(), b"not-a-marker");
    assert_eq!(fs::read(workspace.join("keep.txt")).unwrap(), b"project");
}

#[test]
fn forwarder_clean_drops_dead_markers_and_keeps_live_ones() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let dead = user_data.join("forward_daemon_deadcid.pid");
    fs::write(
        &dead,
        r#"{"pid":2000000000,"container_id":"deadcid","workspace":"/ws","started_at":"2026-01-01T00:00:00Z","log_path":"/tmp/dead.log"}"#,
    )
    .unwrap();
    let live = user_data.join("forward_daemon_livecid.pid");
    fs::write(
        &live,
        format!(
            r#"{{"pid":{},"container_id":"livecid","workspace":"/ws","started_at":"2026-01-01T00:00:00Z","log_path":"/tmp/live.log"}}"#,
            std::process::id()
        ),
    )
    .unwrap();
    fs::write(
        user_data.join("forwarded_ports.json"),
        format!(
            r#"{{"version":1,"entries":[{{"host_port":18080,"container_id":"deadcid","container_port":8080,"workspace":"/ws","pid":2000000000,"label":null}},{{"host_port":18081,"container_id":"livecid","container_port":8081,"workspace":"/ws","pid":{},"label":null}}]}}"#,
            std::process::id()
        ),
    )
    .unwrap();

    deacon()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "clean",
            "--forwarder-state",
        ])
        .assert()
        .success();

    assert!(!dead.exists());
    let registry: Value =
        serde_json::from_str(&fs::read_to_string(user_data.join("forwarded_ports.json")).unwrap())
            .unwrap();
    let entries = registry["entries"].as_array().unwrap();
    // `pid_alive` is Unix-only; on Windows every pid is treated as dead (auto-forward
    // itself is Unix-only), so the "live" marker is also pruned.
    if cfg!(unix) {
        assert!(live.exists(), "a live forwarder marker must be kept");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["container_id"], "livecid");
    } else {
        assert!(!live.exists());
        assert!(entries.is_empty(), "entries: {entries:?}");
    }
}

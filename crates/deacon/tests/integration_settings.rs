//! Hermetic CLI tests for `deacon settings`.
//!
//! The settings file lives only under `--user-data-folder`. These tests never
//! touch a developer's real `~/.deacon`.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use tempfile::TempDir;

fn deacon(user_data: &Path) -> Command {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--user-data-folder").arg(user_data);
    cmd.env_remove("DEACON_WORKSPACE_FOLDER");
    cmd.env_remove("DEACON_STRICT");
    cmd
}

/// Platform-absolute path for settings validation (`Path::is_absolute`).
fn absolute_overlay_path() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\deacon\overlay.json")
    } else {
        PathBuf::from("/etc/deacon/overlay.json")
    }
}

#[test]
fn settings_round_trip_list_get_reset() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let user_data = tmp.path().join("user-data");

    deacon(&user_data)
        .current_dir(&workspace)
        .args(["settings", "set", "hostCa", "auto"])
        .assert()
        .success()
        .stdout(predicates::str::contains("set\thostCa\tauto"));

    deacon(&user_data)
        .args(["settings", "set", "browser", "none"])
        .assert()
        .success();

    deacon(&user_data)
        .args([
            "settings",
            "set",
            "mergeConfig",
            absolute_overlay_path().to_str().unwrap(),
        ])
        .assert()
        .success();

    let get = deacon(&user_data)
        .args(["settings", "get", "hostCa", "--output", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&get).unwrap();
    assert_eq!(parsed["key"], "hostCa");
    assert_eq!(parsed["value"], "auto");

    let list = deacon(&user_data)
        .args(["settings", "list", "--output", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listed: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(listed["hostCa"], "auto");
    assert_eq!(listed["browser"], "none");

    deacon(&user_data)
        .args(["settings", "reset", "hostCa"])
        .assert()
        .success();
    let after = fs::read_to_string(user_data.join("settings.json")).unwrap();
    let stored: Value = serde_json::from_str(&after).unwrap();
    assert!(stored.get("hostCa").is_none());
    assert_eq!(stored["browser"], "none");

    let workspace_entries = fs::read_dir(&workspace).unwrap().count();
    assert_eq!(
        workspace_entries, 0,
        "settings must not write into the workspace"
    );
    assert!(user_data.join("settings.json").is_file());
}

#[test]
fn settings_list_corrupt_file_is_one_json_document() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    fs::write(user_data.join("settings.json"), "{ not json").unwrap();

    let output = deacon(&user_data)
        .args(["settings", "list", "--output", "json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!("stdout was not one JSON document ({err}): {stdout}");
    });
    assert_eq!(parsed["outcome"], "error");
    let stored = fs::read_to_string(user_data.join("settings.json")).unwrap();
    assert_eq!(stored, "{ not json");
}

#[test]
fn settings_rejects_unknown_keys_and_relative_paths() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");

    let unknown = deacon(&user_data)
        .args(["settings", "set", "notAKey", "value"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&unknown);
    assert!(
        stderr.contains("hostCa") && stderr.contains("browser"),
        "stderr should list valid keys: {stderr}"
    );

    deacon(&user_data)
        .args(["settings", "set", "hostCa", "relative.pem"])
        .assert()
        .failure();
    deacon(&user_data)
        .args(["settings", "set", "mergeConfig", "relative.json"])
        .assert()
        .failure();
    deacon(&user_data)
        .args(["settings", "get", "hostCa", "--output", "json"])
        .assert()
        .failure();
    assert!(!user_data.join("settings.json").exists());
}

#[test]
fn settings_preserve_extra_and_reset_all() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    fs::write(
        user_data.join("settings.json"),
        r#"{ "futureKey": 7, "hostCa": "auto" }"#,
    )
    .unwrap();

    deacon(&user_data)
        .args(["settings", "set", "browser", "firefox"])
        .assert()
        .success();
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(user_data.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(stored["futureKey"], 7);
    assert_eq!(stored["hostCa"], "auto");
    assert_eq!(stored["browser"], "firefox");

    deacon(&user_data)
        .args(["settings", "reset", "--all"])
        .assert()
        .failure();
    deacon(&user_data)
        .args(["settings", "reset", "--all", "--yes"])
        .assert()
        .success();
    let cleared: Value =
        serde_json::from_str(&fs::read_to_string(user_data.join("settings.json")).unwrap())
            .unwrap();
    assert!(cleared.as_object().unwrap().is_empty());
}

#[test]
fn parallel_settings_set_leaves_valid_json() {
    let tmp = TempDir::new().unwrap();
    let user_data = tmp.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let user_data = user_data.canonicalize().unwrap();

    let mut handles = Vec::new();
    for i in 0..4 {
        let dir = user_data.clone();
        handles.push(thread::spawn(move || {
            deacon(&dir)
                .args(["settings", "set", "browser", &format!("browser-{i}")])
                .assert()
                .success();
        }));
    }
    for _ in 0..4 {
        let dir = user_data.clone();
        handles.push(thread::spawn(move || {
            deacon(&dir)
                .args(["settings", "set", "hostCa", "auto"])
                .assert()
                .success();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let text = fs::read_to_string(user_data.join("settings.json")).unwrap();
    let stored: Value = serde_json::from_str(&text).expect("settings file must stay valid JSON");
    assert_eq!(stored["hostCa"], "auto");
    assert!(stored["browser"].as_str().unwrap().starts_with("browser-"));
}

/// `doctor --json`'s resolved strict mode (#916).
fn doctor_strict_mode(cmd: &mut Command) -> String {
    let out = cmd
        .args(["doctor", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: Value = serde_json::from_slice(&out).unwrap();
    doc["strict_mode"]["mode"]
        .as_str()
        .unwrap_or_else(|| panic!("no strict_mode.mode in {doc}"))
        .to_string()
}

#[test]
fn strict_setting_round_trips_and_doctor_reports_the_resolved_mode() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let user_data = tmp.path().join("user-data");

    assert_eq!(
        doctor_strict_mode(deacon(&user_data).current_dir(&workspace)),
        "reference"
    );

    deacon(&user_data)
        .args(["settings", "set", "strict", "true"])
        .assert()
        .success();
    let get = deacon(&user_data)
        .args(["settings", "get", "strict", "--output", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&get).unwrap();
    assert_eq!(parsed["value"], Value::Bool(true));
    deacon(&user_data)
        .args(["settings", "list"])
        .assert()
        .success()
        .stdout(predicates::str::contains("strict\ttrue"));

    assert_eq!(
        doctor_strict_mode(deacon(&user_data).current_dir(&workspace)),
        "strict"
    );
    // An explicit DEACON_STRICT=false beats the setting for one run.
    assert_eq!(
        doctor_strict_mode(
            deacon(&user_data)
                .current_dir(&workspace)
                .env("DEACON_STRICT", "false")
        ),
        "reference"
    );

    deacon(&user_data)
        .args(["settings", "set", "strict", "maybe"])
        .assert()
        .failure();
    deacon(&user_data)
        .args(["settings", "reset", "strict"])
        .assert()
        .success();
    assert_eq!(
        doctor_strict_mode(deacon(&user_data).current_dir(&workspace)),
        "reference"
    );
    assert_eq!(
        doctor_strict_mode(
            deacon(&user_data)
                .current_dir(&workspace)
                .env("DEACON_STRICT", "1")
        ),
        "strict"
    );
    assert_eq!(
        doctor_strict_mode(deacon(&user_data).current_dir(&workspace).arg("--strict")),
        "strict"
    );
}

#[test]
fn strict_mode_is_never_read_from_the_workspace() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    // Every workspace-resident spelling a repository could try.
    fs::create_dir_all(workspace.join(".deacon")).unwrap();
    fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".deacon/settings.json"),
        r#"{"strict": true}"#,
    )
    .unwrap();
    fs::write(workspace.join("settings.json"), r#"{"strict": true}"#).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        r#"{"image": "alpine:3.18", "strict": true}"#,
    )
    .unwrap();
    let user_data = tmp.path().join("user-data");
    assert_eq!(
        doctor_strict_mode(
            deacon(&user_data)
                .current_dir(&workspace)
                .arg("--workspace-folder")
                .arg(&workspace)
        ),
        "reference"
    );
}

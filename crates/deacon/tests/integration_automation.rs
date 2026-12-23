//! Headless JSON contracts for commands that advertise a JSON result mode.
//!
//! These tests do not need a container daemon. A missing runtime is pointed at
//! a path that does not exist so a failure is the config or trust decision,
//! not a leaked container.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

const NO_RUNTIME: &str = "/nonexistent/deacon-test-runtime/docker";

fn deacon() -> Command {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.env_remove("DEACON_WORKSPACE_FOLDER");
    cmd.env_remove("DEACON_CONFIG");
    cmd.env_remove("DEACON_PROFILE");
    cmd
}

fn assert_single_error_json(stdout: &[u8]) -> Value {
    let text = String::from_utf8_lossy(stdout);
    let parsed: Value = serde_json::from_str(text.trim()).unwrap_or_else(|err| {
        panic!("stdout was not one JSON document ({err}): {text}");
    });
    assert_eq!(parsed["outcome"], "error", "document: {parsed}");
    assert!(parsed.get("message").is_some(), "document: {parsed}");
    parsed
}

#[test]
fn read_configuration_invalid_config_keeps_empty_stdout() {
    // Live differential compares structured output against the reference, which
    // does not emit a synthetic failure document on this path.
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("devcontainer.json"), "{ not json").unwrap();

    let output = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .env("CI", "1")
        .args(["--workspace-folder"])
        .arg(&workspace)
        .arg("read-configuration")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "read-configuration failure must leave stdout empty: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn run_user_commands_invalid_config_is_json_on_stdout() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("devcontainer.json"), "{ not json").unwrap();

    let output = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .args(["--workspace-folder"])
        .arg(&workspace)
        .args(["--docker-path", NO_RUNTIME, "run-user-commands"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_single_error_json(&output.stdout);
}

#[test]
fn up_trust_denied_under_no_prompt_is_json_without_stdout_logs() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    let marker = workspace.join("should-not-run.txt");
    let config = format!(
        r#"{{
  "name": "trust-json",
  "image": "alpine:3.19",
  "initializeCommand": "echo trusted > {}"
}}"#,
        marker.display()
    );
    fs::write(config_dir.join("devcontainer.json"), config).unwrap();
    let user_data = tmp.path().join("user-data");

    let output = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .env("CI", "1")
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["--docker-path", NO_RUNTIME, "up", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let doc = assert_single_error_json(&output.stdout);
    let rendered = doc.to_string();
    assert!(
        rendered.contains("trust") || rendered.contains("Trust"),
        "trust denial should be visible in the JSON document: {rendered}"
    );
    assert!(!marker.exists(), "initializeCommand must not run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("\nINFO"), "stdout: {stdout}");
}

#[test]
fn build_json_failure_is_one_document() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("devcontainer.json"), "{ not json").unwrap();

    let output = deacon()
        .args(["--workspace-folder"])
        .arg(&workspace)
        .args([
            "--docker-path",
            NO_RUNTIME,
            "build",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_single_error_json(&output.stdout);
}

#[test]
fn build_json_with_progress_json_keeps_single_stdout_document() {
    // `--progress json` without `--progress-file` must not interleave
    // progress events onto stdout when a JSON result document is expected.
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("devcontainer.json"), "{ not json").unwrap();
    let cache = tmp.path().join("cache");

    let output = deacon()
        .env("DEACON_CACHE_DIR", &cache)
        .args(["--workspace-folder"])
        .arg(&workspace)
        .args([
            "--docker-path",
            NO_RUNTIME,
            "--progress",
            "json",
            "build",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_single_error_json(&output.stdout);
}

/// A stand-in runtime whose `ps` succeeds and lists no containers, and which
/// fails anything else. Unix: a shebang script; Windows: a batch file, which
/// `std::process::Command` runs through `cmd.exe`.
fn empty_runtime(dir: &std::path::Path) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("docker");
        fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  ps) exit 0 ;;\n  *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }
    #[cfg(windows)]
    {
        let script = dir.join("docker.cmd");
        fs::write(
            &script,
            "@echo off\r\nif \"%1\"==\"ps\" exit /b 0\r\nexit /b 1\r\n",
        )
        .unwrap();
        script
    }
}

#[test]
fn down_json_success_and_failure_shapes() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("empty-ws");
    fs::create_dir_all(&workspace).unwrap();

    // With no configuration and no recorded state, `down` still asks the runtime
    // for containers labelled for the folder (#854), so the success shape needs a
    // runtime that answers: one whose `ps` lists nothing.
    let runtime = empty_runtime(tmp.path());
    let ok = deacon()
        .args(["--workspace-folder"])
        .arg(&workspace)
        .arg("--docker-path")
        .arg(&runtime)
        .args(["down", "--output", "json"])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stderr {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let doc: Value = serde_json::from_slice(ok.stdout.trim_ascii()).unwrap_or_else(|_| {
        serde_json::from_str(String::from_utf8_lossy(&ok.stdout).trim()).unwrap()
    });
    assert_eq!(doc["outcome"], "success");

    let broken = workspace.join(".devcontainer");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("devcontainer.json"), "{ not json").unwrap();
    let err = deacon()
        .args(["--workspace-folder"])
        .arg(&workspace)
        .args(["--docker-path", NO_RUNTIME, "down", "--output", "json"])
        .output()
        .unwrap();
    assert!(!err.status.success());
    assert_single_error_json(&err.stdout);
}

#[test]
fn unknown_profile_failures_are_one_json_document() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer").join("devcontainer.json"),
        r#"{ "image": "alpine:3.19" }"#,
    )
    .unwrap();
    let user_data = tmp.path().join("user-data");

    for args in [
        vec!["up", "--workspace-folder"],
        vec!["build", "--output-format", "json", "--workspace-folder"],
        vec!["outdated", "--output", "json", "--workspace-folder"],
    ] {
        let mut cmd = deacon();
        cmd.env("DEACON_NO_PROMPT", "1")
            .arg("--user-data-folder")
            .arg(&user_data)
            .args(["--docker-path", NO_RUNTIME, "--profile", "nope"]);
        cmd.args(&args).arg(&workspace);
        let output = cmd.output().unwrap();
        assert!(
            !output.status.success(),
            "{} stderr {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        );
        let doc = assert_single_error_json(&output.stdout);
        let rendered = doc.to_string();
        assert!(
            rendered.contains("profile") || rendered.contains("Profile"),
            "{} document: {rendered}",
            args[0]
        );
    }

    // read-configuration: same fail-closed profile reject, empty stdout (parity).
    let rc = deacon()
        .env("DEACON_NO_PROMPT", "1")
        .arg("--user-data-folder")
        .arg(&user_data)
        .args(["--docker-path", NO_RUNTIME, "--profile", "nope"])
        .args(["read-configuration", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(!rc.status.success());
    assert!(
        rc.stdout.is_empty(),
        "read-configuration profile failure must leave stdout empty: {}",
        String::from_utf8_lossy(&rc.stdout)
    );
    let stderr = String::from_utf8_lossy(&rc.stderr);
    assert!(
        stderr.contains("profile") || stderr.contains("Profile"),
        "stderr: {stderr}"
    );
}

#[test]
fn outdated_missing_workspace_json_is_one_document() {
    let output = deacon()
        .args([
            "--docker-path",
            NO_RUNTIME,
            "outdated",
            "--output",
            "json",
            "--workspace-folder",
            "/nonexistent/deacon-023-outdated",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_single_error_json(&output.stdout);
}

#[test]
fn trust_revoke_missing_target_is_json() {
    let tmp = TempDir::new().unwrap();
    let output = deacon()
        .arg("--user-data-folder")
        .arg(tmp.path())
        .args([
            "trust",
            "revoke",
            "--output",
            "json",
            "/nonexistent/deacon-023-trust",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_single_error_json(&output.stdout);
}

#[test]
fn exec_failure_is_not_a_json_envelope() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("ws");
    fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer").join("devcontainer.json"),
        r#"{ "image": "alpine:3.19" }"#,
    )
    .unwrap();

    let output = deacon()
        .args(["--workspace-folder"])
        .arg(&workspace)
        .args(["--docker-path", NO_RUNTIME, "exec", "echo", "hi"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Ok(value) = serde_json::from_str::<Value>(stdout.trim()) {
        assert!(
            value.get("outcome").is_none(),
            "exec must not grow a JSON outcome envelope: {stdout}"
        );
    }
}

use assert_cmd::Command;
use predicates::prelude::*;

#[test]
fn test_help_output() {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Development container CLI"))
        .stdout(predicate::str::contains(
            "Implements the Development Containers specification",
        ))
        .stdout(predicate::str::contains("up"))
        .stdout(predicate::str::contains("build"))
        .stdout(predicate::str::contains("exec"))
        .stdout(predicate::str::contains("read-configuration"))
        .stdout(predicate::str::contains("features"))
        .stdout(predicate::str::contains("templates"))
        .stdout(predicate::str::contains("run-user-commands"));
}

#[test]
fn test_version_output() {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--version")
        .assert()
        .success()
        // Match current package version dynamically
        .stdout(predicate::str::contains(format!(
            "deacon {}",
            env!("CARGO_PKG_VERSION")
        )));
}

#[test]
fn test_default_output() {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("Development container CLI"))
        .stdout(predicate::str::contains(
            "Run 'deacon --help' to see available commands.",
        ));
}

#[test]
fn test_read_configuration_invalid_id_label_format() {
    // Test that read-configuration validates id-label format at CLI level
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("read-configuration")
        .arg("--id-label")
        .arg("invalid") // Missing '=' sign
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains(
            "Unmatched argument format: id-label must match <name>=<value>.",
        ));
}

#[test]
fn test_subcommand_not_implemented() {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--workspace-folder")
        .arg("/tmp/nonexistent")
        .arg("up")
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("Dev container config ("));

    // Build command is now implemented and should try to find config
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("build")
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("Dev container config ("));

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("exec")
        .arg("echo")
        .arg("test")
        .assert()
        .failure()
        .code(1)
        // Now properly checks for configuration file first before attempting container operations
        .stderr(predicate::str::contains("Dev container config ("));
}

#[test]
fn test_global_logging_options() {
    // Test that debug logging flag is accepted (no errors)
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--log-level")
        .arg("debug")
        .assert()
        .success()
        .stdout(predicate::str::contains("Development container CLI"));

    // Test json log format flag
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--log-format")
        .arg("json")
        .assert()
        .success()
        .stdout(predicate::str::contains("Development container CLI"));
}

#[test]
fn test_workspace_and_config_options() {
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("--workspace-folder")
        .arg("/tmp")
        .arg("--config")
        .arg("/tmp/deacon.json")
        .assert()
        .success()
        .stdout(predicate::str::contains("Development container CLI"));
}

#[test]
fn test_debug_logging_with_subcommand() {
    // Test that debug logging initialization works when a command fails
    // The debug message should be visible in stderr when RUST_LOG is set appropriately
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.env("RUST_LOG", "debug")
        .arg("--log-level")
        .arg("debug")
        .arg("--workspace-folder")
        .arg("/tmp/nonexistent")
        .arg("up")
        .assert()
        .failure()
        .code(1)
        .stderr(predicate::str::contains("Dev container config ("));

    // Note: The actual debug log "CLI initialized with log level: debug"
    // should appear in stderr when running with RUST_LOG=debug, but it's hard
    // to test reliably due to logging initialization timing.
}

/// `features resolve-dependencies` (#1000): the reference's exit 1 and message when the
/// configuration declares no Features, or an empty `features` object.
#[test]
fn features_resolve_dependencies_without_features_exits_1() {
    for body in [
        r#"{"image":"alpine:3.19"}"#,
        r#"{"image":"alpine:3.19","features":{}}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".devcontainer")).unwrap();
        std::fs::write(dir.path().join(".devcontainer/devcontainer.json"), body).unwrap();
        Command::cargo_bin("deacon")
            .unwrap()
            .args(["features", "resolve-dependencies", "--workspace-folder"])
            .arg(dir.path())
            .assert()
            .code(1)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains(
                "Could not parse features object in configuration",
            ));
    }
}

/// `features resolve-dependencies` with no configuration: the reference's
/// `Dev container config (<path>) not found.`, exit 1.
#[test]
fn features_resolve_dependencies_without_config_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    Command::cargo_bin("deacon")
        .unwrap()
        .args(["features", "resolve-dependencies", "--workspace-folder"])
        .arg(dir.path())
        .assert()
        .code(1)
        // Separator-agnostic: Windows prints the path with `\`.
        .stderr(predicate::function(|stderr: &str| {
            let stderr = stderr.replace('\\', "/");
            stderr.contains("Dev container config (")
                && stderr.contains(".devcontainer/devcontainer.json) not found.")
        }));
}

/// `features resolve-dependencies` defaults the workspace to the current directory, reads
/// `.devcontainer.json`, and writes no lockfile (the reference suite's `lockfile.test.ts`
/// "read-only commands do not create a lockfile").
#[test]
fn features_resolve_dependencies_defaults_to_cwd_and_writes_no_lockfile() {
    let dir = tempfile::tempdir().unwrap();
    // A local Feature must live under `.devcontainer/`, also beside a root
    // `.devcontainer.json` (measured: the reference rejects `./hello` there too).
    let feature = dir.path().join(".devcontainer").join("hello");
    std::fs::create_dir_all(&feature).unwrap();
    std::fs::write(
        feature.join("devcontainer-feature.json"),
        r#"{"id":"hello","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(feature.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
    std::fs::write(
        dir.path().join(".devcontainer.json"),
        r#"{"image":"alpine:3.19","features":{"./.devcontainer/hello":{}}}"#,
    )
    .unwrap();
    let out = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(dir.path())
        .args(["features", "resolve-dependencies"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(out).unwrap();
    let json_start = stdout.find("\n{").expect("JSON document") + 1;
    let doc: serde_json::Value = serde_json::from_str(&stdout[json_start..]).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({"installOrder": [{"id": "./.devcontainer/hello", "options": {}}]})
    );
    assert!(stdout.starts_with("flowchart\n"), "{stdout}");
    assert!(!dir.path().join(".devcontainer-lock.json").exists());
}

/// #1010 — `set-up` takes no `--secrets-file`. MEASURED at oracle 0.93.0:
/// `devcontainer set-up --container-id abc --secrets-file <file>` prints its help and
/// `Unknown arguments: secrets-file, secretsFile` and exits 1, before touching any
/// container. deacon's flag is global, so clap accepted it and `set-up` dropped it.
#[test]
fn set_up_refuses_secrets_file_as_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = dir.path().join("secrets.env");
    std::fs::write(&secrets, "TOKEN=x\n").unwrap();
    let secrets = secrets.to_str().unwrap();
    for argv in [
        ["set-up", "--container-id", "abc", "--secrets-file", secrets],
        ["--secrets-file", secrets, "set-up", "--container-id", "abc"],
    ] {
        Command::cargo_bin("deacon")
            .unwrap()
            .args(argv)
            .env_remove("DEACON_SECRETS_FILE")
            .assert()
            .failure()
            .code(1)
            .stderr(predicate::str::contains(
                "unexpected argument '--secrets-file' found",
            ));
    }

    // The deacon-only variable is not a typed argument, so it is not refused: the
    // run gets past parsing and fails on the (nonexistent) container instead.
    Command::cargo_bin("deacon")
        .unwrap()
        .args([
            "set-up",
            "--container-id",
            "deacon-no-such-container-1010",
            "--docker-path",
            "/nonexistent/docker-1010",
        ])
        .env("DEACON_SECRETS_FILE", secrets)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--secrets-file").not());
}

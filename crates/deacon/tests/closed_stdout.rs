//! Every hermetic subcommand survives a closed stdout (#867).
//!
//! Rust ignores `SIGPIPE`, so a write to a pipe whose reader has gone away
//! fails with `EPIPE` — and `println!` turns that failure into a panic (exit
//! 101). `deacon doctor | head -0` crashed that way. Each case here runs one
//! subcommand with stdout on a pipe whose read end is already closed (the far
//! side of `| true`) and asserts there is no panic and the exit status is the
//! ordinary error (1) — the same rule #865 set for `up`, `down --output json`
//! and the JSON failure document, and that `read-configuration` already
//! followed.
//!
//! Commands that need Docker or a registry (`up`, `exec`, `down`, `set-up`,
//! `templates pull`, `outdated`/`upgrade` against real Features) are not here;
//! `up`'s case lives in `json_output_purity.rs`.

use std::path::Path;
use std::process::{Command, Output, Stdio};

use assert_cmd::prelude::*;
use tempfile::TempDir;

/// A workspace with a Features-free `devcontainer.json`, plus an isolated
/// user-data folder and cache directory so nothing touches the real home.
struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("temp dir");
        let dc = root.path().join("ws").join(".devcontainer");
        std::fs::create_dir_all(&dc).expect("create .devcontainer");
        std::fs::write(
            dc.join("devcontainer.json"),
            r#"{ "name": "closed-stdout", "image": "alpine:3.18" }"#,
        )
        .expect("write devcontainer.json");
        let tpl = root.path().join("tpl");
        std::fs::create_dir_all(tpl.join(".devcontainer")).expect("create template");
        std::fs::write(
            tpl.join("devcontainer-template.json"),
            r#"{ "id": "t", "version": "1.0.0", "name": "t" }"#,
        )
        .expect("write devcontainer-template.json");
        std::fs::write(
            tpl.join(".devcontainer").join("devcontainer.json"),
            r#"{ "image": "alpine:3.18" }"#,
        )
        .expect("write template config");
        std::fs::create_dir_all(root.path().join("empty")).expect("create empty dir");
        std::fs::create_dir_all(root.path().join("bin")).expect("create bin dir");
        Self { root }
    }

    fn path(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    fn workspace(&self) -> String {
        self.path("ws")
    }

    fn user_data(&self) -> String {
        self.path("user-data")
    }

    /// Run `deacon <args>` in the workspace with stdout on a closed pipe.
    fn run_with_closed_stdout(&self, args: &[&str]) -> Output {
        self.run_with_closed_stdout_in(&self.workspace(), args)
    }

    fn run_with_closed_stdout_in(&self, cwd: &str, args: &[&str]) -> Output {
        // A pipe whose read end is already gone, like the far side of `| true`.
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);

        let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
        cmd.current_dir(cwd)
            .args(args)
            .env("DEACON_CACHE_DIR", self.path("cache"))
            .env("DEACON_NO_PROMPT", "1")
            .env_remove("DEACON_WORKSPACE_FOLDER")
            .env_remove("DEACON_CONFIG")
            .env_remove("DEACON_LOG")
            .env_remove("RUST_LOG");
        cmd.stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .expect("run deacon")
    }

    /// Run `deacon <args>` normally (stdout captured), for setup steps.
    fn run(&self, args: &[&str]) -> Output {
        Command::cargo_bin("deacon")
            .expect("deacon binary")
            .current_dir(self.workspace())
            .args(args)
            .env("DEACON_CACHE_DIR", self.path("cache"))
            .env_remove("DEACON_WORKSPACE_FOLDER")
            .output()
            .expect("run deacon")
    }
}

/// Assert the run neither panicked nor exited with anything but `expected`.
#[track_caller]
fn assert_no_panic(output: &Output, expected: i32, what: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "{what} panicked writing to a closed stdout:\n{stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{what}: unexpected exit status; stderr:\n{stderr}"
    );
}

#[test]
fn no_subcommand_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let out = sb.run_with_closed_stdout(&[]);
    assert_no_panic(&out, 1, "deacon (no subcommand)");
}

#[test]
fn doctor_text_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    // An empty PATH: no container runtime to probe, so the run stays hermetic
    // and fast; doctor still prints its report.
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let mut cmd = Command::cargo_bin("deacon").expect("deacon");
    let out = cmd
        .current_dir(&ws)
        .args(["doctor", "--workspace-folder", &ws])
        .env("PATH", sb.path("bin"))
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("run doctor");
    assert_no_panic(&out, 1, "doctor");
}

#[test]
fn doctor_json_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let mut cmd = Command::cargo_bin("deacon").expect("deacon");
    let out = cmd
        .current_dir(&ws)
        .args(["doctor", "--json", "--workspace-folder", &ws])
        .env("PATH", sb.path("bin"))
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("run doctor --json");
    assert_no_panic(&out, 1, "doctor --json");
}

#[test]
fn config_substitute_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    for format in ["json", "text"] {
        let out = sb.run_with_closed_stdout(&[
            "config",
            "substitute",
            "--output-format",
            format,
            "--workspace-folder",
            &ws,
        ]);
        assert_no_panic(&out, 1, &format!("config substitute ({format})"));
    }
}

#[test]
fn read_configuration_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    let out = sb.run_with_closed_stdout(&["read-configuration", "--workspace-folder", &ws]);
    assert_no_panic(&out, 1, "read-configuration");
}

#[test]
fn settings_on_a_closed_stdout_do_not_panic() {
    let sb = Sandbox::new();
    let udf = sb.user_data();

    let out = sb.run_with_closed_stdout(&[
        "settings",
        "set",
        "browser",
        "none",
        "--user-data-folder",
        &udf,
    ]);
    assert_no_panic(&out, 1, "settings set");
    // The write itself happened before the report failed.
    let out = sb.run(&["settings", "get", "browser", "--user-data-folder", &udf]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "none\n");

    for args in [
        vec!["settings", "get", "browser"],
        vec!["settings", "get", "browser", "--output", "json"],
        vec!["settings", "list"],
        vec!["settings", "list", "--output", "json"],
        vec!["settings", "reset", "browser"],
    ] {
        let mut full = args.clone();
        full.extend(["--user-data-folder", &udf]);
        let out = sb.run_with_closed_stdout(&full);
        assert_no_panic(&out, 1, &args.join(" "));
    }

    let out = sb.run_with_closed_stdout(&[
        "settings",
        "reset",
        "--all",
        "--yes",
        "--user-data-folder",
        &udf,
    ]);
    assert_no_panic(&out, 1, "settings reset --all");

    // The JSON failure document on a closed stdout: the original error wins.
    let out = sb.run_with_closed_stdout(&[
        "settings",
        "get",
        "no-such-key",
        "--output",
        "json",
        "--user-data-folder",
        &udf,
    ]);
    assert_no_panic(&out, 1, "settings get <unknown> --output json");
}

#[test]
fn trust_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let udf = sb.user_data();
    let ws = sb.workspace();

    // Seed one entry so `list` and `revoke` have something to print. The
    // store keys on the canonical path (`trust::canonicalize_workspace`).
    let canon = std::fs::canonicalize(&ws).expect("canonicalize workspace");
    std::fs::create_dir_all(&udf).expect("create user-data folder");
    let store = serde_json::json!({
        "workspaces": [{ "path": canon, "lastTrustedAt": "2026-01-01T00:00:00Z" }]
    });
    std::fs::write(
        Path::new(&udf).join("trusted_workspaces.json"),
        serde_json::to_vec(&store).expect("serialize store"),
    )
    .expect("write trust store");

    for args in [
        vec!["trust", "list"],
        vec!["trust", "list", "--output", "json"],
        vec!["trust", "check", &ws, "--trust-workspace"],
        vec![
            "trust",
            "check",
            &ws,
            "--trust-workspace",
            "--output",
            "json",
        ],
    ] {
        let mut full = args.clone();
        full.extend(["--user-data-folder", &udf]);
        let out = sb.run_with_closed_stdout(&full);
        assert_no_panic(&out, 1, &args.join(" "));
    }

    let out = sb.run_with_closed_stdout(&["trust", "revoke", &ws, "--user-data-folder", &udf]);
    assert_no_panic(&out, 1, "trust revoke");
    // Not in the store any more: the JSON failure document is what fails to write.
    let out = sb.run_with_closed_stdout(&[
        "trust",
        "revoke",
        &ws,
        "--output",
        "json",
        "--user-data-folder",
        &udf,
    ]);
    assert_no_panic(&out, 1, "trust revoke (not found) --output json");
}

#[test]
fn clean_dry_run_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let udf = sb.user_data();
    let ws = sb.workspace();
    for format in ["text", "json"] {
        let out = sb.run_with_closed_stdout(&[
            "clean",
            "--dry-run",
            "--output",
            format,
            "--workspace-folder",
            &ws,
            "--user-data-folder",
            &udf,
        ]);
        assert_no_panic(&out, 1, &format!("clean --dry-run ({format})"));
    }
}

#[test]
fn outdated_text_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    let out = sb.run_with_closed_stdout(&["outdated", "--workspace-folder", &ws]);
    assert_no_panic(&out, 1, "outdated");
}

#[test]
fn upgrade_dry_run_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let ws = sb.workspace();
    let out = sb.run_with_closed_stdout(&["upgrade", "--dry-run", "--workspace-folder", &ws]);
    assert_no_panic(&out, 1, "upgrade --dry-run");
}

#[test]
fn templates_apply_dry_run_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let tpl = sb.path("tpl");
    let ws = sb.workspace();
    let out = sb.run_with_closed_stdout(&[
        "templates",
        "apply",
        &tpl,
        "--dry-run",
        "--workspace-folder",
        &ws,
    ]);
    assert_no_panic(&out, 1, "templates apply --dry-run");
}

#[test]
fn build_json_failure_document_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let empty = sb.path("empty");
    let out = sb.run_with_closed_stdout_in(
        &empty,
        &[
            "build",
            "--output-format",
            "json",
            "--workspace-folder",
            &empty,
        ],
    );
    // No configuration: the build error is the exit status, not a panic.
    assert_no_panic(&out, 1, "build --output-format json (no config)");
}

#[test]
fn run_user_commands_failure_document_on_a_closed_stdout_does_not_panic() {
    let sb = Sandbox::new();
    let empty = sb.path("empty");
    let out =
        sb.run_with_closed_stdout_in(&empty, &["run-user-commands", "--workspace-folder", &empty]);
    assert_no_panic(&out, 1, "run-user-commands (no config)");
}

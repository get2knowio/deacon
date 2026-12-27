//! `run-user-commands --secrets-file` hands the secrets to the lifecycle hooks and
//! masks them in its output (#1003).
//!
//! deacon used to read the file only to substitute variables in the configuration:
//! the hooks' `docker exec` carried no secret variables. The reference CLI 0.93.0
//! gives a hook `{ ...remoteEnv, ...secrets }` — MEASURED: a secret named like a
//! `remoteEnv` entry, a `--remote-env` value or a `containerEnv` entry replaced it in
//! the hook's environment — and prints a hook's echo of a value as `********`.
//! (deacon already registered the values for redaction before the subcommand ran;
//! the masking assertion is here so a change to the env path cannot unmask them.)
//!
//! `postAttachCommand` is the hook used because a second invocation re-runs it
//! (#895): `up` runs without the secrets file, so whatever the hook records comes
//! from `run-user-commands` alone.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

mod support;

const IMAGE: &str = "alpine:3.19";

/// Sentinel values, long enough for the redaction registry (8+ bytes).
const SECRET1: &str = "SentinelSecret1003a";
const SHADOW: &str = "SentinelSecret1003b";
const CLI_SHADOW: &str = "SentinelSecret1003c";

fn is_docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A temp workspace whose `postAttachCommand` records the secret-bearing variables,
/// and removal of every container labelled with it even when an assertion panics.
struct Workspace {
    _temp: TempDir,
    path: PathBuf,
    secrets_file: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        // Lowercase basename: name sweeps match case-insensitively (#442).
        let path = temp.path().join("ws");
        fs::create_dir_all(path.join(".devcontainer")).expect("workspace dirs");
        fs::write(
            path.join(".devcontainer").join("devcontainer.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "image": IMAGE,
                "containerEnv": {"KEEP": "container"},
                "remoteEnv": {"SHADOW": "from-remote-env"},
                "postAttachCommand": "printf 'SECRET1=%s\\nSHADOW=%s\\nCLI_SHADOW=%s\\nKEEP=%s\\n' \"$SECRET1\" \"$SHADOW\" \"$CLI_SHADOW\" \"$KEEP\" > /tmp/secret-env; echo the-secret-is=$SECRET1"
            }))
            .expect("serialize config"),
        )
        .expect("write devcontainer.json");
        let secrets_file = temp.path().join("secrets.json");
        fs::write(
            &secrets_file,
            serde_json::to_string(&serde_json::json!({
                "SECRET1": SECRET1,
                "SHADOW": SHADOW,
                "CLI_SHADOW": CLI_SHADOW,
            }))
            .expect("serialize secrets"),
        )
        .expect("write secrets file");
        Self {
            _temp: temp,
            path,
            secrets_file,
        }
    }

    fn label_filter(&self) -> String {
        format!(
            "label=devcontainer.local_folder={}",
            deacon_core::workspace::absolutize(&self.path).display()
        )
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let Ok(out) = Command::new("docker")
            .args(["ps", "-aq", "--filter", &self.label_filter()])
            .output()
        else {
            return;
        };
        for id in String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let _ = Command::new("docker")
                .args(["rm", "-f", "-v", id])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

fn deacon_up(workspace: &Path) -> String {
    let out = support::deacon_command()
        .args([
            "up",
            "--mount-workspace-git-root=false",
            "--workspace-folder",
        ])
        .arg(workspace)
        .timeout(std::time::Duration::from_secs(300))
        .output()
        .expect("deacon up runs");
    assert!(
        out.status.success(),
        "deacon up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = support::extract_json_from_output(&String::from_utf8_lossy(&out.stdout))
        .expect("a result document on stdout");
    doc["containerId"]
        .as_str()
        .expect("containerId in the result document")
        .to_string()
}

/// Runs `run-user-commands` with the secrets file; returns its stderr.
fn run_user_commands(ws: &Workspace, extra: &[&str]) -> String {
    let out = support::deacon_command()
        .env("DEACON_LOG", "debug")
        .args(["run-user-commands", "--workspace-folder"])
        .arg(&ws.path)
        .arg("--secrets-file")
        .arg(&ws.secrets_file)
        .args(["--remote-env", "CLI_SHADOW=from-cli"])
        .args(extra)
        .timeout(std::time::Duration::from_secs(300))
        .output()
        .expect("deacon run-user-commands runs");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "deacon run-user-commands failed: {stderr}"
    );
    stderr
}

fn recorded_env(container: &str) -> String {
    let out = Command::new("docker")
        .args(["exec", container, "cat", "/tmp/secret-env"])
        .output()
        .expect("docker exec runs");
    assert!(
        out.status.success(),
        "the hook wrote no record: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn the_hooks_receive_the_secrets_and_the_output_masks_them() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let ws = Workspace::new();
    let container = deacon_up(&ws.path);

    let stderr = run_user_commands(&ws, &[]);

    // A secret reaches the hook, and wins over `remoteEnv` and `--remote-env` for a
    // name both set; a name no secret sets is untouched.
    assert_eq!(
        recorded_env(&container),
        format!("SECRET1={SECRET1}\nSHADOW={SHADOW}\nCLI_SHADOW={CLI_SHADOW}\nKEEP=container\n"),
    );

    // The hook's echo of the value is in the output, masked — and no value appears
    // anywhere in the debug log.
    assert!(
        stderr.contains("the-secret-is=********"),
        "the hook's echo is missing or unmasked:\n{stderr}"
    );
    for value in [SECRET1, SHADOW, CLI_SHADOW] {
        assert!(
            !stderr.contains(value),
            "the raw secret {value} reached stderr:\n{stderr}"
        );
    }
}

#[test]
fn no_redact_surfaces_the_raw_value() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let ws = Workspace::new();
    let container = deacon_up(&ws.path);

    let stderr = run_user_commands(&ws, &["--no-redact"]);

    assert!(recorded_env(&container).contains(&format!("SECRET1={SECRET1}\n")));
    assert!(
        stderr.contains(&format!("the-secret-is={SECRET1}")),
        "--no-redact should print the raw value:\n{stderr}"
    );
}

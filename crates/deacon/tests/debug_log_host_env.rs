//! Debug and trace logs must never carry a host environment variable's VALUE (#999).
//!
//! `run-user-commands` recorded its `SubstitutionContext` — whose `local_env` is the
//! developer's whole host environment, tokens included — as a tracing span field, and
//! tracing repeats a span's fields on every event inside it. One `--log-level trace`
//! run wrote megabytes of stderr, every line a copy of the environment.
//!
//! These run without Docker: `run-user-commands` is pointed at a `--docker-path` shim
//! that answers `inspect` with a canned running container and fails everything else,
//! which is enough to enter `execute_lifecycle_commands` (the leaking span) and emit
//! its events. The sentinel is exported only in the child's environment and is also
//! referenced through `${localEnv:…}`, so the substitution path that resolves it runs
//! too.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const SECRET_NAME: &str = "DEACON_TEST_SECRET";
const SECRET_VALUE: &str = "s3cr3t-sentinel";

/// A workspace whose configuration references the sentinel through `${localEnv:…}`.
fn workspace(root: &Path) -> PathBuf {
    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".devcontainer")).unwrap();
    fs::write(
        ws.join(".devcontainer/devcontainer.json"),
        format!(
            r#"{{
  "image": "alpine:3.18",
  "postCreateCommand": "echo hi",
  "remoteEnv": {{ "FROM_HOST": "${{localEnv:{SECRET_NAME}}}" }}
}}"#
        ),
    )
    .unwrap();
    ws
}

/// A `docker` that reports one running container on `inspect` and fails every other
/// call, so no daemon is needed.
fn docker_shim(root: &Path) -> PathBuf {
    let shim = root.join("docker-shim");
    fs::write(
        &shim,
        r#"#!/bin/sh
if [ "$1" = "inspect" ]; then
  printf '%s\n' '[{"Id":"abc123abc123","Name":"/box","Image":"sha256:00","Created":"2026-01-01T00:00:00Z","Config":{"Image":"alpine:3.18","Env":["PATH=/usr/bin"],"Labels":{},"User":""},"State":{"Status":"running","Running":true,"StartedAt":"2026-01-01T00:00:01Z"},"Mounts":[],"NetworkSettings":{"Ports":{}}}]'
  exit 0
fi
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    shim
}

fn deacon_trace(args: &[&std::ffi::OsStr]) -> (String, std::process::ExitStatus) {
    let out = Command::cargo_bin("deacon")
        .unwrap()
        .env(SECRET_NAME, SECRET_VALUE)
        .env_remove("DEACON_LOG")
        .env_remove("RUST_LOG")
        .env("NO_COLOR", "1")
        .arg("--log-level")
        .arg("trace")
        .args(args)
        .output()
        .expect("spawn deacon");
    (
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status,
    )
}

#[test]
fn run_user_commands_trace_log_never_carries_a_host_env_value() {
    let tmp = TempDir::new().unwrap();
    let ws = workspace(tmp.path());
    let shim = docker_shim(tmp.path());

    let (stderr, _status) = deacon_trace(&[
        "--docker-path".as_ref(),
        shim.as_os_str(),
        "run-user-commands".as_ref(),
        "--workspace-folder".as_ref(),
        ws.as_os_str(),
        "--container-id".as_ref(),
        "abc123".as_ref(),
    ]);

    // Proves the case reached the span that used to leak; without this a run that
    // failed early would pass vacuously.
    assert!(
        stderr.contains("execute_lifecycle_commands"),
        "run never entered execute_lifecycle_commands:\n{stderr}"
    );
    assert!(
        !stderr.contains(SECRET_VALUE),
        "a host environment value reached the trace log"
    );
    // The whole host environment used to ride every line; a generous bound that the
    // old behavior exceeded by an order of magnitude.
    let longest = stderr.lines().map(str::len).max().unwrap_or(0);
    assert!(
        longest < 8 * 1024,
        "a trace line is {longest} bytes long — is an environment map on a span again?"
    );
}

#[test]
fn read_configuration_trace_log_never_carries_a_host_env_value() {
    let tmp = TempDir::new().unwrap();
    let ws = workspace(tmp.path());

    let (stderr, status) = deacon_trace(&[
        "read-configuration".as_ref(),
        "--workspace-folder".as_ref(),
        ws.as_os_str(),
    ]);

    assert!(status.success(), "read-configuration failed:\n{stderr}");
    // The substitution pass that resolves `${localEnv:…}` ran and logged.
    assert!(
        stderr.contains(&format!("localEnv:{SECRET_NAME}")),
        "the localEnv substitution was not traced:\n{stderr}"
    );
    assert!(
        !stderr.contains(SECRET_VALUE),
        "a host environment value reached the trace log"
    );
}

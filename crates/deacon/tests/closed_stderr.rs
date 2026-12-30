//! Hermetic failure paths survive a closed stderr (#869).
//!
//! Rust ignores `SIGPIPE`, so a write to a pipe whose reader has gone away
//! fails with `EPIPE` — and `eprintln!`/`eprint!` turn that failure into a
//! panic (exit 101). `deacon build ... 2>&1 | head -1`, or a supervisor that
//! closes the child's stderr, turned an ordinary failure into a crash that way.
//!
//! Each case runs one command twice: once with stderr on a pipe whose read end
//! is already closed, and once with stderr open (captured). With stderr closed
//! the panic message itself cannot be read, so a panic is detected by its exit
//! status (101). The assertion is that the closed run exits with exactly the
//! status of the open run — the message is dropped, the outcome is not — and
//! the open run proves the case actually reaches the stderr site it names.
//!
//! The companion for stdout is `closed_stdout.rs` (#867).

use std::process::{Command, Output, Stdio};

use assert_cmd::prelude::*;
use tempfile::TempDir;

/// Exit status of a Rust process that panicked.
const PANIC_EXIT: i32 = 101;

/// An isolated root holding an empty workspace and a cache directory.
struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("temp dir");
        std::fs::create_dir_all(root.path().join("empty")).expect("create empty dir");
        Self { root }
    }

    fn path(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    /// A workspace whose `.devcontainer/devcontainer.json` holds `config`.
    fn workspace_with(&self, name: &str, config: &str) -> String {
        let dc = self.root.path().join(name).join(".devcontainer");
        std::fs::create_dir_all(&dc).expect("create .devcontainer");
        std::fs::write(dc.join("devcontainer.json"), config).expect("write devcontainer.json");
        self.path(name)
    }

    fn command(&self, cwd: &str, args: &[&str]) -> Command {
        let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
        cmd.current_dir(cwd)
            .args(args)
            .env("DEACON_CACHE_DIR", self.path("cache"))
            .env("DEACON_NO_PROMPT", "1")
            .env_remove("DEACON_WORKSPACE_FOLDER")
            .env_remove("DEACON_CONFIG")
            .env_remove("DEACON_LOG")
            .env_remove("RUST_LOG")
            .stdout(Stdio::null());
        cmd
    }

    /// Run `deacon <args>` in `cwd` with stderr on a closed pipe.
    fn run_with_closed_stderr(&self, cwd: &str, args: &[&str]) -> Output {
        // A pipe whose read end is already gone, like the far side of `2>&1 | true`.
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        self.command(cwd, args)
            .stderr(writer)
            .output()
            .expect("run deacon")
    }

    /// Run `deacon <args>` in `cwd` with stderr captured.
    fn run_with_open_stderr(&self, cwd: &str, args: &[&str]) -> Output {
        self.command(cwd, args)
            .stderr(Stdio::piped())
            .output()
            .expect("run deacon")
    }
}

/// Run `args` with stderr open and closed; assert the open run wrote
/// `expected_stderr` and exited `expected_code`, and the closed run exited the
/// same way (no panic).
#[track_caller]
fn assert_same_outcome_with_closed_stderr(
    sb: &Sandbox,
    cwd: &str,
    args: &[&str],
    expected_code: i32,
    expected_stderr: &str,
) {
    let open = sb.run_with_open_stderr(cwd, args);
    let open_stderr = String::from_utf8_lossy(&open.stderr);
    assert_eq!(
        open.status.code(),
        Some(expected_code),
        "deacon {args:?} with stderr open: unexpected exit status; stderr:\n{open_stderr}"
    );
    assert!(
        open_stderr.contains(expected_stderr),
        "deacon {args:?} with stderr open did not reach the stderr site \
         (expected {expected_stderr:?}); stderr:\n{open_stderr}"
    );

    let closed = sb.run_with_closed_stderr(cwd, args);
    assert_ne!(
        closed.status.code(),
        Some(PANIC_EXIT),
        "deacon {args:?} panicked writing to a closed stderr"
    );
    assert_eq!(
        closed.status.code(),
        open.status.code(),
        "deacon {args:?}: a closed stderr changed the exit status"
    );
}

/// The error `main` returns is reported by std's `Termination` impl, which
/// writes to stderr without panicking; this guards that path staying so.
#[test]
fn read_configuration_without_a_config_survives_a_closed_stderr() {
    let sb = Sandbox::new();
    let empty = sb.path("empty");
    assert_same_outcome_with_closed_stderr(
        &sb,
        &empty,
        &["read-configuration", "--workspace-folder", &empty],
        1,
        "Error",
    );
}

/// `main.rs`'s own `Error: …` line for a not-implemented configuration
/// (exit 2), reached through an OCI `extends` reference.
#[test]
fn main_not_implemented_error_survives_a_closed_stderr() {
    let sb = Sandbox::new();
    let ws = sb.workspace_with(
        "oci-extends",
        r#"{ "extends": "ghcr.io/example/base:1", "image": "alpine:3.18" }"#,
    );
    assert_same_outcome_with_closed_stderr(
        &sb,
        &ws,
        &["read-configuration", "--workspace-folder", &ws],
        2,
        "Error: Configuration error: Feature not implemented: OCI extends reference",
    );
}

/// `build`'s text-mode failure report (`Error: …` plus its description),
/// reached through a flag refusal that needs no Docker. The refusal follows the
/// configuration load, as in the reference (#989), so the workspace has one.
/// Text mode is an opt-in since #893, so the flag is explicit.
#[test]
fn build_text_failure_report_survives_a_closed_stderr() {
    let sb = Sandbox::new();
    let ws = sb.workspace_with("push-output", r#"{ "image": "alpine:3.18" }"#);
    assert_same_outcome_with_closed_stderr(
        &sb,
        &ws,
        &[
            "build",
            "--output-format",
            "text",
            "--workspace-folder",
            &ws,
            "--push",
            "--output",
            "type=local,dest=out",
        ],
        1,
        "Error: --push true cannot be used with --output.",
    );
}

/// clap's usage error goes to stderr; clap ignores the write failure. It exits 1, the
/// reference's usage-error code (#983).
#[test]
fn usage_error_survives_a_closed_stderr() {
    let sb = Sandbox::new();
    let empty = sb.path("empty");
    assert_same_outcome_with_closed_stderr(&sb, &empty, &["--no-such-flag"], 1, "--no-such-flag");
}

/// The tracing log layer writes to stderr; at trace level a successful run
/// emits plenty of it, and a closed stderr must change nothing.
#[test]
fn trace_logging_survives_a_closed_stderr() {
    let sb = Sandbox::new();
    let ws = sb.workspace_with("ws", r#"{ "image": "alpine:3.18" }"#);
    assert_same_outcome_with_closed_stderr(
        &sb,
        &ws,
        &[
            "--log-level",
            "trace",
            "read-configuration",
            "--workspace-folder",
            &ws,
        ],
        0,
        "TRACE",
    );
}

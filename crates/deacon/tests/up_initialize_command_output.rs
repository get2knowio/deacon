//! `up` shows a host `initializeCommand`'s output on stderr (#1101).
//!
//! The reference CLI runs `initializeCommand` with its output at Info level
//! (`runInitializeCommand`, `spec-node/utils.ts` 0.93.0): the string and array
//! forms stream live under `Running the initializeCommand from
//! devcontainer.json...`, and each entry of the object form is written in one
//! block under `Running '<name>' from initializeCommand...` when it finishes.
//! deacon used to capture the output and drop it, on success and on failure.
//!
//! Hermetic: every case either fails the hook (so `up` stops before touching a
//! runtime) or points `--docker-path` at a program that does not exist (so `up`
//! stops right after the hook). No Docker, no network.
//!
//! Unix-only: the hooks are POSIX `sh` scripts.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use tempfile::TempDir;

/// A runtime path that cannot exist, so `up` fails right after the hook.
const NO_RUNTIME: &str = "/nonexistent/deacon-test-docker";

struct UpRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_up(initialize_command: serde_json::Value, extra: &[&str]) -> UpRun {
    let temp = TempDir::new().unwrap();
    let dc = temp.path().join(".devcontainer");
    fs::create_dir_all(&dc).unwrap();
    fs::write(
        dc.join("devcontainer.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "image": "alpine:3.20",
            "initializeCommand": initialize_command,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        temp.path().join("secrets.env"),
        "MY_SECRET=topsecret_marker_1101\n",
    )
    .unwrap();
    let out = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(temp.path())
        .args(["--trust-workspace", "--docker-path", NO_RUNTIME, "up"])
        .arg("--workspace-folder")
        .arg(temp.path())
        .args(extra)
        .output()
        .unwrap();
    UpRun {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// stdout is exactly one JSON document, and it is returned.
fn single_json_document(stdout: &str) -> serde_json::Value {
    let mut docs = serde_json::Deserializer::from_str(stdout).into_iter::<serde_json::Value>();
    let doc = docs
        .next()
        .expect("stdout carries a document")
        .expect("stdout is JSON");
    assert!(docs.next().is_none(), "stdout has one document: {stdout}");
    doc
}

fn line_index(stderr: &str, line: &str) -> usize {
    stderr
        .lines()
        .position(|l| l == line)
        .unwrap_or_else(|| panic!("stderr lacks the line {line:?}:\n{stderr}"))
}

// The hooks print values the command text does not contain (`OUT-$((1+1))`
// prints `OUT-2`), so a line found anywhere is the command's output, not an
// echo of the command in an error message.

#[test]
fn string_form_output_streams_to_stderr_and_never_to_stdout() {
    let run = run_up(
        serde_json::json!("echo OUT-$((1+1)); echo ERR-$((2+1)) >&2"),
        &[],
    );
    let header = line_index(
        &run.stderr,
        "Running the initializeCommand from devcontainer.json...",
    );
    assert!(line_index(&run.stderr, "OUT-2") > header);
    assert!(line_index(&run.stderr, "ERR-3") > header);
    assert!(!run.stdout.contains("OUT-2") && !run.stdout.contains("ERR-3"));
    // `up` went on past the hook and stopped at the missing runtime.
    let doc = single_json_document(&run.stdout);
    assert_eq!(doc["outcome"], "error");
    assert!(doc["message"].as_str().unwrap().contains("Docker"), "{doc}");
}

#[test]
fn a_failing_string_form_keeps_its_error_and_shows_its_output() {
    let run = run_up(
        serde_json::json!("echo OUT-$((1+1)); echo ERR-$((2+1)) >&2; exit 3"),
        &[],
    );
    assert_eq!(run.code, Some(1));
    line_index(&run.stderr, "OUT-2");
    line_index(&run.stderr, "ERR-3");
    let doc = single_json_document(&run.stdout);
    assert_eq!(doc["outcome"], "error");
    assert_eq!(
        doc["message"],
        "Lifecycle error: Host lifecycle command failed in phase initialize with exit code 3: \
         echo OUT-$((1+1)); echo ERR-$((2+1)) >&2; exit 3"
    );
}

#[test]
fn a_failing_array_form_keeps_its_error_and_shows_its_output() {
    let run = run_up(
        serde_json::json!([
            "sh",
            "-c",
            "echo OUT-$((1+1)); echo ERR-$((2+1)) >&2; exit 4"
        ]),
        &[],
    );
    assert_eq!(run.code, Some(1));
    let header = line_index(
        &run.stderr,
        "Running the initializeCommand from devcontainer.json...",
    );
    assert!(line_index(&run.stderr, "OUT-2") > header);
    assert!(line_index(&run.stderr, "ERR-3") > header);
    let doc = single_json_document(&run.stdout);
    assert_eq!(
        doc["message"],
        "Lifecycle error: Host exec-style command failed in phase initialize with exit code 4: \
         sh -c echo OUT-$((1+1)); echo ERR-$((2+1)) >&2; exit 4"
    );
}

/// Each named entry's header and lines form one contiguous block, even though
/// the two entries run at the same time and their lines would otherwise
/// alternate (`a` prints between `b`'s lines, and the other way round).
#[test]
fn object_form_writes_each_entry_as_one_block_when_it_ends() {
    let run = run_up(
        serde_json::json!({
            "a": "echo A-$((0+1)); sleep 0.4; echo A-$((0+2)) >&2; sleep 0.4; echo A-$((0+3))",
            "b": "sleep 0.2; echo B-$((0+1)); sleep 0.4; echo B-$((0+2)); sleep 0.4; echo B-$((0+3)) >&2; exit 5",
        }),
        &[],
    );
    assert_eq!(run.code, Some(1));
    for (key, prefix) in [("a", "A"), ("b", "B")] {
        let header = line_index(
            &run.stderr,
            &format!("Running '{key}' from initializeCommand..."),
        );
        let mut block: Vec<&str> = run.stderr.lines().skip(header + 1).take(3).collect();
        // Lines from stdout and stderr may arrive in either order across the two
        // pipes; what matters is that the entry's three lines sit together.
        block.sort_unstable();
        let expected: Vec<String> = (1..=3).map(|i| format!("{prefix}-{i}")).collect();
        assert_eq!(
            block, expected,
            "entry {key} is not contiguous:\n{}",
            run.stderr
        );
    }
    assert!(!run.stdout.contains("A-1") && !run.stdout.contains("B-1"));
    let doc = single_json_document(&run.stdout);
    assert_eq!(
        doc["message"],
        "Lifecycle error: Parallel host commands failed in phase initialize: b (exit 5)"
    );
}

/// A `--secrets-file` value printed by the hook is masked, as it is for the
/// container-side hooks' streamed output.
#[test]
fn hook_output_is_redacted_in_both_forms() {
    for hook in [
        serde_json::json!("cat secrets.env"),
        serde_json::json!({ "show": "cat secrets.env" }),
    ] {
        let run = run_up(hook, &["--secrets-file", "secrets.env"]);
        assert!(
            !run.stderr.contains("topsecret_marker_1101"),
            "secret leaked:\n{}",
            run.stderr
        );
        line_index(&run.stderr, "MY_SECRET=********");
    }
}

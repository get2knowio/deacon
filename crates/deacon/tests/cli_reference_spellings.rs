//! The reference's yargs command-line conventions, through the real binary (#983).

use assert_cmd::Command;
use predicates::prelude::*;

/// A usage error exits 1, as a yargs failure does in the reference; clap's own code is 2.
#[test]
fn a_usage_error_exits_1() {
    Command::cargo_bin("deacon")
        .unwrap()
        .args(["up", "--not-an-option"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "unexpected argument '--not-an-option'",
        ));
}

/// `--help` and `--version` are not errors and keep exiting 0.
#[test]
fn help_and_version_still_exit_0() {
    Command::cargo_bin("deacon")
        .unwrap()
        .args(["up", "--help"])
        .assert()
        .success();
    Command::cargo_bin("deacon")
        .unwrap()
        .arg("--version")
        .assert()
        .success();
}

/// The camelCase spelling the reference's own test suite passes (`e2e.test.ts`,
/// `--skipFeatureAutoMapping`) reaches the command instead of failing the parse: the
/// missing configuration is what fails, with the reference's message.
#[test]
fn a_camel_case_option_reaches_the_command() {
    let workspace = tempfile::tempdir().unwrap();
    Command::cargo_bin("deacon")
        .unwrap()
        .args([
            "read-configuration",
            "--skipFeatureAutoMapping",
            "--workspaceFolder",
        ])
        .arg(workspace.path())
        .assert()
        .code(1)
        .stderr(predicate::str::contains("unexpected argument").not())
        .stderr(predicate::str::contains("not found"));
}

//! Every command that loads a configuration document runs the post-substitution
//! checks (`ConfigLoader::validate_substituted`), so each reports the same findings,
//! once each (#1116 follow-up). `down`, `outdated`, `features resolve-dependencies`
//! and `config substitute` used to load without them and said nothing about a literal
//! `onAutoForward` outside the enum, which `up`, `exec`, `read-configuration` and the
//! rest report.
//!
//! Hermetic: no configuration here names a Feature, and `down` is pointed at a
//! daemon socket that does not exist.

use std::path::Path;
use std::process::Output;

use assert_cmd::prelude::*;
use tempfile::TempDir;

/// What every finding about the fixture's `onAutoForward` names.
const FINDING: &str = "`portsAttributes.3000.onAutoForward`: \"bogus\" is not one of";

fn workspace() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".devcontainer")).unwrap();
    std::fs::write(
        dir.path().join(".devcontainer/devcontainer.json"),
        r#"{
            "image": "alpine:3.20",
            "forwardPorts": [3000],
            "portsAttributes": {"3000": {"onAutoForward": "bogus"}}
        }"#,
    )
    .unwrap();
    dir
}

fn run(strict: bool, args: &[&str], workspace: &Path) -> Output {
    let mut cmd = std::process::Command::cargo_bin("deacon").unwrap();
    cmd.env_remove("DEACON_STRICT")
        .env("DOCKER_HOST", "unix:///nonexistent/deacon-test.sock")
        .current_dir(workspace);
    if strict {
        cmd.arg("--strict");
    }
    cmd.args(args)
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap()
}

/// Default mode reports the finding exactly once and keeps going; `--strict` fails on
/// it, naming it.
fn assert_reports_the_finding(args: &[&str]) {
    let ws = workspace();
    let out = run(false, args, ws.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr.matches(FINDING).count(),
        1,
        "`{}` should warn once about onAutoForward; stderr:\n{stderr}",
        args.join(" ")
    );
    assert!(
        stderr.contains("kept as written"),
        "`{}` should keep the value in default mode; stderr:\n{stderr}",
        args.join(" ")
    );

    let out = run(true, args, ws.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "`--strict {}` should fail; stderr:\n{stderr}",
        args.join(" ")
    );
    assert!(
        stderr.contains(FINDING) && stderr.contains("strict mode is on"),
        "`--strict {}` should name the finding; stderr:\n{stderr}",
        args.join(" ")
    );
}

#[test]
fn down_reports_an_unknown_on_auto_forward() {
    assert_reports_the_finding(&["down"]);
}

#[test]
fn outdated_reports_an_unknown_on_auto_forward() {
    assert_reports_the_finding(&["outdated"]);
}

#[test]
fn features_resolve_dependencies_reports_an_unknown_on_auto_forward() {
    assert_reports_the_finding(&["features", "resolve-dependencies"]);
}

#[test]
fn config_substitute_reports_an_unknown_on_auto_forward() {
    assert_reports_the_finding(&["config", "substitute"]);
}

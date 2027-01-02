//! Every command that loads a configuration resolves its `extends` chain, as `up` and
//! `exec` do through the shared loader (#1120). `down` and `config substitute` used to
//! load the one document with `ConfigLoader::load_from_path`, so they never read a base
//! configuration: a mistake there went unreported, a missing base was not an error
//! where every other command fails on it, and `config substitute` printed a
//! configuration without the base's properties.
//!
//! Hermetic: no configuration here names a Feature, and `down` is pointed at a
//! daemon socket that does not exist.

use std::path::Path;
use std::process::Output;

use assert_cmd::prelude::*;
use tempfile::TempDir;

/// What every finding about the base's `onAutoForward` names.
const FINDING: &str = "`portsAttributes.3000.onAutoForward`: \"bogus\" is not one of";

/// A workspace whose configuration extends `./base.json`; `base` is written there
/// unless it is `None`.
fn workspace(base: Option<&str>) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join(".devcontainer");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("devcontainer.json"),
        r#"{ "extends": "./base.json", "forwardPorts": [3000] }"#,
    )
    .unwrap();
    if let Some(base) = base {
        std::fs::write(config_dir.join("base.json"), base).unwrap();
    }
    dir
}

fn down(strict: bool, workspace: &Path) -> Output {
    let mut cmd = std::process::Command::cargo_bin("deacon").unwrap();
    cmd.env_remove("DEACON_STRICT")
        .env("DOCKER_HOST", "unix:///nonexistent/deacon-test.sock")
        .current_dir(workspace);
    if strict {
        cmd.arg("--strict");
    }
    cmd.arg("down")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap()
}

/// A mistake in the BASE configuration is reported once by default and refused under
/// `--strict`, as it is for `up`: `down` reads the base.
#[test]
fn down_reads_the_base_configuration_of_an_extends_chain() {
    let ws = workspace(Some(
        r#"{ "image": "alpine:3.20",
             "portsAttributes": {"3000": {"onAutoForward": "bogus"}} }"#,
    ));
    let out = down(false, ws.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr.matches(FINDING).count(),
        1,
        "`down` should warn once about the base's onAutoForward; stderr:\n{stderr}"
    );

    let out = down(true, ws.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "`--strict down` should fail; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(FINDING) && stderr.contains("strict mode is on"),
        "`--strict down` should name the base's finding; stderr:\n{stderr}"
    );
}

/// A base configuration that does not exist fails `down`, as it fails `up`.
#[test]
fn down_fails_on_a_missing_base_configuration() {
    let ws = workspace(None);
    for strict in [false, true] {
        let out = down(strict, ws.path());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "strict={strict}: `down` should fail on a missing base; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("base.json"),
            "strict={strict}: `down` should name the missing base; stderr:\n{stderr}"
        );
    }
}

/// `config substitute` prints the configuration with its base merged in.
#[test]
fn config_substitute_merges_the_base_configuration() {
    let ws = workspace(Some(r#"{ "image": "alpine:3.20", "remoteUser": "node" }"#));
    let out = std::process::Command::cargo_bin("deacon")
        .unwrap()
        .env_remove("DEACON_STRICT")
        .current_dir(ws.path())
        .args([
            "config",
            "substitute",
            "--output-format",
            "json",
            "--workspace-folder",
        ])
        .arg(ws.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr:\n{stderr}");
    let document: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let configuration = &document["configuration"];
    assert_eq!(configuration["image"], "alpine:3.20", "{document}");
    assert_eq!(configuration["remoteUser"], "node", "{document}");
    assert_eq!(
        configuration["forwardPorts"],
        serde_json::json!([3000]),
        "{document}"
    );
}

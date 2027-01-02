//! `exec` runs as, and with the environment of, a `devcontainer.metadata` label whose
//! configuration entry holds values that do not type (#1120).
//!
//! The reference merges the label's entries without typing them
//! (`src/spec-node/imageMetadata.ts`, `mergeConfiguration`, 0.93.0): the configuration's
//! `"remoteUser": 7` wins over the image's `"vscode"` (`reversed.find(entry =>
//! entry.remoteUser)`), and `createContainerProperties` passes it to `docker exec -u`,
//! which Node's `spawn` stringifies to `7`. A `"remoteEnv": "ab"` is
//! `Object.assign`ed over the image's names, so it spreads to `0=a` and `1=b`. deacon
//! used to run with no user from the merge and without those names.
//!
//! Hermetic: `docker` is a shell script that answers `inspect` with a fixed document
//! and records every invocation. Unix-only (a shell script).
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use assert_cmd::prelude::*;

const INSPECT: &str = r#"[{"Id":"abc123","Name":"/x","Created":"2026-01-01T00:00:00Z","Image":"sha256:1","Config":{"Image":"img","User":"","Env":["PATH=/usr/bin"],"Labels":{"devcontainer.metadata":"[{\"remoteUser\":\"vscode\",\"remoteEnv\":{\"IMAGE\":\"1\"}},{\"remoteUser\":7,\"remoteEnv\":\"ab\"}]"}},"State":{"Status":"running","Running":true,"StartedAt":"2026-01-01T00:00:00Z"},"Mounts":[]}]"#;

fn fake_docker(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("docker");
    let log = dir.join("log");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$1\" in\n  inspect) cat <<'J'\n{INSPECT}\nJ\n  ;;\n  *) exit 0 ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn exec_uses_a_winning_set_aside_remote_user_and_spreads_a_string_remote_env() {
    let dir = tempfile::tempdir().unwrap();
    let docker = fake_docker(dir.path());
    let out = std::process::Command::cargo_bin("deacon")
        .unwrap()
        .env_remove("DEACON_STRICT")
        .current_dir(dir.path())
        .arg("--docker-path")
        .arg(&docker)
        .args(["exec", "--container-id", "abc123", "--", "true"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr:\n{stderr}");
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    let command = log
        .lines()
        .rev()
        .find(|line| line.starts_with("exec ") && line.ends_with(" abc123 true"))
        .unwrap_or_else(|| panic!("no exec of the user's command; log:\n{log}"));
    let words: Vec<&str> = command.split(' ').collect();
    assert!(
        words.windows(2).any(|pair| pair == ["-u", "7"]),
        "`exec` should run as `7`: {command}"
    );
    for pair in ["IMAGE=1", "0=a", "1=b"] {
        assert!(
            words.windows(2).any(|w| w == ["-e", pair]),
            "`exec` should pass `-e {pair}`: {command}"
        );
    }
}

//! Engine calls of `up` on its CREATE path, with no daemon.
//!
//! `up` looks for the workspace's container by its id labels, `devcontainer.local_folder`
//! and `devcontainer.config_file`, once, before building anything. When that finds nothing,
//! it creates. It used to list containers twice more on the way: by
//! `devcontainer.configHash` right before `create`, and by `devcontainer.local_folder`
//! again after it, for the superseded-container sweep. Both were guards for containers
//! an older deacon made, and on the create path both are gone, as in the reference
//! (`singleContainer.ts`: one id-label lookup, then `docker run`). This pins that a cold
//! `up` lists containers exactly ONCE, and that nothing lists them after the `create`.
//!
//! The runtime is a recording shim reached through `--docker-path`, with `PATH` holding
//! nothing else, so no real engine can answer. It cannot run a container, so `up` may
//! fail in a lifecycle step AFTER the create; the assertions are on the calls, not on the
//! exit status. `up_warm_engine_calls` pins the same budget against a real daemon.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

const CONTAINER_ID: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

/// A runtime that logs each argv (one line per call, an argument's own line breaks folded to
/// spaces — the keep-alive script `create` carries is several lines) to `$SHIM_LOG` and answers the
/// handful of questions a cold `up` asks: no container exists, the image is a plain
/// alpine, and the container it creates is running.
fn write_shim(path: &Path) {
    let script = format!(
        r#"#!/bin/sh
(set -f; IFS='
'; set -- $*; IFS=' '; printf '%s\n' "$*") >> "$SHIM_LOG"
case "$1 $2" in
  "image inspect")
    echo '[{{"Id":"sha256:shimimage","Config":{{"User":"","Env":["PATH=/usr/bin:/bin"],"Labels":{{}}}},"Architecture":"amd64","Os":"linux"}}]'
    exit 0 ;;
  "inspect --format")
    echo 'sha256:shimimage'
    exit 0 ;;
esac
case "$1" in
  -v|--version) echo 'Docker version 99.0.0, build shim' ;;
  version) echo '{{"Client":{{"Version":"99.0.0"}},"Server":{{"Version":"99.0.0","Os":"linux","Arch":"amd64"}}}}' ;;
  info) echo '{{}}' ;;
  ps) ;;
  create) echo '{CONTAINER_ID}' ;;
  inspect)
    echo '[{{"Id":"{CONTAINER_ID}","Name":"/shim","Image":"sha256:shimimage","State":{{"Status":"running","Running":true,"StartedAt":"2026-01-01T00:00:00Z"}},"Config":{{"Image":"alpine:3.20","User":"","Env":["PATH=/usr/bin:/bin"],"Labels":{{}}}},"Mounts":[],"NetworkSettings":{{"Ports":{{}}}}}}]' ;;
esac
exit 0
"#
    );
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Host {
    _root: TempDir,
    workspace: PathBuf,
    shim: PathBuf,
    empty_path: PathBuf,
    log: PathBuf,
}

impl Host {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let workspace = root.path().join("ws");
        fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
        fs::write(
            workspace.join(".devcontainer/devcontainer.json"),
            r#"{ "image": "alpine:3.20" }"#,
        )
        .unwrap();
        let empty_path = root.path().join("path");
        fs::create_dir_all(&empty_path).unwrap();
        let shim = root.path().join("docker-shim");
        write_shim(&shim);
        let log = root.path().join("calls.log");
        Self {
            _root: root,
            workspace,
            shim,
            empty_path,
            log,
        }
    }

    /// Run `up` with `flags`, returning each recorded call's verb and full argv.
    fn up(&self, flags: &[&str]) -> Vec<(String, String)> {
        let _ = fs::remove_file(&self.log);
        Command::cargo_bin("deacon")
            .unwrap()
            .arg("--docker-path")
            .arg(&self.shim)
            .arg("up")
            .arg("--workspace-folder")
            .arg(&self.workspace)
            .args(flags)
            .env(
                "PATH",
                format!("{}:/nonexistent", self.empty_path.display()),
            )
            // Host-side lifecycle markers and the env-probe cache live under these; keep
            // them inside the test's own directory so nothing a previous run left decides
            // what this one does.
            .env("HOME", self.workspace.parent().unwrap())
            .env(
                "XDG_CACHE_HOME",
                self.workspace.parent().unwrap().join("cache"),
            )
            .env_remove("DEACON_CONTAINER_RUNTIME")
            .env_remove("DEACON_STRICT")
            .env("DEACON_LOG", "warn")
            .env("SHIM_LOG", &self.log)
            .output()
            .unwrap();
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let verb = line.split_whitespace().next().unwrap_or_default();
                (verb.to_string(), line.to_string())
            })
            .collect()
    }
}

/// The calls a cold `up` makes up to and including the first in-container exec, without
/// the two that depend on the host rather than on this change: the GPU probe (`info`),
/// and the `events` subscription, which runs concurrently with `start` and so lands in
/// the log in either order.
fn pinned_prefix(calls: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (verb, _) in calls {
        if verb == "info" || verb == "events" {
            continue;
        }
        out.push(verb.clone());
        if verb == "exec" {
            break;
        }
    }
    out
}

/// Every listing filters by the workspace's id label, none by `configHash`, and none
/// follows the `create`.
fn assert_no_legacy_listing(calls: &[(String, String)], what: &str) -> usize {
    let ps: Vec<&String> = calls
        .iter()
        .filter(|(verb, _)| verb == "ps")
        .map(|(_, argv)| argv)
        .collect();
    for argv in &ps {
        assert!(
            argv.contains("label=devcontainer.local_folder=") && !argv.contains("configHash"),
            "{what}: a listing that is not by the workspace's id label: {argv}"
        );
    }
    let create = calls
        .iter()
        .position(|(verb, _)| verb == "create")
        .unwrap_or_else(|| panic!("{what}: `up` never reached `create`: {calls:#?}"));
    let after: Vec<&String> = calls[create..]
        .iter()
        .filter(|(verb, _)| verb == "ps")
        .map(|(_, argv)| argv)
        .collect();
    assert!(
        after.is_empty(),
        "{what}: nothing lists containers after the create (no superseded-container sweep \
         on the create path): {after:#?}"
    );
    ps.len()
}

#[test]
fn cold_up_lists_containers_once_and_never_after_the_create() {
    let host = Host::new();
    let calls = host.up(&[]);
    assert_eq!(
        assert_no_legacy_listing(&calls, "cold `up`"),
        1,
        "a cold `up` lists containers once, by id label: {calls:#?}"
    );
    assert_eq!(
        pinned_prefix(&calls),
        [
            "-v",      // runtime version check
            "version", // daemon version
            "ps",      // the workspace's containers, by id label: none
            // The image, once: its metadata merge, the devcontainer.metadata label, and
            // its user and platform all read the same inspect.
            "image",  // the one image inspect
            "create", // no `ps --filter configHash` before it any more
            "start",
            "inspect", // running after the start, and everything read from an inspect
            "exec",    // /etc patches: no supersede `ps` before it any more
        ],
        "cold `up` engine calls changed: {calls:#?}"
    );
}

/// The running check's inspect is the only one a cold `up` takes. The image id
/// (`inspect --format {{.Image}}`), `Config.Env` for `/etc/environment` (#965) and
/// `Config.User` for the result document's `remoteUser` are all read from it: the
/// container is not started again in between, so a second inspect could only repeat it.
#[test]
fn cold_up_inspects_the_container_once() {
    let host = Host::new();
    let calls = host.up(&[]);
    let inspects: Vec<&String> = calls
        .iter()
        .filter(|(verb, _)| verb == "inspect")
        .map(|(_, argv)| argv)
        .collect();
    assert_eq!(
        inspects.len(),
        1,
        "a cold `up` inspects the container once, after the start: {calls:#?}"
    );
    assert!(
        !inspects[0].contains("--format"),
        "the one inspect is the full document, not a `--format` query: {}",
        inspects[0]
    );
}

/// `--remove-existing-container` removes what the id-label lookup found and then
/// creates. The create no longer lists by `configHash` to remove a second time. (Its
/// second listing by id label is the port-forwarder reap, which releases the replaced
/// container's host ports before the new one allocates.)
#[test]
fn remove_existing_container_does_not_list_by_config_hash() {
    let host = Host::new();
    let calls = host.up(&["--remove-existing-container"]);
    assert_eq!(
        assert_no_legacy_listing(&calls, "`up --remove-existing-container`"),
        2,
        "the id-label lookup and the forwarder reap: {calls:#?}"
    );
}

/// The `--name` a recorded `create` passed.
fn created_name(calls: &[(String, String)], what: &str) -> String {
    let (_, argv) = calls
        .iter()
        .find(|(verb, _)| verb == "create")
        .unwrap_or_else(|| panic!("{what}: `up` never reached `create`: {calls:#?}"));
    let mut words = argv.split_whitespace();
    words
        .by_ref()
        .find(|w| *w == "--name")
        .unwrap_or_else(|| panic!("{what}: `create` without `--name`: {argv}"));
    words
        .next()
        .unwrap_or_else(|| panic!("{what}: `--name` without a value: {argv}"))
        .to_string()
}

/// Two documents with identical content in one workspace are two identities to the
/// id-label lookup (`devcontainer.config_file` differs), and the reference gives each its
/// own container. Their content hashes are equal, so a name derived from
/// `workspaceHash` + `configHash` made the second `create` fail with a name conflict.
/// The name now follows the id labels: two documents, two names.
#[test]
fn identical_documents_create_under_distinct_names() {
    let host = Host::new();
    let doc = r#"{ "image": "alpine:3.20" }"#;
    for sub in ["a", "b"] {
        let dir = host.workspace.join(".devcontainer").join(sub);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("devcontainer.json"), doc).unwrap();
    }
    let a = host.workspace.join(".devcontainer/a/devcontainer.json");
    let b = host.workspace.join(".devcontainer/b/devcontainer.json");
    let name_a = created_name(&host.up(&["--config", a.to_str().unwrap()]), "document a");
    let name_b = created_name(&host.up(&["--config", b.to_str().unwrap()]), "document b");
    assert!(name_a.starts_with("deacon-"), "{name_a}");
    assert_ne!(
        name_a, name_b,
        "identical documents at two paths must not compete for one container name"
    );
    // The same document names the same container every time (nothing else changed).
    let again = created_name(
        &host.up(&["--config", a.to_str().unwrap()]),
        "document a again",
    );
    assert_eq!(name_a, again);
}

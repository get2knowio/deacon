//! A RELATIVE `--config` must build exactly like its absolute spelling (#847).
//!
//! `deacon build --workspace-folder rel --config rel/.devcontainer/sub/devcontainer.json`
//! failed with `unable to prepare context: path "rel/.devcontainer/sub/." not found`.
//! The config path was kept as typed, so the build context derived from it (the
//! config's own directory) was relative to the directory deacon was STARTED in —
//! and `docker buildx build` is run from the workspace folder, where that relative
//! path names nothing.
//!
//! This guard needs no daemon. A runtime shim records the directory each invocation
//! ran in and its argv; the assertion resolves the build's context argument the way
//! the runtime itself would — against the shim's own working directory — and
//! requires it to be the config's directory. The deacon process is started from a
//! directory that is NOT the workspace, which is the only arrangement that exposes
//! the defect.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

/// Records `<cwd>\t<argv>` per invocation, answers the probes, exits 0.
const SHIM: &str = r#"#!/bin/sh
printf '%s\t%s\n' "$(pwd)" "$*" >> "$SHIM_LOG"
case "$*" in
  "version --format {{.Server.Os}}/{{.Server.Arch}}"|"info --format {{.Host.OS}}/{{.Host.Arch}}")
    echo 'linux/amd64'; exit 0 ;;
  # The Dockerfile's base: present, so the pre-build inspect deacon makes, as the
  # reference does, finds it (#929). Any other image is absent.
  "image inspect "*alpine:*)
    echo '[{"Id":"sha256:base","Config":{"Env":[]}}]'; exit 0 ;;
esac
case "$1 $2" in
  "image inspect"*) echo '[]' ;;
esac
case "$1" in
  -v|--version) echo "Docker version 99.0.0, build shim" ;;
  version)      echo '{"Client":{"Version":"99.0.0"},"Server":{"Version":"99.0.0"}}' ;;
  inspect)      echo '[]' ;;
esac
exit 0
"#;

fn write_shim(dir: &Path) -> PathBuf {
    let shim = dir.join("runtime-shim");
    fs::write(&shim, SHIM).unwrap();
    let mut perms = fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shim, perms).unwrap();
    shim
}

/// The issue's layout: `<root>/rel/.devcontainer/sub/{devcontainer.json,Dockerfile}`.
fn write_layout(root: &Path) -> PathBuf {
    let sub = root.join("rel/.devcontainer/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
    fs::write(
        sub.join("devcontainer.json"),
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
    )
    .unwrap();
    sub
}

/// Run `deacon build` from `root` with relative paths and return the build
/// invocation's `(cwd, argv)`.
fn build_invocation(root: &Path, bin: &Path) -> (PathBuf, String) {
    let shim = write_shim(bin);
    let log = bin.join("invocations.log");

    // Exit status is not asserted: the shim cannot produce an image. What is under
    // test is the context the runtime was handed and where it was run.
    let _ = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root)
        .args(["build", "--workspace-folder", "rel"])
        .args(["--config", "rel/.devcontainer/sub/devcontainer.json"])
        .args(["--docker-path", shim.to_str().unwrap()])
        .env("SHIM_LOG", &log)
        .assert();

    let recorded = fs::read_to_string(&log).unwrap_or_default();
    let line = recorded
        .lines()
        .find(|l| {
            let argv = l.split_once('\t').map(|(_, a)| a).unwrap_or("");
            argv.starts_with("buildx build") || argv.starts_with("build ")
        })
        .unwrap_or_else(|| panic!("no build invocation reached the runtime:\n{recorded}"));
    let (cwd, argv) = line.split_once('\t').unwrap();
    (PathBuf::from(cwd), argv.to_string())
}

#[test]
fn relative_config_build_context_resolves_from_the_runtimes_working_directory() {
    let root = TempDir::new().unwrap();
    let bin = TempDir::new().unwrap();
    let sub = write_layout(root.path());

    let (cwd, argv) = build_invocation(root.path(), bin.path());

    // The context is the build's last argument.
    let context = argv.rsplit(' ').next().unwrap();
    let resolved = cwd.join(context);
    assert!(
        resolved.is_dir(),
        "the build context `{context}` names nothing from the directory the runtime \
         ran in ({}); a relative --config leaked a relative context (#847)\nargv: {argv}",
        cwd.display()
    );
    assert_eq!(
        fs::canonicalize(&resolved).unwrap(),
        fs::canonicalize(&sub).unwrap(),
        "the build context must be the config's directory\nargv: {argv}"
    );
}

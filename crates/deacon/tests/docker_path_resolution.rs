//! Which binary a relative `--docker-path` / `--docker-compose-path` runs, and how
//! Compose is selected (#951).
//!
//! A relative `--docker-path` used to run a DIFFERENT binary per call: the calls
//! deacon spawns itself resolved it against the cwd, while `buildx build` and every
//! `docker compose` call — spawned with `current_dir(workspace)` — resolved it
//! against the workspace folder. Both paths are now made absolute once, against the
//! directory deacon was RUN from. That is a deliberate difference from the reference,
//! which resolves them against the workspace folder: a repository must not be able
//! to supply the program that runs on the user's machine.
//!
//! Compose is selected as the reference selects it: `<docker> compose version
//! --short`, and when that fails, `--docker-compose-path` with no `compose`
//! subcommand.
//!
//! Every test runs deacon from a parent directory `P` against `--workspace-folder
//! ws`, with a logging shim at BOTH `P/bin/docker` and `P/ws/bin/docker`, and
//! asserts on the recorded invocations, never on deacon's exit status: the shims
//! answer the probes and refuse the build, so no daemon is needed.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use assert_cmd::Command;
use tempfile::TempDir;

/// A stand-in docker: records `<tag> <argv>` in `$SHIM_LOG`, answers the probes
/// deacon makes before it builds, and refuses everything else. `compose version
/// --short` succeeds unless `$SHIM_NO_COMPOSE_PLUGIN` is set, which is how an
/// engine without the Compose plugin answers.
fn docker_shim(tag: &str) -> String {
    format!(
        r#"#!/bin/sh
printf '%s %s\n' '{tag}' "$*" >> "$SHIM_LOG"
case "$1" in
  -v|--version) echo "Docker version 99.0.0, build shim"; exit 0 ;;
  buildx) if [ "$2" = version ]; then echo "github.com/docker/buildx v0.17.0 shim"; exit 0; fi ;;
  version) echo "linux/amd64"; exit 0 ;;
  image|inspect)
    echo '[{{"Id":"sha256:0000","Os":"linux","Architecture":"amd64","Config":{{"User":"","Labels":null,"Env":[]}}}}]'
    exit 0 ;;
  compose)
    if [ -z "$SHIM_NO_COMPOSE_PLUGIN" ] && [ "$2 $3" = "version --short" ]; then
      echo 2.29.0; exit 0
    fi ;;
esac
echo "shim {tag}: refusing $*" >&2
exit 1
"#
    )
}

/// A stand-in standalone `docker-compose`: answers `version --short`, refuses the rest.
fn compose_shim(tag: &str) -> String {
    format!(
        r#"#!/bin/sh
printf '%s %s\n' '{tag}' "$*" >> "$SHIM_LOG"
if [ "$1 $2" = "version --short" ]; then echo 1.29.2; exit 0; fi
echo "shim {tag}: refusing $*" >&2
exit 1
"#
    )
}

fn write_executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

enum Shape {
    Compose,
    Dockerfile,
}

/// `P/` with `P/bin/{docker,compose}` and `P/ws/bin/{docker,compose}` (tagged
/// `cwd-*` and `ws-*`), and `P/ws/.devcontainer` holding a configuration of `shape`.
fn layout(shape: Shape) -> TempDir {
    let parent = TempDir::new().unwrap();
    let p = parent.path();
    write_executable(&p.join("bin/docker"), &docker_shim("cwd-docker"));
    write_executable(&p.join("bin/compose"), &compose_shim("cwd-compose"));
    write_executable(&p.join("ws/bin/docker"), &docker_shim("ws-docker"));
    write_executable(&p.join("ws/bin/compose"), &compose_shim("ws-compose"));
    let dc = p.join("ws/.devcontainer");
    fs::create_dir_all(&dc).unwrap();
    match shape {
        Shape::Compose => {
            fs::write(
                dc.join("devcontainer.json"),
                r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app" }"#,
            )
            .unwrap();
            fs::write(
                dc.join("docker-compose.yml"),
                "services:\n  app:\n    image: alpine:3.19\n",
            )
            .unwrap();
        }
        Shape::Dockerfile => {
            fs::write(
                dc.join("devcontainer.json"),
                r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
            )
            .unwrap();
            fs::write(dc.join("Dockerfile"), "FROM alpine:3.19\n").unwrap();
        }
    }
    parent
}

/// Run `deacon build` from `parent` and return the recorded invocations.
fn build_from(parent: &Path, docker_path: &str, extra: &[&str], no_plugin: bool) -> Vec<String> {
    let log = parent.join("invocations.log");
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(parent)
        .env("SHIM_LOG", &log)
        .env_remove("DEACON_DOCKER_PATH")
        .env_remove("DEACON_DOCKER_COMPOSE_PATH")
        .env_remove("DEACON_CONTAINER_RUNTIME")
        .env("DEACON_NO_PROMPT", "1")
        .args([
            "build",
            "--workspace-folder",
            "ws",
            "--docker-path",
            docker_path,
        ])
        .args(extra);
    if no_plugin {
        cmd.env("SHIM_NO_COMPOSE_PLUGIN", "1");
    } else {
        cmd.env_remove("SHIM_NO_COMPOSE_PLUGIN");
    }
    let output = cmd.output().unwrap();
    let calls: Vec<String> = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    assert!(
        !calls.is_empty(),
        "no shim ran; stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    calls
}

fn assert_all_from(calls: &[String], tag: &str) {
    let strays: Vec<&String> = calls
        .iter()
        .filter(|c| !c.starts_with(&format!("{tag} ")))
        .collect();
    assert!(
        strays.is_empty(),
        "every call must run `{tag}`; these did not: {strays:#?}\nall calls: {calls:#?}"
    );
}

/// The Compose calls — formerly spawned in the workspace folder and so run by
/// `ws/bin/docker` — run the same binary as every other call: the one beside the
/// user. `bin/docker` (no `./`) is a path too, and behaves the same.
#[test]
fn a_relative_docker_path_runs_the_cwd_binary_for_every_compose_build_call() {
    for docker_path in ["./bin/docker", "bin/docker"] {
        let parent = layout(Shape::Compose);
        let calls = build_from(parent.path(), docker_path, &[], false);
        assert_all_from(&calls, "cwd-docker");
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("cwd-docker compose -f ")),
            "a Compose call must have run: {calls:#?}"
        );
    }
}

/// `buildx build` — formerly spawned in the workspace folder — runs the cwd binary too.
#[test]
fn a_relative_docker_path_runs_the_cwd_binary_for_the_dockerfile_build() {
    let parent = layout(Shape::Dockerfile);
    let calls = build_from(parent.path(), "./bin/docker", &[], false);
    assert_all_from(&calls, "cwd-docker");
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("cwd-docker buildx build ")),
        "the build must have run: {calls:#?}"
    );
}

/// The reference's selection: the plugin is asked first and, when present, used
/// with `compose`; `--docker-compose-path` is never run.
#[test]
fn compose_runs_as_the_docker_plugin_when_it_answers() {
    let parent = layout(Shape::Compose);
    let calls = build_from(
        parent.path(),
        "./bin/docker",
        &["--docker-compose-path", "./bin/compose"],
        false,
    );
    let probe = calls
        .iter()
        .position(|c| c == "cwd-docker compose version --short")
        .unwrap_or_else(|| panic!("the plugin must be probed: {calls:#?}"));
    let first_compose_call = calls
        .iter()
        .position(|c| c.starts_with("cwd-docker compose -f "))
        .unwrap_or_else(|| panic!("Compose must run through the plugin: {calls:#?}"));
    assert!(probe < first_compose_call, "{calls:#?}");
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "cwd-docker compose version --short")
            .count(),
        1,
        "the plugin is probed once per run: {calls:#?}"
    );
    assert_all_from(&calls, "cwd-docker");
}

/// Without the plugin, `--docker-compose-path` runs every Compose call with no
/// `compose` subcommand — and, being relative, it is the one beside the user too.
#[test]
fn compose_falls_back_to_docker_compose_path_without_the_plugin() {
    let parent = layout(Shape::Compose);
    let calls = build_from(
        parent.path(),
        "./bin/docker",
        &["--docker-compose-path", "./bin/compose"],
        true,
    );
    let probe = calls
        .iter()
        .position(|c| c == "cwd-docker compose version --short")
        .unwrap_or_else(|| panic!("the plugin must be probed first: {calls:#?}"));
    let fallback = calls
        .iter()
        .position(|c| c == "cwd-compose version --short")
        .unwrap_or_else(|| panic!("the fallback must be asked its version: {calls:#?}"));
    assert!(probe < fallback, "{calls:#?}");
    assert!(
        calls.iter().any(|c| c.starts_with("cwd-compose -f ")),
        "Compose's own calls must run the fallback, without `compose`: {calls:#?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("cwd-docker compose -f ")),
        "no Compose call may go to the absent plugin: {calls:#?}"
    );
    assert!(
        !calls.iter().any(|c| c.starts_with("ws-")),
        "nothing from the workspace may run: {calls:#?}"
    );
}

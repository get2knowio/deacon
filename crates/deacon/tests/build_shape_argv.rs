//! What `deacon build` hands the builder for the configuration shapes the
//! reference decides differently from deacon's old behaviour (#1033, #1034,
//! #1035, #1037, #949, #973).
//!
//! Every assertion is on the argv a runtime shim recorded (or on stderr), never
//! on deacon's exit status: the shim produces no image, so a build fails
//! downstream. No daemon, no network.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

/// Appends each invocation's argv to `$SHIM_LOG`, answers the probes `build`
/// makes plausibly enough to proceed, and exits 0 without building anything.
const SHIM: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$SHIM_LOG"
case "$*" in
  "version --format {{.Server.Os}}/{{.Server.Arch}}"|"info --format {{.Host.OS}}/{{.Host.Arch}}")
    echo 'linux/amd64'; exit 0 ;;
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

struct Run {
    /// Every recorded invocation that is a build.
    builds: Vec<String>,
    stderr: String,
}

fn write_shim(dir: &Path) -> PathBuf {
    let shim = dir.join("runtime-shim");
    fs::write(&shim, SHIM).unwrap();
    let mut perms = fs::metadata(&shim).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shim, perms).unwrap();
    shim
}

/// A workspace whose `.devcontainer/` holds `config` and a Dockerfile that does
/// NOT use the `image` the configurations below name, so the `-f` path tells the
/// two shapes apart.
fn workspace(config: &str) -> TempDir {
    let ws = TempDir::new().unwrap();
    let dc = ws.path().join(".devcontainer");
    fs::create_dir_all(&dc).unwrap();
    fs::write(dc.join("devcontainer.json"), config).unwrap();
    fs::write(dc.join("Dockerfile"), "FROM alpine:3.20\nRUN true\n").unwrap();
    let feat = dc.join("myfeat");
    fs::create_dir_all(&feat).unwrap();
    fs::write(
        feat.join("devcontainer-feature.json"),
        r#"{ "id": "myfeat", "version": "1.0.0" }"#,
    )
    .unwrap();
    fs::write(feat.join("install.sh"), "#!/bin/sh\ntouch /myfeat-marker\n").unwrap();
    ws
}

fn run_build(ws: &TempDir, extra: &[&str], strict: bool) -> Run {
    let bin = TempDir::new().unwrap();
    let shim = write_shim(bin.path());
    let log = bin.path().join("invocations.log");
    let data = TempDir::new().unwrap();
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.arg("build")
        .arg("--workspace-folder")
        .arg(ws.path())
        .args(["--docker-path", shim.to_str().unwrap()])
        .arg("--user-data-folder")
        .arg(data.path())
        .args(extra)
        .env("SHIM_LOG", &log)
        .env_remove("DEACON_STRICT");
    if strict {
        cmd.env("DEACON_STRICT", "1");
    }
    let output = cmd.output().unwrap();
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    Run {
        builds: recorded
            .lines()
            .filter(|l| l.starts_with("buildx build") || l.starts_with("build "))
            .map(str::to_string)
            .collect(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn the_build(run: &Run) -> &str {
    assert_eq!(
        run.builds.len(),
        1,
        "expected exactly one build invocation; stderr:\n{}\nbuilds: {:?}",
        run.stderr,
        run.builds
    );
    &run.builds[0]
}

/// #1033 / #1034: a Dockerfile beside `image` is a Dockerfile configuration
/// (`isDockerFileConfig`): the build runs the Dockerfile, with one warning.
/// Strict mode refuses before anything is built (schema root `oneOf`).
#[test]
fn image_beside_a_dockerfile_builds_the_dockerfile() {
    for (config, key) in [
        (
            r#"{ "image": "alpine:3.19", "dockerFile": "Dockerfile" }"#,
            "dockerFile",
        ),
        (
            r#"{ "image": "alpine:3.19", "build": { "dockerfile": "Dockerfile" } }"#,
            "build.dockerfile",
        ),
    ] {
        let ws = workspace(config);
        let run = run_build(&ws, &[], false);
        let build = the_build(&run);
        assert!(
            build.contains(".devcontainer/Dockerfile"),
            "{key}: the build did not run the configuration's Dockerfile: {build}"
        );
        assert!(
            run.stderr
                .contains(&format!("`image` and `{key}` are both set")),
            "{key}: no warning naming both properties:\n{}",
            run.stderr
        );

        let strict = run_build(&ws, &[], true);
        assert!(strict.builds.is_empty(), "{key}: strict mode built anyway");
        assert!(
            strict.stderr.contains("rejected because strict mode is on"),
            "{key}:\n{}",
            strict.stderr
        );
    }
}

/// #1037: `build.options` `null` / `""` contribute nothing to the build, as the
/// reference's `userArgs` spread does; strict mode refuses them.
#[test]
fn null_or_empty_build_options_build_with_no_options() {
    for options in ["null", "\"\""] {
        let ws = workspace(&format!(
            r#"{{ "build": {{ "dockerfile": "Dockerfile", "options": {options} }} }}"#
        ));
        let run = run_build(&ws, &[], false);
        the_build(&run);
        assert!(
            run.stderr.contains("`build.options` is"),
            "{options}: no warning:\n{}",
            run.stderr
        );
        let strict = run_build(&ws, &[], true);
        assert!(
            strict.builds.is_empty(),
            "{options}: strict mode built anyway"
        );
    }
}

/// #949: `--no-cache` adds `--pull` and drops every `--cache-from`; without it,
/// the CLI's `--cache-from`s come first and `build.cacheFrom` follows.
#[test]
fn no_cache_pulls_and_cache_from_includes_the_configuration() {
    let ws =
        workspace(r#"{ "build": { "dockerfile": "Dockerfile", "cacheFrom": "alpine:3.20" } }"#);

    let run = run_build(&ws, &["--no-cache", "--cache-from", "alpine:3.19"], false);
    let build = the_build(&run);
    assert!(build.contains("--no-cache --pull"), "{build}");
    assert!(!build.contains("--cache-from"), "{build}");

    let run = run_build(&ws, &["--cache-from", "alpine:3.19"], false);
    let build = the_build(&run);
    assert!(
        build.contains("--cache-from alpine:3.19 --cache-from alpine:3.20"),
        "{build}"
    );
    assert!(!build.contains("--pull"), "{build}");

    let ws =
        workspace(r#"{ "build": { "dockerfile": "Dockerfile", "cacheFrom": ["a:1", "b:2"] } }"#);
    let run = run_build(&ws, &[], false);
    let build = the_build(&run);
    assert!(
        build.contains("--cache-from a:1 --cache-from b:2"),
        "{build}"
    );
}

/// #973: `build` creates no container, so it does not evaluate
/// `hostRequirements.gpu` and prints no unmet-GPU warning.
#[test]
fn a_required_gpu_is_not_evaluated_by_build() {
    let ws = workspace(
        r#"{ "build": { "dockerfile": "Dockerfile" }, "hostRequirements": { "gpu": true } }"#,
    );
    let run = run_build(&ws, &[], false);
    the_build(&run);
    assert!(
        !run.stderr.contains("GPU:"),
        "build evaluated the GPU:\n{}",
        run.stderr
    );
}

/// #1035: an `overrideFeatureInstallOrder` entry naming no Feature in the set is
/// ignored with a warning, as the reference does; strict mode keeps the refusal
/// the spec allows (`devcontainer-features.md:353`).
#[test]
fn an_override_entry_outside_the_feature_set_is_ignored() {
    let ws = workspace(
        r#"{
            "build": { "dockerfile": "Dockerfile" },
            "features": { "./myfeat": {} },
            "overrideFeatureInstallOrder": ["./notthere"]
        }"#,
    );
    let run = run_build(&ws, &[], false);
    the_build(&run);
    assert!(
        run.stderr
            .contains("'./notthere' in overrideFeatureInstallOrder"),
        "no warning naming the entry:\n{}",
        run.stderr
    );

    let strict = run_build(&ws, &[], true);
    assert!(strict.builds.is_empty(), "strict mode built anyway");
    assert!(
        strict.stderr.contains("rejected because strict mode is on"),
        "{}",
        strict.stderr
    );
}

fn run_up(ws: &TempDir, extra: &[&str]) -> Run {
    let bin = TempDir::new().unwrap();
    let shim = write_shim(bin.path());
    let log = bin.path().join("invocations.log");
    let data = TempDir::new().unwrap();
    let output = Command::cargo_bin("deacon")
        .unwrap()
        .arg("up")
        .arg("--workspace-folder")
        .arg(ws.path())
        .args(["--docker-path", shim.to_str().unwrap()])
        .arg("--user-data-folder")
        .arg(data.path())
        .args(extra)
        .env("SHIM_LOG", &log)
        .env("DEACON_NO_PROMPT", "1")
        .env_remove("DEACON_STRICT")
        .output()
        .unwrap();
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    Run {
        builds: recorded
            .lines()
            .filter(|l| l.starts_with("buildx build") || l.starts_with("build "))
            .map(str::to_string)
            .collect(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// `up` decides the configuration type the same way (#1034) and passes the same
/// cache flags (#949).
#[test]
fn up_builds_the_dockerfile_beside_an_image_with_the_reference_cache_flags() {
    let ws = workspace(
        r#"{ "image": "alpine:3.19", "build": { "dockerfile": "Dockerfile", "cacheFrom": "alpine:3.20" } }"#,
    );
    let run = run_up(&ws, &["--build-no-cache"]);
    let build = the_build(&run);
    assert!(build.contains(".devcontainer/Dockerfile"), "{build}");
    assert!(build.contains("--no-cache --pull"), "{build}");
    assert!(!build.contains("--cache-from"), "{build}");

    let run = run_up(&ws, &["--cache-from", "alpine:3.19"]);
    let build = the_build(&run);
    assert!(
        build.contains("--cache-from alpine:3.19 --cache-from alpine:3.20"),
        "{build}"
    );
}

/// Every image deacon builds names the workspace it was built for, in deacon's own
/// `org.deacon.localFolder` label (the same label form as a container's
/// `devcontainer.local_folder`): the one handle on a `deacon-build:<hash>` tag, which is
/// keyed on the configuration or the image's own ID and never on the workspace. Both
/// subcommands, the Dockerfile and image-plus-Features shapes, and the Dockerfile-plus-
/// Features single build.
#[test]
fn every_build_labels_the_image_with_its_workspace() {
    for config in [
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
        r#"{ "build": { "dockerfile": "Dockerfile" }, "features": { "./myfeat": {} } }"#,
        r#"{ "image": "alpine:3.20", "features": { "./myfeat": {} } }"#,
    ] {
        let ws = workspace(config);
        let label = format!(
            "--label org.deacon.localFolder={}",
            deacon_core::label_path::for_path(ws.path())
        );
        for (subcommand, run) in [
            ("build", run_build(&ws, &[], false)),
            ("up", run_up(&ws, &[])),
        ] {
            assert!(
                !run.builds.is_empty(),
                "{subcommand} {config}: nothing was built; stderr:\n{}",
                run.stderr
            );
            for build in &run.builds {
                assert!(
                    build.contains(&label),
                    "{subcommand} {config}: the build does not carry `{label}`: {build}"
                );
            }
        }
    }
}

/// An image that leaves the machine — `--push`, or exported with `--output` — carries no
/// `org.deacon.localFolder`: the label names the developer's host path and serves only
/// local reclamation.
#[test]
fn a_published_or_exported_image_carries_no_workspace_label() {
    for config in [
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
        r#"{ "build": { "dockerfile": "Dockerfile" }, "features": { "./myfeat": {} } }"#,
        r#"{ "image": "alpine:3.20", "features": { "./myfeat": {} } }"#,
    ] {
        for extra in [
            &["--image-name", "example.test/ns/img:1", "--push"][..],
            &["--output", "type=oci,dest=/tmp/deacon-label-export.tar"][..],
        ] {
            let ws = workspace(config);
            let run = run_build(&ws, extra, false);
            assert!(
                !run.builds.is_empty(),
                "{config} {extra:?}: nothing was built; stderr:\n{}",
                run.stderr
            );
            for build in &run.builds {
                assert!(
                    !build.contains("org.deacon.localFolder"),
                    "{config} {extra:?}: a published image carries the workspace label: {build}"
                );
            }
        }
    }
}

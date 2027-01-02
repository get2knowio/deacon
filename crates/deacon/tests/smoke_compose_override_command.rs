//! Integration tests for compose overrideCommand support (Bead 13, corrected by T117).
//!
//! Covers BEAD-13-T01, T02, T04 from .maverick/plans/consumer-pt2/briefing.md:
//! - T01: on compose, the DEFAULT runs the service's declared command (spec default `false`)
//! - T02: an explicit `overrideCommand: false` runs the service's natural command
//! - T04: lifecycle commands execute in compose mode when `overrideCommand: true` keeps the
//!   container alive
//!
//! **T117 corrected T01 and T04's premise.** Both were written asserting that the compose
//! default is `overrideCommand: true` — that deacon keeps a service whose command is
//! `echo hello` alive by replacing that command. The spec says the opposite:
//! `overrideCommand` *"Defaults to `true` for when using an image Dockerfile and `false` when
//! referencing a Docker Compose file"*, because *"the default command must run for the
//! container to function properly"*.
//!
//! Verified against the pinned oracle 0.87.0 rather than argued: on the `echo hello` fixture
//! `devcontainer up` **fails** with `{"outcome":"error"}` and exit 1, its container `exited`
//! with code 0 — because the declared command ran and finished. deacon now does the same.
//! These two tests were asserting deacon's defect, which is why the defect survived: any
//! compose service whose command matters never ran.
//!
//! These hit a real Docker daemon and are docker-gated via a graceful skip.

mod support;

use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn is_docker_available() -> bool {
    std::process::Command::new(support::runtime_bin())
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The #723 diagnostic must actually diagnose.
///
/// `host_state_dump` is best-effort by design — every read reports its own failure
/// inline rather than panicking — and that is exactly how it could rot into a block
/// of `<unavailable>` lines that still LOOKS like evidence in a failure log. This
/// repository has already paid for one setup step that provisioned a tool nothing
/// executed, and read like evidence for two batches. So assert the dump carries
/// real numbers on the platform the flake happens on.
///
/// `#[cfg(target_os = "linux")]` because the values come from `/proc`, which no
/// other platform has. The lane this guards is Linux-only, so the gate costs
/// nothing; the helper itself compiles and runs everywhere and simply reports what
/// it cannot read.
#[cfg(target_os = "linux")]
#[test]
fn the_flake_diagnostic_reports_real_numbers() {
    let dump = support::host_state_dump();

    for field in ["MemTotal:", "MemAvailable:", "loadavg:", "pid ceiling:"] {
        assert!(
            dump.contains(field),
            "host dump is missing `{field}`; it would read as evidence while carrying none:\n{dump}"
        );
    }
    assert!(
        !dump.contains("MemAvailable: <"),
        "host dump degraded to unavailable:\n{dump}"
    );

    // The process census is the number the fork hypothesis turns on, so a zero or
    // a missing line is a broken diagnostic rather than a quiet machine.
    let census = dump
        .lines()
        .find_map(|l| l.trim().strip_prefix("processes: "))
        .unwrap_or_else(|| panic!("host dump has no process census:\n{dump}"));
    let count: usize = census
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("process census is not a number: {census:?}"));
    assert!(count > 0, "counted {count} processes, which cannot be true");
    assert!(
        census.contains("conmon:"),
        "process census does not break out conmon, which is the process in question: {census:?}"
    );
}

/// Best-effort cleanup; ignore failures since the project may already be torn down.
fn deacon_down(workspace: &Path) {
    let _ = support::deacon_command()
        .current_dir(workspace)
        .arg("down")
        .arg("--workspace-folder")
        .arg(workspace)
        .output();
}

/// Extract the primary service container id from `deacon up`'s JSON result.
///
/// Using deacon's own reported `containerId` is robust to the compose project
/// name (the reference CLI's `<folder>_devcontainer` derivation, #997, which is
/// not what a bare `docker compose ps` from the workspace would infer).
fn up_container_id(up_output: &std::process::Output) -> Option<String> {
    let stdout = String::from_utf8_lossy(&up_output.stdout);
    let trimmed = stdout.trim();
    let value: serde_json::Value = serde_json::from_str(trimmed).ok().or_else(|| {
        trimmed
            .rfind('{')
            .and_then(|i| serde_json::from_str(&trimmed[i..]).ok())
    })?;
    value
        .get("containerId")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn docker_inspect_cmd(container_id: &str) -> Option<String> {
    let output = std::process::Command::new(support::runtime_bin())
        .args(["inspect", "--format", "{{json .Config.Cmd}}", container_id])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// BEAD-13-T01 (corrected, T117): on compose the DEFAULT runs the service's declared
/// command — it is not replaced by deacon's keep-alive.
///
/// The spec default for compose is `overrideCommand: false`, and this fixture omits the key
/// entirely, so the declared command must run. It proves that by leaving a marker file.
///
/// The test previously asserted the opposite — that a service whose command is `echo hello`
/// stays ALIVE, which is only true if the command is discarded. That premise was deacon's
/// defect, and it is why the defect survived: verified against the pinned oracle 0.87.0, the
/// reference FAILS that fixture (`{"outcome":"error"}`, exit 1) because it honors the
/// default and the container exits with its command.
///
/// The assertion is deliberately on the MARKER, not on `up` failing with a short-lived
/// command. Whether a millisecond-lived container is still present when deacon looks for it
/// is a race — a first draft of this test asserting `up` fails was flaky under parallel load
/// for exactly that reason. "Did the declared command run?" is the actual claim and is
/// deterministic.
#[test]
fn test_compose_default_runs_the_declared_command() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path();

    // Long enough to inspect, and it records that it ran. `sleep infinity` would be
    // indistinguishable from deacon's own keep-alive; the marker is what makes this test
    // able to fail.
    let compose_yml = r#"services:
  app:
    image: alpine:3.18
    command: ["sh", "-c", "touch /tmp/declared-command-ran; sleep 60"]
"#;
    // NOTE: no `overrideCommand` key — the point is the DEFAULT.
    let devcontainer_json = r#"{
  "name": "Compose Override Default",
  "dockerComposeFile": "../docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace"
}"#;

    fs::write(workspace.join("docker-compose.yml"), compose_yml).unwrap();
    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        devcontainer_json,
    )
    .unwrap();

    let up_output = support::deacon_command()
        .current_dir(workspace)
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&up_output.stderr).to_string();
    let success = up_output.status.success();

    if !success {
        // Snapshot the runtime BEFORE tearing down. This file carries the #723
        // Podman flake (`conmon bytes ""` on an exec), and the job-level
        // `if: failure()` diagnostics structurally cannot answer the question
        // that matters -- whether the container was running when the exec was
        // attempted -- because the `deacon_down` below has already removed it by
        // the time a job-level step runs.
        let state = support::runtime_state_dump(workspace);
        deacon_down(workspace);
        panic!(
            "deacon up failed: {}\n\n=== runtime state at failure ===\n{}",
            stderr, state
        );
    }

    let container_id = up_container_id(&up_output).expect("deacon up should report a containerId");
    // `runtime_bin()`, never a hardcoded `docker`: under the Podman lane deacon creates
    // the container in PODMAN's store, while every GitHub runner also has a docker daemon
    // running — so `docker exec <podman id>` fails and the marker reads as absent, turning
    // "we looked in the wrong place" into "the declared command never ran". That is the
    // hazard CLAUDE.md records for `integration_build{,_output}`, and this test tripped it:
    // its sibling `docker_inspect_cmd` already honoured the runtime, so the SAME test
    // reported a correct `Cmd` next to a missing marker.
    let marker = std::process::Command::new(support::runtime_bin())
        .args([
            "exec",
            &container_id,
            "test",
            "-f",
            "/tmp/declared-command-ran",
        ])
        .output()
        .unwrap();
    let cmd_json = docker_inspect_cmd(&container_id).unwrap_or_default();

    deacon_down(workspace);

    assert!(
        marker.status.success(),
        "the compose service's DECLARED command must run under the default \
         (overrideCommand defaults to false for compose) — no marker means deacon replaced \
         it, so the service's own process never ran (T117). Container Cmd was: {cmd_json}; \
         stderr from up: {stderr}"
    );
    assert!(
        !cmd_json.contains("sleep infinity"),
        "the container's Cmd must still be the service's declared command, not deacon's \
         keep-alive; got: {cmd_json}"
    );
}

/// BEAD-13-T02: overrideCommand=false runs the service's natural command.
#[test]
fn test_compose_override_command_explicit_false_runs_natural_command() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path();

    // Natural command is `sleep 30` — long enough to inspect, distinct from our
    // override's `sleep infinity || tail -f /dev/null`.
    let compose_yml = r#"services:
  app:
    image: alpine:3.18
    command: ["sleep", "30"]
"#;
    let devcontainer_json = r#"{
  "name": "Compose Override False",
  "dockerComposeFile": "../docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace",
  "overrideCommand": false
}"#;

    fs::write(workspace.join("docker-compose.yml"), compose_yml).unwrap();
    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        devcontainer_json,
    )
    .unwrap();

    let up_output = support::deacon_command()
        .current_dir(workspace)
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&up_output.stderr).to_string();
    if !up_output.status.success() {
        // Snapshot the runtime BEFORE tearing down. This file carries the #723
        // Podman flake (`conmon bytes ""` on an exec), and the job-level
        // `if: failure()` diagnostics structurally cannot answer the question
        // that matters -- whether the container was running when the exec was
        // attempted -- because the `deacon_down` below has already removed it by
        // the time a job-level step runs.
        let state = support::runtime_state_dump(workspace);
        deacon_down(workspace);
        panic!(
            "deacon up failed: {}\n\n=== runtime state at failure ===\n{}",
            stderr, state
        );
    }

    let container_id = up_container_id(&up_output).expect("deacon up should report a containerId");
    let cmd_json = docker_inspect_cmd(&container_id).unwrap_or_default();

    deacon_down(workspace);

    // The container's CMD must be the compose-file natural command, not our override.
    assert!(
        cmd_json.contains("sleep") && cmd_json.contains("30"),
        "container CMD should be the natural [sleep 30], got: {}",
        cmd_json
    );
    assert!(
        !cmd_json.contains("sleep infinity"),
        "container CMD should NOT be the deacon override; got: {}",
        cmd_json
    );
}

/// BEAD-13-T04 (corrected, T117): lifecycle commands execute in compose mode when
/// `overrideCommand: true` keeps the container alive.
///
/// The fixture now sets `overrideCommand: true` EXPLICITLY. It previously relied on the
/// default doing so, which is the T117 defect: on compose the default is `false`, so
/// `echo init` runs, the container exits, and no lifecycle hook can attach — the reference
/// fails this fixture too. Asking for the keep-alive is what the spec's `true` is for, and
/// the test's real subject is that lifecycle hooks run once the container IS alive.
#[test]
fn test_compose_override_command_lifecycle_runs() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path();

    // Without our override, `echo init` would exit before postCreateCommand
    // could run. With override active, the marker file proves the lifecycle ran.
    //
    // This config declares NO `workspaceFolder` (#460). It used to declare
    // `/workspace` while the service mounted nothing there, and the test passed
    // anyway because the compose path ran its hook through a `cd '<dir>'
    // 2>/dev/null; …` wrapper that shrugged off a missing directory. Now that the
    // compose path uses the shared lifecycle engine, the hook runs under
    // `docker exec -w <workspaceFolder>` and an unmounted one is fatal — which is
    // the REFERENCE's behavior, measured at oracle 0.87.0 on exactly that shape:
    // `chdir to cwd ("/workspace") set in config.json failed: no such file or
    // directory`, the hook exits 127 and `up` exits 1, character for character
    // what deacon now emits. The leniency was the divergence, so the incoherent
    // fixture is corrected rather than the behavior.
    //
    // It is corrected by DROPPING the declaration rather than by mounting it: a
    // compose config with no explicit `workspaceFolder` resolves to `/`
    // (#294/#295), which always exists, and the service keeps the exact shape it
    // has on every runtime today. Adding a `.:/workspace` bind here instead made
    // the container exit before the hook under rootless Podman, which is a
    // property of the added mount and has nothing to do with what this test is
    // for — that lifecycle runs at all once the override keeps the container alive.
    //
    // `overrideCommand: true` is now DECLARED rather than relied on (#749). This service's
    // `command: ["echo", "init"]` exits immediately, so the container has to be held open by
    // deacon for any hook to run — which is what this test is about. That used to happen by
    // default, because the compose path defaulted `overrideCommand` to `true`; the spec says
    // it defaults to `false` when referencing a Docker Compose file, so the default now
    // honours the declared command and this fixture must ask for the override explicitly.
    // Without the declaration the test would still pass for the WRONG reason on a service
    // that happened to be long-lived, which is precisely how the defect hid.
    let compose_yml = r#"services:
  app:
    image: alpine:3.18
    command: ["echo", "init"]
"#;
    let devcontainer_json = r#"{
  "name": "Compose Lifecycle Marker",
  "dockerComposeFile": "../docker-compose.yml",
  "service": "app",
  "overrideCommand": true,
  "postCreateCommand": "touch /tmp/deacon-lifecycle-marker"
}"#;

    fs::write(workspace.join("docker-compose.yml"), compose_yml).unwrap();
    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        devcontainer_json,
    )
    .unwrap();

    let up_output = support::deacon_command()
        .current_dir(workspace)
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&up_output.stderr).to_string();
    if !up_output.status.success() {
        // Snapshot the runtime BEFORE tearing down. This file carries the #723
        // Podman flake (`conmon bytes ""` on an exec), and the job-level
        // `if: failure()` diagnostics structurally cannot answer the question
        // that matters -- whether the container was running when the exec was
        // attempted -- because the `deacon_down` below has already removed it by
        // the time a job-level step runs.
        let state = support::runtime_state_dump(workspace);
        deacon_down(workspace);
        panic!(
            "deacon up failed: {}\n\n=== runtime state at failure ===\n{}",
            stderr, state
        );
    }

    let container_id = up_container_id(&up_output).expect("deacon up should report a containerId");

    let marker = std::process::Command::new(support::runtime_bin())
        .args([
            "exec",
            &container_id,
            "test",
            "-f",
            "/tmp/deacon-lifecycle-marker",
        ])
        .output()
        .unwrap();

    deacon_down(workspace);

    assert!(
        marker.status.success(),
        "postCreateCommand should have created /tmp/deacon-lifecycle-marker; stderr from up: {}",
        stderr
    );
}

/// The configuration's `containerUser` is the user the primary service's container RUNS
/// as, over the service's own `user:` — the reference writes it into its start override
/// (`dockerCompose.ts:525`, `:563`, 0.93.0), which Compose reads last. deacon wrote no
/// `user:` at all, so the container ran as the compose file's `root`.
///
/// `updateRemoteUserUID: false` keeps the uid the image gave `nobody` (65534 on Alpine):
/// the remap would otherwise move it to the host's uid and the assertion would depend on
/// the runner.
#[test]
fn test_compose_container_user_overrides_the_service_user() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path();

    let compose_yml = r#"services:
  app:
    image: alpine:3.18
    user: root
    command: ["sleep", "infinity"]
"#;
    let devcontainer_json = r#"{
  "name": "Compose containerUser",
  "dockerComposeFile": "../docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace",
  "containerUser": "nobody",
  "updateRemoteUserUID": false
}"#;

    fs::write(workspace.join("docker-compose.yml"), compose_yml).unwrap();
    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        devcontainer_json,
    )
    .unwrap();

    let up_output = support::deacon_command()
        .current_dir(workspace)
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&up_output.stderr).to_string();
    if !up_output.status.success() {
        let state = support::runtime_state_dump(workspace);
        deacon_down(workspace);
        panic!(
            "deacon up failed: {}\n\n=== runtime state at failure ===\n{}",
            stderr, state
        );
    }

    let container_id = up_container_id(&up_output).expect("deacon up should report a containerId");
    // `exec` with no `--user` runs as the container's configured user, which is what
    // `user:` sets.
    let id = std::process::Command::new(support::runtime_bin())
        .args(["exec", &container_id, "id", "-u"])
        .output()
        .unwrap();

    deacon_down(workspace);

    assert!(id.status.success(), "id -u failed: {id:?}");
    assert_eq!(
        String::from_utf8_lossy(&id.stdout).trim(),
        "65534",
        "the container must run as containerUser `nobody`, not the service's `root`; \
         stderr from up: {stderr}"
    );
}

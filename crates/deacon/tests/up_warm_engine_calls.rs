//! Engine-call budget of `up` against a container that already exists.
//!
//! A warm `up` (the container is running) used to make 17 container-engine calls where
//! the reference CLI makes 10: it started the running container again, inspected it six
//! times, listed the workspace twice, and detected the shell and probed the environment
//! in two separate `docker exec`s. This pins the count so a later change cannot quietly
//! add calls back, and pins the stopped-container path alongside it, because that is
//! the path where reusing an inspect would be WRONG: a start moves `State.StartedAt`,
//! which keys the `postStartCommand` completion marker, so the hook must still run
//! after a real start.
//!
//! The calls are counted with a `--docker-path` shim that logs each invocation's first
//! argument and then runs the real `docker`.
//!
//! The create path is checked too: one listing of the workspace, before the `create`.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

struct ContainerGuard(String);
impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// A `docker` that appends its first argument to `$ENGINE_CALL_LOG`, then runs the real one.
fn write_shim(dir: &Path) -> PathBuf {
    let shim = dir.join("docker-shim");
    fs::write(
        &shim,
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$ENGINE_CALL_LOG\"\nexec docker \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    shim
}

struct Run {
    stdout: serde_json::Value,
    calls: Vec<String>,
}

fn up(workspace: &Path, shim: &Path, log: &Path) -> Run {
    let _ = fs::remove_file(log);
    let out = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(workspace)
        .arg("--docker-path")
        .arg(shim)
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .env("DEACON_LOG", "warn")
        .env("ENGINE_CALL_LOG", log)
        .output()
        .expect("spawn deacon up");
    assert!(
        out.status.success(),
        "up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = serde_json::from_slice(&out.stdout).expect("up prints one JSON document");
    let calls = fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    Run { stdout, calls }
}

fn count(calls: &[String], verb: &str) -> usize {
    calls.iter().filter(|c| c.as_str() == verb).count()
}

fn in_container(id: &str, script: &str) -> String {
    let out = std::process::Command::new("docker")
        .args(["exec", id, "sh", "-c", script])
        .output()
        .expect("docker exec");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn started_at(id: &str) -> String {
    let out = std::process::Command::new("docker")
        .args(["inspect", "--format", "{{.State.StartedAt}}", id])
        .output()
        .expect("docker inspect");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn warm_and_stopped_up_stay_within_their_engine_call_budget() {
    if !is_docker_available() {
        eprintln!(
            "Skipping warm_and_stopped_up_stay_within_their_engine_call_budget: Docker not available"
        );
        return;
    }

    let temp = TempDir::new().unwrap();
    let workspace = temp.path().join("ws");
    fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        r#"{
  "image": "alpine:3.20",
  "postCreateCommand": "echo pc >> /tmp/post-create.log",
  "postStartCommand": "echo ps >> /tmp/post-start.log"
}"#,
    )
    .unwrap();
    let shim = write_shim(temp.path());
    let log = temp.path().join("calls.log");

    // Create.
    let cold = up(&workspace, &shim, &log);
    let id = cold.stdout["containerId"]
        .as_str()
        .expect("containerId")
        .to_string();
    let _guard = ContainerGuard(id.clone());
    assert_eq!(in_container(&id, "wc -l < /tmp/post-start.log"), "1");
    // The create path lists containers once, by id label, and never after the `create`:
    // no `configHash` listing before it, no superseded-container sweep after it.
    // `up_cold_engine_calls` pins the full sequence without a daemon.
    assert_eq!(count(&cold.calls, "ps"), 1, "{:?}", cold.calls);
    let create = cold
        .calls
        .iter()
        .position(|c| c == "create")
        .expect("a cold `up` creates");
    assert!(
        cold.calls[..create].contains(&"ps".to_string()),
        "the one listing is the lookup before the create: {:?}",
        cold.calls
    );
    // The create path inspects the container once, in the running check after the
    // `start`. The image id, `Config.Env` for `/etc/environment`, `Config.User` for
    // `remoteUser` and the completion markers' `Created` / `State.StartedAt` all come
    // from it; the container is not started again before any of them is read, so the
    // marker it keys is the real post-start one.
    assert_eq!(count(&cold.calls, "inspect"), 1, "{:?}", cold.calls);
    assert_eq!(
        in_container(&id, "cat /root/.devcontainer/.postStartCommandMarker"),
        started_at(&id),
        "the create path's postStartCommand marker must record the container's StartedAt"
    );

    // Warm: the container is running. Measured on the reference CLI 0.93.0: 10 calls.
    let warm = up(&workspace, &shim, &log);
    assert_eq!(warm.stdout["containerId"].as_str(), Some(id.as_str()));
    assert_eq!(warm.stdout["outcome"].as_str(), Some("success"));
    assert_eq!(warm.stdout["remoteUser"].as_str(), Some("root"));
    let expected_warm = [
        "-v",      // runtime version check
        "version", // daemon version
        "ps",      // the workspace's containers, by id label
        "inspect", // the one inspect of the found container
        "exec",    // /etc/profile patch (root)
        "exec",    // shell detection + userEnvProbe, one script
        // ONE shell for every completion-marker check (postCreateCommand's and
        // postStartCommand's, #1017: the in-container marker is the gate), as the
        // reference's `shellServer`; each used to be an exec of its own.
        "exec",
    ];
    assert_eq!(
        warm.calls, expected_warm,
        "warm `up` engine calls changed (was 17 before the reattach stopped re-asking, 8 \
         before the markers shared one shell)"
    );
    assert_eq!(
        in_container(&id, "wc -l < /tmp/post-start.log"),
        "1",
        "postStartCommand must not run again on a warm `up`"
    );

    // Stopped: `up` must start it, inspect it once AFTER the start, and run
    // postStartCommand again, keyed on the new `State.StartedAt`.
    let stop = std::process::Command::new("docker")
        .args(["stop", "-t", "0", &id])
        .output()
        .expect("docker stop");
    assert!(stop.status.success());
    let stopped = up(&workspace, &shim, &log);
    assert_eq!(stopped.stdout["containerId"].as_str(), Some(id.as_str()));
    assert_eq!(count(&stopped.calls, "start"), 1, "{:?}", stopped.calls);
    assert_eq!(count(&stopped.calls, "inspect"), 2, "{:?}", stopped.calls);
    assert_eq!(count(&stopped.calls, "ps"), 1, "{:?}", stopped.calls);
    // patch, detection + probe, the one shell both completion markers (#1017) are
    // checked through, and the hook itself.
    assert_eq!(count(&stopped.calls, "exec"), 4, "{:?}", stopped.calls);
    assert_eq!(stopped.calls.len(), 10, "{:?}", stopped.calls);
    // No GPU probe on any path, the create included: the configuration has no
    // `hostRequirements.gpu`, and the reference probes only for a container it is
    // creating, and only when the configuration asks.
    assert_eq!(count(&cold.calls, "info"), 0, "{:?}", cold.calls);
    assert_eq!(count(&warm.calls, "info"), 0, "{:?}", warm.calls);
    assert_eq!(count(&stopped.calls, "info"), 0, "{:?}", stopped.calls);
    assert_eq!(
        in_container(&id, "wc -l < /tmp/post-start.log"),
        "2",
        "postStartCommand must run again after the container was restarted"
    );
    assert_eq!(
        in_container(&id, "cat /root/.devcontainer/.postStartCommandMarker"),
        started_at(&id),
        "the postStartCommand marker must record the post-start StartedAt"
    );
    assert_eq!(
        in_container(&id, "wc -l < /tmp/post-create.log"),
        "1",
        "postCreateCommand runs once per container"
    );
}

fn deacon_calls(shim: &Path, log: &Path, args: &[&str]) -> Vec<String> {
    let _ = fs::remove_file(log);
    let out = Command::cargo_bin("deacon")
        .unwrap()
        .arg("--docker-path")
        .arg(shim)
        .args(args)
        .env("DEACON_LOG", "warn")
        .env("ENGINE_CALL_LOG", log)
        .output()
        .expect("spawn deacon");
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// `run-user-commands` and `set-up` check every create-time hook's completion marker
/// and `postStartCommand`'s through ONE shell kept open in the container, as the
/// reference does with its `shellServer`; with four gated hooks that was four
/// `docker exec`s of their own. `run-user-commands` also inspects the container it found
/// once, for every reader (the host-CA label, the workspace mount, the metadata label,
/// the markers' timestamps), where it used to inspect it three more times.
#[test]
fn run_user_commands_and_set_up_stay_within_their_engine_call_budget() {
    if !is_docker_available() {
        eprintln!(
            "Skipping run_user_commands_and_set_up_stay_within_their_engine_call_budget: Docker not available"
        );
        return;
    }

    let temp = TempDir::new().unwrap();
    let workspace = temp.path().join("ws");
    fs::create_dir_all(workspace.join(".devcontainer")).unwrap();
    let config = workspace.join(".devcontainer/devcontainer.json");
    fs::write(
        &config,
        r#"{
  "image": "alpine:3.20",
  "onCreateCommand": "echo oc >> /tmp/on-create.log",
  "postCreateCommand": "echo pc >> /tmp/post-create.log",
  "postStartCommand": "echo ps >> /tmp/post-start.log",
  "postAttachCommand": "echo pa >> /tmp/post-attach.log"
}"#,
    )
    .unwrap();
    let shim = write_shim(temp.path());
    let log = temp.path().join("calls.log");
    let hooks_ran = |id: &str| {
        in_container(
            id,
            "for f in on-create post-create post-start post-attach; do wc -l < /tmp/$f.log; done | tr '\\n' ' '",
        )
    };

    let created = up(&workspace, &shim, &log);
    let id = created.stdout["containerId"]
        .as_str()
        .expect("containerId")
        .to_string();
    let _guard = ContainerGuard(id.clone());
    assert_eq!(hooks_ran(&id), "1 1 1 1");

    let ruc = deacon_calls(
        &shim,
        &log,
        &[
            "run-user-commands",
            "--workspace-folder",
            workspace.to_str().unwrap(),
        ],
    );
    assert_eq!(
        ruc,
        [
            "-v",      // runtime version check
            "ps",      // the workspace's containers, by id label
            "inspect", // the id-label lookup's inspect of the candidate
            "inspect", // the one inspect every later reader shares
            "exec",    // shell detection + userEnvProbe, one script
            "exec",    // the one shell all four completion markers are checked through
            "exec",    // postAttachCommand, which has no marker
        ],
        "run-user-commands engine calls changed (was 12 with a marker exec per hook)"
    );
    // Every marker was current: only postAttachCommand ran again.
    assert_eq!(hooks_ran(&id), "1 1 1 2");

    // `set-up` on a container deacon did not create.
    let run = std::process::Command::new("docker")
        .args(["run", "-d", "alpine:3.20", "sleep", "300"])
        .output()
        .expect("docker run");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let foreign = String::from_utf8_lossy(&run.stdout).trim().to_string();
    let _foreign_guard = ContainerGuard(foreign.clone());
    let set_up_args = [
        "set-up",
        "--container-id",
        foreign.as_str(),
        "--config",
        config.to_str().unwrap(),
    ];
    let first = deacon_calls(&shim, &log, &set_up_args);
    assert_eq!(
        first,
        [
            "-v", "inspect", // the container
            "exec",    // /etc/environment + /etc/profile patch (root)
            "exec",    // shell detection + userEnvProbe
            "exec",    // the one shell for the four completion markers
            "exec", "exec", "exec", "exec", // the four hooks
        ],
        "set-up engine calls changed (was 12 with a marker exec per hook)"
    );
    assert_eq!(hooks_ran(&foreign), "1 1 1 1");
    let second = deacon_calls(&shim, &log, &set_up_args);
    assert_eq!(
        second,
        ["-v", "inspect", "exec", "exec", "exec", "exec"],
        "a second set-up checks the markers through one shell and runs only postAttachCommand"
    );
    assert_eq!(hooks_ran(&foreign), "1 1 1 2");
}

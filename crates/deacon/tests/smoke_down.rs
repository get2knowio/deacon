//! Smoke tests for down command behavior
//!
//! Scenarios covered:
//! - Down command before any up: should succeed or gracefully handle "no container"
//! - Down command after up: should successfully tear down (Docker-gated)
//! - Idempotent down behavior: subsequent down calls should not error
//! - Plain down with the state cache gone finds the container by its labels (#849)
//! - `down --remove` after a plain `down` removes the STOPPED devcontainer (#833)
//! - `down --all` with no configuration still sweeps by the workspace label (#854)
//!
//! NOTE: These tests assume Docker is available and running. They will fail
//! if Docker is not present or cannot start containers.

mod support;

use std::fs;
use tempfile::TempDir;

/// The container runtime binary under test (honors `DEACON_CONTAINER_RUNTIME`,
/// the same env var deacon reads). Stale-container setup must use this so it
/// lands in the store deacon-under-podman actually sweeps.
fn runtime_bin() -> String {
    std::env::var("DEACON_CONTAINER_RUNTIME").unwrap_or_else(|_| "docker".to_string())
}

fn is_docker_available() -> bool {
    std::process::Command::new(runtime_bin())
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Removes everything `up` created for a workspace, on drop: `down --all --force`.
struct RemoveOnDrop(std::path::PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = support::deacon_command()
            .args(["down", "--all", "--force", "--workspace-folder"])
            .arg(&self.0)
            .output();
    }
}

/// Test down command before any up: should succeed or gracefully handle "no container"
#[test]
fn test_down_before_up() {
    let temp_dir = TempDir::new().unwrap();

    // Create minimal devcontainer.json
    let devcontainer_config = r#"{
    "name": "Down Test Container",
    "image": "alpine:3.19",
    "workspaceFolder": "/workspace"
}"#;

    fs::create_dir(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test down command before any up
    let mut down_cmd = support::deacon_command();
    let down_output = down_cmd
        .current_dir(&temp_dir)
        .arg("down")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .output()
        .unwrap();

    let down_stderr = String::from_utf8_lossy(&down_output.stderr);
    // Expected: should succeed when no container to tear down
    // If CLI chooses to report "no container" as non-zero, allow known message
    if !down_output.status.success() {
        assert!(
            down_stderr.contains("No running containers")
                || down_stderr.contains("no container")
                || down_stderr.contains("not found"),
            "Down before up failed unexpectedly: {}",
            down_stderr
        );
    }
}

/// Test down command after up and idempotent behavior (Docker-gated)
#[test]
fn test_down_after_up_idempotent() {
    if !is_docker_available() {
        eprintln!("Skipping test_down_after_up_idempotent: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    // Plain `down` STOPS (the default `shutdownAction`), so nothing in this test removes
    // the container; without this every run left one behind. Declared after `temp_dir`
    // so it drops first, while the configuration `down` reads still exists.
    let _cleanup = RemoveOnDrop(temp_dir.path().to_path_buf());

    // Create minimal devcontainer.json
    let devcontainer_config = r#"{
    "name": "Down After Up Test Container",
    "image": "alpine:3.19",
    "workspaceFolder": "/workspace"
}"#;

    fs::create_dir(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // First: up command
    let mut up_cmd = support::deacon_command();
    let up_output = up_cmd
        .current_dir(&temp_dir)
        .arg("up")
        .arg("--skip-post-create")
        .arg("--skip-non-blocking-commands")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .output()
        .unwrap();

    assert!(
        up_output.status.success(),
        "Up command failed: {}",
        String::from_utf8_lossy(&up_output.stderr)
    );

    // Second: down command (should succeed)
    let mut down_cmd = support::deacon_command();
    let down_output = down_cmd
        .current_dir(&temp_dir)
        .arg("down")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .output()
        .unwrap();

    let down_stderr = String::from_utf8_lossy(&down_output.stderr);

    assert!(
        down_output.status.success(),
        "Down command failed after up: {}",
        down_stderr
    );

    println!("Down after up succeeded");

    // Third: down command again (should be idempotent, not error)
    let mut down_cmd2 = support::deacon_command();
    let down_output2 = down_cmd2
        .current_dir(&temp_dir)
        .arg("down")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .output()
        .unwrap();

    let down_stderr2 = String::from_utf8_lossy(&down_output2.stderr);

    if !down_output2.status.success() {
        assert!(
            down_stderr2.contains("No running containers")
                || down_stderr2.contains("no container")
                || down_stderr2.contains("not found"),
            "Unexpected error in second down: {}",
            down_stderr2
        );
    }
}

/// Test `down --all` sweeps *every* container carrying this workspace's
/// `devcontainer.local_folder` label — including a stale container that was
/// NOT created by deacon (no `source`/hash labels) and whose config never
/// matched. Regression test for `--all` over-pinning on `config_hash`.
#[test]
fn test_down_all_sweeps_stale_by_local_folder() {
    if !is_docker_available() {
        eprintln!("Skipping test_down_all_sweeps_stale_by_local_folder: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    // The workspace is NAMED in canonical form, so it is also what deacon writes to the
    // devcontainer.local_folder label and what we filter on below. Since #665 deacon
    // absolutizes rather than canonicalizes, so what goes in is what comes out — passing the
    // canonical spelling here keeps the filter exact on macOS's `/var` symlink too.
    let workspace = temp_dir.path().canonicalize().unwrap();

    let devcontainer_config = r#"{
    "name": "Down All Stale Test",
    "image": "alpine:3.19",
    "workspaceFolder": "/workspace"
}"#;
    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Bring up the deacon-managed container.
    let up_output = support::deacon_command()
        .arg("up")
        .arg("--skip-post-create")
        .arg("--skip-non-blocking-commands")
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        up_output.status.success(),
        "Up failed: {}",
        String::from_utf8_lossy(&up_output.stderr)
    );

    // Create a *stale* container that only carries the workspace's
    // local_folder label (simulating a container from an older deacon run
    // whose state file / config no longer matches).
    let local_folder_label = format!("devcontainer.local_folder={}", workspace.display());
    // No `--rm`. This test's subject is the label sweep, not auto-removal.
    // `docker run --rm` makes the daemon start its own removal when `down`
    // stops the container, and that removal can still be in progress after
    // `run_removal`'s 7 attempts (#785). Concurrent removal is covered by
    // `down_wins_a_race_with_a_concurrent_removal`.
    let stale = std::process::Command::new(runtime_bin())
        .args([
            "run",
            "-d",
            "--label",
            &local_folder_label,
            "alpine:3.19",
            "sleep",
            "300",
        ])
        .output()
        .unwrap();
    assert!(
        stale.status.success(),
        "Failed to create stale container: {}",
        String::from_utf8_lossy(&stale.stderr)
    );
    let stale_id = String::from_utf8_lossy(&stale.stdout).trim().to_string();

    // Count containers with this workspace label before sweep (expect >= 2).
    let count_label = || -> usize {
        let out = std::process::Command::new(runtime_bin())
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("label={}", local_folder_label),
                "-q",
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    };
    assert!(
        count_label() >= 2,
        "expected at least the deacon container + stale container before sweep"
    );

    // Sweep everything with --all --remove.
    let down_output = support::deacon_command()
        .arg("down")
        .arg("--workspace-folder")
        .arg(&workspace)
        .arg("--all")
        .arg("--remove")
        .arg("--force")
        .output()
        .unwrap();

    let remaining = count_label();
    // Best-effort cleanup of the stale container regardless of assertion outcome.
    let _ = std::process::Command::new(runtime_bin())
        .args(["rm", "-f", &stale_id])
        .output();

    assert!(
        down_output.status.success(),
        "down --all failed: {}",
        String::from_utf8_lossy(&down_output.stderr)
    );
    assert_eq!(
        remaining, 0,
        "down --all --remove must sweep ALL containers labeled for this workspace (including the stale, non-deacon one); {remaining} remained"
    );
}

/// A teardown that races another removal of the same container must still leave
/// the container gone — and must say so truthfully.
///
/// Docker answers a second concurrent `rm -f` with `removal of container <id> is
/// already in progress`, and the container is **still present** when it does
/// (measured 6/6). Before [#688] deacon issued a single `rm -f` and took that
/// answer at face value, which broke in two opposite directions:
///
/// * `down --remove` propagated it and exited **1** with the container present;
/// * `down --all --remove` classified it as "already gone" and exited **0** with
///   the container present — a teardown that reported success over a container
///   that was still there.
///
/// The reference retries until the removal actually completes (`removeContainer`,
/// `src/spec-shutdown/dockerUtils.ts` at v0.87.0).
///
/// **The assertion is the container's ABSENCE, not the exit code.** The `--all`
/// shape already exited 0 while failing, so an exit-code assertion could not have
/// caught it — and that is the half most likely to be written by reflex.
///
/// Both shapes run because they failed in opposite directions and a fix for one
/// is not a fix for the other.
///
/// What this test does NOT cover: the STOP step's half of the race. Narrowing the
/// shared predicate fixed the removal and regressed `--all` to exit 2, because a
/// container already being removed cannot be stopped either — but reinstating that
/// bug and re-running this test passes more often than not, since whether the stop
/// loses the race is timing. That distinction is pinned deterministically by
/// `commands::down::tests::already_in_progress_is_not_already_gone` instead. Do not
/// read a green run here as covering it.
///
/// [#688]: https://github.com/get2knowio/deacon/issues/688
#[test]
fn down_wins_a_race_with_a_concurrent_removal() {
    if !support::is_runtime_available() {
        eprintln!("skipping: container runtime unavailable");
        return;
    }
    // The race needs `docker rm -f`'s exact "already in progress" wording.
    if !support::runtime_is_docker() {
        eprintln!("skipping: concurrent-removal wording is docker-specific");
        return;
    }

    for flags in [vec!["--remove"], vec!["--all", "--remove"]] {
        let temp_dir = TempDir::new().unwrap();
        fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
        fs::write(
            temp_dir.path().join(".devcontainer/devcontainer.json"),
            r#"{"name":"Down Race","image":"debian:bookworm-slim","overrideCommand":true}"#,
        )
        .unwrap();

        let up = support::deacon_command()
            .args(["up", "--workspace-folder"])
            .arg(temp_dir.path())
            .args(["--mount-workspace-git-root", "false"])
            .output()
            .unwrap();
        if !up.status.success() {
            eprintln!(
                "skipping {flags:?}: up failed: {}",
                String::from_utf8_lossy(&up.stderr)
            );
            return;
        }

        // Take the id from `up`'s own result document rather than rebuilding the
        // identity label here: the label's spelling is normalized (#682) and a
        // test that reconstructs it is testing its own arithmetic.
        let up_stdout = String::from_utf8_lossy(&up.stdout).to_string();
        let container_id = support::extract_json_from_output(&up_stdout)
            .ok()
            .and_then(|v| v.get("containerId")?.as_str().map(str::to_string))
            .unwrap_or_default();
        assert!(
            !container_id.is_empty(),
            "up reported no containerId; stdout:\n{up_stdout}"
        );

        // Widen the removal window so the race is reliable rather than lucky:
        // a container with real bytes in its writable layer takes measurably
        // longer to delete than an empty one.
        let _ = std::process::Command::new(support::runtime_bin())
            .args([
                "exec",
                &container_id,
                "sh",
                "-c",
                "dd if=/dev/zero of=/big bs=1M count=800 2>/dev/null",
            ])
            .output();

        let racer_id = container_id.clone();
        let racer = std::thread::spawn(move || {
            let _ = std::process::Command::new(support::runtime_bin())
                .args(["rm", "-f", &racer_id])
                .output();
        });
        std::thread::sleep(std::time::Duration::from_millis(50));

        let down = support::deacon_command()
            .args(["down", "--workspace-folder"])
            .arg(temp_dir.path())
            .args(&flags)
            .output()
            .unwrap();

        let still_there = std::process::Command::new(support::runtime_bin())
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("id={container_id}"),
                "--format",
                "{{.ID}}",
            ])
            .output()
            .unwrap();
        let remaining = String::from_utf8_lossy(&still_there.stdout)
            .trim()
            .to_string();

        let _ = racer.join();
        let _ = std::process::Command::new(support::runtime_bin())
            .args(["rm", "-f", &container_id])
            .output();

        assert!(
            remaining.is_empty(),
            "down {flags:?} returned while container {container_id} was still present \
             (exit {:?}); a teardown must not report completion before the container is gone.\n\
             stderr:\n{}",
            down.status.code(),
            String::from_utf8_lossy(&down.stderr)
        );
        assert!(
            down.status.success(),
            "down {flags:?} failed on a benign removal race; stderr:\n{}",
            String::from_utf8_lossy(&down.stderr)
        );
    }
}

/// Tears a Compose project down by name on drop, so a failing assertion below cannot
/// leave the very resources the test is about behind.
struct ComposeProjectGuard(String);

impl Drop for ComposeProjectGuard {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let scratch = TempDir::new().unwrap();
        let _ = std::process::Command::new(runtime_bin())
            .current_dir(scratch.path())
            .args(["compose", "-p", &self.0, "down", "--volumes"])
            .output();
    }
}

/// `down --all` on a Compose workspace tears down the PROJECT, not only the container
/// carrying the workspace label. It used to `docker rm` each labelled container and stop:
/// the project network, its named volumes and every sidecar service — which carries no
/// `devcontainer.local_folder` label, so was never in the sweep — all survived. Leaked
/// networks each hold an address pool, and enough of them exhaust the daemon
/// (`all predefined address pools have been fully subnetted`). Asserts ABSENCE of each
/// resource kind, never the exit code: the defect exited 0.
#[test]
fn test_down_all_tears_down_the_compose_project() {
    if !is_docker_available() {
        eprintln!("Skipping test_down_all_tears_down_the_compose_project: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let dc = workspace.join(".devcontainer");
    fs::create_dir(&dc).unwrap();
    fs::write(
        dc.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
    )
    .unwrap();
    fs::write(
        dc.join("docker-compose.yml"),
        "services:\n  app:\n    image: alpine:3.19\n    command: sleep infinity\n  db:\n    image: alpine:3.19\n    command: sleep infinity\n    volumes: [data:/data]\nvolumes:\n  data: {}\n",
    )
    .unwrap();

    let up = support::deacon_command()
        .args(["up", "--skip-post-create", "--skip-non-blocking-commands"])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "Up failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );

    // Read the label through `inspect` with `index`: `ps --format '{{.Label "…"}}'` is a
    // Docker-only template method and prints nothing under Podman.
    let project = {
        let ids = std::process::Command::new(runtime_bin())
            .args(["ps", "-a", "-q", "--filter"])
            .arg(format!(
                "label=devcontainer.local_folder={}",
                workspace.display()
            ))
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&ids.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let out = std::process::Command::new(runtime_bin())
            .args([
                "inspect",
                "--format",
                "{{index .Config.Labels \"com.docker.compose.project\"}}",
                &id,
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let _guard = ComposeProjectGuard(project.clone());
    assert!(
        !project.is_empty(),
        "the service container names no compose project"
    );

    let count = |kind: &str| -> usize {
        let mut cmd = std::process::Command::new(runtime_bin());
        match kind {
            "container" => cmd.args(["ps", "-a"]),
            other => cmd.args([other, "ls"]),
        };
        let out = cmd
            .args(["-q", "--filter"])
            .arg(format!("label=com.docker.compose.project={project}"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    };
    // The premise: both services, the project network and the named volume exist.
    assert_eq!(count("container"), 2, "expected the app and db services");
    assert_eq!(count("network"), 1, "expected the project network");
    assert_eq!(count("volume"), 1, "expected the named volume");

    let down = support::deacon_command()
        .args(["down", "--all", "--force", "--volumes"])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert_eq!(
        count("container"),
        0,
        "a service survived down --all: {stderr}"
    );
    assert_eq!(
        count("network"),
        0,
        "the project network survived down --all: {stderr}"
    );
    assert_eq!(
        count("volume"),
        0,
        "the named volume survived down --all --volumes: {stderr}"
    );
}

/// The temp dir every [`support::deacon_command`] in this test process uses, and so
/// the one its state cache lives under; deleting the cache there touches nothing
/// outside this test.
///
/// Deliberately the process-lifetime home rather than a `TempDir` of the test's own:
/// a directory deleted when the test returns would still be the `TMPDIR` of every
/// process the runtime started on deacon's behalf (conmon, a rootless network
/// helper, an exit-command cleanup), and no other test hands the runtime one.
fn state_home() -> &'static std::path::Path {
    support::isolated_home_for_external_spawn()
}

/// Rootless Podman's shared network state, for a failure message: the network
/// helper and pause processes with their owners and ages, and the files Podman keeps
/// for the rootless network namespace. Empty under Docker, which has neither.
fn rootless_network_snapshot() -> String {
    if runtime_bin() != "podman" {
        return String::new();
    }
    let script = r#"ps -eo pid,ppid,pgid,user,etimes,args | grep -E '[p]asta|[c]atatonit|[s]lirp4netns|[a]ardvark|[p]odman system service'
dir="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/containers/networks/rootless-netns"
echo "--- $dir"
ls -la "$dir" 2>&1
for f in "$dir"/*; do [ -f "$f" ] && { echo "--- $f"; head -c 400 "$f"; echo; }; done
pause="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/libpod/tmp/pause.pid"
echo "--- $pause"; cat "$pause" 2>&1; echo
log="${RUNNER_TEMP:-/nonexistent}/podman-service.log"
[ -f "$log" ] && { echo "--- $log (tail)"; tail -n 40 "$log"; }"#;
    match std::process::Command::new("sh")
        .args(["-c", script])
        .output()
    {
        Ok(out) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) => format!("(could not take the snapshot: {e})"),
    }
}

/// Delete every state directory under `tmp`, asserting there was one to delete — the
/// premise of a "state cache is gone" test is that it existed.
fn delete_state_cache(tmp: &std::path::Path) {
    let mut deleted = 0;
    for entry in fs::read_dir(tmp).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("deacon-state")
        {
            fs::remove_dir_all(entry.path()).unwrap();
            deleted += 1;
        }
    }
    assert!(deleted > 0, "no state directory under {}", tmp.display());
}

/// `(id, state)` of every container carrying `label`, all states.
fn containers_labelled(label: &str) -> Vec<(String, String)> {
    let out = std::process::Command::new(runtime_bin())
        .args(["ps", "-a", "--no-trunc", "--format", "{{.ID}} {{.State}}"])
        .arg("--filter")
        .arg(format!("label={label}"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(id, state)| (id.to_string(), state.to_string()))
        .collect()
}

/// #849: plain `down` (and `down --remove`) must find the workspace's container by its
/// labels when the state cache has no entry for it. The cache is a temp-dir file, so a
/// reboot, a temp cleaner, a different `TMPDIR` or an upgrade across #841's per-user
/// state directory all lose it; `down` used to log "No running containers…" over a
/// running container and exit 0. Asserts the container's STATE, not the exit code,
/// because the defect exited 0.
#[test]
fn plain_down_without_state_finds_the_container_by_label() {
    if !is_docker_available() {
        eprintln!(
            "Skipping plain_down_without_state_finds_the_container_by_label: Docker not available"
        );
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let _cleanup = RemoveOnDrop(workspace.clone());

    fs::create_dir(workspace.join(".devcontainer")).unwrap();
    fs::write(
        workspace.join(".devcontainer/devcontainer.json"),
        r#"{ "name": "Down Without State", "image": "alpine:3.19", "workspaceFolder": "/workspace" }"#,
    )
    .unwrap();

    let up = support::deacon_command()
        .args(["up", "--skip-post-create", "--skip-non-blocking-commands"])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "Up failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );
    let label = format!("devcontainer.local_folder={}", workspace.display());
    let before = containers_labelled(&label);
    assert_eq!(before.len(), 1, "expected one container: {before:?}");
    assert_eq!(before[0].1, "running");

    // Plain `down` with no state: stopped, not removed (`shutdownAction: stopContainer`).
    delete_state_cache(state_home());
    let down = support::deacon_command()
        .args(["down", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down failed: {stderr}");
    let after = containers_labelled(&label);
    assert_eq!(
        after.len(),
        1,
        "plain down must not remove the container: {after:?}\n{stderr}"
    );
    assert_eq!(after[0].0, before[0].0);
    assert_ne!(
        after[0].1, "running",
        "plain down without state left the container running: {stderr}"
    );

    // `down --remove` with no state: gone. `down` above left no entry behind, and the
    // cache directory is deleted again so this does not rest on that.
    delete_state_cache(state_home());
    let down = support::deacon_command()
        .args(["down", "--remove", "--output", "json", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down --remove failed: {stderr}");
    assert_eq!(
        String::from_utf8_lossy(&down.stdout).trim(),
        r#"{"outcome":"success"}"#,
        "the JSON document is the same whichever way the container was found"
    );
    let remaining = containers_labelled(&label);
    assert!(
        remaining.is_empty(),
        "down --remove without state left {remaining:?}: {stderr}"
    );
}

/// #849, Compose: with no state entry, plain `down` stops the PROJECT the labelled
/// service belongs to, and `down --remove` removes it with its network, as the
/// recorded path (`execute_compose_down`) would.
#[test]
fn plain_down_without_state_finds_the_compose_project_by_label() {
    if !is_docker_available() {
        eprintln!(
            "Skipping plain_down_without_state_finds_the_compose_project_by_label: Docker not available"
        );
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let dc = workspace.join(".devcontainer");
    fs::create_dir(&dc).unwrap();
    fs::write(
        dc.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
    )
    .unwrap();
    fs::write(
        dc.join("docker-compose.yml"),
        "services:\n  app:\n    image: alpine:3.19\n    command: sleep infinity\n  db:\n    image: alpine:3.19\n    command: sleep infinity\n",
    )
    .unwrap();

    let up = support::deacon_command()
        .args(["up", "--skip-post-create", "--skip-non-blocking-commands"])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "Up failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );
    let labelled = containers_labelled(&format!(
        "devcontainer.local_folder={}",
        workspace.display()
    ));
    assert_eq!(labelled.len(), 1, "expected the app service: {labelled:?}");
    let project = {
        let out = std::process::Command::new(runtime_bin())
            .args([
                "inspect",
                "--format",
                "{{index .Config.Labels \"com.docker.compose.project\"}}",
                &labelled[0].0,
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let _guard = ComposeProjectGuard(project.clone());
    assert!(!project.is_empty(), "the service names no compose project");
    let project_label = format!("com.docker.compose.project={project}");
    let networks = || -> usize {
        let out = std::process::Command::new(runtime_bin())
            .args(["network", "ls", "-q", "--filter"])
            .arg(format!("label={project_label}"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().count()
    };
    assert_eq!(containers_labelled(&project_label).len(), 2);
    assert_eq!(networks(), 1, "expected the project network");

    // Control: the same plain `down` WITH the state cache, which is the path that
    // predates the label fallback. If this fails the way the label path does, the
    // failure is in stopping the project, not in finding it.
    let network_before_recorded = rootless_network_snapshot();
    let recorded = support::deacon_command()
        .args(["down", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        recorded.status.success(),
        "the RECORDED-state down (no label fallback involved) failed: {}\n=== rootless network before down ===\n{network_before_recorded}\n=== after ===\n{}",
        String::from_utf8_lossy(&recorded.stderr),
        rootless_network_snapshot()
    );
    let up = support::deacon_command()
        .args(["up", "--skip-post-create", "--skip-non-blocking-commands"])
        .arg("--workspace-folder")
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "Up after the recorded-state down failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );

    // Plain `down` with no state: every service stopped, nothing removed.
    let network_before = rootless_network_snapshot();
    delete_state_cache(state_home());
    let down = support::deacon_command()
        .args(["down", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(
        down.status.success(),
        "down failed: {stderr}\n=== rootless network before down ===\n{network_before}\n=== after ===\n{}",
        rootless_network_snapshot()
    );
    let services = containers_labelled(&project_label);
    assert_eq!(services.len(), 2, "plain down removed a service: {stderr}");
    assert!(
        services.iter().all(|(_, state)| state != "running"),
        "plain down without state left a service running: {services:?}\n{stderr}"
    );

    // `down --remove` with no state, over the project the plain `down` above just
    // STOPPED (#833). It used to be treated as "not running" and left in place, every
    // stopped service and the network with it, while `down` exited 0. The plain `down`
    // left no entry behind, and `delete_state_cache` is not repeated: there is nothing
    // to delete, which is the point.
    let down = support::deacon_command()
        .args(["down", "--remove", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down --remove failed: {stderr}");
    assert_eq!(
        containers_labelled(&project_label),
        Vec::<(String, String)>::new(),
        "down --remove without state left a service: {stderr}"
    );
    assert_eq!(networks(), 0, "the project network survived: {stderr}");
}

/// Writes `.devcontainer/devcontainer.json` under `workspace` and runs `up`.
fn up_with_config(workspace: &std::path::Path, config: &str) {
    let dc = workspace.join(".devcontainer");
    fs::create_dir_all(&dc).unwrap();
    fs::write(dc.join("devcontainer.json"), config).unwrap();
    let up = support::deacon_command()
        .args(["up", "--skip-post-create", "--skip-non-blocking-commands"])
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "Up failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );
}

/// #833: `down` followed by `down --remove` removes the workspace's container. The
/// plain `down` stops it (an image configuration's `shutdownAction` is
/// `stopContainer`) and drops the state entry, so the follow-up has to find a STOPPED
/// container through its labels. Asserts the container's absence, not the exit code:
/// the defect exited 0.
#[test]
fn down_remove_after_plain_down_removes_the_stopped_container() {
    if !is_docker_available() {
        eprintln!(
            "Skipping down_remove_after_plain_down_removes_the_stopped_container: Docker not available"
        );
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let _cleanup = RemoveOnDrop(workspace.clone());
    up_with_config(
        &workspace,
        r#"{ "image": "alpine:3.19", "overrideCommand": true, "workspaceFolder": "/workspace" }"#,
    );
    let label = format!("devcontainer.local_folder={}", workspace.display());

    let down = support::deacon_command()
        .args(["down", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down failed: {stderr}");
    let stopped = containers_labelled(&label);
    assert_eq!(stopped.len(), 1, "plain down must only stop: {stopped:?}");
    assert_ne!(stopped[0].1, "running", "plain down left it running");

    let down = support::deacon_command()
        .args(["down", "--remove", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down --remove failed: {stderr}");
    let remaining = containers_labelled(&label);
    assert!(
        remaining.is_empty(),
        "down --remove after a plain down left the stopped container: {remaining:?}\n{stderr}"
    );
}

/// #833, Compose, with the state entry still RECORDED: the services were stopped
/// behind deacon's back (`docker compose stop`), so the recorded project is "not
/// running". `down --remove` must still remove it — its services and its network —
/// rather than drop the entry and leave everything behind.
#[test]
fn down_remove_removes_a_recorded_compose_project_that_is_stopped() {
    if !is_docker_available() {
        eprintln!(
            "Skipping down_remove_removes_a_recorded_compose_project_that_is_stopped: Docker not available"
        );
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let dc = workspace.join(".devcontainer");
    fs::create_dir(&dc).unwrap();
    fs::write(
        dc.join("docker-compose.yml"),
        "services:\n  app:\n    image: alpine:3.19\n    command: sleep infinity\n  db:\n    image: alpine:3.19\n    command: sleep infinity\n",
    )
    .unwrap();
    up_with_config(
        &workspace,
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
    );
    let labelled = containers_labelled(&format!(
        "devcontainer.local_folder={}",
        workspace.display()
    ));
    assert_eq!(labelled.len(), 1, "expected the app service: {labelled:?}");
    let project = {
        let out = std::process::Command::new(runtime_bin())
            .args([
                "inspect",
                "--format",
                "{{index .Config.Labels \"com.docker.compose.project\"}}",
                &labelled[0].0,
            ])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let _guard = ComposeProjectGuard(project.clone());
    assert!(!project.is_empty(), "the service names no compose project");
    let project_label = format!("com.docker.compose.project={project}");

    // Stop it without deacon, so the state entry survives.
    let scratch = TempDir::new().unwrap();
    let stop = std::process::Command::new(runtime_bin())
        .current_dir(scratch.path())
        .args(["compose", "-p", &project, "stop"])
        .output()
        .unwrap();
    assert!(
        stop.status.success(),
        "compose stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );
    let services = containers_labelled(&project_label);
    assert_eq!(services.len(), 2);
    assert!(services.iter().all(|(_, s)| s != "running"), "{services:?}");

    let down = support::deacon_command()
        .args(["down", "--remove", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    assert!(down.status.success(), "down --remove failed: {stderr}");
    assert_eq!(
        containers_labelled(&project_label),
        Vec::<(String, String)>::new(),
        "down --remove left the stopped project's services: {stderr}"
    );
    let networks = std::process::Command::new(runtime_bin())
        .args(["network", "ls", "-q", "--filter"])
        .arg(format!("label={project_label}"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&networks.stdout).lines().count(),
        0,
        "the stopped project's network survived: {stderr}"
    );
}

/// #854: with no configuration to discover, `down --all` must still sweep every
/// container labelled for the workspace folder — the `devcontainer.local_folder`
/// selector needs only the path. It used to fall into the state-only auto-discovery
/// path, which never consulted `--all`: it tore down at most the one recorded
/// container and, with no entry, logged "No running containers…" and exited 0.
#[test]
fn down_all_without_configuration_sweeps_by_label() {
    if !is_docker_available() {
        eprintln!("Skipping down_all_without_configuration_sweeps_by_label: Docker not available");
        return;
    }
    let temp_dir = TempDir::new().unwrap();
    let workspace = temp_dir.path().canonicalize().unwrap();
    let _cleanup = RemoveOnDrop(workspace.clone());
    up_with_config(
        &workspace,
        r#"{ "image": "alpine:3.19", "overrideCommand": true, "workspaceFolder": "/workspace" }"#,
    );
    let label = format!("devcontainer.local_folder={}", workspace.display());
    // A second, stale container for the same folder (no `--rm`: see
    // `test_down_all_sweeps_stale_by_local_folder`).
    let stale = std::process::Command::new(runtime_bin())
        .args([
            "run",
            "-d",
            "--label",
            &label,
            "alpine:3.19",
            "sleep",
            "300",
        ])
        .output()
        .unwrap();
    assert!(
        stale.status.success(),
        "Failed to create stale container: {}",
        String::from_utf8_lossy(&stale.stderr)
    );
    let stale_id = String::from_utf8_lossy(&stale.stdout).trim().to_string();
    assert_eq!(containers_labelled(&label).len(), 2);

    // No configuration left to discover.
    fs::remove_dir_all(workspace.join(".devcontainer")).unwrap();

    // Without `--remove`, `--all` stops every labelled container.
    let down = support::deacon_command()
        .args(["down", "--all", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&down.stderr);
    let stopped = containers_labelled(&label);

    // With `--remove`, it removes them all.
    let down_rm = support::deacon_command()
        .args(["down", "--all", "--remove", "--workspace-folder"])
        .arg(&workspace)
        .output()
        .unwrap();
    let stderr_rm = String::from_utf8_lossy(&down_rm.stderr);
    let remaining = containers_labelled(&label);
    let _ = std::process::Command::new(runtime_bin())
        .args(["rm", "-f", &stale_id])
        .output();

    assert!(down.status.success(), "down --all failed: {stderr}");
    assert_eq!(stopped.len(), 2, "down --all must only stop: {stopped:?}");
    assert!(
        stopped.iter().all(|(_, s)| s != "running"),
        "down --all without a configuration left a container running: {stopped:?}\n{stderr}"
    );
    assert!(
        down_rm.status.success(),
        "down --all --remove failed: {stderr_rm}"
    );
    assert!(
        remaining.is_empty(),
        "down --all --remove without a configuration left {remaining:?}\n{stderr_rm}"
    );
}

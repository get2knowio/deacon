//! What a lifecycle hook sees, and how it is run, under `set-up`, `up` and
//! `run-user-commands` — each pinned to the reference CLI's measured behaviour.
//!
//! - `set-up` hands its hooks the configuration's `remoteEnv` over `--remote-env`, and
//!   NOT `containerEnv`, a create-time property it never applies (#957, #976).
//! - `set-up` runs hooks in the remote user's home when the configuration authors no
//!   `workspaceFolder` (#967).
//! - `set-up` probes with the configuration's `userEnvProbe`, else
//!   `--default-user-env-probe` (`loginInteractiveShell`), and not at all for `none`
//!   (#964).
//! - Every string-form hook runs as `/bin/sh -c <command>`: no login or interactive
//!   flags, never the user's own shell (#966).
//! - `run-user-commands` substitutes the `${devcontainerId}` `up` stamped, the hash of
//!   `{local_folder, config_file}` (#959).
//!
//! The expectations were MEASURED against `@devcontainers/cli` 0.93.0 on the same
//! configurations (recorded in each issue).
//!
//! Requires Docker; self-skips otherwise, like its siblings.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::Path;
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
            .args(["rm", "-f", "-v", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn deacon(root: &Path, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("deacon")
        .expect("deacon binary")
        .current_dir(root)
        .args(args)
        .env("DEACON_LOG", "warn")
        .env("DEACON_HOOK_ENV_TEST_LOCAL", "tok123")
        .env_remove("DEACON_DEFAULT_USER_ENV_PROBE")
        .output()
        .expect("spawn deacon")
}

fn succeed(output: std::process::Output, what: &str) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{what} failed\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(stdout.trim()).expect("one JSON document on stdout")
}

fn in_container(container: &str, script: &str) -> String {
    let output = std::process::Command::new("docker")
        .args(["exec", "-u", "root", container, "sh", "-c", script])
        .output()
        .expect("docker exec");
    assert!(
        output.status.success(),
        "`{script}` failed in the container: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Start a plain container the way `set-up` users do: `docker run -d`, outside any CLI.
fn plain_container(image: &str, command: &[&str]) -> String {
    let mut args = vec!["run", "-d", image];
    args.extend_from_slice(command);
    let output = std::process::Command::new("docker")
        .args(&args)
        .output()
        .expect("docker run");
    assert!(
        output.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn set_up_hooks_get_remote_env_not_container_env_and_run_in_home() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let config = root.join("cfg.json");
    fs::write(
        &config,
        r#"{
  "image": "alpine:3.20",
  "containerEnv": { "CE": "ce" },
  "remoteEnv": { "RE": "re-val", "LE": "le-${localEnv:DEACON_HOOK_ENV_TEST_LOCAL}", "BOTH": "config" },
  "postCreateCommand": "echo \"RE=$RE LE=$LE BOTH=$BOTH CLIONLY=$CLIONLY CE=$CE pwd=$(pwd)\" > /tmp/hookenv"
}"#,
    )
    .expect("write config");
    let container = plain_container("alpine:3.20", &["sleep", "infinity"]);
    let _guard = ContainerGuard(container.clone());

    succeed(
        deacon(
            root,
            &[
                "set-up",
                "--container-id",
                &container,
                "--config",
                config.to_str().expect("utf-8 path"),
                "--remote-env",
                "BOTH=cli",
                "--remote-env",
                "CLIONLY=x",
            ],
        ),
        "set-up",
    );

    // MEASURED, reference 0.93.0: `remoteEnv` (with `${localEnv}` resolved) reaches the
    // hook and wins over `--remote-env`; `containerEnv` does not; the cwd is root's home.
    assert_eq!(
        in_container(&container, "cat /tmp/hookenv"),
        "RE=re-val LE=le-tok123 BOTH=config CLIONLY=x CE= pwd=/root\n"
    );
}

/// A Debian container whose `/etc/bash.bashrc` exports a variable only an
/// interactive bash sees.
fn bashrc_container() -> String {
    plain_container(
        "debian:bookworm-slim",
        &[
            "sh",
            "-c",
            "echo 'export FROMRC=yes' >> /etc/bash.bashrc; sleep infinity",
        ],
    )
}

fn write_probe_config(path: &Path, user_env_probe: Option<&str>) {
    let probe = user_env_probe
        .map(|mode| format!(r#""userEnvProbe": "{mode}","#))
        .unwrap_or_default();
    fs::write(
        path,
        format!(
            r#"{{
  "image": "debian:bookworm-slim",
  {probe}
  "postCreateCommand": "echo \"rc=$FROMRC shell=$(readlink /proc/$$/exe) flags=$-\" > /tmp/hook"
}}"#
        ),
    )
    .expect("write config");
}

fn set_up_hook_output(extra: &[&str], user_env_probe: Option<&str>) -> String {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let config = root.join("cfg.json");
    write_probe_config(&config, user_env_probe);
    let container = bashrc_container();
    let _guard = ContainerGuard(container.clone());
    let mut args = vec![
        "set-up",
        "--container-id",
        &container,
        "--config",
        config.to_str().expect("utf-8 path"),
    ];
    args.extend_from_slice(extra);
    succeed(deacon(root, &args), "set-up");
    in_container(&container, "cat /tmp/hook")
}

#[test]
fn set_up_probes_with_user_env_probe_and_runs_hooks_in_bin_sh() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    // MEASURED, reference 0.93.0: the default probe is `bash -lic`, so the interactive
    // rc reaches the hook; the hook itself is `/bin/sh -c` (dash), with no flags.
    assert_eq!(
        set_up_hook_output(&[], None),
        "rc=yes shell=/usr/bin/dash flags=\n"
    );
    // `none` makes no probe; `loginShell` sources no interactive rc.
    assert_eq!(
        set_up_hook_output(&[], Some("none")),
        "rc= shell=/usr/bin/dash flags=\n"
    );
    assert_eq!(
        set_up_hook_output(&["--default-user-env-probe", "loginShell"], None),
        "rc= shell=/usr/bin/dash flags=\n"
    );
    assert_eq!(
        set_up_hook_output(&["--default-user-env-probe", "none"], None),
        "rc= shell=/usr/bin/dash flags=\n"
    );
}

#[test]
fn up_hooks_run_in_bin_sh_and_run_user_commands_sees_ups_devcontainer_id() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let dc = root.join(".devcontainer");
    fs::create_dir_all(&dc).expect("create .devcontainer");
    fs::write(
        dc.join("devcontainer.json"),
        r#"{
  "image": "debian:bookworm-slim",
  "containerEnv": { "CID": "${devcontainerId}" },
  "onCreateCommand": "echo 'export FROMRC=yes' >> /etc/bash.bashrc",
  "postCreateCommand": "echo \"shell=$(readlink /proc/$$/exe) flags=$-\" > /tmp/hook",
  "postAttachCommand": "if [ \"${devcontainerId}\" = \"$CID\" ]; then echo same; else echo differ; fi > /tmp/id; echo \"rc=$FROMRC\" > /tmp/rc"
}"#,
    )
    .expect("write config");
    let workspace = root.to_str().expect("utf-8 path");

    let doc = succeed(
        deacon(
            root,
            &[
                "up",
                "--workspace-folder",
                workspace,
                "--remove-existing-container",
            ],
        ),
        "up",
    );
    let container = doc["containerId"]
        .as_str()
        .expect("containerId")
        .to_string();
    let _guard = ContainerGuard(container.clone());

    // MEASURED, reference 0.93.0: `up` runs the hook as `/bin/sh -c` (dash), no flags.
    assert_eq!(
        in_container(&container, "cat /tmp/hook"),
        "shell=/usr/bin/dash flags=\n"
    );
    assert_eq!(in_container(&container, "cat /tmp/id"), "same\n");

    // `run-user-commands` must substitute the id `up` stamped into `containerEnv` (#959),
    // and probe with the default `loginInteractiveShell`, so the rc file `onCreateCommand`
    // wrote reaches its hooks (#964).
    in_container(&container, "rm /tmp/id");
    succeed(
        deacon(
            root,
            &["run-user-commands", "--workspace-folder", workspace],
        ),
        "run-user-commands",
    );
    assert_eq!(in_container(&container, "cat /tmp/id"), "same\n");
    assert_eq!(in_container(&container, "cat /tmp/rc"), "rc=yes\n");

    in_container(&container, "rm /tmp/id");
    succeed(
        deacon(
            root,
            &[
                "run-user-commands",
                "--workspace-folder",
                workspace,
                "--container-id",
                &container,
            ],
        ),
        "run-user-commands --container-id",
    );
    assert_eq!(in_container(&container, "cat /tmp/id"), "same\n");
}

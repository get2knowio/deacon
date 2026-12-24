//! `run-user-commands` implements the reference CLI's `--remote-env`, `--dotfiles-*`
//! and `--mount-workspace-git-root` (#894), which deacon used to refuse with
//! `error: unexpected argument`.
//!
//! The hermetic `case-run-user-commands-accepts-*` parity cases pin that each flag
//! PARSES; what each one DOES needs a container, so it is pinned here. Every
//! expectation was measured against the reference CLI 0.92.0 first:
//!
//! - `--remote-env` reaches the hooks (and the dotfiles installer), an empty value
//!   included — but a name the configuration's `remoteEnv` also sets keeps the
//!   CONFIGURATION's value. The reference layers `{...shellEnv, ...cliRemoteEnv,
//!   ...config.remoteEnv}`.
//! - `--dotfiles-repository` installs dotfiles between `postCreateCommand` and
//!   `postStartCommand`, with `--dotfiles-install-command` naming the script and
//!   `--dotfiles-target-path` the clone directory.
//! - `--mount-workspace-git-root false` roots the container workspace folder — the
//!   hooks' working directory and `${containerWorkspaceFolder}` — at the workspace
//!   folder instead of its Git root.
//!
//! The target is a plain `docker run` container, so nothing here depends on `up`. Its
//! workspace is an anonymous VOLUME at `/workspaces/sub`: deacon reads a bind-mounted
//! workspace straight off the container, so the flag only decides the folder where no
//! bind mount answers, and a volume is that case. The dotfiles repository is created
//! INSIDE the container, so it is owned by the container's root whatever uid runs the
//! test — a host bind mount would trip git's `safe.directory` check on CI runners.
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use tempfile::TempDir;

mod support;

/// Has `git`, which the dotfiles installer needs, and is already used across this suite.
const BASE_IMAGE: &str = "mcr.microsoft.com/devcontainers/base:ubuntu";

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A container deacon did not create, removed together with its anonymous volume.
struct ContainerGuard(String);

impl ContainerGuard {
    fn run() -> Self {
        let out = std::process::Command::new("docker")
            .args([
                "run",
                "-d",
                "-v",
                "/workspaces/sub",
                BASE_IMAGE,
                "sleep",
                "infinity",
            ])
            .output()
            .expect("docker run should spawn");
        assert!(
            out.status.success(),
            "docker run failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!id.is_empty(), "docker run printed no container id");
        Self(id)
    }

    fn sh(&self, script: &str) -> String {
        let out = std::process::Command::new("docker")
            .args(["exec", "-u", "root", &self.0, "sh", "-c", script])
            .output()
            .expect("docker exec should spawn");
        assert!(
            out.status.success(),
            "`{script}` failed in the container: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", "-v", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// `<root>/repo/sub` inside a Git repository rooted at `<root>/repo`, holding the
/// configuration at `.devcontainer/devcontainer.json`.
fn git_subdir_workspace(root: &Path, config: &str) -> std::path::PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let sub = repo.join("sub");
    fs::create_dir_all(sub.join(".devcontainer")).unwrap();
    fs::write(sub.join(".devcontainer").join("devcontainer.json"), config).unwrap();
    sub
}

#[test]
fn run_user_commands_implements_remote_env_dotfiles_and_mount_workspace_git_root() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }

    let container = ContainerGuard::run();
    // The dotfiles repository: one install script, under a name the default
    // detection would NOT pick, so only `--dotfiles-install-command` can run it.
    container.sh(
        "mkdir -p /dots-src && cd /dots-src && git init -q \
         && printf '#!/bin/sh\\necho \"dotfiles BOTH=$BOTH CLIONLY=$CLIONLY\" >> /tmp/order.log\\n' > custom.sh \
         && chmod +x custom.sh && git add custom.sh \
         && git -c user.email=t@t -c user.name=t commit -qm init",
    );

    let tmp = TempDir::new().unwrap();
    let workspace = git_subdir_workspace(
        tmp.path(),
        r#"{
  "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
  "remoteUser": "root",
  "remoteEnv": { "BOTH": "config" },
  "postCreateCommand": "echo postCreate >> /tmp/order.log && echo \"BOTH=$BOTH CLIONLY=$CLIONLY EMPTY=[${EMPTY-unset}]\" > /tmp/env.txt",
  "postStartCommand": "echo postStart >> /tmp/order.log",
  "postAttachCommand": "pwd > /tmp/cwd.txt && echo '${containerWorkspaceFolder}' >> /tmp/cwd.txt"
}"#,
    );
    let user_data = tmp.path().join("user-data");

    let output = support::deacon_command()
        .args([
            "--user-data-folder",
            user_data.to_str().unwrap(),
            "run-user-commands",
            "--container-id",
            &container.0,
            "--workspace-folder",
            workspace.to_str().unwrap(),
            "--remote-env",
            "BOTH=cli",
            "--remote-env",
            "CLIONLY=x",
            "--remote-env",
            "EMPTY=",
            "--mount-workspace-git-root",
            "false",
            "--dotfiles-repository",
            "/dots-src",
            "--dotfiles-install-command",
            "custom.sh",
            "--dotfiles-target-path",
            "/opt/my-dotfiles",
        ])
        .output()
        .expect("deacon should run");
    assert!(
        output.status.success(),
        "run-user-commands failed.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // --remote-env: reaches the hook, empty value included; the configuration's
    // `remoteEnv` keeps a name both set.
    assert_eq!(
        container.sh("cat /tmp/env.txt").trim(),
        "BOTH=config CLIONLY=x EMPTY=[]"
    );

    // --dotfiles-*: cloned to the target path, the named script ran with the same
    // environment, between postCreate and postStart.
    container.sh("test -x /opt/my-dotfiles/custom.sh");
    assert_eq!(
        container.sh("cat /tmp/order.log"),
        "postCreate\ndotfiles BOTH=config CLIONLY=x\npostStart\n"
    );

    // --mount-workspace-git-root false: `/workspaces/<workspace basename>`, not
    // `/workspaces/repo/sub` — the cwd and the variable alike.
    assert_eq!(
        container.sh("cat /tmp/cwd.txt"),
        "/workspaces/sub\n/workspaces/sub\n"
    );
}

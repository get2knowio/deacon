//! The one place a container-runtime CLI child process is built.
//!
//! `--docker-arg` (reference CLI 0.91.0+, `@devcontainers/cli` PR #1304) carries
//! GLOBAL arguments for the Docker CLI — `-H <host>`, `--context <name>`,
//! `--config <dir>`, `--log-level debug` — that go BEFORE the subcommand of every
//! invocation: `docker <global args> run …`, `docker <global args> compose …`,
//! `docker <global args> buildx build …`. MEASURED against the pinned reference
//! (0.92.0) with an unreachable `DOCKER_HOST` and `--docker-arg=-H
//! --docker-arg=unix:///var/run/docker.sock`: every one of its `docker` calls on
//! `up` — the `-v` flavor probe, `version`, `buildx version`, `ps`, `inspect`,
//! `buildx build`, `run`, `events`, `exec`, `compose version` and `compose …` —
//! carried both arguments, in order, ahead of the subcommand.
//!
//! The reason this module exists is that a missed spawn site is a SILENT drop:
//! the invocation still runs, against whatever the ambient environment selects,
//! which is precisely the daemon the user asked not to use. So every spawn of the
//! runtime binary goes through [`command`] or [`std_command`], and
//! `crates/core/tests/runtime_cli_chokepoint.rs` fails on any `Command::new` in
//! product code that is not on its short list of programs that are not the
//! runtime (`git`, `sh`, `stty`, …).
//!
//! The arguments apply to the runtime binary whichever flavor it is: the
//! reference passes them to whatever `--docker-path` names, podman included,
//! and to the Compose PLUGIN (`docker <args> compose`). A separate
//! `--docker-compose-path` executable — the fallback when the plugin is absent
//! ([`crate::compose::select_compose_cli`]) — never receives them, in the
//! reference or in deacon.

use std::ffi::OsStr;

/// A `tokio` command for `program` with `global_args` already in place, so
/// whatever the caller appends lands AFTER them — the subcommand first.
pub fn command(program: impl AsRef<OsStr>, global_args: &[String]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.args(global_args);
    command
}

/// The blocking twin of [`command`], for the few call sites that are not async
/// (synchronous `Drop`-time cleanup and the like).
pub fn std_command(program: impl AsRef<OsStr>, global_args: &[String]) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.args(global_args);
    command
}

/// A command as one line, its program and arguments joined by single spaces.
///
/// The reference CLI's wording for a failed invocation, `Command failed: <cmd> <args>`
/// (`spec-common/commonUtils.ts:151`), joins them the same way, with no quoting.
pub fn render(command: &std::process::Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn global_args_precede_the_subcommand() {
        let global = vec!["-H".to_string(), "unix:///tmp/other.sock".to_string()];
        let mut cmd = command("docker", &global);
        cmd.args(["ps", "-q"]);
        assert_eq!(cmd.as_std().get_program(), "docker");
        assert_eq!(
            argv(cmd.as_std()),
            ["-H", "unix:///tmp/other.sock", "ps", "-q"]
        );
    }

    #[test]
    fn global_args_keep_their_order_and_repeats() {
        let global = vec![
            "--log-level=debug".to_string(),
            "-H".to_string(),
            "tcp://a:1".to_string(),
            "-H".to_string(),
            "tcp://b:2".to_string(),
        ];
        let mut cmd = std_command("podman", &global);
        cmd.arg("info");
        assert_eq!(
            argv(&cmd),
            [
                "--log-level=debug",
                "-H",
                "tcp://a:1",
                "-H",
                "tcp://b:2",
                "info"
            ]
        );
    }

    #[test]
    fn no_global_args_is_the_bare_invocation() {
        let mut cmd = command("docker", &[]);
        cmd.arg("version");
        assert_eq!(argv(cmd.as_std()), ["version"]);
    }

    /// Every argv a real `CliRuntime` method spawns carries the global arguments
    /// first — through the methods, not just through `command()` — and the
    /// runtime selection's `-v` flavor probe carries them too.
    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_methods_and_the_flavor_probe_carry_the_global_args() {
        use crate::docker::Docker;
        use crate::runtime::{RuntimeFactory, RuntimeKind};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("argv");
        let shim = dir.path().join("docker-shim");
        // Answers as docker only when the global args reached it; anything else is
        // logged and fails, so an invocation that dropped them cannot pass.
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
                 [ \"$1\" = '-H' ] && [ \"$2\" = 'unix:///tmp/elsewhere.sock' ] || exit 9\n\
                 shift 2\n\
                 case \"$1\" in -v) echo 'Docker version 29.0.0';; version) echo '29.0.0';; esac\n\
                 exit 0\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shim = shim.display().to_string();
        let global = vec!["-H".to_string(), "unix:///tmp/elsewhere.sock".to_string()];

        assert_eq!(
            RuntimeFactory::detect_runtime_for_path(None, &shim, &global).await,
            RuntimeKind::Docker
        );
        let cli = RuntimeFactory::create_runtime_with_path(RuntimeKind::Docker, &shim)
            .with_global_args(global.clone())
            .cli_docker();
        assert_eq!(cli.global_args(), global.as_slice());
        cli.ping().await.expect("ping through the shim");
        assert_eq!(
            cli.server_version_output()
                .await
                .expect("server version through the shim"),
            "29.0.0"
        );

        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert!(
            lines.len() >= 3,
            "expected the probe, ping and version: {lines:?}"
        );
        for line in &lines {
            assert!(
                line.starts_with("-H unix:///tmp/elsewhere.sock "),
                "an invocation dropped the global args: {line:?}"
            );
        }
        assert_eq!(lines[0], "-H unix:///tmp/elsewhere.sock -v");
    }
}

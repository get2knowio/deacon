//! Container environment probing for lifecycle execution
//!
//! This module implements in-container environment probing to capture the user's
//! shell environment (PATH, etc.) for lifecycle command execution. This ensures
//! tools like nvm-installed Node.js are available in lifecycle phases.
//!
//! ## Probe Process
//!
//! 1. Detect the user's shell (from $SHELL, /etc/passwd, or fallback)
//! 2. Execute shell with login flags to source profile/rc files
//! 3. Capture environment variables via `env` command
//! 4. Merge with existing containerEnv/remoteEnv
//!
//! ## Probing Modes
//!
//! - `None`: No environment probing (use containerEnv as-is)
//! - `LoginShell`: Execute `shell -lc 'env'` to capture login environment
//! - `LoginInteractiveShell`: Execute `shell -lic 'env'` (interactive + login)
//!
//! ## Shell Selection
//!
//! - Prefer user's `$SHELL` environment variable
//! - Fall back to /etc/passwd entry for remoteUser
//! - Ultimate fallback: try zsh → bash → sh

use crate::docker::Docker;
use crate::errors::{DeaconError, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use tracing::{debug, info, instrument, warn};

/// Environment probing modes for container
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ContainerProbeMode {
    /// No environment probing
    None,
    /// Login shell only (`shell -lc 'env'`)
    #[default]
    LoginShell,
    /// Interactive shell only (`shell -ic 'env'`) — sources interactive
    /// startup files like `~/.bashrc` without sourcing login profiles.
    /// Matches the spec's `interactiveShell` mode.
    InteractiveShell,
    /// Login + Interactive shell (`shell -lic 'env'`)
    LoginInteractiveShell,
    /// A plain shell, neither login nor interactive (`shell -c 'env'`).
    ///
    /// Not a spec value, and never parsed from a configuration or the command
    /// line: it is what the reference CLI runs for a `userEnvProbe` value it does
    /// not recognize, which falls through every comparison to its `-c` branch
    /// (#916). Reached only through
    /// [`crate::config::DevContainerConfig::effective_user_env_probe`].
    #[serde(skip)]
    PlainShell,
}

impl std::str::FromStr for ContainerProbeMode {
    type Err = String;

    /// Parse a string into a ContainerProbeMode.
    ///
    /// Accepts several common spellings (case-insensitive).
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(ContainerProbeMode::None),
            "loginshell" | "login-shell" | "login_shell" => Ok(ContainerProbeMode::LoginShell),
            "logininteractiveshell"
            | "login-interactive-shell"
            | "login_interactive"
            | "logininteractive" => Ok(ContainerProbeMode::LoginInteractiveShell),
            "interactive" | "interactiveshell" | "interactive-shell" | "interactive_shell" => {
                Ok(ContainerProbeMode::InteractiveShell)
            }
            other => Err(format!("Unknown container probe mode: {}", other)),
        }
    }
}

/// Helper to parse common CLI-style probe strings (keeps a stable API surface)
pub fn parse_container_probe_mode(s: &str) -> std::result::Result<ContainerProbeMode, String> {
    s.parse()
}

/// The file name of one env-probe cache entry:
/// `env_probe_<container>_<user>_<mode>.json`.
///
/// Keyed by the probe mode as well as the container and user, as the reference
/// keys its own cache (`env-${userEnvProbe}.json`): the modes source different
/// startup files, so an entry for one is not an answer for another, and changing
/// `userEnvProbe` must not keep serving the old mode's environment. The container
/// and user are encoded (see [`cache_key_component`]) so neither can leave the
/// cache folder or collide with another entry.
fn env_probe_cache_file_name(
    container_id: &str,
    user: Option<&str>,
    mode: ContainerProbeMode,
) -> String {
    let mode = match mode {
        ContainerProbeMode::None => "none",
        ContainerProbeMode::LoginShell => "loginShell",
        ContainerProbeMode::InteractiveShell => "interactiveShell",
        ContainerProbeMode::LoginInteractiveShell => "loginInteractiveShell",
        ContainerProbeMode::PlainShell => "plainShell",
    };
    format!(
        "env_probe_{}_{}_{}.json",
        cache_key_component(container_id),
        cache_key_component(user.unwrap_or("root")),
        mode
    )
}

/// One component of a cache file name: ASCII letters, digits, `-` and `.` pass
/// through; every other byte, `_` (the separator) and `%` included, is written as
/// `%XX`. Injective, so two different values never share a file, and free of path
/// separators, so a user such as `../x` stays a plain file name inside the folder.
fn cache_key_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.' {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Write a cache entry atomically: to a unique temp file beside it, then renamed
/// into place. Concurrent `exec`s share the entry, and a plain write truncates
/// then streams, so a reader could see a partial document.
async fn write_cache_atomically(path: &std::path::Path, contents: String) -> std::io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "cache path has no parent")
        })?;
        let mut temp = tempfile::Builder::new()
            .prefix(".env_probe_")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        std::io::Write::write_all(&mut temp, contents.as_bytes())?;
        temp.persist(&path).map_err(|e| e.error)?;
        Ok(())
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Result of container environment probe
#[derive(Debug, Clone)]
pub struct ContainerProbeResult {
    /// Environment variables captured from container shell
    pub env_vars: HashMap<String, String>,
    /// Shell used for probing
    pub shell_used: String,
    /// Number of variables captured
    pub var_count: usize,
}

/// A probe this invocation has already run, handed to a later consumer so the
/// container is not probed again.
///
/// `up` resolves the environment once (for its result and `remoteEnv`) and then
/// runs the lifecycle hooks, which need the same probed environment. Probing a second time cost a `docker exec` per shell candidate
/// plus another login-shell `env`, on every `up`. The reference probes once per
/// invocation too. A consumer uses it only when it would have probed as the same
/// `user` in the same `mode`; anything else probes afresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorProbe {
    /// User the probe ran as (`None` = the container's default user).
    pub user: Option<String>,
    /// Probe mode it ran in.
    pub mode: ContainerProbeMode,
    /// Environment it captured.
    pub env_vars: HashMap<String, String>,
}

impl PriorProbe {
    /// Record a completed probe. `None` for `ContainerProbeMode::None`, which
    /// captured nothing worth reusing.
    pub fn from_result(
        user: Option<&str>,
        mode: ContainerProbeMode,
        result: &ContainerProbeResult,
    ) -> Option<Self> {
        if mode == ContainerProbeMode::None {
            return None;
        }
        Some(Self {
            user: user.map(String::from),
            mode,
            env_vars: result.env_vars.clone(),
        })
    }

    /// The environment captured for `user` in `mode`, if this probe matches both.
    pub fn env_for(
        &self,
        user: Option<&str>,
        mode: ContainerProbeMode,
    ) -> Option<&HashMap<String, String>> {
        (self.user.as_deref() == user && self.mode == mode).then_some(&self.env_vars)
    }
}

/// Container environment prober
#[derive(Debug)]
pub struct ContainerEnvironmentProber {
    /// Timeout for probe execution (reserved for future use)
    #[allow(dead_code)]
    probe_timeout: Duration,
}

impl Default for ContainerEnvironmentProber {
    fn default() -> Self {
        Self::new()
    }
}

/// The one-exec shell detection script run by
/// [`ContainerEnvironmentProber::detect_container_shell`].
///
/// With `consult_passwd`, it also tries the login shell the passwd database
/// records for the user the exec runs as (`id -un`, which is the user passed to
/// `docker exec -u`), so no user name is ever spliced into the command. It prints
/// the chosen shell on its last line.
///
/// It uses no `case`: [`detect_and_probe_script`] embeds it in a `$( … )`, and bash
/// before 4.0 (macOS's `/bin/sh`, and any image whose `sh` is an old bash) reads an
/// unparenthesized `case` pattern's `)` as the end of the substitution and fails with
/// a syntax error.
pub fn shell_detection_script(consult_passwd: bool) -> &'static str {
    if consult_passwd {
        concat!(
            r#"s="$SHELL"; if [ -n "$s" ] && [ "$s" != /bin/sh ] && [ "$s" != sh ] && test -x "$s"; then echo "$s"; exit 0; fi; "#,
            r#"u=$(id -un 2>/dev/null); "#,
            r#"p=$( (getent passwd "$u" || grep "^$u:" /etc/passwd) 2>/dev/null | head -n 1 | cut -d: -f7); "#,
            r#"if [ -n "$p" ] && test -x "$p"; then echo "$p"; exit 0; fi; "#,
            r#"for s in /bin/zsh /usr/bin/zsh /bin/bash /bin/sh; do if test -x "$s"; then echo "$s"; exit 0; fi; done; echo sh"#,
        )
    } else {
        concat!(
            r#"s="$SHELL"; if [ -n "$s" ] && [ "$s" != /bin/sh ] && [ "$s" != sh ] && test -x "$s"; then echo "$s"; exit 0; fi; "#,
            r#"for s in /bin/zsh /usr/bin/zsh /bin/bash /bin/sh; do if test -x "$s"; then echo "$s"; exit 0; fi; done; echo sh"#,
        )
    }
}

/// The flags the probe runs the detected shell with, or `None` for
/// [`ContainerProbeMode::None`], which runs no probe.
fn probe_shell_flags(mode: ContainerProbeMode) -> Option<&'static str> {
    match mode {
        ContainerProbeMode::None => None,
        ContainerProbeMode::LoginShell => Some("-lc"),
        ContainerProbeMode::InteractiveShell => Some("-ic"),
        ContainerProbeMode::LoginInteractiveShell => Some("-lic"),
        ContainerProbeMode::PlainShell => Some("-c"),
    }
}

/// The error a failed probe command reports.
fn probe_command_failed(result: &crate::docker::ExecResult) -> DeaconError {
    DeaconError::Internal(crate::errors::InternalError::Generic {
        message: format!(
            "Container command failed with exit code {}: {}",
            result.exit_code,
            result.stderr.trim()
        ),
    })
}

/// The first word of the line [`detect_and_probe_script`] prints between the
/// detection's output and the probe's.
pub const DETECT_AND_PROBE_MARKER: &str = "__DEACON_SHELL_PROBE_8d1f4c2a__";

/// Shell detection ([`shell_detection_script`]) and the userEnvProbe in ONE script, for
/// one `docker exec` where they used to take two (about 80 ms each).
///
/// The detection runs in a command substitution with its stderr discarded (it
/// discards it itself, and its stderr was never reported), so its `exit 0`s leave the
/// substitution and nothing it sets reaches the probe. Its output is printed back
/// verbatim, then one line, `<marker> <detection exit code> run|skip`. With `run`,
/// the probe follows as the script's last command, `"<shell>" <flags> 'env 2>/dev/null'`
/// — what the separate probe exec ran under `sh -c` — so the exec's exit status,
/// stdout after the marker line and stderr are the probe's. It runs only when the
/// detection exited 0 and printed exactly one plain path (letters, digits, `/._+-`):
/// then the shell the caller picks from the output by its rule is that very string,
/// and quoting it changes nothing. Anything else prints `skip`, and the caller probes
/// with its own pick in a separate exec, as before.
pub fn detect_and_probe_script(consult_passwd: bool, shell_flags: &str) -> String {
    let detection = shell_detection_script(consult_passwd);
    format!(
        "__deacon_shell=$( {{ {detection}\n}} 2>/dev/null ); __deacon_rc=$?; \
         printf '%s\n' \"$__deacon_shell\"; \
         case \"$__deacon_rc:$__deacon_shell\" in \
         0:*[!A-Za-z0-9/._+-]*|0:) printf '%s %s skip\n' {DETECT_AND_PROBE_MARKER} \"$__deacon_rc\" ;; \
         0:*) printf '%s %s run\n' {DETECT_AND_PROBE_MARKER} \"$__deacon_rc\"; \
         \"$__deacon_shell\" {shell_flags} 'env 2>/dev/null' ;; \
         *) printf '%s %s skip\n' {DETECT_AND_PROBE_MARKER} \"$__deacon_rc\" ;; \
         esac"
    )
}

/// What one run of [`detect_and_probe_script`] printed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DetectAndProbe<'a> {
    /// The detection's stdout (trailing newlines stripped by the substitution).
    detection_output: &'a str,
    /// The detection's exit status.
    detection_exit: i32,
    /// Whether the script went on to run the probe.
    probe_ran: bool,
    /// The probe's stdout, when it ran.
    probe_output: &'a str,
}

/// Split [`detect_and_probe_script`]'s stdout at its marker line; `None` when there is
/// no well-formed one (the script never got that far).
fn parse_detect_and_probe(stdout: &str) -> Option<DetectAndProbe<'_>> {
    let mut offset = 0;
    for line in stdout.split_inclusive('\n') {
        let mut words = line.trim_end_matches(['\n', '\r']).split(' ');
        if words.next() == Some(DETECT_AND_PROBE_MARKER) {
            let detection_exit = words.next()?.parse().ok()?;
            let probe_ran = match words.next()? {
                "run" => true,
                "skip" => false,
                _ => return None,
            };
            if words.next().is_some() || offset == 0 {
                return None;
            }
            // The detection's output, without the newline `printf '%s\n'` added.
            let detection_output = &stdout[..offset - 1];
            return Some(DetectAndProbe {
                detection_output,
                detection_exit,
                probe_ran,
                probe_output: &stdout[offset + line.len()..],
            });
        }
        offset += line.len();
    }
    None
}

impl ContainerEnvironmentProber {
    /// Create a new container environment prober
    pub fn new() -> Self {
        Self {
            probe_timeout: Duration::from_secs(10),
        }
    }

    /// Create a new container environment prober with custom timeout
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            probe_timeout: timeout,
        }
    }

    /// Probe environment in container
    ///
    /// Executes shell probe in the container to capture environment variables
    /// that are set by shell initialization files (e.g., ~/.bashrc, ~/.zshrc)
    #[instrument(skip(self, docker))]
    pub async fn probe_container_environment<D>(
        &self,
        docker: &D,
        container_id: &str,
        mode: ContainerProbeMode,
        user: Option<&str>,
        cache_folder: Option<&std::path::Path>,
    ) -> Result<ContainerProbeResult>
    where
        D: Docker,
    {
        // Validate container ID
        if container_id.is_empty() {
            return Err(DeaconError::Internal(
                crate::errors::InternalError::Generic {
                    message: "Container ID cannot be empty for environment probing".to_string(),
                },
            ));
        }

        if mode == ContainerProbeMode::None {
            debug!("Container environment probing disabled (mode: None)");
            return Ok(ContainerProbeResult {
                env_vars: HashMap::new(),
                shell_used: "none".to_string(),
                var_count: 0,
            });
        }

        // Attempt to load cached probe result if available. NotFound is a normal
        // cache-miss; any other read error is logged and we fall back to fresh probe.
        if let Some(folder) = cache_folder {
            let cache_path = folder.join(env_probe_cache_file_name(container_id, user, mode));
            match tokio::fs::read_to_string(&cache_path).await {
                Ok(contents) => match serde_json::from_str::<HashMap<String, String>>(&contents) {
                    Ok(env_vars) => {
                        let var_count = env_vars.len();
                        debug!(cache_path = %cache_path.display(), var_count = var_count, "Loaded cached env probe");
                        return Ok(ContainerProbeResult {
                            env_vars,
                            shell_used: "cache".to_string(),
                            var_count,
                        });
                    }
                    Err(e) => {
                        warn!(
                            cache_path = %cache_path.display(),
                            error = %e,
                            "Failed to parse cache file, falling back to fresh probe"
                        );
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    warn!(
                        cache_path = %cache_path.display(),
                        error = %e,
                        "Failed to read cache file, falling back to fresh probe"
                    );
                }
            }
        }

        // Cache miss - execute fresh probe
        debug!(container_id = %container_id, user = ?user, "Cache miss: executing fresh probe");

        // Detect the shell and run the probe with it: one `docker exec` (see
        // [`detect_and_probe_script`]), two when the combined run cannot settle it.
        let (shell, env_output) = self
            .detect_shell_and_probe(docker, container_id, mode, user)
            .await?;

        // Parse environment output
        let env_vars = self.parse_env_output(&env_output)?;
        let var_count = env_vars.len();

        info!(
            "Container environment probe completed: shell={}, mode={:?}, variables_captured={}",
            shell, mode, var_count
        );

        // Persist cache if requested
        if let Some(folder) = cache_folder {
            if let Err(e) = tokio::fs::create_dir_all(folder).await {
                warn!(
                    cache_folder = %folder.display(),
                    error = %e,
                    "Failed to create cache directory"
                );
            } else {
                let cache_path = folder.join(env_probe_cache_file_name(container_id, user, mode));
                match serde_json::to_string(&env_vars) {
                    Ok(contents) => {
                        if let Err(e) = write_cache_atomically(&cache_path, contents).await {
                            warn!(
                                cache_path = %cache_path.display(),
                                error = %e,
                                "Failed to write cache file"
                            );
                        } else {
                            debug!(
                                cache_path = %cache_path.display(),
                                var_count = env_vars.len(),
                                "Persisted env probe cache"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(
                            error = %e,
                            "Failed to serialize env vars for cache"
                        );
                    }
                }
            }
        }

        Ok(ContainerProbeResult {
            env_vars,
            shell_used: shell,
            var_count,
        })
    }

    /// Detect the shell to use in the container
    ///
    /// Order of detection, unchanged from when each step was its own `docker exec`:
    /// 1. `$SHELL`, if it is set, is not `sh`/`/bin/sh`, and is executable
    /// 2. when a user is given, that user's login shell from the passwd database,
    ///    if executable
    /// 3. the first executable of `/bin/zsh`, `/usr/bin/zsh`, `/bin/bash`, `/bin/sh`
    /// 4. `sh`
    ///
    /// All four steps run as ONE script in ONE `docker exec` (see
    /// [`shell_detection_script`]). They used to cost up to six round trips, about
    /// 90 ms each, on every `up` and `exec`.
    pub async fn detect_container_shell<D>(
        &self,
        docker: &D,
        container_id: &str,
        user: Option<&str>,
    ) -> Result<String>
    where
        D: Docker,
    {
        // Validate container ID
        if container_id.is_empty() {
            return Err(DeaconError::Internal(
                crate::errors::InternalError::Generic {
                    message: "Container ID cannot be empty for shell detection".to_string(),
                },
            ));
        }

        let script = shell_detection_script(user.is_some());
        match self
            .exec_simple_command(docker, container_id, &["sh", "-c", script], user)
            .await
        {
            Ok(output) => {
                if let Some(shell) = output.lines().map(str::trim).rfind(|l| !l.is_empty()) {
                    debug!("Detected container shell: {}", shell);
                    return Ok(shell.to_string());
                }
                debug!("Shell detection printed nothing; using ultimate fallback: sh");
            }
            Err(e) => {
                debug!(
                    "Shell detection failed ({}); using ultimate fallback: sh",
                    e
                );
            }
        }
        Ok("sh".to_string())
    }

    /// Detect the shell ([`detect_container_shell`](Self::detect_container_shell)) and
    /// run the probe with it, in ONE `docker exec` when it can (see
    /// [`detect_and_probe_script`]); returns the shell and the probe's stdout.
    ///
    /// The outcome is the two separate execs' outcome. The detection's result is
    /// chosen by the same rule (its last non-empty line, `sh` when it failed or printed
    /// nothing), and the probe's exit status, stdout and stderr are the combined exec's,
    /// since the probe runs last and nothing else writes to its output after the
    /// marker line. Whenever the combined run cannot settle it — the exec did not
    /// return the marker line (no `sh`, a runtime error), the detection failed, or the
    /// shell it chose is not a plain path the script may run quoted — this falls back
    /// to the separate exec(s), so a rare shape costs a round trip, never a
    /// different answer.
    async fn detect_shell_and_probe<D>(
        &self,
        docker: &D,
        container_id: &str,
        mode: ContainerProbeMode,
        user: Option<&str>,
    ) -> Result<(String, String)>
    where
        D: Docker,
    {
        let combined = match probe_shell_flags(mode) {
            Some(flags) => {
                let script = detect_and_probe_script(user.is_some(), flags);
                self.exec_command(docker, container_id, &["sh", "-c", &script], user)
                    .await
                    .ok()
            }
            None => None,
        };
        let parsed = combined
            .as_ref()
            .and_then(|result| parse_detect_and_probe(&result.stdout));
        let Some((result, parsed)) = combined.as_ref().zip(parsed) else {
            debug!("Combined shell detection and probe did not report; running them separately");
            let shell = self
                .detect_container_shell(docker, container_id, user)
                .await?;
            info!("Detected shell in container: {}", shell);
            let env_output = self
                .execute_probe_in_container(docker, container_id, &shell, mode, user)
                .await?;
            return Ok((shell, env_output));
        };

        // `detect_container_shell`'s rule, applied to the detection's own output.
        let shell = if parsed.detection_exit != 0 {
            debug!(
                "Shell detection failed (exit code {}); using ultimate fallback: sh",
                parsed.detection_exit
            );
            "sh".to_string()
        } else if let Some(shell) = parsed
            .detection_output
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
        {
            debug!("Detected container shell: {}", shell);
            shell.to_string()
        } else {
            debug!("Shell detection printed nothing; using ultimate fallback: sh");
            "sh".to_string()
        };
        info!("Detected shell in container: {}", shell);

        if !parsed.probe_ran || parsed.detection_output != shell {
            let env_output = self
                .execute_probe_in_container(docker, container_id, &shell, mode, user)
                .await?;
            return Ok((shell, env_output));
        }
        if !result.success {
            return Err(probe_command_failed(result));
        }
        Ok((shell, parsed.probe_output.to_string()))
    }

    /// Execute probe command in container
    #[instrument(skip(self, docker))]
    async fn execute_probe_in_container<D>(
        &self,
        docker: &D,
        container_id: &str,
        shell: &str,
        mode: ContainerProbeMode,
        user: Option<&str>,
    ) -> Result<String>
    where
        D: Docker,
    {
        // Build shell command based on mode
        let Some(shell_flags) = probe_shell_flags(mode) else {
            return Err(DeaconError::Internal(
                crate::errors::InternalError::Generic {
                    message: "None mode should be handled earlier".to_string(),
                },
            ));
        };

        let probe_cmd = format!("{} {} 'env 2>/dev/null'", shell, shell_flags);
        debug!("Executing probe command: {}", probe_cmd);

        self.exec_simple_command(docker, container_id, &["sh", "-c", &probe_cmd], user)
            .await
    }

    /// Execute a simple command in container and return stdout
    async fn exec_simple_command<D>(
        &self,
        docker: &D,
        container_id: &str,
        command: &[&str],
        user: Option<&str>,
    ) -> Result<String>
    where
        D: Docker,
    {
        let result = self
            .exec_command(docker, container_id, command, user)
            .await?;

        if !result.success {
            return Err(probe_command_failed(&result));
        }

        // Return the captured stdout
        Ok(result.stdout)
    }

    /// Run `command` the way every probe exec runs: as `user`, silently, output captured.
    async fn exec_command<D>(
        &self,
        docker: &D,
        container_id: &str,
        command: &[&str],
        user: Option<&str>,
    ) -> Result<crate::docker::ExecResult>
    where
        D: Docker,
    {
        use crate::docker::ExecConfig;

        let command_strings: Vec<String> = command.iter().map(|s| s.to_string()).collect();

        let exec_config = ExecConfig {
            user: user.map(String::from),
            working_dir: None,
            env: HashMap::new(),
            tty: false,
            interactive: false,
            detach: false,
            silent: true, // Suppress output for environment probes
            stdout_to_stderr: false,
            terminal_size: None,
        };

        docker
            .exec(container_id, &command_strings, exec_config)
            .await
    }

    /// Parse environment output from shell
    ///
    /// Handles:
    /// - Standard KEY=VALUE pairs
    /// - Empty values (KEY=)
    /// - Values containing equals signs (KEY=val=ue)
    /// - Skips invalid lines and keys
    ///
    /// Note: Multiline values are challenging without proper quoting/escaping from the shell.
    /// This implementation handles single-line values robustly.
    fn parse_env_output(&self, output: &str) -> Result<HashMap<String, String>> {
        let mut env_vars = HashMap::new();

        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            // Find the first '=' which separates key from value
            if let Some(eq_pos) = line.find('=') {
                let key = &line[..eq_pos];

                // Only include if key is valid (non-empty and contains only valid characters)
                // Valid environment variable names: alphanumeric and underscore, cannot start with digit
                if !key.is_empty()
                    && key.chars().all(|c| c.is_alphanumeric() || c == '_')
                    && !key.chars().next().unwrap().is_ascii_digit()
                {
                    let value = &line[eq_pos + 1..];
                    env_vars.insert(key.to_string(), value.to_string());
                }
            }
        }

        Ok(env_vars)
    }

    /// Merge probed environment with existing containerEnv/remoteEnv
    ///
    /// Precedence order (highest to lowest):
    /// 1. remoteEnv (explicit user override)
    /// 2. containerEnv (from config)
    /// 3. probed_env (from shell initialization)
    pub fn merge_environments(
        &self,
        probed_env: &HashMap<String, String>,
        container_env: Option<&HashMap<String, String>>,
        remote_env: Option<&HashMap<String, String>>,
    ) -> HashMap<String, String> {
        let mut result = probed_env.clone();

        // Layer 2: containerEnv overrides probed
        if let Some(container_env) = container_env {
            for (key, value) in container_env {
                result.insert(key.clone(), value.clone());
            }
        }

        // Layer 3: remoteEnv overrides all
        if let Some(remote_env) = remote_env {
            for (key, value) in remote_env {
                let old_value = result.insert(key.clone(), value.clone());
                if let Some(old_val) = old_value {
                    debug!(
                        "Remote env variable '{}' overrode value '{}' with '{}'",
                        key, old_val, value
                    );
                }
            }
        }

        result
    }

    /// Build an effective environment for ExecConfig from the given sources.
    ///
    /// Rules:
    /// - Start from `probed_env` (lowest precedence)
    /// - Overlay `cli_env` (`--remote-env`, in CLI argument order)
    /// - Overlay `config_remote_env` (highest precedence; values are `Option<String>`,
    ///   `None` means set empty string)
    /// - Preserve empty string values explicitly set
    ///
    /// The configuration beating the command line is the reference CLI's order, not
    /// the intuitive one: `exec`, `up` and `run-user-commands` all merge
    /// `{...shellEnv, ...cliRemoteEnv, ...config.remoteEnv}` (oracle 0.92.0).
    /// deacon used to apply the CLI last.
    pub fn build_effective_env(
        &self,
        probed_env: &HashMap<String, String>,
        container_env_for_substitution: &HashMap<String, String>,
        config_remote_env: Option<&IndexMap<String, Option<String>>>,
        cli_env: &IndexMap<String, String>,
    ) -> HashMap<String, String> {
        let mut result = probed_env.clone();

        // `--remote-env`, beneath the configuration's `remoteEnv` (see above).
        for (k, v) in cli_env {
            result.insert(k.clone(), v.clone());
        }

        // Apply config.remoteEnv (Option<String> -> String, None -> "null", #932).
        //
        // remoteEnv values may reference `${containerEnv:VAR}` (e.g. the
        // canonical PATH-append `"${containerEnv:PATH}:/custom/bin"`). That
        // reference is unresolvable at config-load time (no container yet), so
        // it survives config substitution as a literal — it must be resolved
        // HERE against the probed container env. Without this, the literal
        // template would be exported into the remote environment.
        if let Some(remote) = config_remote_env {
            // Lightweight context: only `${containerEnv:VAR}` resolution needs
            // the probed env; the `${localEnv:…}` / workspace refs were already
            // resolved during config substitution.
            let ctx = crate::variable::SubstitutionContext {
                local_workspace_folder: String::new(),
                local_env: HashMap::new(),
                devcontainer_id: String::new(),
                container_workspace_folder: None,
                container_env: Some(container_env_for_substitution.clone()),
                feature_vars: HashMap::new(),
                template_options: None,
                // Same reasoning as the workspace tokens below: this context carries an
                // EMPTY `devcontainer_id`, so resolving here could only blank a
                // `${devcontainerId}` that a workspace-less pass kept literal (#751).
                resolve_devcontainer_id: false,
                // This context carries an EMPTY `local_workspace_folder`, so resolving
                // the workspace-derived tokens here would silently blank them. Per the
                // comment above they are already resolved by the time this pass runs;
                // where one does survive (`set-up` keeps them literal on purpose, #510)
                // preserving the token is strictly safer than emptying it.
                resolve_workspace_folder_vars: false,
            };
            let mut report = crate::variable::SubstitutionReport::new();
            for (k, v_opt) in remote {
                match v_opt {
                    Some(v) => {
                        let resolved = crate::variable::VariableSubstitution::substitute_string(
                            v,
                            &ctx,
                            &mut report,
                        );
                        result.insert(k.clone(), resolved);
                    }
                    None => {
                        // An authored `null`: the reference exports the string `null` (#932).
                        result.insert(k.clone(), crate::config::remote_env_value(None));
                    }
                }
            }
        }

        result
    }
}

/// The argv a string-form lifecycle hook runs with: `/bin/sh -c <command>`.
///
/// The reference's own invocation for every string-form hook, in `up`,
/// `run-user-commands` and `set-up` alike (`runLifecycleCommand` in
/// `src/spec-common/injectHeadless.ts`: `['/bin/sh', '-c', postCommand]`). The hook
/// shell is neither a login nor an interactive shell, and it is always `/bin/sh`,
/// whatever shell the user has: the `userEnvProbe` result is what carries the
/// startup files' environment, passed to the exec as `-e` flags, so the startup
/// files are sourced once, by the probe, and not again inside every hook (#966).
pub fn lifecycle_hook_argv(command: &str) -> Vec<String> {
    vec!["/bin/sh".to_string(), "-c".to_string(), command.to_string()]
}

/// Resolve the container user's home directory.
///
/// Mirrors the reference CLI's `getHomeFolder` in injectHeadless.ts:281-294 —
/// trust `$HOME` from the probed environment if set, otherwise shell-out to
/// `getent passwd <user>` (field 6, 1-indexed), and finally fall back to `/root`.
///
/// The writability / passwd-match guards from the reference algorithm are
/// intentionally omitted: the probed env was captured *as* the target user,
/// so HOME is already what they would see at login.
pub async fn resolve_home_folder<D>(
    docker: &D,
    container_id: &str,
    user: Option<&str>,
    container_env: &HashMap<String, String>,
) -> String
where
    D: Docker,
{
    if let Some(home) = container_env.get("HOME").filter(|h| !h.is_empty()) {
        debug!(home = %home, "Using HOME from probed container env");
        return home.clone();
    }

    if let Some(u) = user {
        match getent_passwd_home(docker, container_id, u).await {
            Ok(Some(home)) => {
                debug!(user = u, home = %home, "Resolved home folder via getent passwd");
                return home;
            }
            Ok(None) => {
                debug!(user = u, "User not present in /etc/passwd");
            }
            Err(e) => {
                warn!(user = u, error = %e, "getent passwd lookup failed");
            }
        }
    }

    debug!("Falling back to /root for home folder");
    "/root".to_string()
}

/// Look up the home directory for `user` by running `getent passwd` inside the
/// container, with a `grep` fallback for images lacking glibc's `getent`.
async fn getent_passwd_home<D>(docker: &D, container_id: &str, user: &str) -> Result<Option<String>>
where
    D: Docker,
{
    use crate::docker::ExecConfig;

    if !is_safe_username(user) {
        debug!(
            user,
            "Username contains unsafe characters; skipping passwd lookup"
        );
        return Ok(None);
    }

    let cmd = format!(
        "getent passwd '{0}' 2>/dev/null || grep '^{0}:' /etc/passwd 2>/dev/null",
        user
    );
    let result = docker
        .exec(
            container_id,
            &["sh".to_string(), "-c".to_string(), cmd],
            ExecConfig {
                user: None,
                working_dir: None,
                env: HashMap::new(),
                tty: false,
                interactive: false,
                detach: false,
                silent: true,
                stdout_to_stderr: false,
                terminal_size: None,
            },
        )
        .await?;

    if !result.success {
        return Ok(None);
    }
    Ok(parse_passwd_home(&result.stdout))
}

/// Parse the HOME field (index 5, 0-based) from the first `:`-separated record
/// in a /etc/passwd-style payload. Returns None when the input is empty,
/// malformed, or has an empty home field.
fn parse_passwd_home(passwd_output: &str) -> Option<String> {
    let line = passwd_output.lines().next()?;
    let parts: Vec<&str> = line.split(':').collect();
    let home = parts.get(5)?;
    if home.is_empty() {
        None
    } else {
        Some((*home).to_string())
    }
}

/// Restrict usernames to the POSIX-portable charset that's safe to interpolate
/// directly into a single-quoted shell argument. Linux normally limits usernames
/// to `[a-z_][a-z0-9_-]*[$]?` but we are lenient for digits/upper-case.
fn is_safe_username(user: &str) -> bool {
    !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_probe_mode_default() {
        assert_eq!(
            ContainerProbeMode::default(),
            ContainerProbeMode::LoginShell
        );
    }

    #[test]
    fn test_parse_env_output() {
        let prober = ContainerEnvironmentProber::new();
        let output = "PATH=/usr/bin:/bin\nHOME=/home/user\nINVALID_LINE\n=INVALID_KEY\nEMPTY=\n";

        let result = prober.parse_env_output(output).unwrap();

        assert_eq!(result.get("PATH"), Some(&"/usr/bin:/bin".to_string()));
        assert_eq!(result.get("HOME"), Some(&"/home/user".to_string()));
        assert_eq!(result.get("EMPTY"), Some(&"".to_string()));
        assert!(!result.contains_key("INVALID_KEY"));
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn test_merge_environments_precedence() {
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        probed_env.insert("HOME".to_string(), "/home/user".to_string());

        let mut container_env = HashMap::new();
        container_env.insert("PATH".to_string(), "/custom/bin:/usr/bin".to_string());
        container_env.insert("MY_VAR".to_string(), "container_value".to_string());

        let mut remote_env = HashMap::new();
        remote_env.insert("PATH".to_string(), "/remote/bin:/usr/bin".to_string());
        remote_env.insert("REMOTE_VAR".to_string(), "remote_value".to_string());

        let result =
            prober.merge_environments(&probed_env, Some(&container_env), Some(&remote_env));

        // Remote env should have highest precedence
        assert_eq!(
            result.get("PATH"),
            Some(&"/remote/bin:/usr/bin".to_string())
        );
        // Container env vars should be included
        assert_eq!(result.get("MY_VAR"), Some(&"container_value".to_string()));
        // Remote-only vars should be included
        assert_eq!(result.get("REMOTE_VAR"), Some(&"remote_value".to_string()));
        // Probed-only vars should be preserved
        assert_eq!(result.get("HOME"), Some(&"/home/user".to_string()));
    }

    #[test]
    fn test_merge_environments_container_overrides_probed() {
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert("VAR".to_string(), "probed".to_string());

        let mut container_env = HashMap::new();
        container_env.insert("VAR".to_string(), "container".to_string());

        let result = prober.merge_environments(&probed_env, Some(&container_env), None);

        // Container env should override probed
        assert_eq!(result.get("VAR"), Some(&"container".to_string()));
    }

    #[test]
    fn test_merge_environments_remote_overrides_all() {
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert("VAR".to_string(), "probed".to_string());

        let mut container_env = HashMap::new();
        container_env.insert("VAR".to_string(), "container".to_string());

        let mut remote_env = HashMap::new();
        remote_env.insert("VAR".to_string(), "remote".to_string());

        let result =
            prober.merge_environments(&probed_env, Some(&container_env), Some(&remote_env));

        // Remote env should override both container and probed
        assert_eq!(result.get("VAR"), Some(&"remote".to_string()));
    }

    #[test]
    fn test_parse_env_output_with_equals_in_value() {
        let prober = ContainerEnvironmentProber::new();
        let output = "KEY=value=with=equals\nANOTHER=normal";

        let result = prober.parse_env_output(output).unwrap();

        assert_eq!(result.get("KEY"), Some(&"value=with=equals".to_string()));
        assert_eq!(result.get("ANOTHER"), Some(&"normal".to_string()));
    }

    #[test]
    fn test_parse_env_output_empty_values() {
        let prober = ContainerEnvironmentProber::new();
        let output = "EMPTY=\nNONEMPTY=value\nALSO_EMPTY=";

        let result = prober.parse_env_output(output).unwrap();

        assert_eq!(result.get("EMPTY"), Some(&"".to_string()));
        assert_eq!(result.get("NONEMPTY"), Some(&"value".to_string()));
        assert_eq!(result.get("ALSO_EMPTY"), Some(&"".to_string()));
    }

    #[test]
    fn test_parse_env_output_invalid_keys_ignored() {
        let prober = ContainerEnvironmentProber::new();
        let output = "VALID=value\nINVALID-KEY=bad\n123START=bad\nVALID_KEY=good";

        let result = prober.parse_env_output(output).unwrap();

        assert_eq!(result.get("VALID"), Some(&"value".to_string()));
        assert_eq!(result.get("VALID_KEY"), Some(&"good".to_string()));
        assert!(!result.contains_key("INVALID-KEY"));
        assert!(!result.contains_key("123START"));
    }

    #[test]
    fn prior_probe_matches_only_its_own_user_and_mode() {
        let result = |shell: &str| ContainerProbeResult {
            env_vars: HashMap::from([("A".to_string(), "1".to_string())]),
            shell_used: shell.to_string(),
            var_count: 1,
        };
        let mode = ContainerProbeMode::LoginShell;
        let fresh = PriorProbe::from_result(Some("dev"), mode, &result("/bin/zsh")).unwrap();
        assert!(fresh.env_for(Some("dev"), mode).is_some());
        assert!(fresh.env_for(Some("root"), mode).is_none(), "another user");
        assert!(
            fresh.env_for(None, mode).is_none(),
            "the default user is another user"
        );
        assert!(
            fresh
                .env_for(Some("dev"), ContainerProbeMode::LoginInteractiveShell)
                .is_none(),
            "another mode captures another environment"
        );

        let cached = PriorProbe::from_result(Some("dev"), mode, &result("cache")).unwrap();
        assert!(cached.env_for(Some("dev"), mode).is_some());

        assert!(PriorProbe::from_result(None, ContainerProbeMode::None, &result("none")).is_none());
    }

    /// #966: whatever the probe mode, a hook is `/bin/sh -c`, never a login or
    /// interactive shell and never the user's own shell.
    #[test]
    fn a_lifecycle_hook_runs_in_plain_bin_sh() {
        assert_eq!(
            lifecycle_hook_argv("echo hello"),
            vec!["/bin/sh", "-c", "echo hello"]
        );
    }

    #[test]
    fn test_build_effective_env_precedence_and_empty_preservation() {
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert("A".to_string(), "from_probed".to_string());
        probed_env.insert("KEEP".to_string(), "keep_me".to_string());

        let mut config_remote_env: IndexMap<String, Option<String>> = IndexMap::new();
        // Config sets A to Some -> should override probed
        config_remote_env.insert("A".to_string(), Some("from_config".to_string()));
        // Config sets B to None (an authored `null`) -> the string `null`, as the
        // reference interpolates it (#932)
        config_remote_env.insert("B".to_string(), None);

        let mut cli_env: IndexMap<String, String> = IndexMap::new();
        // CLI sets B to 'from_cli' -> the config's explicit null wins, as in the
        // reference (`{...cliRemoteEnv, ...config.remoteEnv}`)
        cli_env.insert("B".to_string(), "from_cli".to_string());
        // CLI sets A too -> the config's value wins
        cli_env.insert("A".to_string(), "from_cli_a".to_string());
        // CLI sets C to value -> should be present
        cli_env.insert("C".to_string(), "from_cli_c".to_string());

        let result = prober.build_effective_env(
            &probed_env,
            &probed_env,
            Some(&config_remote_env),
            &cli_env,
        );

        // A should come from config (overrides probed)
        assert_eq!(result.get("A"), Some(&"from_config".to_string()));
        // B should come from config's explicit None (the CLI does not override it)
        assert_eq!(result.get("B"), Some(&"null".to_string()));
        // C should be present from CLI
        assert_eq!(result.get("C"), Some(&"from_cli_c".to_string()));
        // KEEP should be preserved from probed since not overridden
        assert_eq!(result.get("KEEP"), Some(&"keep_me".to_string()));
    }

    #[test]
    fn test_build_effective_env_resolves_container_env_refs() {
        // remoteEnv values referencing ${containerEnv:VAR} must be resolved
        // against the probed container env (the canonical PATH-append idiom).
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert("PATH".to_string(), "/usr/local/bin:/usr/bin".to_string());

        let mut config_remote_env: IndexMap<String, Option<String>> = IndexMap::new();
        config_remote_env.insert(
            "PATH".to_string(),
            Some("${containerEnv:PATH}:/custom/bin".to_string()),
        );
        config_remote_env.insert(
            "DERIVED".to_string(),
            Some("prefix-${containerEnv:PATH}".to_string()),
        );

        let cli_env: IndexMap<String, String> = IndexMap::new();
        let result = prober.build_effective_env(
            &probed_env,
            &probed_env,
            Some(&config_remote_env),
            &cli_env,
        );

        assert_eq!(
            result.get("PATH"),
            Some(&"/usr/local/bin:/usr/bin:/custom/bin".to_string()),
            "remoteEnv ${{containerEnv:PATH}} must resolve against probed env"
        );
        assert_eq!(
            result.get("DERIVED"),
            Some(&"prefix-/usr/local/bin:/usr/bin".to_string())
        );
        // No unresolved template should remain.
        assert!(!result.get("PATH").unwrap().contains("${"));
    }

    #[test]
    fn test_build_effective_env_keeps_workspace_tokens_it_cannot_answer() {
        // #751: this pass's context has no workspace and no devcontainer id. A token a
        // workspace-less pass deliberately kept literal (`exec --container-id`) must
        // survive it rather than be blanked.
        let prober = ContainerEnvironmentProber::new();
        let probed_env = HashMap::new();

        let mut config_remote_env: IndexMap<String, Option<String>> = IndexMap::new();
        for (k, v) in [
            ("LWF", "${localWorkspaceFolder}"),
            ("LWFB", "${localWorkspaceFolderBasename}"),
            ("DID", "${devcontainerId}"),
        ] {
            config_remote_env.insert(k.to_string(), Some(v.to_string()));
        }

        let result = prober.build_effective_env(
            &probed_env,
            &probed_env,
            Some(&config_remote_env),
            &IndexMap::new(),
        );

        assert_eq!(result["LWF"], "${localWorkspaceFolder}");
        assert_eq!(result["LWFB"], "${localWorkspaceFolderBasename}");
        assert_eq!(result["DID"], "${devcontainerId}");
    }

    #[test]
    fn test_build_effective_env_uses_container_env_not_probed_for_container_substitute() {
        // Parity (#298): ${containerEnv:PATH} should resolve from container env
        // (Config.Env), not userEnvProbe-augmented PATH.
        let prober = ContainerEnvironmentProber::new();

        let mut probed_env = HashMap::new();
        probed_env.insert(
            "PATH".to_string(),
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/home/vscode/.local/bin"
                .to_string(),
        );
        let mut container_env = HashMap::new();
        container_env.insert(
            "PATH".to_string(),
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string(),
        );

        let mut config_remote_env: IndexMap<String, Option<String>> = IndexMap::new();
        config_remote_env.insert(
            "R2_PATH".to_string(),
            Some("${containerEnv:PATH}".to_string()),
        );

        let cli_env: IndexMap<String, String> = IndexMap::new();
        let result = prober.build_effective_env(
            &probed_env,
            &container_env,
            Some(&config_remote_env),
            &cli_env,
        );

        assert_eq!(
            result.get("R2_PATH"),
            Some(&"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string())
        );
    }

    /// Spec parity: the `userEnvProbe` config field (deserialized via serde from
    /// devcontainer.json) accepts every containers.dev value. Anchored to the
    /// spec's authoritative set so a future missing variant fails here rather
    /// than rejecting a valid config (cf. the onAutoForward gap). The `FromStr`
    /// CLI path is covered separately by `test_parse_container_probe_mode_*`.
    #[test]
    fn test_user_env_probe_serde_accepts_all_spec_values() {
        let cases = [
            ("none", ContainerProbeMode::None),
            ("loginShell", ContainerProbeMode::LoginShell),
            (
                "loginInteractiveShell",
                ContainerProbeMode::LoginInteractiveShell,
            ),
            ("interactiveShell", ContainerProbeMode::InteractiveShell),
        ];
        for (value, expected) in cases {
            let json = format!("\"{value}\"");
            let parsed: ContainerProbeMode = serde_json::from_str(&json)
                .unwrap_or_else(|e| panic!("userEnvProbe {value:?} must deserialize: {e}"));
            assert_eq!(parsed, expected, "value {value:?}");
            // Round-trips back to the same camelCase token.
            assert_eq!(serde_json::to_value(parsed).unwrap(), value);
        }
    }

    #[test]
    fn test_parse_container_probe_mode_valid_inputs() {
        // Valid variants map to expected enum
        assert_eq!(
            "none".parse::<ContainerProbeMode>().unwrap(),
            ContainerProbeMode::None
        );
        assert_eq!(
            "LoginShell".parse::<ContainerProbeMode>().unwrap(),
            ContainerProbeMode::LoginShell
        );
        assert_eq!(
            "login-interactive-shell"
                .parse::<ContainerProbeMode>()
                .unwrap(),
            ContainerProbeMode::LoginInteractiveShell
        );
        // `interactiveShell` is its own distinct mode per spec (`shell -ic 'env'`).
        // Previously aliased to `LoginShell` "for compatibility" — that was
        // spec-incorrect and lost user-intended behavior.
        assert_eq!(
            "interactiveShell".parse::<ContainerProbeMode>().unwrap(),
            ContainerProbeMode::InteractiveShell
        );
    }

    #[test]
    fn test_parse_container_probe_mode_invalid_input() {
        let res = "i-should-fail".parse::<ContainerProbeMode>();
        assert!(res.is_err());
    }

    /// BEAD-9-T01: HOME from probed env wins when present and non-empty.
    #[tokio::test]
    async fn resolve_home_folder_uses_probed_home() {
        use crate::docker::mock::MockDocker;
        let docker = MockDocker::new();
        let mut env = HashMap::new();
        env.insert("HOME".to_string(), "/home/vscode".to_string());
        let home = resolve_home_folder(&docker, "cid", Some("vscode"), &env).await;
        assert_eq!(home, "/home/vscode");
        // Must not have shelled out for passwd lookup.
        let history = docker.get_exec_history();
        assert!(history.is_empty(), "no exec should have occurred");
    }

    /// BEAD-9-T02: when HOME is absent, fall back to `getent passwd <user>` and parse field 6.
    #[tokio::test]
    async fn resolve_home_folder_uses_getent_when_home_missing() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let docker = MockDocker::new();
        let cmd = "sh -c getent passwd 'node' 2>/dev/null || grep '^node:' /etc/passwd 2>/dev/null";
        docker.set_exec_response(
            cmd.to_string(),
            MockExecResponse {
                exit_code: 0,
                success: true,
                stdout: Some("node:x:1000:1000:Node user:/home/node:/bin/bash\n".to_string()),
                ..Default::default()
            },
        );
        let env = HashMap::new();
        let home = resolve_home_folder(&docker, "cid", Some("node"), &env).await;
        assert_eq!(home, "/home/node");
    }

    /// BEAD-9-T03: empty HOME is treated as absent (falls through to getent / /root).
    #[tokio::test]
    async fn resolve_home_folder_treats_empty_home_as_absent() {
        use crate::docker::mock::MockDocker;
        let docker = MockDocker::new();
        let mut env = HashMap::new();
        env.insert("HOME".to_string(), String::new());
        // No user → no getent lookup → /root fallback.
        let home = resolve_home_folder(&docker, "cid", None, &env).await;
        assert_eq!(home, "/root");
    }

    /// BEAD-9-T04: when getent fails (no user known), fall back to `/root` — never
    /// guess `/home/{user}`, because container images frequently put homes elsewhere.
    #[tokio::test]
    async fn resolve_home_folder_falls_back_to_root_when_getent_fails() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let docker = MockDocker::new();
        let cmd = "sh -c getent passwd 'nosuchuser' 2>/dev/null || grep '^nosuchuser:' /etc/passwd 2>/dev/null";
        docker.set_exec_response(
            cmd.to_string(),
            MockExecResponse {
                exit_code: 2,
                success: false,
                stdout: Some(String::new()),
                ..Default::default()
            },
        );
        let env = HashMap::new();
        let home = resolve_home_folder(&docker, "cid", Some("nosuchuser"), &env).await;
        assert_eq!(home, "/root");
    }

    /// BEAD-9-T05: usernames with shell metacharacters are rejected before injection.
    /// Falls back to /root rather than shell-out with quoting holes.
    #[tokio::test]
    async fn resolve_home_folder_rejects_unsafe_usernames() {
        use crate::docker::mock::MockDocker;
        let docker = MockDocker::new();
        let env = HashMap::new();
        let home = resolve_home_folder(&docker, "cid", Some("evil'; rm -rf /;'"), &env).await;
        assert_eq!(home, "/root");
        assert!(
            docker.get_exec_history().is_empty(),
            "unsafe username must not reach docker exec"
        );
    }

    #[test]
    fn parse_passwd_home_extracts_field_six() {
        let line = "vscode:x:1000:1000::/home/vscode:/bin/bash";
        assert_eq!(parse_passwd_home(line).as_deref(), Some("/home/vscode"));
    }

    #[test]
    fn parse_passwd_home_returns_none_for_empty_home() {
        let line = "vscode:x:1000:1000::/:/bin/bash";
        // Field 5 (0-indexed) is "/", which is non-empty, so this returns Some("/")
        assert_eq!(parse_passwd_home(line).as_deref(), Some("/"));

        let line = "vscode:x:1000:1000:::/bin/bash";
        // Empty home field → None
        assert!(parse_passwd_home(line).is_none());
    }

    #[test]
    fn parse_passwd_home_handles_malformed_input() {
        assert!(parse_passwd_home("").is_none());
        assert!(parse_passwd_home("not-a-passwd-line").is_none());
        assert!(parse_passwd_home("a:b:c").is_none());
    }

    #[test]
    fn is_safe_username_accepts_typical_devcontainer_users() {
        assert!(is_safe_username("vscode"));
        assert!(is_safe_username("node"));
        assert!(is_safe_username("user_1"));
        assert!(is_safe_username("dev-user.alt"));
        assert!(is_safe_username("root"));
    }

    #[test]
    fn is_safe_username_rejects_shell_metacharacters() {
        assert!(!is_safe_username(""));
        assert!(!is_safe_username("a'b"));
        assert!(!is_safe_username("a;rm -rf /"));
        assert!(!is_safe_username("$(whoami)"));
        assert!(!is_safe_username("a b"));
    }

    fn marker_line(rc: i32, verdict: &str) -> String {
        format!("{DETECT_AND_PROBE_MARKER} {rc} {verdict}\n")
    }

    #[test]
    fn detect_and_probe_output_splits_at_the_marker_line() {
        let stdout = format!(
            "/bin/bash\n{}HOME=/root\nPATH=/bin\n",
            marker_line(0, "run")
        );
        let parsed = parse_detect_and_probe(&stdout).expect("well-formed");
        assert_eq!(parsed.detection_output, "/bin/bash");
        assert_eq!(parsed.detection_exit, 0);
        assert!(parsed.probe_ran);
        assert_eq!(parsed.probe_output, "HOME=/root\nPATH=/bin\n");
    }

    #[test]
    fn detect_and_probe_output_keeps_a_skipped_run_and_an_empty_detection() {
        let stdout = format!("\n{}", marker_line(3, "skip"));
        let parsed = parse_detect_and_probe(&stdout).expect("well-formed");
        assert_eq!(parsed.detection_output, "");
        assert_eq!(parsed.detection_exit, 3);
        assert!(!parsed.probe_ran);
        assert_eq!(parsed.probe_output, "");
    }

    /// The probe's own output may contain anything, the marker included: only the
    /// FIRST marker line separates the two halves.
    #[test]
    fn only_the_first_marker_line_counts() {
        let stdout = format!(
            "/bin/sh\n{}X={}",
            marker_line(0, "run"),
            marker_line(0, "skip")
        );
        let parsed = parse_detect_and_probe(&stdout).expect("well-formed");
        assert!(parsed.probe_ran);
        assert_eq!(parsed.probe_output, format!("X={}", marker_line(0, "skip")));
    }

    #[test]
    fn output_without_a_well_formed_marker_line_is_not_understood() {
        for stdout in [
            String::new(),
            "/bin/sh\n".to_string(),
            format!("/bin/sh\n{DETECT_AND_PROBE_MARKER} 0\n"),
            format!("/bin/sh\n{DETECT_AND_PROBE_MARKER} x run\n"),
            format!("/bin/sh\n{DETECT_AND_PROBE_MARKER} 0 maybe\n"),
            format!("/bin/sh\n{DETECT_AND_PROBE_MARKER} 0 run extra\n"),
            marker_line(0, "run"),
        ] {
            assert_eq!(parse_detect_and_probe(&stdout), None, "{stdout:?}");
        }
    }

    #[test]
    fn the_combined_script_embeds_the_detection_and_the_probe_flags() {
        for consult in [false, true] {
            let script = detect_and_probe_script(consult, "-lic");
            assert!(script.contains(shell_detection_script(consult)));
            assert!(script.contains("\"$__deacon_shell\" -lic 'env 2>/dev/null'"));
        }
    }

    fn combined_probe_command(consult: bool, flags: &str) -> String {
        format!("sh -c {}", detect_and_probe_script(consult, flags))
    }

    #[test]
    fn the_cache_file_name_carries_the_probe_mode() {
        assert_eq!(
            env_probe_cache_file_name("abc123", Some("vscode"), ContainerProbeMode::LoginShell),
            "env_probe_abc123_vscode_loginShell.json"
        );
        assert_eq!(
            env_probe_cache_file_name("abc123", None, ContainerProbeMode::LoginInteractiveShell),
            "env_probe_abc123_root_loginInteractiveShell.json"
        );
        assert_ne!(
            env_probe_cache_file_name("c", Some("u"), ContainerProbeMode::LoginShell),
            env_probe_cache_file_name("c", Some("u"), ContainerProbeMode::InteractiveShell)
        );
    }

    /// A user name cannot reach outside the cache folder, and the encoding is
    /// injective: `a_b` as a user and `a` + `b` split differently never collide.
    #[test]
    fn the_cache_file_name_encodes_the_user_and_container() {
        let name =
            env_probe_cache_file_name("cid", Some("../../etc/x"), ContainerProbeMode::LoginShell);
        assert!(!name.contains('/') && !name.contains('\\'), "{name}");
        assert_eq!(name, "env_probe_cid_..%2F..%2Fetc%2Fx_loginShell.json");
        assert_ne!(
            env_probe_cache_file_name("a_b", Some("c"), ContainerProbeMode::LoginShell),
            env_probe_cache_file_name("a", Some("b_c"), ContainerProbeMode::LoginShell)
        );
    }

    /// Changing `userEnvProbe` is a cache miss: an entry for the login shell is not
    /// served for an interactive-shell probe of the same container and user.
    #[tokio::test]
    async fn another_probe_modes_cache_entry_is_not_served() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let cache = tempfile::tempdir().unwrap();
        std::fs::write(
            cache.path().join(env_probe_cache_file_name(
                "cid",
                Some("dev"),
                ContainerProbeMode::LoginShell,
            )),
            r#"{"FROM_LOGIN":"1"}"#,
        )
        .unwrap();
        let docker = MockDocker::new();
        docker.set_exec_response(
            combined_probe_command(true, "-ic"),
            MockExecResponse {
                exit_code: 0,
                success: true,
                stdout: Some(format!(
                    "/bin/bash\n{}FROM_INTERACTIVE=1\n",
                    marker_line(0, "run")
                )),
                ..Default::default()
            },
        );
        let prober = ContainerEnvironmentProber::new();
        let result = prober
            .probe_container_environment(
                &docker,
                "cid",
                ContainerProbeMode::InteractiveShell,
                Some("dev"),
                Some(cache.path()),
            )
            .await
            .expect("probe");
        assert_eq!(
            result.shell_used, "/bin/bash",
            "must not be served from cache"
        );
        assert!(!result.env_vars.contains_key("FROM_LOGIN"));

        // The fresh probe was written under its own mode, whole, and no temp file
        // is left beside it.
        let written = cache.path().join(env_probe_cache_file_name(
            "cid",
            Some("dev"),
            ContainerProbeMode::InteractiveShell,
        ));
        let cached: HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(
            cached.get("FROM_INTERACTIVE").map(String::as_str),
            Some("1")
        );
        let leftovers: Vec<_> = std::fs::read_dir(cache.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        // And a second probe in the same mode is now a hit.
        let again = prober
            .probe_container_environment(
                &docker,
                "cid",
                ContainerProbeMode::InteractiveShell,
                Some("dev"),
                Some(cache.path()),
            )
            .await
            .expect("probe");
        assert_eq!(again.shell_used, "cache");
    }

    /// The warm-`up` saving: shell detection and the probe are ONE exec.
    #[tokio::test]
    async fn detection_and_probe_take_one_exec() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let docker = MockDocker::new();
        docker.set_exec_response(
            combined_probe_command(true, "-lic"),
            MockExecResponse {
                exit_code: 0,
                success: true,
                stdout: Some(format!(
                    "/bin/bash\n{}HOME=/home/dev\nPROBED=1\n",
                    marker_line(0, "run")
                )),
                ..Default::default()
            },
        );
        let result = ContainerEnvironmentProber::new()
            .probe_container_environment(
                &docker,
                "cid",
                ContainerProbeMode::LoginInteractiveShell,
                Some("dev"),
                None,
            )
            .await
            .expect("probe");
        assert_eq!(result.shell_used, "/bin/bash");
        assert_eq!(result.env_vars.get("PROBED").map(String::as_str), Some("1"));
        assert_eq!(result.var_count, 2);
        let history = docker.get_exec_history();
        assert_eq!(history.len(), 1, "{history:#?}");
        assert_eq!(history[0].config.user.as_deref(), Some("dev"));
    }

    /// A probe that fails inside the combined exec fails exactly as the separate probe
    /// exec did, with its exit code and stderr.
    #[tokio::test]
    async fn a_failed_probe_in_the_combined_exec_reports_like_the_separate_one() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let docker = MockDocker::new();
        docker.set_exec_response(
            combined_probe_command(false, "-lc"),
            MockExecResponse {
                exit_code: 7,
                success: false,
                stdout: Some(format!("/bin/sh\n{}", marker_line(0, "run"))),
                stderr: Some("probe broke\n".to_string()),
                ..Default::default()
            },
        );
        let error = ContainerEnvironmentProber::new()
            .probe_container_environment(&docker, "cid", ContainerProbeMode::LoginShell, None, None)
            .await
            .expect_err("the probe failed");
        assert!(
            error
                .to_string()
                .contains("Container command failed with exit code 7: probe broke"),
            "{error}"
        );
        assert_eq!(docker.get_exec_history().len(), 1);
    }

    /// When the script did not run the probe (here: detection failed), the shell is
    /// chosen by `detect_container_shell`'s rule and the probe runs on its own exec.
    #[tokio::test]
    async fn a_skipped_probe_runs_separately_with_the_fallback_shell() {
        use crate::docker::mock::{MockDocker, MockExecResponse};
        let docker = MockDocker::new();
        docker.set_exec_response(
            combined_probe_command(false, "-lic"),
            MockExecResponse {
                exit_code: 0,
                success: true,
                stdout: Some(format!("/bin/zsh\n{}", marker_line(1, "skip"))),
                ..Default::default()
            },
        );
        docker.set_exec_response(
            "sh -c sh -lic 'env 2>/dev/null'".to_string(),
            MockExecResponse {
                exit_code: 0,
                success: true,
                stdout: Some("FROM_SEPARATE=1\n".to_string()),
                ..Default::default()
            },
        );
        let result = ContainerEnvironmentProber::new()
            .probe_container_environment(
                &docker,
                "cid",
                ContainerProbeMode::LoginInteractiveShell,
                None,
                None,
            )
            .await
            .expect("probe");
        assert_eq!(result.shell_used, "sh");
        assert_eq!(
            result.env_vars.get("FROM_SEPARATE").map(String::as_str),
            Some("1")
        );
        assert_eq!(docker.get_exec_history().len(), 2);
    }

    /// An exec that never reached the marker line (no `sh`, a runtime error, a test
    /// double that knows nothing of the script) falls back to the two separate execs.
    #[tokio::test]
    async fn an_unreported_combined_run_falls_back_to_separate_execs() {
        use crate::docker::mock::MockDocker;
        let docker = MockDocker::new();
        ContainerEnvironmentProber::new()
            .probe_container_environment(
                &docker,
                "cid",
                ContainerProbeMode::LoginInteractiveShell,
                None,
                None,
            )
            .await
            .expect("probe");
        let history = docker.get_exec_history();
        assert_eq!(history.len(), 3, "combined, then detection, then probe");
        assert_eq!(
            history[1].command,
            ["sh", "-c", shell_detection_script(false)]
        );
    }

    /// bash before 4.0 cannot parse a `case` inside `$( … )`, and the combined script
    /// puts the detection there. Linux CI has no such bash; macOS's `/bin/sh` is one.
    #[test]
    fn the_detection_script_uses_no_case_so_old_bash_can_embed_it() {
        for consult_passwd in [false, true] {
            let script = shell_detection_script(consult_passwd);
            assert!(!script.contains("case "), "{script}");
            assert!(!script.contains("esac"), "{script}");
        }
    }

    /// The script is real POSIX shell: run it with the host's `sh` and read it back.
    #[cfg(unix)]
    #[test]
    fn the_combined_script_runs_under_a_posix_sh() {
        let script = detect_and_probe_script(false, "-c");
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .env("PROBE_MARK", "seen")
            .output()
            .expect("run sh");
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).expect("utf-8");
        let parsed = parse_detect_and_probe(&stdout).expect("marker line");
        assert_eq!(parsed.detection_exit, 0);
        assert!(parsed.probe_ran, "{stdout}");
        assert!(parsed.detection_output.starts_with('/'), "{stdout}");
        assert!(parsed.probe_output.contains("PROBE_MARK=seen"), "{stdout}");
        assert!(
            !parsed.probe_output.contains("__deacon_"),
            "the script's own variables are not exported to the probe: {stdout}"
        );
    }
}

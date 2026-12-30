//! One shell kept open in the container for deacon's own short internal checks — the
//! reference CLI's `shellServer` (`spec-common/shellServer.ts`).
//!
//! Every `docker exec` costs a round trip through the CLI and the daemon (about 80 ms
//! on a local engine) before the command inside it even starts. The lifecycle runs one
//! completion-marker check-and-set per hook (`crate::container_markers`), each of them
//! a few microseconds of shell work, so a run with four hooks spent four whole execs on
//! them. The reference CLI sends the same checks, one after another, down ONE
//! `docker exec -i <container> /bin/sh` it keeps open; this module does the same.
//!
//! What goes through a session is deliberately narrow: deacon's own fixed scripts,
//! never a user command, a hook, or anything carrying a secret. Those keep their own
//! `docker exec`, with their own user, environment and working directory.
//!
//! # Protocol
//!
//! Each script is written to the shell's stdin as one line:
//!
//! ```text
//! printf '%s' <token>; ( <script> ) </dev/null; printf '%s%s%s' <token> "$?" <token>; printf '%s' <token> >&2
//! ```
//!
//! and its stdout, exit code and stderr are read back from between the tokens. The
//! token is random per session, so a script's own output cannot end it early. The
//! script runs in a subshell, so nothing it sets leaks into the next one, and with
//! `/dev/null` as its stdin, so nothing it reads can swallow the protocol.
//!
//! # Equivalence with one exec per script
//!
//! The session is started exactly as a per-script exec would have been — the same
//! `exec` argv builder, the same user, no extra environment, no working directory —
//! so a script sees the same shell, user, `HOME` and `PATH` either way. If the shell
//! dies (the container stopped, the user does not exist, `sh` is missing), every
//! script from then on reports the failed exec's exit code and stderr, which is what
//! a separate `docker exec` would have reported for it.
//!
//! A runtime that cannot hold a shell open (the test doubles) gets
//! [`ShellSession::per_exec`], which runs each script as its own
//! [`Docker::exec`](crate::docker::Docker::exec), as deacon always did.

use std::collections::HashMap;
use std::fmt;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tracing::debug;

use crate::docker::{Docker, ExecConfig, ExecResult};
use crate::errors::{DockerError, Result};

/// A way to run deacon's internal scripts in one container as one user. See the
/// module documentation.
pub struct ShellSession {
    kind: Kind,
}

enum Kind {
    /// One `docker exec … sh -c <script>` per script.
    PerExec {
        container_id: String,
        user: Option<String>,
    },
    /// One long-lived `docker exec -i … sh`.
    Persistent(Box<Mutex<Persistent>>),
}

impl fmt::Debug for ShellSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            Kind::PerExec { container_id, user } => f
                .debug_struct("ShellSession::PerExec")
                .field("container_id", container_id)
                .field("user", user)
                .finish(),
            Kind::Persistent(_) => f.write_str("ShellSession::Persistent"),
        }
    }
}

/// The exec configuration every internal script runs under, persistent or not.
pub(crate) fn internal_exec_config(user: Option<String>) -> ExecConfig {
    ExecConfig {
        user,
        working_dir: None,
        env: HashMap::new(),
        tty: false,
        interactive: false,
        detach: false,
        silent: true,
        stdout_to_stderr: true,
        terminal_size: None,
    }
}

impl ShellSession {
    /// A session that runs each script as its own exec.
    pub fn per_exec(container_id: impl Into<String>, user: Option<String>) -> Self {
        Self {
            kind: Kind::PerExec {
                container_id: container_id.into(),
                user,
            },
        }
    }

    /// A session over an already spawned `<runtime> exec -i … sh` whose stdin, stdout
    /// and stderr are all piped.
    pub(crate) fn persistent(mut child: Child) -> Result<Self> {
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(DockerError::CLIError(
                "the container shell session was spawned without piped stdio".to_string(),
            )
            .into());
        };
        let token = format!(
            "__DEACON_SHELL_{:016x}{:016x}__",
            fastrand::u64(..),
            fastrand::u64(..)
        );
        Ok(Self {
            kind: Kind::Persistent(Box::new(Mutex::new(Persistent {
                stdin: Some(stdin),
                stdout: Stream::new(stdout),
                stderr: Stream::new(stderr),
                token,
                exited: None,
                child,
            }))),
        })
    }

    /// Run `script` with `sh` in the container and report its exit code, stdout and
    /// stderr. Scripts run one at a time, in the order they are sent.
    pub async fn run<D: Docker + ?Sized>(&self, docker: &D, script: &str) -> Result<ExecResult> {
        match &self.kind {
            Kind::PerExec { container_id, user } => {
                docker
                    .exec(
                        container_id,
                        &["sh".to_string(), "-c".to_string(), script.to_string()],
                        internal_exec_config(user.clone()),
                    )
                    .await
            }
            Kind::Persistent(shell) => shell.lock().await.run(script).await,
        }
    }
}

struct Persistent {
    // Declared first so it is dropped first: closing the shell's stdin ends it
    // cleanly before the child handle (kill-on-drop) goes.
    stdin: Option<ChildStdin>,
    stdout: Stream<ChildStdout>,
    stderr: Stream<ChildStderr>,
    token: String,
    /// What every script reports once the shell has gone.
    exited: Option<ExecResult>,
    child: Child,
}

impl Persistent {
    async fn run(&mut self, script: &str) -> Result<ExecResult> {
        if let Some(exited) = &self.exited {
            return Ok(exited.clone());
        }
        let token = &self.token;
        let line = format!(
            "printf '%s' {token}; ( {script}\n) </dev/null; printf '%s%s%s' {token} \"$?\" {token}; printf '%s' {token} >&2\n"
        );
        let written = match self.stdin.as_mut() {
            Some(stdin) => match stdin.write_all(line.as_bytes()).await {
                Ok(()) => stdin.flush().await.is_ok(),
                Err(_) => false,
            },
            None => false,
        };
        if !written {
            return self.shell_exited().await;
        }

        let start = token.as_bytes();
        let (out, err) = tokio::join!(
            self.stdout.read_framed(start, 3),
            self.stderr.read_framed(start, 1)
        );
        let (Some(out), Some(err)) = (out?, err?) else {
            return self.shell_exited().await;
        };
        // stdout: <token> STDOUT <token> CODE <token>; stderr: STDERR <token>.
        let [_, stdout, code]: [Vec<u8>; 3] = match <[Vec<u8>; 3]>::try_from(out) {
            Ok(parts) => parts,
            Err(_) => return self.shell_exited().await,
        };
        let code = String::from_utf8_lossy(&code);
        let exit_code = code.trim().parse::<i32>().map_err(|_| {
            DockerError::CLIError(format!(
                "the container shell session reported an unreadable exit code {code:?}"
            ))
        })?;
        Ok(ExecResult {
            exit_code,
            success: exit_code == 0,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: err
                .first()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default(),
        })
    }

    /// The shell is gone: report what its exec reported, for this script and every
    /// later one.
    async fn shell_exited(&mut self) -> Result<ExecResult> {
        self.stdin = None;
        let rest_out = self.stdout.drain().await;
        let rest_err = self.stderr.drain().await;
        let status = self.child.wait().await.map_err(|e| {
            DockerError::CLIError(format!("Failed to wait for the container shell: {e}"))
        })?;
        let exit_code = status.code().unwrap_or(-1);
        debug!(exit_code, "The container shell session exited");
        let exited = ExecResult {
            exit_code,
            // A shell that exited on its own between scripts would report 0; a script
            // that never ran must not read as one that succeeded.
            success: false,
            stdout: String::from_utf8_lossy(&rest_out).into_owned(),
            stderr: String::from_utf8_lossy(&rest_err).into_owned(),
        };
        self.exited = Some(exited.clone());
        Ok(exited)
    }
}

/// A pipe read in frames ended by a delimiter.
struct Stream<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Stream<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
        }
    }

    /// Read until `frames` delimiters have arrived and return the bytes before each.
    /// `None` when the pipe closes first; what it had read stays buffered for
    /// [`drain`](Self::drain).
    async fn read_framed(
        &mut self,
        delimiter: &[u8],
        frames: usize,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(parts) = split_frames(&mut self.buffer, delimiter, frames) {
                return Ok(Some(parts));
            }
            let n = self.reader.read(&mut chunk).await.map_err(|e| {
                DockerError::CLIError(format!("Failed to read from the container shell: {e}"))
            })?;
            if n == 0 {
                return Ok(None);
            }
            self.buffer.extend_from_slice(&chunk[..n]);
        }
    }

    /// Everything left in the pipe up to its end, buffered bytes first.
    async fn drain(&mut self) -> Vec<u8> {
        let mut rest = std::mem::take(&mut self.buffer);
        let _ = self.reader.read_to_end(&mut rest).await;
        rest
    }
}

/// Take `frames` delimiter-ended frames off the front of `buffer`, or leave it alone
/// and return `None` when fewer have arrived.
fn split_frames(buffer: &mut Vec<u8>, delimiter: &[u8], frames: usize) -> Option<Vec<Vec<u8>>> {
    let mut ends = Vec::with_capacity(frames);
    let mut from = 0;
    while ends.len() < frames {
        let at = find(&buffer[from..], delimiter)? + from;
        ends.push(at);
        from = at + delimiter.len();
    }
    let mut parts = Vec::with_capacity(frames);
    let mut begin = 0;
    for end in ends {
        parts.push(buffer[begin..end].to_vec());
        begin = end + delimiter.len();
    }
    buffer.drain(..begin);
    Some(parts)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_split_on_the_delimiter_and_keep_the_rest() {
        let mut buffer = b"TOKout\nputTOK0TOKnext".to_vec();
        let parts = split_frames(&mut buffer, b"TOK", 3).unwrap();
        assert_eq!(
            parts,
            vec![b"".to_vec(), b"out\nput".to_vec(), b"0".to_vec()]
        );
        assert_eq!(buffer, b"next");
    }

    #[test]
    fn an_incomplete_frame_leaves_the_buffer_untouched() {
        let mut buffer = b"TOKout".to_vec();
        assert!(split_frames(&mut buffer, b"TOK", 3).is_none());
        assert_eq!(buffer, b"TOKout");
    }

    /// The session over a real local `sh`, standing in for `docker exec -i … sh`:
    /// the protocol, exit codes, stderr, isolation between scripts, a script that
    /// reads stdin, and the shell going away.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_shell_runs_scripts_in_order_and_reports_each() {
        let child = tokio::process::Command::new("sh")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let session = ShellSession::persistent(child).unwrap();
        let docker = crate::docker::mock::MockDocker::new();

        let ok = session
            .run(&docker, "echo hello; echo oops >&2")
            .await
            .unwrap();
        assert_eq!((ok.exit_code, ok.success), (0, true));
        assert_eq!(ok.stdout, "hello\n");
        assert_eq!(ok.stderr, "oops\n");

        let failed = session.run(&docker, "X=1; [ a = b ]").await.unwrap();
        assert_eq!((failed.exit_code, failed.success), (1, false));
        assert_eq!((failed.stdout.as_str(), failed.stderr.as_str()), ("", ""));

        // Nothing leaks from one script into the next, and a script reading stdin
        // reads nothing of the protocol.
        let isolated = session
            .run(&docker, "echo \"[$X]\"; cat; exit 7")
            .await
            .unwrap();
        assert_eq!((isolated.exit_code, isolated.stdout.as_str()), (7, "[]\n"));

        // A multi-line script, with a heredoc.
        let heredoc = session
            .run(&docker, "cat <<'EOF'\nline one\nline two\nEOF")
            .await
            .unwrap();
        assert_eq!(heredoc.stdout, "line one\nline two\n");

        // The shell exits: this script and every later one fail with its status.
        let gone = session
            .run(&docker, "echo bye >&2; kill -9 $$")
            .await
            .unwrap();
        assert!(!gone.success);
        let again = session.run(&docker, "true").await.unwrap();
        assert_eq!(again, gone);
    }

    #[tokio::test]
    async fn per_exec_runs_each_script_as_its_own_exec() {
        let docker = crate::docker::mock::MockDocker::new();
        let session = ShellSession::per_exec("c1", Some("vscode".to_string()));
        session.run(&docker, "true").await.unwrap();
        let history = docker.get_exec_history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].command, vec!["sh", "-c", "true"]);
        assert_eq!(history[0].config.user.as_deref(), Some("vscode"));
    }
}

//! In-container lifecycle completion markers, the reference CLI's own mechanism.
//!
//! The reference CLI records, INSIDE the container, which lifecycle hooks have
//! already run for it, and skips one whose record is current. Every entry point
//! that runs the lifecycle (`up`, `set-up`, `run-user-commands`) goes through the
//! same check, so a second invocation against one container re-runs only what the
//! container has not done yet (#895):
//!
//! | Hook | Marker file | Keyed on |
//! |---|---|---|
//! | `onCreateCommand` | `.onCreateCommandMarker` | the container's `Created` |
//! | `updateContentCommand` | `.updateContentCommandMarker` | `Created` |
//! | `postCreateCommand` | `.postCreateCommandMarker` | `Created` |
//! | dotfiles | `.dotfilesMarker` | its existence (see [`dotfiles_marker_guard`]) |
//! | `postStartCommand` | `.postStartCommandMarker` | `State.StartedAt` |
//! | `postAttachCommand` | none: it always runs | |
//!
//! Each file lives in `<home of the remote user>/.devcontainer/` and holds the
//! timestamp string verbatim. A new container has a new `Created`, so its
//! create-time hooks run once; a restart changes `StartedAt`, so `postStartCommand`
//! runs again after one.
//!
//! The check and the update are ONE shell command, run as the remote user before
//! the hook (transcribed from the pinned bundle's `I6`):
//!
//! ```text
//! mkdir -p '<dir>' && CONTENT="$(cat '<file>' 2>/dev/null || echo ENOENT)" \
//!   && [ "${CONTENT:-<value>}" != '<value>' ] && echo '<value>' > '<file>'
//! ```
//!
//! It exits 0 only when it wrote the marker, and only then does the hook run. The
//! marker is written BEFORE the hook, so a hook that fails is not retried by the
//! next invocation — the reference's behavior, kept on purpose so that deacon and
//! the reference agree about one container whichever of them runs next.
//!
//! These markers are the ONLY completion gate for create-time hooks, dotfiles and
//! `postStartCommand`, as in the reference (#944). deacon also writes host-side phase
//! records (`crate::state`, `~/.deacon/state/<workspace hash>/`), but nothing reads
//! them to skip a hook: they are keyed by workspace, so they outlive the container,
//! and gating on them skipped every create-time hook and the dotfiles on a brand-new
//! container after `docker rm -f` or `down --remove`.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::OnceCell;
use tracing::{debug, info, warn};

use crate::docker::Docker;
use crate::errors::{DeaconError, Result};
use crate::lifecycle::LifecyclePhase;
use crate::shell_session::ShellSession;

/// The reference's default `--container-data-folder`, resolved against the remote
/// user's home directory.
pub const CONTAINER_DATA_FOLDER: &str = ".devcontainer";

/// The dotfiles installer's marker file name.
pub const DOTFILES_MARKER: &str = ".dotfilesMarker";

/// The marker file name for a hook that has one, or `None` (`postAttachCommand`,
/// `initializeCommand`, dotfiles — the last has its own existence-only marker).
pub fn marker_file_name(phase: LifecyclePhase) -> Option<&'static str> {
    match phase {
        LifecyclePhase::OnCreate => Some(".onCreateCommandMarker"),
        LifecyclePhase::UpdateContent => Some(".updateContentCommandMarker"),
        LifecyclePhase::PostCreate => Some(".postCreateCommandMarker"),
        LifecyclePhase::PostStart => Some(".postStartCommandMarker"),
        LifecyclePhase::Initialize | LifecyclePhase::Dotfiles | LifecyclePhase::PostAttach => None,
    }
}

/// The reference's check-and-set command for one marker. Exits 0 exactly when it
/// wrote `value` into `file`, i.e. when the hook should run.
pub fn check_and_set_script(file: &str, value: &str) -> String {
    let dir = posix_dirname(file);
    let q_dir = shell_words::quote(dir);
    let q_file = shell_words::quote(file);
    let q_value = shell_words::quote(value);
    // `${CONTENT:-<value>}`: an EMPTY marker counts as current, exactly as the
    // reference's unquoted interpolation does. The value is a runtime timestamp
    // (digits, `-`, `:`, `.`, `T`, `Z`, `+`), so it is safe inside the expansion;
    // `value_is_safe` refuses anything else before this is reached.
    format!(
        "mkdir -p {q_dir} && CONTENT=\"$(cat {q_file} 2>/dev/null || echo ENOENT)\" \
         && [ \"${{CONTENT:-{value}}}\" != {q_value} ] && echo {q_value} > {q_file}"
    )
}

/// The line the reference puts at the top of its dotfiles script: create the
/// marker if it is absent (atomically, under `noclobber`), and otherwise exit 0
/// without installing anything. Dotfiles therefore install once per container.
pub fn dotfiles_marker_guard(marker: &str) -> String {
    let q_marker = shell_words::quote(marker);
    let q_dir = shell_words::quote(posix_dirname(marker));
    format!(
        "test ! -f {q_marker} && set -o noclobber && mkdir -p {q_dir} && {{ > {q_marker} ; }} 2> /dev/null \
         || (echo dotfiles marker found && exit 1) || exit 0\n"
    )
}

fn posix_dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => ".",
    }
}

/// A timestamp the check-and-set may embed. Docker and Podman report RFC 3339
/// strings; anything else is refused rather than spliced into a shell command.
fn value_is_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.' | '+' | ' '))
}

/// What the check-and-set decided for one hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerDecision {
    /// The marker was absent or stale and now records this container: run the hook.
    Run,
    /// The marker already records this container: the hook has run, skip it.
    AlreadyCompleted,
    /// The marker could not be checked or written (e.g. an unwritable home). The
    /// reference skips the hook in this case too; `reason` is the command's stderr.
    Unwritable { reason: String },
    /// The runtime reported no timestamp to key the marker on. The reference skips
    /// the hook (its `!!createdAt && …` guard).
    NoTimestamp,
}

impl MarkerDecision {
    /// Whether the hook runs.
    pub fn runs(&self) -> bool {
        matches!(self, MarkerDecision::Run)
    }
}

/// The marker state of one container, resolved once per lifecycle run.
#[derive(Debug, Clone)]
pub struct ContainerMarkers {
    container_id: String,
    user: Option<String>,
    /// `<home>/.devcontainer`.
    folder: String,
    created: Option<String>,
    started_at: Option<String>,
    /// The shell every check-and-set of this run goes through, opened on the first
    /// one: the reference sends all of them down its one `shellServer`, where a
    /// separate exec per hook cost a whole `docker exec` round trip each.
    session: Arc<OnceCell<ShellSession>>,
}

impl ContainerMarkers {
    /// Build directly (tests, and callers that already hold the values).
    pub fn new(
        container_id: impl Into<String>,
        user: Option<String>,
        home_folder: &str,
        created: Option<String>,
        started_at: Option<String>,
    ) -> Self {
        let home = home_folder.trim_end_matches('/');
        Self {
            container_id: container_id.into(),
            user,
            folder: format!("{home}/{CONTAINER_DATA_FOLDER}"),
            created,
            started_at,
            session: Arc::new(OnceCell::new()),
        }
    }

    /// Resolve the markers for `container_id`: its `Created` / `State.StartedAt`
    /// from `inspect`, and the remote user's home directory.
    ///
    /// Returns `Ok(None)` when the runtime reports no `Created` at all — no
    /// production runtime does that (Docker and Podman both always report it), but
    /// test doubles do, and for them the lifecycle runs unconditionally, as it did
    /// before #895. Likewise when inspect does not find the container (the hooks'
    /// own execs then fail on it). An inspect that FAILS is an error.
    pub async fn resolve<D: Docker>(
        docker: &D,
        container_id: &str,
        user: Option<&str>,
        probed_env: &HashMap<String, String>,
    ) -> Result<Option<Self>> {
        Self::resolve_with_inspect(docker, container_id, user, probed_env, None).await
    }

    /// [`resolve`](Self::resolve), from an inspect the caller already holds instead of
    /// a new one when `inspected` is `Some`.
    ///
    /// `inspected` MUST postdate the container's last start: `State.StartedAt` keys the
    /// `postStartCommand` marker, and a pre-start value would make a restarted
    /// container look as if its `postStartCommand` had already run.
    pub async fn resolve_with_inspect<D: Docker>(
        docker: &D,
        container_id: &str,
        user: Option<&str>,
        probed_env: &HashMap<String, String>,
        inspected: Option<&crate::docker::ContainerInfo>,
    ) -> Result<Option<Self>> {
        let inspected = match inspected {
            Some(info) => Some(info.clone()),
            None => docker.inspect_container(container_id).await?,
        };
        let Some(info) = inspected else {
            // Nothing to key a marker on; the hooks' own execs report the missing
            // container, so nothing is hidden by not failing here first.
            debug!(
                container_id,
                "Container not found by inspect; lifecycle completion markers are not consulted"
            );
            return Ok(None);
        };
        if info.created.is_none() {
            debug!(
                container_id,
                "Runtime reported no `Created` for the container; lifecycle completion markers are not consulted"
            );
            return Ok(None);
        }
        let home =
            crate::container_env_probe::resolve_home_folder(docker, container_id, user, probed_env)
                .await;
        Ok(Some(Self::new(
            container_id,
            user.map(str::to_string),
            &home,
            info.created,
            info.started_at,
        )))
    }

    /// Run one internal script through this run's shell session, opening it first.
    async fn run_in_session<D: Docker>(
        &self,
        docker: &D,
        script: &str,
    ) -> Result<crate::docker::ExecResult> {
        let session = self
            .session
            .get_or_try_init(|| docker.open_shell_session(&self.container_id, self.user.as_deref()))
            .await?;
        session.run(docker, script).await
    }

    /// The marker directory in the container (`<home>/.devcontainer`).
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The marker file for `phase`, if it has one.
    pub fn marker_path(&self, phase: LifecyclePhase) -> Option<String> {
        marker_file_name(phase).map(|name| format!("{}/{}", self.folder, name))
    }

    /// The dotfiles marker file.
    pub fn dotfiles_marker_path(&self) -> String {
        format!("{}/{}", self.folder, DOTFILES_MARKER)
    }

    /// The value `phase`'s marker is keyed on.
    fn value_for(&self, phase: LifecyclePhase) -> Option<&str> {
        match phase {
            LifecyclePhase::PostStart => self.started_at.as_deref(),
            _ => self.created.as_deref(),
        }
    }

    /// Run the reference's check-and-set for `phase` and report whether the hook
    /// runs. `force` is the reference's own bypass (only `updateContentCommand`
    /// under `--prebuild`): the marker is still updated, and the hook runs either way.
    ///
    /// A phase without a marker (`postAttachCommand`) always runs.
    pub async fn check_and_set<D: Docker>(
        &self,
        docker: &D,
        phase: LifecyclePhase,
        force: bool,
    ) -> Result<MarkerDecision> {
        let Some(path) = self.marker_path(phase) else {
            return Ok(MarkerDecision::Run);
        };
        let decision = match self.value_for(phase) {
            None => MarkerDecision::NoTimestamp,
            Some(value) if !value_is_safe(value) => MarkerDecision::Unwritable {
                reason: format!("refusing to record an unexpected timestamp {value:?}"),
            },
            Some(value) => {
                let script = check_and_set_script(&path, value);
                let result = self.run_in_session(docker, &script).await.map_err(|e| {
                    DeaconError::Lifecycle(format!(
                        "Failed to check the {} completion marker in the container: {e}",
                        phase.as_str()
                    ))
                })?;
                if result.success {
                    MarkerDecision::Run
                } else if result.stderr.trim().is_empty() {
                    // The `[ … != … ]` test failed silently: the marker is current.
                    MarkerDecision::AlreadyCompleted
                } else {
                    MarkerDecision::Unwritable {
                        reason: result.stderr.trim().to_string(),
                    }
                }
            }
        };

        match &decision {
            MarkerDecision::Run => {
                debug!(phase = phase.as_str(), marker = %path, "Completion marker updated; running hook");
            }
            MarkerDecision::AlreadyCompleted => {
                info!(
                    phase = phase.as_str(),
                    marker = %path,
                    "{} already ran in this container; skipping it",
                    phase.as_str()
                );
            }
            MarkerDecision::Unwritable { reason } => {
                warn!(
                    phase = phase.as_str(),
                    marker = %path,
                    "Could not record the {} completion marker ({reason}); skipping the hook, as the reference CLI does",
                    phase.as_str()
                );
            }
            MarkerDecision::NoTimestamp => {
                warn!(
                    phase = phase.as_str(),
                    "The runtime reported no timestamp to key the {} completion marker on; skipping the hook, as the reference CLI does",
                    phase.as_str()
                );
            }
        }

        if force && !decision.runs() {
            debug!(
                phase = phase.as_str(),
                "Running hook regardless of its completion marker (--prebuild)"
            );
            return Ok(MarkerDecision::Run);
        }
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::mock::{MockContainer, MockDocker, MockDockerConfig, MockExecResponse};

    const CREATED: &str = "2026-12-23T23:10:39.226471926Z";
    const STARTED: &str = "2026-12-23T23:10:40.000000001Z";

    #[test]
    fn script_is_the_references_check_and_set() {
        // Transcribed from the pinned bundle's `I6`, with the same file and value.
        assert_eq!(
            check_and_set_script("/root/.devcontainer/.onCreateCommandMarker", CREATED),
            "mkdir -p /root/.devcontainer && CONTENT=\"$(cat /root/.devcontainer/.onCreateCommandMarker 2>/dev/null || echo ENOENT)\" \
             && [ \"${CONTENT:-2026-12-23T23:10:39.226471926Z}\" != 2026-12-23T23:10:39.226471926Z ] \
             && echo 2026-12-23T23:10:39.226471926Z > /root/.devcontainer/.onCreateCommandMarker"
        );
    }

    /// The script's semantics, run by a real POSIX shell against a temp directory:
    /// absent -> write + run; same value -> skip; different value -> rewrite + run.
    #[cfg(unix)]
    #[test]
    fn script_runs_once_per_value_in_a_real_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("nested/.postStartCommandMarker");
        let file = file.to_str().expect("utf-8 path");
        let run = |value: &str| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(check_and_set_script(file, value))
                .status()
                .expect("sh runs")
                .success()
        };
        assert!(run(CREATED), "absent marker: the hook runs");
        assert_eq!(
            std::fs::read_to_string(file).expect("marker written"),
            format!("{CREATED}\n")
        );
        assert!(!run(CREATED), "current marker: the hook is skipped");
        assert!(run(STARTED), "a new value re-arms the hook");
        assert!(!run(STARTED));
    }

    #[cfg(unix)]
    #[test]
    fn dotfiles_guard_passes_once_then_exits_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("dc/.dotfilesMarker");
        let marker = marker.to_str().expect("utf-8 path");
        let script = format!("{}echo installed\n", dotfiles_marker_guard(marker));
        let run = || {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&script)
                .output()
                .expect("sh runs");
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).to_string(),
            )
        };
        assert_eq!(run(), (true, "installed\n".to_string()));
        assert_eq!(run(), (true, "dotfiles marker found\n".to_string()));
    }

    #[test]
    fn marker_paths_follow_the_reference_names() {
        let markers = ContainerMarkers::new("c", None, "/home/dev/", None, None);
        assert_eq!(markers.folder(), "/home/dev/.devcontainer");
        assert_eq!(
            markers
                .marker_path(LifecyclePhase::UpdateContent)
                .as_deref(),
            Some("/home/dev/.devcontainer/.updateContentCommandMarker")
        );
        assert_eq!(markers.marker_path(LifecyclePhase::PostAttach), None);
        assert_eq!(
            markers.dotfiles_marker_path(),
            "/home/dev/.devcontainer/.dotfilesMarker"
        );
    }

    fn docker_where_the_script_exits(exit_code: i32, stderr: Option<&str>) -> MockDocker {
        MockDocker::with_config(MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code,
                success: exit_code == 0,
                stderr: stderr.map(str::to_string),
                ..MockExecResponse::default()
            },
            ..MockDockerConfig::default()
        })
    }

    #[tokio::test]
    async fn decisions_map_from_the_scripts_exit() {
        let markers = ContainerMarkers::new(
            "c",
            Some("dev".into()),
            "/home/dev",
            Some(CREATED.into()),
            Some(STARTED.into()),
        );
        let run = docker_where_the_script_exits(0, None);
        assert_eq!(
            markers
                .check_and_set(&run, LifecyclePhase::OnCreate, false)
                .await
                .unwrap(),
            MarkerDecision::Run
        );
        // postStart is keyed on StartedAt, the create hooks on Created.
        let history = run.get_exec_history();
        assert!(history[0].command[2].contains(CREATED));
        assert_eq!(history[0].config.user.as_deref(), Some("dev"));
        markers
            .check_and_set(&run, LifecyclePhase::PostStart, false)
            .await
            .unwrap();
        assert!(run.get_exec_history()[1].command[2].contains(STARTED));

        let done = docker_where_the_script_exits(1, None);
        assert_eq!(
            markers
                .check_and_set(&done, LifecyclePhase::PostCreate, false)
                .await
                .unwrap(),
            MarkerDecision::AlreadyCompleted
        );
        // --prebuild's bypass runs the hook anyway.
        assert_eq!(
            markers
                .check_and_set(&done, LifecyclePhase::UpdateContent, true)
                .await
                .unwrap(),
            MarkerDecision::Run
        );

        let unwritable = docker_where_the_script_exits(1, Some("mkdir: permission denied"));
        assert!(matches!(
            markers
                .check_and_set(&unwritable, LifecyclePhase::OnCreate, false)
                .await
                .unwrap(),
            MarkerDecision::Unwritable { .. }
        ));

        // postAttach has no marker and never execs a check.
        let none = docker_where_the_script_exits(1, None);
        assert!(
            markers
                .check_and_set(&none, LifecyclePhase::PostAttach, false)
                .await
                .unwrap()
                .runs()
        );
        assert!(none.get_exec_history().is_empty());
    }

    #[tokio::test]
    async fn resolve_reads_the_inspect_timestamps() {
        let docker = MockDocker::new();
        docker.add_container(
            MockContainer::new("c1".into(), "n".into(), "alpine".into())
                .with_lifecycle_timestamps(CREATED, STARTED),
        );
        let env = HashMap::from([("HOME".to_string(), "/home/dev".to_string())]);
        let markers = ContainerMarkers::resolve(&docker, "c1", Some("dev"), &env)
            .await
            .unwrap()
            .expect("timestamps reported");
        assert_eq!(markers.folder(), "/home/dev/.devcontainer");
        assert_eq!(markers.value_for(LifecyclePhase::OnCreate), Some(CREATED));
        assert_eq!(markers.value_for(LifecyclePhase::PostStart), Some(STARTED));

        // A runtime that reports no `Created` disarms the markers.
        let bare = MockDocker::new();
        bare.add_container(MockContainer::new("c2".into(), "n".into(), "alpine".into()));
        assert!(
            ContainerMarkers::resolve(&bare, "c2", None, &env)
                .await
                .unwrap()
                .is_none()
        );
    }
}

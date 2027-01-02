//! Down command implementation
//!
//! Implements the `deacon down` subcommand for stopping development containers
//! and compose projects according to their shutdown actions.

use crate::commands::shared::canonical_reconnect_identity;
use anyhow::Result;
use deacon_core::compose::{ComposeManager, ComposeProject};
use deacon_core::config::{ConfigLoader, DevContainerConfig, DiscoveryResult};
use deacon_core::container::{
    ContainerIdentity, ContainerOps, DEACON_SOURCE, LABEL_CONFIG_FILE, LABEL_CONFIG_HASH,
    LABEL_SOURCE, LABEL_WORKSPACE_HASH,
};
use deacon_core::docker::{CliDocker, ContainerInfo, Docker};
use deacon_core::errors::{ConfigError, DeaconError};
use deacon_core::label_path::{self, Platform};
use deacon_core::state::{ComposeState, ContainerState, StateManager, WorkspaceState};
use std::path::{Path, PathBuf};
use tracing::{debug, info, instrument, warn};

/// Down command arguments
#[derive(Debug, Clone)]
pub struct DownArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    /// Remove containers after stopping them
    pub remove: bool,
    /// Sweep every container labelled for the workspace folder (stale ones and
    /// other configurations' too), not only its one devcontainer
    pub all: bool,
    /// Remove associated anonymous volumes
    pub volumes: bool,
    /// Force removal of running containers
    pub force: bool,
    /// Timeout in seconds for stopping containers (default: 30)
    pub timeout: Option<u32>,
    /// Workspace folder path
    pub workspace_folder: Option<PathBuf>,
    /// Configuration file path
    pub config_path: Option<PathBuf>,
    /// Host-side user data folder (locates port-forward markers/registry).
    pub user_data_folder: Option<PathBuf>,
    /// Path to docker executable
    #[allow(dead_code)] // Future: Will be used for custom docker executable path
    pub docker_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    /// Path to docker-compose executable (legacy standalone binary)
    #[allow(dead_code)] // Future: Will be used for standalone docker-compose binary support
    pub docker_compose_path: String,
}

/// Execute the down command
///
/// Without `--all` this tears down ONE devcontainer: the one the state cache
/// recorded for the workspace or, when the cache has no entry, the one its labels
/// identify (`resolve_down_target`, #849). With `--all` it sweeps every container
/// labelled for the workspace folder (`execute_down_all`).
#[instrument(skip(args))]
pub async fn execute_down(
    args: DownArgs,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    debug!("Starting down command execution");
    debug!("Down args: {:?}", args);

    // Add structured tracing for container lifecycle
    let _span = tracing::info_span!(
        "container.down",
        all = args.all,
        volumes = args.volumes,
        force = args.force,
        timeout = args.timeout,
    )
    .entered();

    let workspace_folder = args.workspace_folder.as_deref().unwrap_or(Path::new("."));

    // Try to load configuration, remembering WHICH document it was: the label
    // fallback below must not reach into a container stamped with another one.
    let (config_file, config_result) = if let Some(config_path) = args.config_path.as_ref() {
        (
            config_path.clone(),
            ConfigLoader::load_from_path(config_path, args.strictness).await,
        )
    } else {
        match ConfigLoader::discover_config(workspace_folder).await? {
            DiscoveryResult::Single(path) => {
                let loaded = ConfigLoader::load_from_path(&path, args.strictness).await;
                (path, loaded)
            }
            DiscoveryResult::Multiple(paths) => {
                let display_paths: Vec<String> = paths
                    .iter()
                    .map(|p| {
                        p.strip_prefix(workspace_folder)
                            .unwrap_or(p)
                            .to_string_lossy()
                            .to_string()
                    })
                    .collect();
                return Err(DeaconError::Config(ConfigError::MultipleConfigs {
                    paths: display_paths,
                })
                .into());
            }
            DiscoveryResult::None(_) => {
                debug!("No configuration found, attempting auto-discovery from state");
                return execute_down_with_auto_discovery(workspace_folder, &args, runtime).await;
            }
        }
    };

    // A configuration was NAMED but could not be loaded — either discovery found a
    // document that will not parse, or `--config-path` names a file that is missing or
    // unreadable. Both are developer mistakes, not an absent configuration (that case
    // took the `DiscoveryResult::None` branch above), so it fails here rather than
    // falling through to auto-discovery (constitution IV, "strict on mistakes").
    // Tolerating it was worse than merely quiet: auto-discovery re-derives the identity
    // from a DEFAULT config, so a `down` over an unparseable document silently scoped
    // the teardown differently from the `up` that created the container and then exited
    // 0 having removed nothing. This matches `up`/`exec`, which pass an explicit
    // `--config` straight to the loader and surface the same `NotFound`/parse errors
    // (`commands/shared/config_loader.rs`); `down` was the one subcommand that did not.
    let config = config_result?;
    // The post-substitution checks every command that loads a configuration runs
    // (#1116 follow-up). Under `--strict` a finding fails `down` here, as a load-time
    // finding already does above: strict mode is opt-in, and the same `down` without
    // it reports the finding as a warning and tears down.
    ConfigLoader::validate_loaded(&config, &config_file, workspace_folder, args.strictness)?;

    debug!("Loaded configuration: {:?}", config.name);

    // Get workspace hash for state lookup. Built from the config as loaded so
    // the label selector matches what `up` stamped (#187). The config file only
    // adds the `devcontainer.config_file` label `up` stamps; it does not move
    // either hash.
    let identity =
        canonical_reconnect_identity(workspace_folder, &config, None, Some(&config_file));
    let workspace_hash = &identity.workspace_hash;

    debug!("Workspace hash: {}", workspace_hash);

    // If --all flag is set, find and remove all containers with matching labels
    if args.all {
        return execute_down_all(&identity, &args, runtime).await;
    }

    // Load saved state
    let mut state_manager = StateManager::new()?;
    let saved_state = state_manager.get_workspace_state(workspace_hash);

    // The state cache is a temp-dir index, so a missing entry says nothing about
    // whether the workspace has a container (#849): fall back to its labels.
    let target = resolve_down_target(
        saved_state,
        async || {
            crate::commands::shared::resolve_runtime(
                runtime,
                &args.docker_path,
                &args.docker_compose_path,
                &args.docker_args,
            )
            .await
            .cli_docker()
        },
        &identity,
        config.service.as_deref(),
    )
    .await?;

    // Add container.count to span: one container, or one Compose project (which
    // may run several services).
    tracing::Span::current().record("container.count", usize::from(target.is_some()));

    match target {
        Some(target) => {
            execute_down_target(
                &config,
                target,
                &args,
                &mut state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
        None => {
            info!("No running containers or compose projects found for workspace");
            Ok(())
        }
    }
}

/// What a plain `down` tears down: exactly one devcontainer.
#[derive(Debug, PartialEq)]
enum DownTarget {
    /// The container or Compose project the state cache recorded for the workspace.
    Recorded(WorkspaceState),
    /// No state entry, but a container carrying the workspace's labels (#849).
    Labelled(LabelledTarget),
}

/// The devcontainer the label fallback found when the state cache had no entry.
#[derive(Debug, PartialEq, Eq)]
enum LabelledTarget {
    /// A single container, torn down as a recorded one would be.
    Container { id: String, image: String },
    /// The Compose project the devcontainer's service belongs to, torn down as a
    /// project: by name, because there is no recorded compose file to hand Compose.
    Compose { project: String, service: String },
}

/// Decide what a plain `down` acts on.
///
/// The recorded state wins when there is one, and the runtime is not consulted to
/// find it. Without one, the workspace's containers are looked up by label — the
/// cache lives under the temp dir, so a reboot, a temp cleaner, a different
/// `TMPDIR`, or an upgrade across the per-user state directory (#841) all leave a
/// running container with no entry, and a `down` that trusted the cache alone
/// reported "nothing found" over it and exited 0 (#849).
///
/// The lookup uses `down --all`'s selector ([`sweep_selector`]) but does NOT do what
/// `--all` does. Plain `down` reconstructs the ONE entry the cache would have held,
/// so it picks a single devcontainer ([`pick_labelled_target`]): a container
/// carrying this configuration's identity — the one `up` would reuse — and failing
/// that the newest deacon container stamped for this workspace and configuration
/// file. `--all` stays the sweep: every container carrying the workspace label,
/// stale, foreign or from another configuration file.
async fn resolve_down_target<D: Docker>(
    saved_state: Option<WorkspaceState>,
    runtime: impl AsyncFnOnce() -> D,
    identity: &ContainerIdentity,
    config_service: Option<&str>,
) -> Result<Option<DownTarget>> {
    if let Some(state) = saved_state {
        if let WorkspaceState::Compose(compose_state) = &state {
            debug!("Found compose project: {}", compose_state.project_name);
        }
        return Ok(Some(DownTarget::Recorded(state)));
    }

    debug!("No saved state for this workspace; looking its container up by label");
    let docker = runtime().await;
    let listed = docker
        .list_containers(Some(&sweep_selector(identity)))
        .await?;
    let mut inspected = Vec::with_capacity(listed.len());
    for (_, info) in inspect_listed(&docker, &listed).await {
        // Unlike `--all`'s best-effort sweep, an inspect that fails here fails the
        // command: skipping the container would report "nothing found" over it.
        if let Some(info) = info? {
            inspected.push(info);
        }
    }
    Ok(pick_labelled_target(&inspected, identity, config_service).map(DownTarget::Labelled))
}

/// Pick the one devcontainer a state-less plain `down` acts on, from the inspected
/// containers [`sweep_selector`] listed, newest first (the runtime's `ps` order —
/// the same order `up` takes its reuse candidate from).
///
/// Eligible: containers deacon created (`devcontainer.source=deacon`) whose
/// `devcontainer.config_file`, when both sides know it, names this configuration
/// file (so `down --config b.json` never stops `a.json`'s container), and containers
/// that carry NO `devcontainer.source` but do carry this workspace's id labels —
/// `devcontainer.local_folder` (the selector) and a `devcontainer.config_file`
/// naming this configuration file. The latter is what the reference CLI stamps, and
/// exactly what `up` adopts by its id labels (#883), so a `down` after such an `up`
/// must find it (#941). A container naming any other source is never eligible.
/// Among those, a container carrying this configuration's
/// `workspaceHash`+`configHash` — what `up` would reuse — wins; otherwise the newest,
/// which is what the cache's last-writer-wins entry would have named after the
/// configuration was edited or the hashing changed across an upgrade.
fn pick_labelled_target(
    inspected: &[ContainerInfo],
    identity: &ContainerIdentity,
    config_service: Option<&str>,
) -> Option<LabelledTarget> {
    fn label<'c>(c: &'c ContainerInfo, key: &str) -> Option<&'c str> {
        c.labels.get(key).map(String::as_str)
    }
    let our_config_file = identity
        .config_file
        .as_ref()
        .map(|p| label_path::normalize(Platform::HOST, &p.to_string_lossy()));
    let names_our_config_file = |c: &ContainerInfo| match &our_config_file {
        Some(ours) => label(c, LABEL_CONFIG_FILE)
            .is_some_and(|theirs| *ours == label_path::normalize(Platform::HOST, theirs)),
        None => false,
    };
    let eligible: Vec<&ContainerInfo> = inspected
        .iter()
        .filter(|c| match label(c, LABEL_SOURCE) {
            Some(DEACON_SOURCE) => match (&our_config_file, label(c, LABEL_CONFIG_FILE)) {
                (Some(ours), Some(theirs)) => {
                    *ours == label_path::normalize(Platform::HOST, theirs)
                }
                _ => true,
            },
            // The reference's own label set: adopted by `up` through the id labels.
            None => names_our_config_file(c),
            Some(_) => false,
        })
        .collect();
    let current = eligible.iter().find(|c| {
        label(c, LABEL_WORKSPACE_HASH) == Some(identity.workspace_hash.as_str())
            && label(c, LABEL_CONFIG_HASH) == Some(identity.config_hash.as_str())
    });
    let chosen = current.or(eligible.first())?;
    let project = label(chosen, COMPOSE_PROJECT_LABEL).filter(|p| !p.is_empty());

    // A Compose project's `runServices` carry the identity labels too; they go down
    // with it, so they are not "left alone".
    let left_alone = eligible
        .iter()
        .filter(|c| c.id != chosen.id)
        .filter(|c| project.is_none() || label(c, COMPOSE_PROJECT_LABEL) != project)
        .count();
    if left_alone > 0 {
        info!(
            chosen = %chosen.id,
            left_alone,
            "Other containers carry this workspace's labels and are left alone; \
             `deacon down --all` sweeps them all"
        );
    }

    let target = match project {
        Some(project) => LabelledTarget::Compose {
            project: project.to_string(),
            // The configuration names the primary service; the label is the
            // fallback, since `runServices` containers carry the identity labels too.
            service: config_service
                .or_else(|| label(chosen, COMPOSE_SERVICE_LABEL))
                .unwrap_or_default()
                .to_string(),
        },
        None => LabelledTarget::Container {
            id: chosen.id.clone(),
            image: chosen.image.clone(),
        },
    };
    info!(
        ?target,
        "No saved state for this workspace; found its devcontainer by label"
    );
    Some(target)
}

/// Tear down what [`resolve_down_target`] found, through the same code a recorded
/// entry takes — `shutdownAction`, `--remove`, `--volumes`, `--force` and
/// `--timeout` mean the same thing whichever way the devcontainer was found.
async fn execute_down_target(
    config: &DevContainerConfig,
    target: DownTarget,
    args: &DownArgs,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    match target {
        DownTarget::Recorded(WorkspaceState::Container(container_state)) => {
            execute_container_down(
                config,
                &container_state,
                args,
                state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
        DownTarget::Recorded(WorkspaceState::Compose(compose_state)) => {
            execute_compose_down(
                config,
                &compose_state,
                args,
                state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
        DownTarget::Labelled(LabelledTarget::Container { id, image }) => {
            // `shutdown_action: None` defers to the configuration, which is where
            // a recorded entry's value came from in the first place.
            let container_state = ContainerState {
                container_id: id,
                container_name: None,
                image_id: image,
                shutdown_action: None,
            };
            execute_container_down(
                config,
                &container_state,
                args,
                state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
        DownTarget::Labelled(LabelledTarget::Compose { project, service }) => {
            // No compose file is recorded, and none is needed: Compose resolves a
            // project's containers by their labels. Run from an empty directory, as
            // `--all` does (`compose_down_by_name`), so a compose file that happens to
            // sit in the working directory cannot widen the teardown.
            let scratch = tempfile::tempdir()?;
            let compose_state = ComposeState {
                project_name: project,
                service_name: service,
                base_path: scratch.path().to_string_lossy().into_owned(),
                compose_files: Vec::new(),
                shutdown_action: None,
            };
            execute_compose_down(
                config,
                &compose_state,
                args,
                state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
    }
}

/// Execute down for all containers with matching labels
#[instrument(skip(identity, args))]
async fn execute_down_all(
    identity: &ContainerIdentity,
    args: &DownArgs,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    debug!("Finding all containers with matching labels");

    let docker = crate::commands::shared::resolve_runtime(
        runtime,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
    )
    .await
    .cli_docker();

    let label_selector = sweep_selector(identity);

    debug!("Label selector: {}", label_selector);

    // List all containers with matching labels
    let containers = docker.list_containers(Some(&label_selector)).await?;

    if containers.is_empty() {
        info!("No running containers or compose projects found for workspace");
        return Ok(());
    }

    let container_count = containers.len();
    info!(
        "Found {} container(s) with matching labels",
        container_count
    );
    tracing::Span::current().record("container.count", container_count);

    // Get timeout value (use provided or default to 30)
    let stop_timeout = args.timeout.or(Some(30));

    // Stop and optionally remove each container. `--all` is a best-effort
    // sweep across potentially many containers, so a per-container failure
    // must NOT abort the whole sweep — log it and keep going, then fail at
    // the end only if a container genuinely survived. Errors that just mean
    // "the container is already gone" (e.g. a `--rm` container auto-removed
    // on stop, or a concurrent removal) are treated as success.
    let tearing_down = args.remove || args.force || args.volumes;
    let compose_projects = if tearing_down {
        compose_projects_of(&docker, &containers).await
    } else {
        Vec::new()
    };
    let mut failures = 0usize;
    for container in containers {
        debug!("Processing container: {}", container.id);

        // Reap the port forwarder for this container before teardown (FR-013).
        if let Err(e) =
            deacon_core::port_forward::reap(args.user_data_folder.as_deref(), &container.id)
        {
            warn!(
                container_id = %container.id,
                error = %e,
                "failed to reap port forwarder during down --all"
            );
        }

        // Only stop if container is running
        if container.state == "running" {
            debug!(
                "Stopping container {} with timeout: {:?}",
                container.id, stop_timeout
            );
            if let Err(e) = docker.stop_container(&container.id, stop_timeout).await {
                if stopping_is_moot(&e) {
                    debug!("Container {} already gone while stopping", container.id);
                } else {
                    warn!("Failed to stop container {}: {}", container.id, e);
                    failures += 1;
                    continue;
                }
            }
        } else {
            debug!(
                "Container {} is not running (state: {})",
                container.id, container.state
            );
        }

        // Remove if requested
        if args.remove || args.force || args.volumes {
            debug!("Removing container {}", container.id);
            if let Err(e) = remove_container_with_options(&docker, &container.id, args).await {
                if is_already_gone(&e) {
                    debug!("Container {} already removed", container.id);
                } else {
                    warn!("Failed to remove container {}: {}", container.id, e);
                    failures += 1;
                }
            }
        }
    }

    // Removing a Compose service's container one `docker rm` at a time leaves the
    // PROJECT behind: its network, its named volumes, and any sidecar service, which
    // carries no `devcontainer.local_folder` label and so was never in the sweep. Each
    // surviving network holds an address pool, and enough of them exhaust the daemon
    // (`all predefined address pools have been fully subnetted`). Tear each project
    // down as a project, the way the non-`--all` path does.
    if tearing_down {
        for project in &compose_projects {
            if let Err(e) = compose_down_by_name(docker.runtime_path(), project, args).await {
                warn!("Failed to tear down compose project {}: {}", project, e);
                failures += 1;
            }
        }
    }

    if failures > 0 {
        anyhow::bail!("{} container(s) could not be torn down by --all", failures);
    }

    // The current workspace's container was just swept (if it had one), so
    // drop its saved state — otherwise a subsequent plain `down` would read
    // state pointing at a now-removed container. Best-effort: a missing state
    // entry is fine.
    if args.remove || args.force || args.volumes {
        // The sweep already succeeded, so an unusable state directory does not
        // fail it — but it is said, not swallowed.
        match StateManager::new() {
            Ok(mut state_manager) => {
                state_manager.remove_workspace_state(&identity.workspace_hash);
            }
            Err(err) => warn!("Could not clear saved workspace state: {err}"),
        }
    }

    info!("All matching containers processed successfully");
    Ok(())
}

/// The selector for every container belonging to this workspace.
///
/// `--all` sweeps *every* container for this workspace, including stale
/// ones created under an older/different config. Match on the durable,
/// spec-canonical `devcontainer.local_folder` label (the workspace path)
/// rather than the config-pinned `source`+`workspace_hash`+`config_hash`
/// selector used to find the single current container — otherwise a
/// container whose config has drifted (different `config_hash`) would
/// never be swept, defeating the purpose of `--all`. Fall back to the
/// strict selector if the workspace path could not be canonicalized.
///
/// Plain `down`'s label fallback (#849) lists with the same selector and then
/// narrows to one devcontainer ([`pick_labelled_target`]).
fn sweep_selector(identity: &ContainerIdentity) -> String {
    identity
        .workspace_label_selector()
        .unwrap_or_else(|| identity.label_selector())
}

/// The label Compose stamps on every container it creates, naming its project.
const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";

/// The label Compose stamps on every container it creates, naming its service.
const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";

/// Inspect each listed container, in listing order, pairing its id with the result.
///
/// Labels are read through `inspect`, not from the listing: `ps --format json`
/// reports labels as one comma-joined string that cannot be split safely
/// (`devcontainer.metadata` alone is JSON full of commas), so `list_containers`
/// leaves `labels` empty. `Ok(None)` is a container that vanished in between.
async fn inspect_listed<D: Docker>(
    docker: &D,
    containers: &[ContainerInfo],
) -> Vec<(String, deacon_core::errors::Result<Option<ContainerInfo>>)> {
    let mut inspected = Vec::with_capacity(containers.len());
    for container in containers {
        let info = docker.inspect_container(&container.id).await;
        inspected.push((container.id.clone(), info));
    }
    inspected
}

/// The distinct Compose projects the swept containers belong to, in a stable order.
///
/// Called BEFORE the sweep, while the containers still exist to be inspected.
async fn compose_projects_of(docker: &CliDocker, containers: &[ContainerInfo]) -> Vec<String> {
    let mut labels = Vec::with_capacity(containers.len());
    for (container_id, info) in inspect_listed(docker, containers).await {
        match info {
            Ok(Some(info)) => labels.push(info.labels),
            Ok(None) => {}
            Err(e) => warn!(
                container_id = %container_id,
                error = %e,
                "could not inspect container for its compose project; its project network may survive down --all"
            ),
        }
    }
    distinct_compose_projects(&labels)
}

fn distinct_compose_projects(labels: &[std::collections::HashMap<String, String>]) -> Vec<String> {
    let projects: std::collections::BTreeSet<&String> = labels
        .iter()
        .filter_map(|l| l.get(COMPOSE_PROJECT_LABEL))
        .filter(|p| !p.is_empty())
        .collect();
    projects.into_iter().cloned().collect()
}

/// `docker compose -p <project> down`, by name alone.
///
/// `--all` reaches a project through a container label, not through saved state, so
/// there is no compose file to hand Compose — and none is needed: Compose resolves a
/// project's resources by their labels. It runs from an empty directory so that a
/// compose file which happens to sit in the working directory cannot be loaded and
/// widen the teardown to resources that are not this project's.
async fn compose_down_by_name(docker_path: &str, project: &str, args: &DownArgs) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let command =
        deacon_core::compose::ComposeCommand::new(scratch.path().to_path_buf(), Vec::new())
            .with_docker_path(docker_path.to_string())
            .with_compose_path(args.docker_compose_path.clone())
            .with_docker_args(args.docker_args.clone())
            .with_project_name(project.to_string());
    let flags: &[&str] = if args.volumes { &["--volumes"] } else { &[] };
    command.down_with_flags(flags).await?;
    Ok(())
}

/// Returns true if a Docker error simply means the container is already gone
/// (concurrently removed, auto-removed via `--rm` on stop, or never existed).
/// Such errors are benign for a teardown whose goal is the container's absence.
///
/// `removal ... is already in progress` is deliberately NOT here, though it reads
/// like a sibling. The two mean opposite things: one says the container is gone,
/// the other says removing it has *started* — and the container is still present
/// when the daemon says so. Conflating them let a `--all` teardown report success
/// over a container that was still there (#688). Waiting for a concurrent removal
/// belongs to `CliDocker::run_removal`, one layer down, so by the time a removal
/// error reaches a caller it has already been waited out and is real.
fn is_already_gone(err: &impl std::fmt::Display) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("no such container")
}

/// Returns true if there is no point stopping this container.
///
/// Broader than [`is_already_gone`] by exactly one case, and only the STOP step
/// may use it: a container whose removal is already in progress is on its way
/// out, so failing to stop it is moot rather than a failure — the removal that
/// is already running will take it. Applying this to the REMOVE step instead is
/// what produced the silent success in #688, and applying `is_already_gone` to
/// the stop step turns a benign race into a non-zero exit.
fn stopping_is_moot(err: &impl std::fmt::Display) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    is_already_gone(err) || msg.contains("already in progress")
}

/// Stop a container, treating "it is already gone or on its way out" as done.
///
/// Every teardown path needs this, not just `--all`: the single-container path
/// propagated the stop error with `?`, so a `down` that raced a removal failed on
/// the STOP step before it ever reached the removal it was asked to perform
/// (#688). Real stop failures still propagate.
async fn stop_tolerating_teardown_race(
    docker: &CliDocker,
    container_id: &str,
    stop_timeout: Option<u32>,
) -> Result<()> {
    match docker.stop_container(container_id, stop_timeout).await {
        Ok(()) => Ok(()),
        Err(e) if stopping_is_moot(&e) => {
            debug!(
                "Container {} is already gone or being removed; nothing to stop",
                container_id
            );
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// Execute down for single container configurations
#[instrument(skip(config, container_state, state_manager, args))]
#[allow(clippy::too_many_arguments)]
async fn execute_container_down(
    config: &DevContainerConfig,
    container_state: &deacon_core::state::ContainerState,
    args: &DownArgs,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    debug!("Shutting down container: {}", container_state.container_id);

    // Reap the port forwarder (if any) before tearing the container down: stop
    // its relays, release its host ports, and remove its marker (FR-013).
    if let Err(e) = deacon_core::port_forward::reap(
        args.user_data_folder.as_deref(),
        &container_state.container_id,
    ) {
        warn!(
            container_id = %container_state.container_id,
            error = %e,
            "failed to reap port forwarder during down"
        );
    }

    let docker = crate::commands::shared::resolve_runtime(
        runtime,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
    )
    .await
    .cli_docker();

    // Determine if we should remove based on flags
    let should_remove = args.remove || args.force;

    // Get timeout value (use provided or default to 30)
    let stop_timeout = args.timeout.or(Some(30));

    // Check if container is still running
    let Some(container_info) = docker
        .inspect_container(&container_state.container_id)
        .await?
    else {
        debug!(
            "Container {} not found, removing from state",
            container_state.container_id
        );
        state_manager.remove_workspace_state(workspace_hash);
        return Ok(());
    };
    if container_info.state != "running" {
        debug!(
            "Container {} is already stopped",
            container_state.container_id
        );
        if should_remove || should_remove_container(config, container_state) {
            debug!("Removing stopped container");
            remove_container_with_options(&docker, &container_state.container_id, args).await?;
        }
        state_manager.remove_workspace_state(workspace_hash);
        return Ok(());
    }

    // Determine shutdown action - force flag overrides configuration
    let shutdown_action = if args.force {
        "stopContainer"
    } else {
        container_state
            .shutdown_action
            .as_deref()
            .or(config.shutdown_action.as_deref())
            .unwrap_or("stopContainer")
    };

    match shutdown_action {
        "none" => {
            debug!("Shutdown action is 'none', leaving container running");
            // Don't remove from state since container is still running
        }
        "stopContainer" => {
            debug!("Stopping container with timeout: {:?}", stop_timeout);
            stop_tolerating_teardown_race(&docker, &container_state.container_id, stop_timeout)
                .await?;

            if should_remove || should_remove_container(config, container_state) {
                debug!("Removing stopped container");
                remove_container_with_options(&docker, &container_state.container_id, args).await?;
            }

            // Remove from state since container is stopped
            state_manager.remove_workspace_state(workspace_hash);
            info!("Container shutdown completed");
        }
        _ => {
            warn!(
                "Invalid shutdown action '{}' for container, defaulting to stopContainer",
                shutdown_action
            );
            stop_tolerating_teardown_race(&docker, &container_state.container_id, stop_timeout)
                .await?;

            if should_remove {
                debug!("Removing stopped container");
                remove_container_with_options(&docker, &container_state.container_id, args).await?;
            }

            state_manager.remove_workspace_state(workspace_hash);
        }
    }

    Ok(())
}

/// Remove a container with optional volume removal
async fn remove_container_with_options(
    docker: &CliDocker,
    container_id: &str,
    args: &DownArgs,
) -> Result<()> {
    if args.volumes {
        debug!("Removing container with volumes");
        docker.remove_container_with_volumes(container_id).await?;
    } else {
        docker.remove_container(container_id).await?;
    }
    Ok(())
}

/// Execute down for compose configurations
#[instrument(skip(config, compose_state, state_manager, args))]
async fn execute_compose_down(
    config: &DevContainerConfig,
    compose_state: &deacon_core::state::ComposeState,
    args: &DownArgs,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    debug!(
        "Shutting down compose project: {}",
        compose_state.project_name
    );

    // The compose CLIENT follows the RESOLVED runtime, not the raw `--docker-path`
    // (#710) — `binary_for` maps an untouched default to the flavor's own name, so
    // under `--runtime podman` the flag still reads "docker". Tearing a project down
    // with a different client than `up` created it with finds nothing to remove.
    let compose_manager = ComposeManager::for_runtime(
        &crate::commands::shared::resolve_runtime(
            runtime,
            &args.docker_path,
            &args.docker_compose_path,
            &args.docker_args,
        )
        .await
        .cli_docker(),
    );

    // Create project from saved state
    let project = ComposeProject {
        name: compose_state.project_name.clone(),
        base_path: PathBuf::from(&compose_state.base_path),
        compose_files: compose_state
            .compose_files
            .iter()
            .map(PathBuf::from)
            .collect(),
        service: compose_state.service_name.clone(),
        run_services: vec![], // We don't track run_services in state currently
        env_files: Vec::new(),
        additional_mounts: Vec::new(), // Not needed for down operation
        profiles: Vec::new(),          // Not needed for down operation
        additional_env: deacon_core::IndexMap::new(),
        external_volumes: Vec::new(), // Not needed for down operation
        override_command: None,       // Not needed for down operation
        service_image_override: None,
        deacon_labels: deacon_core::IndexMap::new(), // Not needed for down operation
    };

    // Check if project is still running
    if !compose_manager.is_project_running(&project).await? {
        debug!(
            "Compose project {} is not running, removing from state",
            project.name
        );
        state_manager.remove_workspace_state(workspace_hash);
        return Ok(());
    }

    // Determine shutdown action - force flag overrides configuration
    let shutdown_action = if args.force {
        "stopCompose"
    } else {
        compose_state
            .shutdown_action
            .as_deref()
            .or(config.shutdown_action.as_deref())
            .unwrap_or("stopCompose")
    };

    match shutdown_action {
        "none" => {
            debug!("Shutdown action is 'none', leaving compose project running");
            // Don't remove from state since project is still running
        }
        "stopCompose" => {
            // Use docker-compose down if remove or volumes flags are set
            let should_remove = args.remove || args.force;

            if should_remove {
                debug!("Stopping and removing compose project");
                if args.volumes {
                    debug!("Removing compose project with volumes");
                    compose_manager.down_project_with_volumes(&project).await?;
                } else {
                    compose_manager.down_project(&project).await?;
                }
            } else {
                debug!("Stopping compose project");
                compose_manager.stop_project(&project).await?;
            }

            // Remove from state since project is stopped
            state_manager.remove_workspace_state(workspace_hash);
            info!("Compose project shutdown completed");
        }
        _ => {
            warn!(
                "Invalid shutdown action '{}' for compose project, defaulting to stopCompose",
                shutdown_action
            );
            compose_manager.stop_project(&project).await?;
            state_manager.remove_workspace_state(workspace_hash);
        }
    }

    Ok(())
}

/// Execute down when no configuration is found for the workspace.
///
/// The identity is built from a default configuration, so only the workspace
/// folder means anything — which is all both selectors need. `--all` sweeps every
/// container labelled for the folder, exactly as it does with a configuration
/// (#854: it used to be ignored here, and only the state cache's one entry went
/// down). A plain `down` takes the recorded entry, or failing that the label
/// fallback (#849) — with no configuration file to match, the newest deacon
/// container labelled for the folder. The default configuration's
/// `shutdownAction` (stop, unless `--remove`) applies either way.
async fn execute_down_with_auto_discovery(
    workspace_folder: &Path,
    args: &DownArgs,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    debug!("No configuration; acting on the workspace's state entry and labels");

    let config = DevContainerConfig::default();
    let identity = canonical_reconnect_identity(workspace_folder, &config, None, None);
    let workspace_hash = &identity.workspace_hash;

    debug!("Auto-discovery workspace hash: {}", workspace_hash);

    if args.all {
        return execute_down_all(&identity, args, runtime).await;
    }

    let mut state_manager = StateManager::new()?;
    let saved_state = state_manager.get_workspace_state(workspace_hash);
    let target = resolve_down_target(
        saved_state,
        async || {
            crate::commands::shared::resolve_runtime(
                runtime,
                &args.docker_path,
                &args.docker_compose_path,
                &args.docker_args,
            )
            .await
            .cli_docker()
        },
        &identity,
        None,
    )
    .await?;
    tracing::Span::current().record("container.count", usize::from(target.is_some()));

    match target {
        Some(target) => {
            execute_down_target(
                &config,
                target,
                args,
                &mut state_manager,
                workspace_hash,
                runtime,
            )
            .await
        }
        None => {
            info!("No running containers or compose projects found for workspace");
            Ok(())
        }
    }
}

/// Determine if a container should be removed based on configuration
fn should_remove_container(
    config: &DevContainerConfig,
    _container_state: &deacon_core::state::ContainerState,
) -> bool {
    // For now, only remove if explicitly configured to do so
    // Future enhancement: could check for additional removal policies
    config.shutdown_action.as_deref() == Some("removeContainer")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #688. These two predicates differ by exactly one message, and the whole
    /// defect was that one function answered both questions.
    ///
    /// `removal ... is already in progress` means the container is STILL THERE
    /// and going away. For the REMOVE step that is something to wait out, never
    /// to accept — accepting it is what let a `--all` teardown exit 0 over a
    /// container that was still present. For the STOP step it is moot: something
    /// else is already removing it, so there is nothing left to stop.
    ///
    /// This is a unit test rather than another arm of the Docker-gated race
    /// because the stop-step race is timing-dependent — reinstating the bug and
    /// re-running the end-to-end test passes more often than not, so only this
    /// pins the distinction.
    #[test]
    fn already_in_progress_is_not_already_gone() {
        let in_progress = anyhow::anyhow!(
            "Remove command failed: Error response from daemon: removal of \
             container abc123 is already in progress"
        );
        let no_such = anyhow::anyhow!("Error response from daemon: No such container: abc123");
        let real_failure = anyhow::anyhow!("Error response from daemon: driver failed to remove");

        // The container is not gone just because its removal started.
        assert!(!is_already_gone(&in_progress));
        assert!(is_already_gone(&no_such));
        assert!(!is_already_gone(&real_failure));

        // ...but there is no point stopping one that is on its way out.
        assert!(stopping_is_moot(&in_progress));
        assert!(stopping_is_moot(&no_such));
        assert!(!stopping_is_moot(&real_failure));

        // Case-insensitive: the daemon's capitalization is not a contract.
        assert!(is_already_gone(&anyhow::anyhow!("NO SUCH CONTAINER: x")));
        assert!(stopping_is_moot(&anyhow::anyhow!(
            "Removal Of Container x Is ALREADY IN PROGRESS"
        )));
    }

    #[test]
    fn test_down_args_creation() {
        let args = DownArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            remove: true,
            all: false,
            volumes: false,
            force: false,
            timeout: None,
            workspace_folder: Some(PathBuf::from("/test")),
            config_path: None,
            user_data_folder: None,
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
        };

        assert!(args.remove);
        assert!(!args.all);
        assert!(!args.volumes);
        assert!(!args.force);
        assert_eq!(args.timeout, None);
        assert_eq!(args.workspace_folder, Some(PathBuf::from("/test")));
        assert!(args.config_path.is_none());
    }

    #[test]
    fn test_should_remove_container() {
        let config = DevContainerConfig {
            shutdown_action: Some("removeContainer".to_string()),
            ..Default::default()
        };

        let container_state = ContainerState {
            container_id: "test123".to_string(),
            container_name: None,
            image_id: "image123".to_string(),
            shutdown_action: None,
        };

        assert!(should_remove_container(&config, &container_state));
    }

    #[test]
    fn test_should_not_remove_container_default() {
        let config = DevContainerConfig::default();

        let container_state = ContainerState {
            container_id: "test123".to_string(),
            container_name: None,
            image_id: "image123".to_string(),
            shutdown_action: None,
        };

        assert!(!should_remove_container(&config, &container_state));
    }

    /// #849: what plain `down` acts on, recorded state first and labels when the
    /// state cache has no entry.
    mod label_fallback {
        use super::*;
        use deacon_core::docker::mock::{MockContainer, MockDocker};
        use std::cell::Cell;
        use tempfile::TempDir;

        struct Fixture {
            _dir: TempDir,
            identity: ContainerIdentity,
            config_file: PathBuf,
        }

        fn fixture() -> Fixture {
            let dir = TempDir::new().unwrap();
            let config_file = dir.path().join(".devcontainer/devcontainer.json");
            let config = DevContainerConfig {
                name: Some("fallback".to_string()),
                image: Some("alpine:3.19".to_string()),
                ..Default::default()
            };
            let identity =
                canonical_reconnect_identity(dir.path(), &config, None, Some(&config_file));
            Fixture {
                _dir: dir,
                identity,
                config_file,
            }
        }

        /// A container carrying exactly the labels `up` stamps for `identity`.
        fn stamped(id: &str, identity: &ContainerIdentity) -> MockContainer {
            let mut container =
                MockContainer::new(id.to_string(), format!("name-{id}"), "img".to_string());
            container.labels = identity.labels();
            container
        }

        fn compose(mut container: MockContainer, project: &str, service: &str) -> MockContainer {
            container
                .labels
                .insert(COMPOSE_PROJECT_LABEL.to_string(), project.to_string());
            container
                .labels
                .insert(COMPOSE_SERVICE_LABEL.to_string(), service.to_string());
            container
        }

        async fn resolve(
            saved: Option<WorkspaceState>,
            docker: MockDocker,
            identity: &ContainerIdentity,
            service: Option<&str>,
        ) -> Option<DownTarget> {
            resolve_down_target(saved, async || docker, identity, service)
                .await
                .unwrap()
        }

        fn container_state(id: &str) -> WorkspaceState {
            WorkspaceState::Container(ContainerState {
                container_id: id.to_string(),
                container_name: None,
                image_id: "img".to_string(),
                shutdown_action: None,
            })
        }

        #[tokio::test]
        async fn state_hit_wins_and_never_consults_the_runtime() {
            let fx = fixture();
            let consulted = Cell::new(false);
            let target = resolve_down_target(
                Some(container_state("recorded")),
                async || {
                    consulted.set(true);
                    let docker = MockDocker::new();
                    docker.add_container(stamped("labelled", &fx.identity));
                    docker
                },
                &fx.identity,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                target,
                Some(DownTarget::Recorded(container_state("recorded")))
            );
            assert!(!consulted.get(), "a state hit must not list containers");
        }

        #[tokio::test]
        async fn state_miss_finds_the_single_labelled_container() {
            let fx = fixture();
            let docker = MockDocker::new();
            docker.add_container(stamped("abc", &fx.identity));
            assert_eq!(
                resolve(None, docker, &fx.identity, None).await,
                Some(DownTarget::Labelled(LabelledTarget::Container {
                    id: "abc".to_string(),
                    image: "img".to_string(),
                }))
            );
        }

        #[tokio::test]
        async fn state_miss_finds_the_compose_project_of_the_labelled_service() {
            let fx = fixture();
            let docker = MockDocker::new();
            // `runServices` containers carry the identity labels too; the
            // configuration's `service` names the primary one either way.
            docker.add_container(compose(stamped("db", &fx.identity), "proj", "db"));
            docker.add_container(compose(stamped("app", &fx.identity), "proj", "app"));
            assert_eq!(
                resolve(None, docker, &fx.identity, Some("app")).await,
                Some(DownTarget::Labelled(LabelledTarget::Compose {
                    project: "proj".to_string(),
                    service: "app".to_string(),
                }))
            );
        }

        #[tokio::test]
        async fn state_miss_with_no_labelled_container_finds_nothing() {
            let fx = fixture();
            let docker = MockDocker::new();
            // Another workspace's container is not this one's.
            let other = fixture();
            docker.add_container(stamped("elsewhere", &other.identity));
            assert_eq!(resolve(None, docker, &fx.identity, None).await, None);
        }

        #[tokio::test]
        async fn prefers_the_container_up_would_reuse_then_the_newest() {
            let fx = fixture();
            let mut drifted = stamped("drifted-newer", &fx.identity);
            drifted
                .labels
                .insert(LABEL_CONFIG_HASH.to_string(), "older-config".to_string());

            // Listing order is newest first, as `ps` reports it.
            let docker = MockDocker::new();
            docker.add_container(drifted.clone());
            docker.add_container(stamped("current", &fx.identity));
            assert_eq!(
                resolve(None, docker, &fx.identity, None).await,
                Some(DownTarget::Labelled(LabelledTarget::Container {
                    id: "current".to_string(),
                    image: "img".to_string(),
                })),
                "the container carrying this configuration's identity is the one `up` reuses"
            );

            // With no current one, the newest stands in for the cache's last entry —
            // which is also how a container whose hash changed across an upgrade is found.
            let mut drifted_older = drifted.clone();
            drifted_older.id = "drifted-older".to_string();
            let docker = MockDocker::new();
            docker.add_container(drifted);
            docker.add_container(drifted_older);
            assert_eq!(
                resolve(None, docker, &fx.identity, None).await,
                Some(DownTarget::Labelled(LabelledTarget::Container {
                    id: "drifted-newer".to_string(),
                    image: "img".to_string(),
                }))
            );
        }

        /// The label set the reference CLI stamps: the two id labels (and
        /// `devcontainer.metadata`), with no `devcontainer.source` and no hashes.
        fn reference_made(id: &str, identity: &ContainerIdentity) -> MockContainer {
            let mut container = stamped(id, identity);
            container.labels.retain(|key, _| {
                key == deacon_core::container::LABEL_LOCAL_FOLDER || key == LABEL_CONFIG_FILE
            });
            container.labels.insert(
                deacon_core::container::LABEL_DEVCONTAINER_METADATA.to_string(),
                "[]".to_string(),
            );
            container
        }

        /// #941: `up` adopts a project the reference created by its id labels, so a
        /// state-less `down` must find it too, single container and Compose alike.
        #[tokio::test]
        async fn state_miss_finds_a_reference_made_container_up_would_adopt() {
            let fx = fixture();
            let docker = MockDocker::new();
            docker.add_container(compose(
                reference_made("app", &fx.identity),
                "ws_devcontainer",
                "app",
            ));
            assert_eq!(
                resolve(None, docker, &fx.identity, Some("app")).await,
                Some(DownTarget::Labelled(LabelledTarget::Compose {
                    project: "ws_devcontainer".to_string(),
                    service: "app".to_string(),
                }))
            );

            let docker = MockDocker::new();
            docker.add_container(reference_made("single", &fx.identity));
            assert_eq!(
                resolve(None, docker, &fx.identity, None).await,
                Some(DownTarget::Labelled(LabelledTarget::Container {
                    id: "single".to_string(),
                    image: "img".to_string(),
                }))
            );
        }

        /// Without a `devcontainer.source`, the configuration file is what ties the
        /// container to this configuration, so it has to be there and match: a
        /// reference-made container of a sibling document, or one with no
        /// `devcontainer.config_file` at all, is not this one's.
        #[tokio::test]
        async fn a_sourceless_container_must_name_this_configuration_file() {
            let fx = fixture();
            let mut sibling = reference_made("sibling", &fx.identity);
            sibling.labels.insert(
                LABEL_CONFIG_FILE.to_string(),
                label_path::for_path(&fx.config_file.with_file_name("other.json")),
            );
            let mut unnamed = reference_made("unnamed", &fx.identity);
            unnamed.labels.remove(LABEL_CONFIG_FILE);

            let docker = MockDocker::new();
            docker.add_container(sibling);
            docker.add_container(unnamed);
            assert_eq!(resolve(None, docker, &fx.identity, None).await, None);
        }

        #[tokio::test]
        async fn never_picks_a_foreign_container_or_another_configuration_files() {
            let fx = fixture();
            // Same workspace folder, but made by another tool that names itself.
            let mut foreign = stamped("foreign", &fx.identity);
            foreign
                .labels
                .insert(LABEL_SOURCE.to_string(), "another-tool".to_string());
            // Same workspace folder, another configuration file.
            let other_config = fx.config_file.with_file_name("other.json");
            let mut sibling = stamped("sibling", &fx.identity);
            sibling.labels.insert(
                LABEL_CONFIG_FILE.to_string(),
                label_path::for_path(&other_config),
            );

            let docker = MockDocker::new();
            docker.add_container(foreign);
            docker.add_container(sibling);
            assert_eq!(resolve(None, docker, &fx.identity, None).await, None);
        }
    }

    #[test]
    fn distinct_compose_projects_dedupes_and_skips_non_compose_containers() {
        use std::collections::HashMap;
        let label = |p: &str| HashMap::from([(COMPOSE_PROJECT_LABEL.to_string(), p.to_string())]);
        let labels = vec![
            label("proj_b"),
            label("proj_a"),
            label("proj_b"),
            label(""),
            HashMap::from([("devcontainer.local_folder".to_string(), "/ws".to_string())]),
        ];
        assert_eq!(distinct_compose_projects(&labels), vec!["proj_a", "proj_b"]);
    }
}

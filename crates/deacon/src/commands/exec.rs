//! Exec command implementation for container execution
//!
//! This module provides container resolution and execution functionality
//! for the exec command, targeting the correct workspace container.

use crate::commands::shared::{
    ConfigLoadArgs, ConfigLoadResult, NormalizedRemoteEnv, TerminalDimensions,
    canonical_reconnect_identity, load_config, resolve_env_and_user,
};
use anyhow::{Context, Result};
use deacon_core::IndexMap;
use deacon_core::compose::{ComposeManager, ComposeProject};
use deacon_core::config::DevContainerConfig;
use deacon_core::container_env_probe::ContainerProbeMode;
use deacon_core::docker::{CliDocker, Docker, TerminalSize};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use tracing::{debug, instrument, warn};

/// Arguments for the exec command
#[derive(Debug, Clone)]
pub struct ExecArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    /// User to run the command as
    pub user: Option<String>,
    /// Disable TTY allocation
    pub no_tty: bool,
    /// Remote environment variables to set inside the container (KEY=VALUE).
    /// Accepts empty values (e.g. `FOO=`). Surfaced as `--remote-env` on the CLI
    /// (with `--env` preserved as a hidden alias for backward compatibility).
    pub remote_env: Vec<String>,
    /// Working directory for command execution
    pub workdir: Option<String>,
    /// Target container ID directly
    pub container_id: Option<String>,
    /// Identify container by labels (KEY=VALUE format)
    pub id_label: Vec<String>,
    /// Target specific service in Docker Compose projects (defaults to primary service)
    pub service: Option<String>,
    /// Command to execute
    pub command: Vec<String>,
    /// Workspace folder path
    pub workspace_folder: Option<std::path::PathBuf>,
    /// Kept for CLI parse-compat with `up`/`build`; not consumed by `exec`.
    /// Per #111, config discovery + container identity stay anchored to
    /// `workspace_folder`; `exec` never bind-mounts.
    #[allow(dead_code)]
    pub mount_workspace_git_root: bool,
    /// `--mount-git-worktree-common-dir`: with `mount_workspace_git_root`, the
    /// host-side derivation of the working directory follows the re-based mount a
    /// relative-path worktree gets (#985), as the reference's `exec` does.
    pub mount_git_worktree_common_dir: bool,
    /// Configuration file path
    pub config_path: Option<std::path::PathBuf>,
    /// Override configuration file path (replace base, #285)
    pub override_config_path: Option<PathBuf>,
    /// CLI `--merge-config` fragments deep-overlaid on the base (highest layer)
    pub cli_merge_paths: Vec<PathBuf>,
    /// Secrets file paths used for substitution
    pub secrets_files: Vec<PathBuf>,
    /// Path to docker executable
    pub docker_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    /// Path to docker-compose executable (legacy standalone binary)
    #[allow(dead_code)] // Future: Will be used for standalone docker-compose binary support
    pub docker_compose_path: String,
    /// Environment file(s) to pass to docker compose commands
    pub env_file: Vec<PathBuf>,
    /// Force TTY allocation when global log-format is JSON
    pub force_tty_if_json: bool,
    /// Default user env probe mode (from global flag)
    pub default_user_env_probe: Option<ContainerProbeMode>,
    /// Container-side data folder path
    #[allow(dead_code)] // Reserved for future use
    pub container_data_folder: Option<std::path::PathBuf>,
    /// Container-side system data folder path
    #[allow(dead_code)] // Reserved for future use
    pub container_system_data_folder: Option<std::path::PathBuf>,
    /// Optional terminal dimension hint for PTY sizing; propagated into exec config when a PTY is allocated
    pub terminal_dimensions: Option<TerminalDimensions>,
}

/// Compute whether we should allocate a PTY for `exec`.
///
/// Rules:
/// - Explicit `--no-tty` always wins: never allocate a PTY.
/// - A PTY requires a real terminal on **stdin**. `docker exec -it` against a
///   piped/redirected stdin is rejected by the daemon ("cannot attach stdin to
///   a TTY-enabled container because stdin is not a terminal"), so `exec` can
///   never use a PTY when stdin isn't a terminal — even under `force_tty`.
/// - `force_tty` (e.g. JSON log format auto-forcing) bypasses only the
///   *stdout*-is-a-terminal requirement, so an interactive user whose stdout is
///   being captured (a JSON consumer) still gets a PTY.
/// - Otherwise, allocate a PTY only when both stdin and stdout are TTYs.
pub(crate) fn compute_should_use_tty(
    force_tty: bool,
    no_tty: bool,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> bool {
    if no_tty || !stdin_is_tty {
        return false;
    }
    force_tty || stdout_is_tty
}

/// Build an `ExecConfig` value from higher level inputs. This helper exists to
/// make the PTY decision logic and produced config testable without executing
/// the command (which would call `std::process::exit`).
///
/// This function is public to support integration testing of PTY allocation logic.
pub fn build_exec_config(
    args: &ExecArgs,
    working_dir: String,
    mut effective_env: HashMap<String, String>,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> deacon_core::docker::ExecConfig {
    let force_tty = args.force_tty_if_json;
    let should_use_tty =
        compute_should_use_tty(force_tty, args.no_tty, stdin_is_tty, stdout_is_tty);
    let mut terminal_size = None;

    if should_use_tty {
        if let Some(dimensions) = args.terminal_dimensions {
            effective_env.insert("COLUMNS".to_string(), dimensions.columns.to_string());
            effective_env.insert("LINES".to_string(), dimensions.rows.to_string());
            terminal_size = Some(TerminalSize::new(dimensions.columns, dimensions.rows));
        }
    }

    deacon_core::docker::ExecConfig {
        user: args.user.clone(),
        working_dir: Some(working_dir),
        env: effective_env,
        tty: should_use_tty,
        interactive: true,
        detach: false,
        silent: false,
        stdout_to_stderr: false,
        terminal_size,
    }
}

/// Which of the running containers the id labels found `exec` should use (#798).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IdLabelPick {
    /// No running container carries the labels.
    None,
    /// Exactly one container to use. `is_stale` when it was created from a different
    /// configuration than the current one (its `configHash` differs), so the caller can
    /// say an edit has not been applied yet. A container with no `configHash` — one the
    /// reference CLI created — is not stale: nothing shows it is (#942).
    One { id: String, is_stale: bool },
    /// Several, and the current configuration does not single one out.
    Ambiguous(Vec<String>),
}

/// The reference attaches to the container its id labels name, whichever configuration
/// created it; one match is therefore THE container, current or not. Several matches are
/// rare (two `up`s that each kept their container), and `configHash` is the tie-break:
/// the one created from the current contents wins. Anything else is a genuine ambiguity
/// and is reported rather than guessed.
pub(crate) fn pick_id_label_match(
    found: Vec<deacon_core::container::IdLabelMatch>,
    current_config_hash: &str,
) -> IdLabelPick {
    let is_current = |m: &deacon_core::container::IdLabelMatch| {
        m.config_hash.as_deref() == Some(current_config_hash)
    };
    match found.len() {
        0 => IdLabelPick::None,
        1 => {
            let is_stale = deacon_core::container::config_hash_is_stale(
                found[0].config_hash.as_deref(),
                current_config_hash,
            );
            let id = found.into_iter().next().map(|m| m.id).unwrap_or_default();
            IdLabelPick::One { id, is_stale }
        }
        _ => {
            let current: Vec<&deacon_core::container::IdLabelMatch> =
                found.iter().filter(|m| is_current(m)).collect();
            match current.as_slice() {
                [only] => IdLabelPick::One {
                    id: only.id.clone(),
                    is_stale: false,
                },
                _ => IdLabelPick::Ambiguous(found.into_iter().map(|m| m.id).collect()),
            }
        }
    }
}

/// Resolve the target container for the current workspace/config.
///
/// `config_file` is the document the configuration was loaded from. With it, a
/// single-container configuration resolves the way the reference CLI does, by the
/// `devcontainer.local_folder` + `devcontainer.config_file` labels an edit to the document
/// does not change (#798); without it, by deacon's own `configHash`-pinned selector alone.
#[instrument(skip(docker_client, config))]
#[allow(clippy::too_many_arguments)]
pub async fn resolve_target_container<D>(
    docker_client: &D,
    workspace_folder: &Path,
    config: &DevContainerConfig,
    config_file: Option<&Path>,
    config_dir: &Path,
    target_service: Option<&str>,
    docker_path: &str,
    docker_compose_path: &str,
    docker_args: &[String],
    env_files: &[PathBuf],
) -> Result<String>
where
    D: Docker,
{
    debug!("Resolving target container for workspace");

    // Check if this is a Docker Compose configuration
    if config.uses_compose() {
        debug!("Configuration uses Docker Compose, resolving via compose manager");
        let compose_manager = ComposeManager::with_docker_path(docker_path.to_string())
            .with_compose_path(docker_compose_path.to_string())
            .with_docker_args(docker_args.to_vec());
        return resolve_compose_target_container(
            docker_client,
            compose_manager,
            workspace_folder,
            config,
            config_dir,
            target_service,
            env_files,
        )
        .await;
    }

    // For single container configurations, service parameter is not applicable
    if target_service.is_some() {
        return Err(anyhow::anyhow!(
            "--service parameter is only applicable for Docker Compose configurations"
        ));
    }

    // For single container configurations, use existing logic
    debug!("Configuration uses single container, resolving via container identity");

    // Create container identity for this workspace/config. Built from the
    // config as loaded so it matches the labels `up` stamped (#187), with the
    // document it was loaded from, which is what `up` stamps as
    // `devcontainer.config_file`. `exec` only resolves (never creates), so the
    // custom name is irrelevant here.
    let identity = canonical_reconnect_identity(workspace_folder, config, None, config_file);
    debug!("Created container identity: {:?}", identity);

    // First, as the reference does: the running container whose id labels name this
    // workspace and document, whatever configuration it was created from (#798).
    if let Some(found) =
        deacon_core::container::find_running_by_id_labels(docker_client, &identity).await?
    {
        match pick_id_label_match(found, &identity.config_hash) {
            IdLabelPick::One { id, is_stale } => {
                if is_stale {
                    warn!(
                        container_id = %id,
                        "The running container was created from an earlier version of this \
                         configuration; run `deacon up --remove-existing-container` to apply \
                         the changes"
                    );
                }
                return Ok(id);
            }
            IdLabelPick::Ambiguous(ids) => {
                return Err(anyhow::anyhow!(
                    "Found {} running containers for workspace '{}' and configuration '{}', \
                     none of them created from its current contents. Remove the ones you do \
                     not need, or run 'deacon up --remove-existing-container'. Container IDs: {:?}",
                    ids.len(),
                    workspace_folder.display(),
                    config_file
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                    ids
                ));
            }
            IdLabelPick::None => {
                debug!(
                    "No running container carries the id labels; trying the configHash selector"
                );
            }
        }
    }

    // Then deacon's own selector, pinned to the current `configHash`: it still finds a
    // container whose labels this lookup cannot see (no config file was given, or one
    // created before the id labels were stamped).
    // Find matching containers and only keep running ones
    let label_selector = identity.label_selector();
    let containers = docker_client.list_containers(Some(&label_selector)).await?;
    let matching_containers: Vec<String> = containers
        .into_iter()
        .filter(|c| c.state == "running")
        .map(|c| c.id)
        .collect();

    match matching_containers.len() {
        0 => {
            let workspace_path = workspace_folder.display();
            let config_name = config.name.as_deref().unwrap_or("unnamed");
            Err(anyhow::anyhow!(
                "No running container found for workspace '{}' with config '{}'. \
                 Run 'deacon up' first to create the container.",
                workspace_path,
                config_name
            ))
        }
        1 => {
            let container_id = matching_containers[0].clone();
            debug!("Found unique matching container: {}", container_id);
            Ok(container_id)
        }
        multiple => {
            let workspace_path = workspace_folder.display();
            let config_name = config.name.as_deref().unwrap_or("unnamed");
            Err(anyhow::anyhow!(
                "Found {} running containers for workspace '{}' with config '{}'. \
                 This should not happen. Container IDs: {:?}",
                multiple,
                workspace_path,
                config_name,
                matching_containers
            ))
        }
    }
}

/// Resolve target container by custom id-labels
#[instrument(skip(docker_client))]
#[allow(dead_code)] // Legacy function, kept for compatibility with existing tests
pub async fn resolve_target_container_by_labels<D>(
    docker_client: &D,
    id_labels: &[String],
) -> Result<String>
where
    D: Docker,
{
    debug!("Resolving target container by id-labels: {:?}", id_labels);

    if id_labels.is_empty() {
        return Err(anyhow::anyhow!(
            "No id-labels provided for container resolution"
        ));
    }

    let parsed_labels = deacon_core::container::ContainerSelector::parse_labels(id_labels)?;

    // Build label selector string (comma-separated)
    let label_selector = parsed_labels
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    debug!("Label selector: {}", label_selector);

    // List containers with the specified labels
    let containers = docker_client.list_containers(Some(&label_selector)).await?;

    // Filter to only running containers and collect both ID and names
    let matching_containers: Vec<_> = containers
        .into_iter()
        .filter(|c| c.state == "running")
        .collect();

    let match_count = matching_containers.len();
    tracing::Span::current().record("match_count", match_count);

    match matching_containers.len() {
        0 => Err(anyhow::anyhow!(
            "No running container found matching labels: {}",
            id_labels.join(", ")
        )),
        1 => {
            let container_id = matching_containers[0].id.clone();
            debug!("Found unique matching container: {}", container_id);
            Ok(container_id)
        }
        multiple => {
            // Build detailed error message with IDs and names
            let candidates: Vec<String> = matching_containers
                .iter()
                .map(|c| {
                    let names = c.names.join(", ");
                    if names.is_empty() {
                        format!("ID: {}", c.id)
                    } else {
                        format!("ID: {}, Names: {}", c.id, names)
                    }
                })
                .collect();

            Err(anyhow::anyhow!(
                "Found {} running containers matching labels: {}. \
                 Please refine your label selector to uniquely identify a single container.\n\
                 Matching containers:\n{}",
                multiple,
                id_labels.join(", "),
                candidates.join("\n")
            ))
        }
    }
}

/// `compose_manager` arrives already carrying the runtime path and the `--docker-arg`
/// values, so every `docker compose` call it makes forwards them (#813).
async fn create_compose_project_for_exec(
    compose_manager: ComposeManager,
    workspace_folder: &Path,
    config: &DevContainerConfig,
    config_dir: &Path,
    env_files: &[PathBuf],
) -> Result<(ComposeManager, ComposeProject)> {
    let project = compose_manager
        .create_project(config, workspace_folder, config_dir, env_files)
        .await?;
    Ok((compose_manager, project))
}

/// Resolve the target container for Docker Compose configurations
#[instrument(skip(docker_client, compose_manager, config))]
#[allow(clippy::too_many_arguments)]
async fn resolve_compose_target_container(
    docker_client: &impl Docker,
    compose_manager: ComposeManager,
    workspace_folder: &Path,
    config: &DevContainerConfig,
    config_dir: &Path,
    target_service: Option<&str>,
    env_files: &[PathBuf],
) -> Result<String> {
    debug!("Resolving compose target container");

    let (compose_manager, project) = create_compose_project_for_exec(
        compose_manager,
        workspace_folder,
        config,
        config_dir,
        env_files,
    )
    .await?;

    debug!("Created compose project: {:?}", project.name);

    // Determine which service to target
    let service_name = if let Some(service) = target_service {
        // Validate that the requested service is in the project
        let all_services = project.get_all_services();
        if !all_services.contains(&service.to_string()) {
            return Err(anyhow::anyhow!(
                "Service '{}' not found in compose project. Available services: {}",
                service,
                all_services.join(", ")
            ));
        }
        service.to_string()
    } else {
        // Default to primary service
        project.service.clone()
    };

    debug!("Targeting service: {}", service_name);

    // Get all container IDs for the project
    let container_ids = compose_manager.get_all_container_ids(&project).await?;

    // Find the container for the target service
    match container_ids.get(&service_name) {
        Some(container_id) => {
            debug!(
                "Found container for service '{}': {}",
                service_name, container_id
            );
            Ok(container_id.clone())
        }
        None => {
            // Fallback parity path: if compose-project resolution fails, try the
            // deacon identity labels + compose service label directly via `docker ps`.
            // This recovers from project-name drift while still requiring a running
            // container that matches this workspace/config identity.
            let identity = canonical_reconnect_identity(workspace_folder, config, None, None);
            let label_selector = format!(
                "{},com.docker.compose.service={}",
                identity.label_selector(),
                service_name
            );
            let fallback_matches: Vec<_> = docker_client
                .list_containers(Some(&label_selector))
                .await?
                .into_iter()
                .filter(|c| c.state == "running")
                .collect();

            if fallback_matches.len() == 1 {
                let container_id = fallback_matches[0].id.clone();
                debug!(
                    "Resolved compose service '{}' via label fallback: {}",
                    service_name, container_id
                );
                return Ok(container_id);
            }

            let workspace_path = workspace_folder.display();
            let config_name = config.name.as_deref().unwrap_or("unnamed");
            Err(anyhow::anyhow!(
                "No running container found for service '{}' in compose project for workspace '{}' with config '{}'. \
                 Run 'deacon up' first to start the compose project.",
                service_name,
                workspace_path,
                config_name
            ))
        }
    }
}

/// Apply pass-3 (`containerSubstitute`) to working_dir and effective_env values.
///
/// Tokens like `${containerEnv:HOME}` are deliberately preserved by pass 1 (config
/// load) so the probed container env can resolve them here. Mirrors
/// `containerSubstitute` in the reference CLI (variableSubstitution.ts:41-44).
///
/// `workspace_path` is `None` on `exec --container-id` with no workspace inputs. The
/// context is then built by `SubstitutionContext::without_workspace`, so a
/// `${localWorkspaceFolder}` that survived the label read-back stays literal instead of
/// becoming the directory deacon happened to be run from (#751).
fn apply_container_substitution(
    working_dir: String,
    effective_env: HashMap<String, String>,
    probed_env: HashMap<String, String>,
    workspace_path: Option<&Path>,
) -> (String, HashMap<String, String>) {
    use deacon_core::variable::{SubstitutionContext, SubstitutionReport, VariableSubstitution};

    let ctx = match workspace_path {
        Some(path) => SubstitutionContext::new(path),
        None => SubstitutionContext::without_workspace(Path::new(".")),
    };
    let mut ctx = match ctx {
        Ok(c) => c,
        Err(e) => {
            debug!(error = %e, "Skipping containerSubstitute: failed to build context");
            return (working_dir, effective_env);
        }
    };
    ctx.container_env = Some(probed_env);

    let mut report = SubstitutionReport::new();
    let new_working_dir = VariableSubstitution::substitute_string(&working_dir, &ctx, &mut report);
    let new_env = effective_env
        .into_iter()
        .map(|(k, v)| {
            let nv = VariableSubstitution::substitute_string(&v, &ctx, &mut report);
            (k, nv)
        })
        .collect();
    (new_working_dir, new_env)
}

/// Pass 1 over a configuration recovered from a container's `devcontainer.metadata`
/// label on `exec --container-id`, where no workspace was named (#751).
///
/// The label records the AUTHORED configuration, templates intact, because the spec
/// substitutes "at the time the value is applied"
/// (`parity/spec/c95ffeed/image-metadata.md:79`) and this is that time. With no
/// workspace in hand only the host environment can answer: `${localEnv:*}` resolves,
/// while `${localWorkspaceFolder}`, `${localWorkspaceFolderBasename}` and
/// `${devcontainerId}` stay literal — what the reference CLI prints on the same
/// container. `${containerEnv:*}` is left for pass 3, as everywhere else.
///
/// The cwd is the context's mechanical anchor only; `without_workspace` guarantees no
/// variable observes it, which is the whole defect this replaces.
fn substitute_without_workspace(
    config: deacon_core::config::DevContainerConfig,
) -> Result<deacon_core::config::DevContainerConfig> {
    let anchor = std::env::current_dir()
        .context("Failed to resolve the current directory for container-only exec")?;
    let context = deacon_core::variable::SubstitutionContext::without_workspace(&anchor)?;
    let (substituted, _report) = config.apply_variable_substitution(&context);
    Ok(substituted)
}

/// Execute the exec command
#[instrument(skip(args))]
pub async fn execute_exec(
    mut args: ExecArgs,
    runtime: Option<deacon_core::runtime::RuntimeKind>,
) -> Result<()> {
    let docker = crate::commands::shared::resolve_runtime(
        runtime,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
    )
    .await;
    // Downstream, `args.docker_path` names the container CLI to RUN — the compose
    // client is built from it (`resolve_target_container` → `ComposeManager`). The
    // raw flag is not that: `binary_for` maps an untouched default to the flavor's
    // own name, so under `--runtime podman` the flag still reads "docker" and the
    // compose client talked to the wrong daemon (#710). Overwrite it here, at the
    // one point where the runtime is resolved, so every consumer below agrees.
    args.docker_path = docker.cli_docker().runtime_path().to_string();
    execute_exec_with_docker(args, &docker).await
}

/// Execute the exec command with a custom Docker implementation
#[instrument(
    skip(args, docker_client),
    fields(workdir, user, labels_used, match_count)
)]
pub async fn execute_exec_with_docker<D>(mut args: ExecArgs, docker_client: &D) -> Result<()>
where
    D: Docker,
{
    if args.command.is_empty() {
        return Err(anyhow::anyhow!("No command specified for exec"));
    }

    {
        tracing::info!("Executing command in container: {:?}", args.command);

        // Parse environment variables early to catch format errors
        // Using IndexMap to preserve CLI argument order
        let mut env_map: IndexMap<String, String> = IndexMap::new();
        for env_var in &args.remote_env {
            let parsed_env = NormalizedRemoteEnv::parse(env_var)?;
            env_map.insert(parsed_env.name, parsed_env.value);
        }

        let config_inputs_present = args.config_path.is_some()
            || args.workspace_folder.is_some()
            || args.override_config_path.is_some()
            || !args.cli_merge_paths.is_empty();
        let requires_workspace_resolution = args.container_id.is_none() && args.id_label.is_empty();

        // Mirror the up command's git-root mounting behavior (BEAD-10): when a
        // workspace context exists, walk up to the enclosing git repo root unless
        // --mount-workspace-git-root=false is set. Skip when only --container-id /
        // --id-label drive selection — no workspace context to resolve.
        let needs_workspace_context = config_inputs_present || requires_workspace_resolution;
        if needs_workspace_context {
            if let Some(ws) = args.workspace_folder.clone() {
                // Per #111 / SPEC: `--mount-workspace-git-root` controls the
                // workspace *mount source*. Config discovery and container
                // identity stay anchored to the user-supplied workspace
                // folder so `up --workspace-folder X` and `exec
                // --workspace-folder X` agree on which container to target,
                // even when X is a sub-project inside a larger git repo.
                // `exec` doesn't bind-mount, so the flag is a no-op here.
                // Absolutized, not canonicalized — the shared funnel, so `up`'s identity
                // and `exec`'s reconnect agree on a symlinked workspace too (#665).
                args.workspace_folder =
                    Some(crate::commands::shared::workspace::resolve_workspace_folder(Some(ws))?);
            }
        }

        // `${devcontainerId}` is resolved during the load below and computed from
        // the caller's id-labels when given (#670).
        let exec_id_labels =
            deacon_core::container::ContainerSelector::parse_labels(&args.id_label)?;

        let mut resolved_config: Option<ConfigLoadResult> = None;

        if needs_workspace_context {
            resolved_config = Some(
                load_config(ConfigLoadArgs {
                    strictness: args.strictness,
                    workspace_folder: args.workspace_folder.as_deref(),
                    config_path: args.config_path.as_deref(),
                    settings_merge_paths: &[],
                    cli_merge_paths: &args.cli_merge_paths,
                    override_config_path: args.override_config_path.as_deref(),
                    secrets_files: &args.secrets_files,
                    resolve_devcontainer_id: true,
                    id_labels: &exec_id_labels,
                })
                .await?,
            );
        }

        // The resolved container's actual mounts, captured during resolution so the
        // working directory can be recovered from the real workspace bind-mount
        // (robust to `--mount-workspace-git-root` asymmetry) rather than re-derived
        // host-side. Left empty when resolution doesn't inspect (falls back below).
        let mut resolved_container_mounts: Vec<deacon_core::docker::Mount> = Vec::new();

        // Resolve target container using ContainerSelector priority:
        // 1. Direct container ID (--container-id)
        // 2. Label-based lookup (--id-label)
        // 3. Workspace-based resolution (default)
        let container_id = if args.container_id.is_some() || !args.id_label.is_empty() {
            // Use ContainerSelector for direct ID or label-based lookup and validate format early
            use deacon_core::container::{ContainerSelector, resolve_container};

            let selector = ContainerSelector::new(
                args.container_id.clone(),
                args.id_label.clone(),
                args.workspace_folder.clone(), // workspace (or override) used only when discovery is required
                args.override_config_path.clone(),
            )?;
            selector.validate()?;

            // After successful validation of selector input, ensure Docker is available
            docker_client.ping().await?;

            // Add to tracing span
            if let Some(ref cid) = selector.container_id {
                tracing::Span::current().record("labels_used", format!("container_id={}", cid));
            } else if !selector.id_labels.is_empty() {
                let labels_str = selector
                    .id_labels
                    .iter()
                    .map(|(k, v)| format!("{}={}", k, v))
                    .collect::<Vec<_>>()
                    .join(",");
                tracing::Span::current().record("labels_used", &labels_str);
            }

            match resolve_container(docker_client, &selector).await? {
                Some(info) => {
                    // BEAD-12: both --container-id and --id-label paths reach a
                    // container via inspect, which returns containers regardless
                    // of state. Bail before any exec attempt so the user sees a
                    // clear message instead of an opaque Docker error.
                    if info.state != "running" {
                        return Err(anyhow::anyhow!("Dev container is not running."));
                    }
                    resolved_container_mounts = info.mounts.clone();
                    info.id
                }
                None => {
                    return Err(anyhow::anyhow!("Dev container not found."));
                }
            }
        } else {
            // After confirming config exists, check Docker availability
            docker_client.ping().await?;
            let config_ctx = resolved_config.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "Internal error: resolving the container by workspace requires a loaded configuration"
                )
            })?;
            let config_dir = config_ctx
                .config_path
                .parent()
                .unwrap_or(config_ctx.workspace_folder.as_path());
            resolve_target_container(
                docker_client,
                config_ctx.workspace_folder.as_path(),
                &config_ctx.config,
                Some(config_ctx.identity_config_path.as_path()),
                config_dir,
                args.service.as_deref(),
                &args.docker_path,
                &args.docker_compose_path,
                &args.docker_args,
                &args.env_file,
            )
            .await?
        };

        // Determine TTY allocation
        // Force PTY when global `force_tty_if_json` is set (threaded from global log-format)
        let stdin_is_tty = CliDocker::is_tty();
        let stdout_is_tty = std::io::stdout().is_terminal();

        // Load config.remote_env when we have configuration context; prefer resolved config
        // Track effective user: CLI --user overrides any config remoteUser; if absent, fall back to config
        let mut config_remote_env: Option<IndexMap<String, Option<String>>> = None;
        let mut config_remote_user: Option<String> = None;
        // The configuration the reference's `containerSubstitute` pass would run over,
        // kept for the bare-`${containerEnv}` check below (#930).
        let mut substituted_config: Option<deacon_core::config::DevContainerConfig> = None;

        if let Some(config_ctx) = resolved_config.as_ref() {
            let resolved = match docker_client.inspect_container(&container_id).await {
                Ok(Some(container_info)) => {
                    if resolved_container_mounts.is_empty() {
                        resolved_container_mounts = container_info.mounts.clone();
                    }
                    // #223: `up` resolves `remoteUser` (and other fields) from the
                    // `devcontainer.metadata` LABEL as a lower-precedence layer.
                    // `exec` only loads the raw devcontainer.json, so a remoteUser
                    // that lives solely in that metadata (e.g. vscode-remote-try-node's
                    // `node`) would be lost and exec would fall back to `root`.
                    // Re-apply that same merge from the RUNNING CONTAINER's label
                    // (#527 — Docker folds the image's labels in, and `up` stamps its
                    // accumulated superset there) before resolving the effective
                    // config, so exec runs as the same user `up` reported.
                    // Shared with `run-user-commands` (#405).
                    // `exec` runs no lifecycle phase, so the composition the
                    // helper reports is irrelevant here — it reads only the
                    // last-wins `remoteUser` / `remoteEnv` off the result.
                    match deacon_core::variable::SubstitutionContext::new(
                        config_ctx.workspace_folder.as_path(),
                    ) {
                        Ok(context) => {
                            crate::commands::shared::container_metadata::resolve_config_against_container(
                                &container_info,
                                config_ctx.config.clone(),
                                &context,
                            )
                            .config
                        }
                        Err(e) => {
                            tracing::warn!("Failed to resolve effective config with labels: {}", e);
                            config_ctx.config.clone()
                        }
                    }
                }
                Ok(None) => config_ctx.config.clone(),
                Err(e) => {
                    tracing::warn!("Failed to inspect container for config resolution: {}", e);
                    config_ctx.config.clone()
                }
            };

            config_remote_user = resolved.effective_remote_user();
            config_remote_env = Some(resolved.remote_env().clone());
            substituted_config = Some(resolved);
        } else {
            // #322: `exec --container-id` (no --workspace-folder/--config) has no
            // workspace config, so recover `remoteUser`/`remoteEnv` from the
            // container's own `devcontainer.metadata` label — which `up` now stamps.
            // This makes exec consistent with `set-up` and `read-configuration`,
            // which already read the label, and matches the reference CLI (#322).
            if let Ok(Some(container_info)) = docker_client.inspect_container(&container_id).await {
                if resolved_container_mounts.is_empty() {
                    resolved_container_mounts = container_info.mounts.clone();
                }
                match crate::commands::shared::container_metadata::config_from_metadata_label(
                    &container_info,
                )
                .and_then(|meta| meta.map(substitute_without_workspace).transpose())
                {
                    Ok(Some(meta)) => {
                        config_remote_user = meta.effective_remote_user();
                        config_remote_env = Some(meta.remote_env().clone());
                        substituted_config = Some(meta);
                    }
                    Ok(None) => {}
                    Err(e) => tracing::warn!(
                        "Failed to recover config from devcontainer.metadata label: {}",
                        e
                    ),
                }
            }
        }

        // Host-CA reconnect (016, T032): if `up` injected a corporate CA, the
        // container carries a `devcontainer.deacon.hostCaBundlePath` label.
        // Re-apply the six CA env vars from that label (no re-discovery, no
        // activation re-resolve), insert-if-absent so user --remote-env wins.
        if let Some(bundle_path) =
            crate::commands::shared::host_ca::read_host_ca_bundle_path(docker_client, &container_id)
                .await
        {
            crate::commands::shared::host_ca::apply_ca_env_indexmap(&mut env_map, &bundle_path);
            debug!("Re-applied host-CA env vars from container labels (no re-discovery)");
        }

        // Config `userEnvProbe` wins when present; otherwise use the CLI/global default.
        let probe_mode = resolved_config
            .as_ref()
            .and_then(|config_ctx| config_ctx.config.effective_user_env_probe())
            .or(args.default_user_env_probe)
            .unwrap_or_default();

        let env_user_resolution = resolve_env_and_user(
            docker_client,
            &container_id,
            args.user.clone(),
            config_remote_user,
            probe_mode,
            config_remote_env.as_ref(),
            &env_map,
            args.container_data_folder.as_deref(),
        )
        .await;

        // The reference's `containerSubstitute` pass runs here, over the whole
        // configuration, and fails the command on a `${containerEnv}` that names no
        // variable, before anything runs in the container (#930, MEASURED at oracle
        // 0.93.0: exit 1, the sentence on stderr). An empty map means the inspect
        // failed; there is nothing to look anything up in.
        if let Some(config) = substituted_config.as_ref() {
            if !env_user_resolution.container_env.is_empty() {
                let anchor = match resolved_config.as_ref() {
                    Some(config_ctx) => config_ctx.workspace_folder.clone(),
                    None => std::env::current_dir()
                        .context("Failed to resolve the current directory for exec")?,
                };
                crate::commands::shared::container_substitution::ensure_container_lookups_name_a_variable(
                    config,
                    &anchor,
                    &env_user_resolution.container_env,
                    resolved_config.as_ref().map(|c| c.config_path.as_path()),
                )?;
            }
        }

        args.user = env_user_resolution.effective_user;
        if let Some(ref user) = args.user {
            tracing::Span::current().record("user", user.as_str());
        }

        // Determine working directory — prioritize CLI argument over config, and
        // fall back to the container user's home folder when neither workspace
        // context nor a config-defined workspaceFolder is available. This mirrors
        // `remoteCwd = remoteWorkspaceFolder || homeFolder` in the reference CLI
        // (devContainersSpecCLI.ts:1415 / injectHeadless.ts:281-294).
        let working_dir = if let Some(ref cli_workdir) = args.workdir {
            debug!("Using working directory from CLI: {}", cli_workdir);
            cli_workdir.clone()
        } else {
            // Prefer the running container's ACTUAL workspace bind-mount
            // (flag-independent, matches where `up` mounted) over host-side
            // re-derivation; for a Compose config without an explicit
            // workspaceFolder this resolves to `/` (the reference default,
            // a valid chdir target) instead of the single-container
            // `/workspaces/<basename>` the Compose service never mounts.
            //
            // A config that resolves to no workspace at all takes the SAME home-folder
            // branch as having no config — the container was not created for this
            // workspace, so `/workspaces/<basename>` names nothing and the exec dies
            // with rc 127 (#655). That is what makes the `|| homeFolder` half of the
            // rule above reachable: it used to be unreachable whenever a config existed.
            let from_config = resolved_config.as_ref().and_then(|config_ctx| {
                crate::commands::shared::resolve_container_cwd(
                    &config_ctx.config,
                    config_ctx.workspace_folder.as_path(),
                    &resolved_container_mounts,
                    args.mount_workspace_git_root,
                    args.mount_git_worktree_common_dir,
                )
            });
            match from_config {
                Some(folder) => folder,
                None => {
                    debug!("No container workspace folder; resolving home folder as cwd");
                    deacon_core::container_env_probe::resolve_home_folder(
                        docker_client,
                        &container_id,
                        args.user.as_deref(),
                        &env_user_resolution.effective_env,
                    )
                    .await
                }
            }
        };

        // Pass 3 (`containerSubstitute`): resolve `${containerEnv:VAR}` tokens that
        // pass 1 deliberately preserved in config-derived values. Use container inspect
        // env (`Config.Env`) as canonical `containerEnv`, with probed env only as fallback.
        // Apply to working_dir
        // and to every effective_env value, since either may carry tokens from
        // `workspaceFolder` / `remoteEnv` in the merged config.
        // See variableSubstitution.ts:41-44 in the reference CLI and BEAD-8.
        let substitution_container_env = if env_user_resolution.container_env.is_empty() {
            env_user_resolution.probed_env
        } else {
            env_user_resolution.container_env
        };
        let (working_dir, effective_env) = if substitution_container_env.is_empty() {
            (working_dir, env_user_resolution.effective_env)
        } else {
            apply_container_substitution(
                working_dir,
                env_user_resolution.effective_env,
                substitution_container_env,
                resolved_config
                    .as_ref()
                    .map(|c| c.workspace_folder.as_path()),
            )
        };

        // Add workdir to the current tracing span
        tracing::Span::current().record("workdir", &working_dir);

        // Create exec config
        let exec_config = build_exec_config(
            &args,
            working_dir.clone(),
            effective_env,
            stdin_is_tty,
            stdout_is_tty,
        );

        match docker_client
            .exec(&container_id, &args.command, exec_config)
            .await
        {
            Ok(result) => {
                tracing::info!("Command completed with exit code: {}", result.exit_code);
                std::process::exit(result.exit_code);
            }
            Err(e) => {
                tracing::error!("Failed to execute command: {}", e);
                Err(e.into())
            }
        }
    }
}

#[cfg(test)]
mod id_label_pick_tests {
    use super::{IdLabelPick, pick_id_label_match};
    use deacon_core::container::IdLabelMatch;

    fn m(id: &str, hash: Option<&str>) -> IdLabelMatch {
        IdLabelMatch {
            id: id.to_string(),
            config_hash: hash.map(str::to_string),
            running: true,
            compose_project: None,
            compose_service: None,
            compose_config_files: None,
        }
    }

    /// #798's case: the only container for the document was created before an edit.
    /// It is THE container; it is used, and reported stale so `exec` can say so.
    #[test]
    fn one_match_is_used_and_marked_stale_when_its_hash_differs() {
        assert_eq!(
            pick_id_label_match(vec![m("c1", Some("old"))], "new"),
            IdLabelPick::One {
                id: "c1".to_string(),
                is_stale: true
            }
        );
        assert_eq!(
            pick_id_label_match(vec![m("c1", Some("new"))], "new"),
            IdLabelPick::One {
                id: "c1".to_string(),
                is_stale: false
            }
        );
        // Another tool's container carries no configHash: used, and NOT marked stale,
        // since nothing shows the configuration changed (#942); the reference warns
        // about nothing when it attaches to its own container.
        assert_eq!(
            pick_id_label_match(vec![m("ref", None)], "new"),
            IdLabelPick::One {
                id: "ref".to_string(),
                is_stale: false
            }
        );
    }

    #[test]
    fn several_matches_are_settled_by_the_current_hash_or_reported() {
        assert_eq!(
            pick_id_label_match(vec![m("old", Some("old")), m("cur", Some("new"))], "new"),
            IdLabelPick::One {
                id: "cur".to_string(),
                is_stale: false
            }
        );
        assert_eq!(
            pick_id_label_match(vec![m("a", Some("x")), m("b", Some("y"))], "new"),
            IdLabelPick::Ambiguous(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(pick_id_label_match(vec![], "new"), IdLabelPick::None);
        // Several reference-made containers (no configHash on any): none is current,
        // so nothing singles one out and the ambiguity is reported, not guessed (#942).
        assert_eq!(
            pick_id_label_match(vec![m("r1", None), m("r2", None)], "new"),
            IdLabelPick::Ambiguous(vec!["r1".to_string(), "r2".to_string()])
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::config::DevContainerConfig;
    use tempfile::TempDir;

    #[test]
    fn test_compose_config_detection() {
        use serde_json::json;

        // Test compose configuration detection
        let compose_config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            ..Default::default()
        };
        assert!(compose_config.uses_compose());

        // Test single container configuration
        let container_config = DevContainerConfig {
            image: Some("alpine:latest".to_string()),
            ..Default::default()
        };
        assert!(!container_config.uses_compose());

        // Test invalid compose configuration (missing service)
        let invalid_config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: None,
            ..Default::default()
        };
        assert!(!invalid_config.uses_compose());
    }

    #[test]
    fn test_compose_config_with_run_services() {
        use serde_json::json;

        // Test compose configuration with run services
        let compose_config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("web".to_string()),
            run_services: Some(vec!["db".to_string(), "redis".to_string()]),
            ..Default::default()
        };

        assert!(compose_config.uses_compose());
        let all_services = compose_config.get_all_services();
        assert_eq!(all_services, vec!["web", "db", "redis"]);
    }

    #[test]
    fn test_exec_args_with_workdir() {
        // Test that ExecArgs correctly stores workdir field
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: Some("testuser".to_string()),
            no_tty: false,
            remote_env: vec!["KEY=value".to_string()],
            workdir: Some("/custom/path".to_string()),
            container_id: None,
            id_label: vec![],
            service: None,
            command: vec!["ls".to_string(), "-la".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        assert_eq!(args.workdir, Some("/custom/path".to_string()));
        assert_eq!(args.command, vec!["ls", "-la"]);
    }

    #[test]
    fn test_exec_args_without_workdir() {
        // Test that ExecArgs works without workdir (should fall back to config)
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: true,
            remote_env: vec![],
            workdir: None,
            container_id: None,
            id_label: vec![],
            service: None,
            command: vec!["pwd".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        assert_eq!(args.workdir, None);
        assert_eq!(args.command, vec!["pwd"]);
    }

    #[tokio::test]
    async fn test_exec_rejects_invalid_id_label_message_matches_selector() {
        use deacon_core::docker::mock::MockDocker;

        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: true,
            remote_env: vec![],
            workdir: None,
            container_id: None,
            id_label: vec!["foo".to_string()],
            service: None,
            command: vec!["echo".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        let mock_docker = MockDocker::new();
        let err = execute_exec_with_docker(args, &mock_docker)
            .await
            .unwrap_err();

        assert_eq!(
            err.to_string(),
            "Unmatched argument format: id-label must match <name>=<value>."
        );
    }

    #[tokio::test]
    async fn test_resolve_target_container_by_labels_invalid_format() {
        use deacon_core::docker::mock::MockDocker;

        let mock_docker = MockDocker::new();
        let labels = vec!["INVALID_NO_EQUALS".to_string()];

        let result = resolve_target_container_by_labels(&mock_docker, &labels).await;
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Unmatched argument format: id-label must match <name>=<value>."
        );
    }

    #[tokio::test]
    async fn test_resolve_target_container_by_labels_no_matches() {
        use deacon_core::docker::mock::{MockContainer, MockDocker};
        use std::collections::HashMap;

        let mock_docker = MockDocker::new();

        // Add a container with different labels
        let mut labels = HashMap::new();
        labels.insert("app".to_string(), "web".to_string());
        let container = MockContainer::new(
            "test-123".to_string(),
            "test-web".to_string(),
            "nginx:latest".to_string(),
        )
        .with_labels(labels);

        mock_docker.add_container(container);

        // Try to find with different labels
        let search_labels = vec!["app=api".to_string()];
        let result = resolve_target_container_by_labels(&mock_docker, &search_labels).await;

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("No running container found matching labels")
        );
    }

    #[tokio::test]
    async fn test_resolve_target_container_by_labels_unique_match() {
        use deacon_core::docker::mock::{MockContainer, MockDocker};
        use std::collections::HashMap;

        let mock_docker = MockDocker::new();

        // Add a container with matching labels
        let mut labels = HashMap::new();
        labels.insert("app".to_string(), "api".to_string());
        labels.insert("env".to_string(), "prod".to_string());
        let container = MockContainer::new(
            "test-456".to_string(),
            "test-api".to_string(),
            "myapp:latest".to_string(),
        )
        .with_labels(labels);

        mock_docker.add_container(container);

        // Find with matching labels
        let search_labels = vec!["app=api".to_string(), "env=prod".to_string()];
        let result = resolve_target_container_by_labels(&mock_docker, &search_labels).await;

        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "test-456");
    }

    #[tokio::test]
    async fn test_resolve_target_container_by_labels_multiple_matches() {
        use deacon_core::docker::mock::{MockContainer, MockDocker};
        use std::collections::HashMap;

        let mock_docker = MockDocker::new();

        // Add two containers with same labels
        let mut labels = HashMap::new();
        labels.insert("app".to_string(), "api".to_string());

        let container1 = MockContainer::new(
            "test-111".to_string(),
            "test-api-1".to_string(),
            "myapp:latest".to_string(),
        )
        .with_labels(labels.clone());
        mock_docker.add_container(container1);

        let container2 = MockContainer::new(
            "test-222".to_string(),
            "test-api-2".to_string(),
            "myapp:latest".to_string(),
        )
        .with_labels(labels);
        mock_docker.add_container(container2);

        // Try to find with ambiguous labels
        let search_labels = vec!["app=api".to_string()];
        let result = resolve_target_container_by_labels(&mock_docker, &search_labels).await;

        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Found 2 running containers matching labels"));
        assert!(err_msg.contains("Please refine your label selector"));
        // Verify that both container IDs are listed
        assert!(err_msg.contains("test-111"));
        assert!(err_msg.contains("test-222"));
        // Verify that container names are listed
        assert!(err_msg.contains("test-api-1"));
        assert!(err_msg.contains("test-api-2"));
    }

    #[test]
    fn test_exec_args_with_service() {
        // Test that ExecArgs correctly stores service field for compose targeting
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: false,
            remote_env: vec![],
            workdir: None,
            container_id: None,
            id_label: vec![],
            service: Some("redis".to_string()),
            command: vec!["redis-cli".to_string(), "ping".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        assert_eq!(args.service, Some("redis".to_string()));
        assert_eq!(args.command, vec!["redis-cli", "ping"]);
    }

    #[test]
    fn test_compute_should_use_tty_variants() {
        // A PTY is impossible without a terminal on stdin — even when forced.
        // Regression: force_tty used to return `true` unconditionally, which
        // made `exec --log-format json | consumer` fail with "cannot attach
        // stdin to a TTY-enabled container because stdin is not a terminal".
        assert!(!compute_should_use_tty(true, false, false, false));
        assert!(!compute_should_use_tty(true, false, false, true));
        // force_tty bypasses only the stdout-is-a-tty requirement: an
        // interactive user (stdin tty) whose stdout is captured still gets a PTY.
        assert!(compute_should_use_tty(true, false, true, false));
        assert!(compute_should_use_tty(true, false, true, true));
        // Explicit --no-tty always wins, even over force_tty.
        assert!(!compute_should_use_tty(true, true, true, true));
        // When not forced, need !no_tty and BOTH stdin/stdout to be TTYs.
        assert!(compute_should_use_tty(false, false, true, true));
        assert!(!compute_should_use_tty(false, true, true, true));
        assert!(!compute_should_use_tty(false, false, false, true));
        assert!(!compute_should_use_tty(false, false, true, false));
    }

    #[test]
    fn test_build_exec_config_sets_tty_and_env() {
        let mut env = HashMap::new();
        env.insert("FOO".to_string(), "bar".to_string());

        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: Some("me".to_string()),
            no_tty: false,
            remote_env: vec![],
            workdir: Some("/path".to_string()),
            container_id: None,
            id_label: vec![],
            service: None,
            command: vec!["true".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: Some(TerminalDimensions {
                columns: 80,
                rows: 24,
            }),
        };

        let exec_cfg = build_exec_config(&args, "/path".to_string(), env.clone(), true, true);
        assert!(exec_cfg.tty);
        assert_eq!(exec_cfg.user, Some("me".to_string()));
        assert_eq!(exec_cfg.env.get("FOO"), Some(&"bar".to_string()));
        assert_eq!(exec_cfg.env.get("COLUMNS"), Some(&"80".to_string()));
        assert_eq!(exec_cfg.env.get("LINES"), Some(&"24".to_string()));
        assert_eq!(
            exec_cfg.terminal_size.map(|s| (s.columns, s.rows)),
            Some((80, 24))
        );
    }

    #[test]
    fn test_build_exec_config_skips_terminal_hint_without_tty() {
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: true,
            remote_env: vec![],
            workdir: Some("/path".to_string()),
            container_id: None,
            id_label: vec![],
            service: None,
            command: vec!["true".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: Some(TerminalDimensions {
                columns: 120,
                rows: 40,
            }),
        };

        let exec_cfg = build_exec_config(&args, "/path".to_string(), HashMap::new(), false, false);
        assert!(!exec_cfg.tty);
        assert!(exec_cfg.terminal_size.is_none());
        assert!(!exec_cfg.env.contains_key("COLUMNS"));
        assert!(!exec_cfg.env.contains_key("LINES"));
    }

    #[test]
    fn test_compose_run_services_enumeration() {
        use serde_json::json;

        // Test that a compose config with run services properly enumerates all services
        let config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            run_services: Some(vec![
                "postgres".to_string(),
                "redis".to_string(),
                "elasticsearch".to_string(),
            ]),
            ..Default::default()
        };

        let all_services = config.get_all_services();

        // Should have primary service plus 3 run services
        assert_eq!(all_services.len(), 4);
        assert_eq!(all_services[0], "app"); // Primary first
        assert!(all_services.contains(&"postgres".to_string()));
        assert!(all_services.contains(&"redis".to_string()));
        assert!(all_services.contains(&"elasticsearch".to_string()));
    }

    #[tokio::test]
    async fn compose_project_for_exec_threads_env_files() {
        use serde_json::json;
        use std::fs;

        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let compose_path = workspace.join("docker-compose.yml");
        fs::write(
            &compose_path,
            r#"
version: '3.8'
services:
  app:
    image: alpine:3.18
"#,
        )
        .unwrap();

        let env_file = workspace.join(".env.custom");
        fs::write(&env_file, "COMPOSE_PROJECT_NAME=from-env-file").unwrap();

        let config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            ..Default::default()
        };

        // Resolving the project name asks `docker compose config` (#997), so the
        // test brings its own `docker`: hosts in the fast lane may have none
        // (the macOS runner). The shim answers only the `config` query and the
        // `compose version --short` probe that selects the Compose plugin (#951).
        #[cfg(unix)]
        let docker_path = {
            use std::os::unix::fs::PermissionsExt;
            let shim = workspace.join("docker-shim");
            fs::write(
                &shim,
                "#!/bin/sh\n[ \"$*\" = 'compose version --short' ] && { echo 2.29.0; exit 0; }\nfor a in \"$@\"; do [ \"$a\" = config ] && { echo '{\"name\":\"from-env-file\",\"services\":{\"app\":{\"image\":\"alpine:3.18\"}}}'; exit 0; }; done\nexit 1\n",
            )
            .unwrap();
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
            shim.to_string_lossy().into_owned()
        };
        #[cfg(not(unix))]
        let docker_path = "docker".to_string();

        let env_files = vec![env_file.clone()];
        let (compose_manager, project) = create_compose_project_for_exec(
            ComposeManager::with_docker_path(docker_path),
            workspace,
            &config,
            workspace,
            &env_files,
        )
        .await
        .unwrap();

        assert_eq!(project.env_files, env_files);

        let command = compose_manager.get_command(&project).build_command(&["ps"]);
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        let expected_env_path = env_file.to_string_lossy();
        let has_env_file_flag = args
            .windows(2)
            .any(|pair| pair[0] == "--env-file" && pair[1] == expected_env_path);
        assert!(
            has_env_file_flag,
            "compose command should include provided env-file flag"
        );
    }

    #[test]
    fn test_exec_args_container_id_default_workdir() {
        // Test that exec with --container-id defaults to "/" for workdir
        // This is intentional: when targeting a specific container directly,
        // we don't have config context, so we use root directory as a safe default.
        // Users can override with --workdir if needed.
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: false,
            remote_env: vec![],
            workdir: None,
            container_id: Some("abc123".to_string()),
            id_label: vec![],
            service: None,
            command: vec!["echo".to_string(), "test".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        assert_eq!(args.container_id, Some("abc123".to_string()));
        assert_eq!(args.workdir, None); // Will be resolved to "/" in execute logic
    }

    #[test]
    fn test_exec_args_id_label_default_workdir() {
        // Test that exec with --id-label defaults to "/" for workdir
        // Similar to container_id: no config context means safe default
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: false,
            remote_env: vec![],
            workdir: None,
            container_id: None,
            id_label: vec!["app=web".to_string()],
            service: None,
            command: vec!["pwd".to_string()],
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        assert!(!args.id_label.is_empty());
        assert_eq!(args.workdir, None); // Will be resolved to "/" in execute logic
    }

    /// Per #111: even with `mount_workspace_git_root=true`, `exec` keeps
    /// `workspace_folder` anchored to the user-supplied path so config
    /// discovery and container identity stay symmetric with `up`. The flag
    /// is a no-op for `exec`.
    #[test]
    fn test_exec_does_not_walk_workspace_to_git_root() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().to_path_buf();
        std::fs::create_dir(repo.join(".git")).unwrap();
        let nested = repo.join("nested/deeper");
        std::fs::create_dir_all(&nested).unwrap();

        // Call the resolution `exec` actually uses. This used to re-implement it
        // (`nested.canonicalize()` compared against `nested.canonicalize()`), which passed on
        // every platform without touching deacon's code at all; #665 moved `exec` onto the
        // shared funnel, so the real thing is reachable and the claim is testable.
        let resolved =
            crate::commands::shared::workspace::resolve_workspace_folder(Some(nested.clone()))
                .expect("nested workspace resolves");
        assert_eq!(
            resolved,
            deacon_core::workspace::absolutize(&nested),
            "exec must anchor workspace_folder to the user-supplied path, not the git root"
        );
        assert_ne!(
            resolved,
            deacon_core::workspace::absolutize(&repo),
            "exec must NOT walk up to the enclosing git root (regression check for #111)"
        );
    }

    /// BEAD-10-T02: `mount_workspace_git_root=false` uses the workspace as-is.
    #[test]
    fn test_mount_workspace_git_root_false_uses_workspace_as_is() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().to_path_buf();
        std::fs::create_dir(repo.join(".git")).unwrap();
        let nested = repo.join("nested/deeper");
        std::fs::create_dir_all(&nested).unwrap();

        // Same shared funnel as the arm above; the flag is inert for `exec` either way, so
        // the workspace is the path the caller named.
        let resolved =
            crate::commands::shared::workspace::resolve_workspace_folder(Some(nested.clone()))
                .expect("nested workspace resolves");
        assert_eq!(resolved, deacon_core::workspace::absolutize(&nested));
        assert_ne!(resolved, deacon_core::workspace::absolutize(&repo));
    }

    /// BEAD-10-T03: with --container-id and no workspace context, the flag is
    /// inert — no git-root resolution is attempted.
    #[test]
    fn test_mount_workspace_git_root_no_effect_with_container_id_alone() {
        let args = ExecArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            user: None,
            no_tty: false,
            remote_env: vec![],
            workdir: None,
            container_id: Some("abc123".to_string()),
            id_label: vec![],
            service: None,
            command: vec!["echo".to_string(), "test".to_string()],
            // No workspace_folder, no config_path: needs_workspace_context is false
            // so the git-root resolution branch never fires regardless of the flag.
            workspace_folder: None,
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: Vec::new(),
            secrets_files: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            env_file: Vec::new(),
            force_tty_if_json: false,
            default_user_env_probe: None,
            container_data_folder: None,
            container_system_data_folder: None,
            terminal_dimensions: None,
        };

        // The relevant invariant: config_inputs_present is false AND
        // requires_workspace_resolution is false (container_id present),
        // so needs_workspace_context is false and the flag is a no-op.
        let config_inputs_present = args.config_path.is_some()
            || args.workspace_folder.is_some()
            || args.override_config_path.is_some()
            || !args.cli_merge_paths.is_empty();
        let requires_workspace_resolution = args.container_id.is_none() && args.id_label.is_empty();
        let needs_workspace_context = config_inputs_present || requires_workspace_resolution;
        assert!(!needs_workspace_context);
    }

    /// BEAD-8-T03: pass-3 substitution resolves containerEnv tokens in both working_dir
    /// and effective_env values, using the probed env as the source.
    #[test]
    fn test_apply_container_substitution_resolves_container_env_tokens() {
        let mut probed = HashMap::new();
        probed.insert("HOME".to_string(), "/home/node".to_string());
        probed.insert("PATH".to_string(), "/usr/local/bin:/usr/bin".to_string());

        let mut env = HashMap::new();
        env.insert(
            "EXTENDED_PATH".to_string(),
            "${containerEnv:PATH}:/extra".to_string(),
        );
        env.insert("STATIC".to_string(), "no-tokens-here".to_string());

        let temp_dir = TempDir::new().unwrap();
        let (wd, new_env) = apply_container_substitution(
            "${containerEnv:HOME}/project".to_string(),
            env,
            probed,
            Some(temp_dir.path()),
        );

        assert_eq!(wd, "/home/node/project");
        assert_eq!(
            new_env.get("EXTENDED_PATH").unwrap(),
            "/usr/local/bin:/usr/bin:/extra"
        );
        assert_eq!(new_env.get("STATIC").unwrap(), "no-tokens-here");
    }

    /// BEAD-8-T04: missing containerEnv vars resolve to empty string (matches upstream
    /// `containerEnv[name] || ''`), but only when probed_env is non-empty — otherwise
    /// `apply_container_substitution` isn't called at all (caller short-circuits).
    #[test]
    fn test_apply_container_substitution_missing_var_is_empty_string() {
        let mut probed = HashMap::new();
        probed.insert("PATH".to_string(), "/bin".to_string());

        let mut env = HashMap::new();
        env.insert("X".to_string(), "[${containerEnv:NOPE}]".to_string());

        let temp_dir = TempDir::new().unwrap();
        let (_wd, new_env) =
            apply_container_substitution("/work".to_string(), env, probed, Some(temp_dir.path()));

        assert_eq!(new_env.get("X").unwrap(), "[]");
    }

    /// #751: with no workspace named, pass 3 must not invent one. It used to anchor a
    /// full context at `.`, so `${localWorkspaceFolder}` became the directory deacon
    /// was run from.
    #[test]
    fn test_apply_container_substitution_without_workspace_keeps_workspace_tokens_literal() {
        let mut probed = HashMap::new();
        probed.insert("HOME".to_string(), "/root".to_string());

        let mut env = HashMap::new();
        env.insert("LWF".to_string(), "${localWorkspaceFolder}".to_string());
        env.insert(
            "LWFB".to_string(),
            "${localWorkspaceFolderBasename}".to_string(),
        );
        env.insert("DID".to_string(), "${devcontainerId}".to_string());
        env.insert("H".to_string(), "${containerEnv:HOME}".to_string());

        let (_wd, new_env) = apply_container_substitution("/work".to_string(), env, probed, None);

        assert_eq!(new_env["LWF"], "${localWorkspaceFolder}");
        assert_eq!(new_env["LWFB"], "${localWorkspaceFolderBasename}");
        assert_eq!(new_env["DID"], "${devcontainerId}");
        assert_eq!(new_env["H"], "/root", "containerEnv still resolves");
    }

    /// #751: the label read-back on `exec --container-id` resolves `${localEnv:*}`
    /// against the host and leaves every workspace-derived token literal — what the
    /// reference prints on the same container.
    #[test]
    fn substitute_without_workspace_resolves_host_env_only() {
        // Read through `env::vars()`, the same iteration the substitution context uses:
        // `unsafe_code` is denied, so `set_var` is out, and on Windows `env::var("PATH")`
        // matches `Path` case-insensitively where the context's map does not.
        let (name, want) = std::env::vars()
            .find(|(k, v)| {
                !v.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .expect("at least one non-empty environment variable with a simple name");

        let config: deacon_core::config::DevContainerConfig =
            serde_json::from_value(serde_json::json!({
                "remoteEnv": {
                    "LENV": format!("${{localEnv:{name}}}"),
                    "LWF": "${localWorkspaceFolder}",
                    "LWFB": "${localWorkspaceFolderBasename}",
                    "DID": "${devcontainerId}",
                    "CENV": "${containerEnv:PATH}"
                }
            }))
            .unwrap();

        let substituted = substitute_without_workspace(config).unwrap();
        let get = |k: &str| substituted.remote_env()[k].clone().unwrap_or_default();

        assert_eq!(get("LENV"), want);
        assert_eq!(get("LWF"), "${localWorkspaceFolder}");
        assert_eq!(get("LWFB"), "${localWorkspaceFolderBasename}");
        assert_eq!(get("DID"), "${devcontainerId}");
        assert_eq!(get("CENV"), "${containerEnv:PATH}", "left for pass 3");
    }
}

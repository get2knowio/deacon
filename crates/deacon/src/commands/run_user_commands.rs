//! Run user-defined lifecycle commands implementation
//!
//! This module provides execution of lifecycle commands in an existing container
//! without going through the full `up` workflow.

use crate::commands::shared::{
    ConfigLoadArgs, ConfigLoadResult, canonical_reconnect_identity, load_config, resolve_runtime,
};
use anyhow::{Context, Result};
use deacon_core::IndexMap;
use deacon_core::config::DevContainerConfig;
use deacon_core::container::LABEL_HOST_CA_BUNDLE_PATH;
use deacon_core::container_lifecycle::{
    ContainerLifecycleCommands, ContainerLifecycleConfig, DotfilesConfig, LifecycleCommandList,
    aggregate_lifecycle_commands, execute_container_lifecycle_with_progress_callback_and_docker,
};
use deacon_core::docker::CliRuntime;
use deacon_core::lifecycle::{
    LifecyclePhase, config_wait_for_phase, should_queue_phase_for_wait_for,
    should_run_dotfiles_for_wait_for,
};
use deacon_core::runtime::RuntimeKind;
use deacon_core::variable::SubstitutionContext;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{debug, info, instrument};

use crate::commands::exec::resolve_target_container;

/// Arguments for the run-user-commands command
#[derive(Debug, Clone)]
pub struct RunUserCommandsArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    pub skip_post_create: bool,
    pub skip_post_attach: bool,
    pub skip_non_blocking_commands: bool,
    pub prebuild: bool,
    /// Stop after `postCreateCommand`, before `postStartCommand` (#637).
    pub stop_for_personalization: bool,
    /// When set, target this container directly; skips workspace-based discovery.
    pub container_id: Option<String>,
    /// When non-empty, resolve target container by matching these `key=value` labels;
    /// takes precedence over workspace-based discovery but yields to `container_id`.
    pub id_label: Vec<String>,
    /// `--remote-env` entries, already validated by [`parse_cli_remote_env`], in
    /// command-line order (a repeated name keeps its last value). Layered BENEATH
    /// the configuration's `remoteEnv` — see [`lifecycle_environment`].
    pub remote_env: IndexMap<String, String>,
    /// `--mount-workspace-git-root` (default true): roots the host-side derivation
    /// of the container workspace folder at the Git root. Only consulted where the
    /// running container's own workspace mount does not already answer.
    pub mount_workspace_git_root: bool,
    /// `--mount-git-worktree-common-dir`: with `mount_workspace_git_root`, that
    /// derivation follows the re-based mount a relative-path worktree gets (#985),
    /// as the reference's `run-user-commands` does.
    pub mount_git_worktree_common_dir: bool,
    /// `--dotfiles-repository`; dotfiles are installed only when this is set.
    pub dotfiles_repository: Option<String>,
    /// `--dotfiles-install-command`.
    pub dotfiles_install_command: Option<String>,
    /// `--dotfiles-target-path` (default `~/dotfiles`, applied by the installer).
    pub dotfiles_target_path: Option<String>,
    pub workspace_folder: Option<std::path::PathBuf>,
    pub config_path: Option<std::path::PathBuf>,
    pub override_config_path: Option<std::path::PathBuf>,
    /// CLI `--merge-config` fragments deep-overlaid on the base (highest layer)
    pub cli_merge_paths: Vec<std::path::PathBuf>,
    pub secrets_files: Vec<std::path::PathBuf>,
    /// Whether `--secrets-file` values are published for redaction (`--no-redact`
    /// turns it off), as on `up`.
    pub redaction_config: deacon_core::redaction::RedactionConfig,
    /// The process redaction registry the logging writer and the lifecycle stream
    /// scan.
    pub secret_registry: deacon_core::redaction::SecretRegistry,
    pub progress_tracker: Arc<Mutex<Option<deacon_core::progress::ProgressTracker>>>,
    pub docker_path: String,
    /// The standalone Compose (`--docker-compose-path`) to fall back to when the
    /// runtime has no `compose` plugin; reached on a Compose configuration.
    pub docker_compose_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    pub container_data_folder: Option<std::path::PathBuf>,
    /// Host user-data folder (`--user-data-folder`); `None` → `~/.deacon`.
    /// Roots lifecycle markers outside the project (#280).
    pub user_data_folder: Option<std::path::PathBuf>,
    /// `--default-user-env-probe`: the probe mode when the merged configuration
    /// authors no `userEnvProbe` (#964).
    pub default_user_env_probe: deacon_core::container_env_probe::ContainerProbeMode,
}

/// Validate and collect `--remote-env` values with the reference CLI's own rule.
///
/// The reference checks every value against `/.+=.*/` before doing anything and fails
/// the invocation with `Unmatched argument format: remote-env must match
/// <name>=<value>` otherwise: the name must be non-empty, the value may be empty
/// (`FOO=` sets `FOO` to the empty string) and may itself contain `=` (the split is
/// at the FIRST one). Measured at oracle 0.92.0 (`--remote-env NOEQ` and
/// `--remote-env =v` both exit 1 with that sentence).
pub fn parse_cli_remote_env(values: &[String]) -> Result<IndexMap<String, String>> {
    let mut env = IndexMap::new();
    for value in values {
        match value.split_once('=') {
            Some((name, val)) if !name.is_empty() => {
                env.insert(name.to_string(), val.to_string());
            }
            _ => anyhow::bail!("Unmatched argument format: remote-env must match <name>=<value>"),
        }
    }
    Ok(env)
}

/// The environment the user commands (and the dotfiles installer) run with.
///
/// Layered lowest to highest: the configuration's `containerEnv`, then the CLI's
/// `--remote-env`, then the configuration's `remoteEnv` (image metadata included).
/// The last two are the reference's order and it is not the intuitive one:
/// `{...shellEnv, ...cliRemoteEnv, ...config.remoteEnv}`, so a configuration that
/// sets a name WINS over `--remote-env` for the same name. Measured at oracle 0.92.0
/// with `remoteEnv: {"BOTH": "config"}` and `--remote-env BOTH=cli`: the hook saw
/// `BOTH=config`, while a name only the CLI set (`CLIONLY=x`) and an empty value
/// (`EMPTY=`) both reached it. `containerEnv` is part of the container's own
/// environment there, beneath both. A `remoteEnv` value authored as `null` is the
/// string `"null"`, as the reference's interpolation makes it (#932).
///
/// `--secrets-file` values go on top of all of it: the reference hands a hook
/// `{ ...remoteEnv, ...secrets }`, so a secret replaces a `remoteEnv`, `--remote-env`
/// or `containerEnv` value of the same name (measured at oracle 0.93.0, #1003; see
/// [`crate::commands::shared::secrets`]).
fn lifecycle_environment(
    config: &DevContainerConfig,
    cli_remote_env: &IndexMap<String, String>,
    secrets: &IndexMap<String, String>,
) -> IndexMap<String, String> {
    let mut env = config.container_env().clone();
    env.extend(crate::commands::shared::remote_env::hook_remote_env(
        config,
        cli_remote_env,
    ));
    crate::commands::shared::secrets::overlay_secrets(&mut env, secrets);
    env
}

/// The dotfiles to install on this run, or `None`.
///
/// The reference installs them between `postCreateCommand` and `postStartCommand`,
/// and only on a run that gets that far: not under `--prebuild`, and not when
/// `--skip-non-blocking-commands` stops the run at or before `postCreateCommand`.
/// `--stop-for-personalization` stops AFTER the dotfiles, so they are installed
/// there. `--prebuild` and deacon's `--skip-post-create` are enforced again by the
/// lifecycle executor itself, which is the same gate `up` goes through.
fn dotfiles_for_run(
    args: &RunUserCommandsArgs,
    wait_for: LifecyclePhase,
) -> Option<DotfilesConfig> {
    let repository = args.dotfiles_repository.clone()?;
    if args.prebuild || !should_run_dotfiles_for_wait_for(args.skip_non_blocking_commands, wait_for)
    {
        return None;
    }
    Some(DotfilesConfig {
        repository: Some(repository),
        target_path: args.dotfiles_target_path.clone(),
        install_command: args.dotfiles_install_command.clone(),
    })
}

/// How far the run got, reported as the `result` field of the success document.
///
/// The four values are the reference CLI's own (#635), and each corresponds to a
/// flag deacon already parses. They are not decoration: "stopped early because you
/// asked me to" and "ran everything" are both exit 0, so `result` is the ONLY thing
/// that tells a caller which one happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunOutcome {
    /// `--skip-non-blocking-commands` cut the run off at the `waitFor` phase.
    SkipNonBlocking,
    /// `--prebuild`: stops after `updateContentCommand`.
    Prebuild,
    /// `--stop-for-personalization`: stops after `postCreateCommand`.
    StopForPersonalization,
    /// Ran to the end.
    Done,
}

impl RunOutcome {
    fn as_str(self) -> &'static str {
        match self {
            RunOutcome::SkipNonBlocking => "skipNonBlocking",
            RunOutcome::Prebuild => "prebuild",
            RunOutcome::StopForPersonalization => "stopForPersonalization",
            RunOutcome::Done => "done",
        }
    }
}

/// Decide how far the run will get, from the flags and the configured `waitFor`.
///
/// This is a transcription of the reference CLI's own chain at 0.87.0, and the ORDER
/// is the whole content — each early stop sits at a specific point between two
/// phases, so a rearrangement changes the answer for flag combinations that reach
/// more than one checkpoint:
///
/// ```text
///   onCreate, updateContent          → --skip-non-blocking-commands cuts off here first
///   --prebuild stops here
///   postCreate                       → --skip-non-blocking-commands cuts off here
///   --stop-for-personalization stops here
///   postStart                        → --skip-non-blocking-commands cuts off here
///   postAttach                       → "done"
/// ```
///
/// It is a pure function of the four inputs BECAUSE the phases themselves cannot
/// change any of them, which is what makes the reported value and the phases that
/// actually run derivable from ONE decision — see the `postStart` gate at the call
/// site. Reporting `stopForPersonalization` while `postStart` had in fact run is
/// precisely the defect [#637](https://github.com/get2knowio/deacon/issues/637) is
/// about, and it can only reappear if these two are computed separately again.
fn run_outcome(
    skip_non_blocking_commands: bool,
    wait_for: LifecyclePhase,
    prebuild: bool,
    stop_for_personalization: bool,
) -> RunOutcome {
    let cuts_off_at = |phase| {
        skip_non_blocking_commands
            && !should_queue_phase_for_wait_for(skip_non_blocking_commands, wait_for, phase)
    };

    if cuts_off_at(LifecyclePhase::PostCreate) {
        // `waitFor` is initializeCommand, onCreateCommand or updateContentCommand:
        // the run stops before postCreate, ahead of --prebuild's own stop.
        RunOutcome::SkipNonBlocking
    } else if prebuild {
        RunOutcome::Prebuild
    } else if cuts_off_at(LifecyclePhase::PostStart) {
        RunOutcome::SkipNonBlocking
    } else if stop_for_personalization {
        RunOutcome::StopForPersonalization
    } else if cuts_off_at(LifecyclePhase::PostAttach) {
        RunOutcome::SkipNonBlocking
    } else {
        RunOutcome::Done
    }
}

/// The result document written to stdout on success (#635).
///
/// The reference CLI prints this on every terminating path and its own e2e suite
/// parses it; deacon printed nothing at all, on success and on failure alike.
#[derive(Debug, serde::Serialize)]
struct RunUserCommandsSuccess {
    outcome: &'static str,
    result: &'static str,
}

/// The reference's own sentence, when `err` is a variable lookup that names no
/// variable (#916, #930).
pub(crate) fn variable_name_missing(err: &anyhow::Error) -> Option<String> {
    err.chain().find_map(|cause| {
        match cause.downcast_ref::<deacon_core::errors::DeaconError>()? {
            deacon_core::errors::DeaconError::Config(
                e @ deacon_core::errors::ConfigError::VariableNameMissing { .. },
            ) => Some(e.to_string()),
            _ => None,
        }
    })
}

/// The result document written to stdout on failure (#635). `set-up` prints the same
/// shape (#930).
#[derive(Debug, serde::Serialize)]
pub(crate) struct RunUserCommandsErrorDocument {
    outcome: &'static str,
    message: String,
    description: String,
}

/// Render a failure as the result document.
///
/// Same split `build` settled on for [#594](https://github.com/get2knowio/deacon/issues/594):
/// `message` is the outermost context — what deacon was doing — and `description` is
/// the chain beneath it, where the actionable detail lives. The reference fills both
/// with the same sentence; deacon's chain carries more, so it goes in the field meant
/// for it rather than being thrown away.
///
/// A `${localEnv}` / `${env}` / `${containerEnv}` naming no variable is the exception:
/// the reference's sentence is the whole report there, as `up`'s result document
/// already prints it (#930), so it is both fields, unprefixed.
pub(crate) fn error_document(err: &anyhow::Error) -> RunUserCommandsErrorDocument {
    if let Some(sentence) = variable_name_missing(err) {
        return RunUserCommandsErrorDocument {
            outcome: "error",
            message: sentence.clone(),
            description: sentence,
        };
    }
    let causes: Vec<String> = err.chain().skip(1).map(|c| c.to_string()).collect();
    let message = err.to_string();
    let description = if causes.is_empty() {
        message.clone()
    } else {
        causes.join(": ")
    };
    RunUserCommandsErrorDocument {
        outcome: "error",
        message,
        description,
    }
}

/// Execute the run-user-commands command, writing the result document to stdout.
///
/// Exactly one JSON document reaches stdout on every terminating path — success and
/// failure alike ([#635](https://github.com/get2knowio/deacon/issues/635)) — which is
/// what `up`, `set-up` and (since #594) `build` already do, and what the reference
/// CLI does here. Logs and diagnostics stay on stderr; the error is still propagated
/// so the binary boundary renders it there and exits 1.
///
/// Unconditional rather than gated on an output-format flag, because
/// `run-user-commands` has none — on either CLI.
#[instrument(skip(args, runtime))]
pub async fn execute_run_user_commands(
    args: RunUserCommandsArgs,
    runtime: Option<RuntimeKind>,
) -> Result<()> {
    match execute_run_user_commands_inner(args, runtime).await {
        Ok(outcome) => {
            let document = RunUserCommandsSuccess {
                outcome: "success",
                result: outcome.as_str(),
            };
            let json = serde_json::to_string(&document)
                .context("Failed to serialize run-user-commands result")?;
            crate::commands::shared::stdout_document::write_stdout_document(&json)
                .context("Failed to write the run-user-commands result to stdout")?;
            Ok(())
        }
        Err(err) => {
            if let Ok(json) = serde_json::to_string(&error_document(&err)) {
                // `err` is what the caller reports; a closed stdout must not
                // replace it with a panic (#867).
                if let Err(write_err) =
                    crate::commands::shared::stdout_document::write_stdout_document(&json)
                {
                    tracing::warn!(error = %write_err, "could not write the run-user-commands failure document to stdout");
                }
            }
            Err(err)
        }
    }
}

#[instrument(skip(args, runtime))]
async fn execute_run_user_commands_inner(
    args: RunUserCommandsArgs,
    runtime: Option<RuntimeKind>,
) -> Result<RunOutcome> {
    info!("Starting run-user-commands execution");

    // Select the runtime (docker/podman) honoring --runtime/DEACON_CONTAINER_RUNTIME.
    // Hardcoding CliDocker::new() here would talk to docker while the container
    // lives in podman → "Dev container not found" (mirrors the up/exec/down fix).
    let cli = resolve_runtime(
        runtime,
        &args.docker_path,
        &args.docker_compose_path,
        &args.docker_args,
    )
    .await
    .cli_docker();

    // Container-only mode: a selector named the target and nothing named a
    // configuration, so there is no document to discover — the container's own
    // `devcontainer.metadata` label is the configuration, folded in further down by
    // `resolve_config_against_container` (#656).
    //
    // Discovering one from the current directory instead is what deacon used to do,
    // and it is wrong twice over. It FAILED outright when the cwd held no document —
    // `run-user-commands --container-id <id>` against a metadata-labelled container
    // exited 1 with `Configuration file not found`, where every sibling subcommand
    // (`set-up`, `read-configuration`, `exec`) already succeeded. And when the cwd
    // DID hold one it silently used it: measured at oracle 0.87.0 from a directory
    // with its own `postCreateCommand`, the reference ran the LABEL's hook and
    // ignored the cwd entirely.
    //
    // The gate is deliberately narrow. Without a container selector, a missing
    // document is still an error — `case-runusercommands-upstream-no-config-in-cwd-rejected`
    // pins that — and naming any of `--config` / `--override-config` /
    // `--workspace-folder` still means the caller chose a configuration.
    let container_only_mode = (args.container_id.is_some() || !args.id_label.is_empty())
        && args.config_path.is_none()
        && args.override_config_path.is_none()
        && args.workspace_folder.is_none();

    // Load configuration with override and secrets support via shared helper
    // `loaded_config_path` is the IDENTITY document: what `up` stamps as
    // `devcontainer.config_file`, and so what finds its container again after the
    // document is edited (#798) or replaced by `--override-config` (#882). None in
    // container-only mode, which loads no document.
    // `${devcontainerId}` is resolved during the load and computed from the caller's
    // id-labels when given (#670); the hooks' own value is recomputed once the
    // container is found (#959).
    let ruc_id_labels = deacon_core::container::ContainerSelector::parse_labels(&args.id_label)?;
    let (mut config, workspace_folder, loaded_config_path, document_path, secrets) =
        if container_only_mode {
            debug!(
                "Container-only mode: taking the configuration from the container's metadata label"
            );
            let cwd = std::env::current_dir().context(
                "Failed to resolve the current directory for container-only run-user-commands",
            )?;
            // No document to substitute, but the hooks still receive the secrets: the
            // reference reads `--secrets-file` whatever names the container.
            let secrets = if args.secrets_files.is_empty() {
                None
            } else {
                Some(deacon_core::secrets::SecretsCollection::load_from_files(
                    &args.secrets_files,
                )?)
            };
            (DevContainerConfig::default(), cwd, None, None, secrets)
        } else {
            let ConfigLoadResult {
                config,
                workspace_folder,
                identity_config_path,
                config_path,
                secrets,
                ..
            } = load_config(ConfigLoadArgs {
                strictness: args.strictness,
                workspace_folder: args.workspace_folder.as_deref(),
                config_path: args.config_path.as_deref(),
                settings_merge_paths: &[],
                cli_merge_paths: &args.cli_merge_paths,
                override_config_path: args.override_config_path.as_deref(),
                secrets_files: &args.secrets_files,
                resolve_devcontainer_id: true,
                id_labels: &ruc_id_labels,
            })
            .await?;
            // The IDENTITY document, not the loaded one: under `--override-config` the
            // container `up` created carries the discovered config's path in its
            // `devcontainer.config_file` label, and looking it up by the override's path
            // found nothing — `run-user-commands --override-config` failed with "No
            // running container found" (the same rule `up` and `exec` follow, #882).
            (
                config,
                workspace_folder,
                Some(identity_config_path),
                Some(config_path),
                secrets,
            )
        };

    // Published before any hook runs, so the streamed hook output and every log line
    // after this point mask the values (#1003).
    let lifecycle_secrets = crate::commands::shared::secrets::lifecycle_secrets(
        secrets.as_ref(),
        &args.redaction_config,
        &args.secret_registry,
    );

    debug!("Loaded configuration with overrides and secrets support");

    // Host-side lifecycle phase records are keyed on the WORKSPACE hash alone, so
    // `up` and `run-user-commands` write into the same directory, and both stamp the
    // resolved config hash on them (#372). They are a record only: no command skips a
    // hook on them any more (#944) — the in-container markers decide that — so a
    // stale or mismatched record can no longer make a new container skip `postCreate`.
    //
    // The hash must be computed from the configuration **as loaded**, via the same
    // `canonical_reconnect_identity` contract that makes this command's container
    // lookup agree with `up`'s labels (#187) — i.e. BEFORE the host-CA
    // `containerEnv` injection below and BEFORE the image-metadata fold inside
    // `execute_lifecycle_commands`. Hashing a mutated config would produce a value
    // `up` can never reproduce, turning the erased-drift bug into a permanent
    // false-positive drift instead.
    let config_hash =
        canonical_reconnect_identity(workspace_folder.as_path(), &config, None, None).config_hash;
    debug!(
        config_hash = %config_hash,
        "Resolved config hash for lifecycle markers"
    );

    let container_id = {
        let docker_client = cli.clone();

        // Container selection precedence (matches `exec`):
        // 1. --container-id (direct lookup)
        // 2. --id-label (label-based lookup)
        // 3. workspace-based discovery
        if args.container_id.is_some() || !args.id_label.is_empty() {
            use deacon_core::container::{ContainerSelector, resolve_container};

            let selector = ContainerSelector::new(
                args.container_id.clone(),
                args.id_label.clone(),
                args.workspace_folder.clone(),
                args.override_config_path.clone(),
            )?;
            selector.validate()?;

            match resolve_container(&docker_client, &selector).await? {
                Some(info) => {
                    if info.state != "running" {
                        return Err(anyhow::anyhow!("Dev container is not running."));
                    }
                    info.id
                }
                None => {
                    return Err(anyhow::anyhow!("Dev container not found."));
                }
            }
        } else {
            // Compose files resolve relative to the directory containing
            // devcontainer.json, not the workspace folder (spec parity).
            let target_config_dir = match args.config_path.as_deref() {
                Some(cfg) if cfg.is_dir() => cfg.to_path_buf(),
                Some(cfg) => cfg
                    .parent()
                    .unwrap_or(workspace_folder.as_path())
                    .to_path_buf(),
                None => {
                    let dc = workspace_folder.join(".devcontainer");
                    if dc.is_dir() {
                        dc
                    } else {
                        workspace_folder.to_path_buf()
                    }
                }
            };
            match resolve_target_container(
                &docker_client,
                workspace_folder.as_path(),
                &config,
                loaded_config_path.as_deref(),
                &target_config_dir,
                None,
                &args.docker_path,
                &args.docker_compose_path,
                &args.docker_args,
                &[],
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    debug!(error = ?e, "Failed to resolve target container for workspace");
                    return Err(anyhow::anyhow!(
                        "No running container found. Run 'deacon up' first"
                    ));
                }
            }
        }
    };

    info!("Found target container: {}", container_id);

    // ONE inspect of the container serves every reader below: the host-CA label,
    // the workspace mount, the metadata label, `${devcontainerId}`, the
    // `${containerEnv}` check and the completion markers' timestamps. Each of them
    // used to inspect it again. This command never starts the container, so the
    // inspect postdates its last start, as the markers require. A failed inspect
    // leaves every reader where its own failed inspect left it.
    let container_info = {
        use deacon_core::docker::Docker;
        match cli.inspect_container(&container_id).await {
            Ok(Some(info)) => Some(info),
            Ok(None) => None,
            Err(e) => {
                debug!("Could not inspect container {}: {}", container_id, e);
                None
            }
        }
    };

    // Host-CA reconnect (016, T033): re-apply the six CA env vars from the
    // container's `devcontainer.deacon.hostCaBundlePath` label (no re-discovery,
    // no activation re-resolve) into containerEnv, insert-if-absent so user
    // values win. Mirrors `exec`.
    {
        if let Some(bundle_path) = container_info
            .as_ref()
            .and_then(|info| info.labels.get(LABEL_HOST_CA_BUNDLE_PATH).cloned())
        {
            for name in deacon_core::host_ca::CA_ENV_VARS {
                config
                    .container_env
                    .get_or_insert_default()
                    .entry(name.to_string())
                    .or_insert_with(|| bundle_path.clone());
            }
            debug!("Re-applied host-CA env vars from container labels (no re-discovery)");
        }
    }

    let substitution_context = if container_only_mode {
        container_only_substitution_context(workspace_folder.as_path(), &args.id_label)?
    } else {
        SubstitutionContext::new(workspace_folder.as_path())?
    };

    // Execute lifecycle commands
    let outcome = execute_lifecycle_commands(
        &container_id,
        container_info,
        &config,
        workspace_folder.as_path(),
        &substitution_context,
        &args,
        &cli,
        LoadedDocument {
            config_hash: &config_hash,
            path: document_path.as_deref(),
            secrets: &lifecycle_secrets,
            identity: (!container_only_mode).then_some(HookIdentity {
                id_labels: &ruc_id_labels,
                config_file: loaded_config_path.as_deref(),
            }),
        },
    )
    .await?;

    info!("Run-user-commands execution completed successfully");
    Ok(outcome)
}

/// The substitution context for container-only mode (`--container-id` / `--id-label`
/// with no `--workspace-folder`, `--config` or `--override-config`) (#765).
///
/// No workspace was named, so `${localWorkspaceFolder}` and
/// `${localWorkspaceFolderBasename}` stay LITERAL — in `remoteEnv` and in hook commands
/// alike — while `${localEnv:*}` resolves against the host. `anchor` is the cwd and roots
/// only the mechanical paths; no variable observes it. Substituting it is what handed
/// the container whatever directory the operator happened to run from.
///
/// `${devcontainerId}` follows the id-labels the CALLER named, exactly as the reference
/// computes it (`dg` returns them as-is): `--id-label` identifies the container, so its
/// hash is the dev container's id. With `--container-id` alone there are no such labels
/// and the token stays literal. The reference instead hashes the label it builds from an
/// absent workspace, `devcontainer.local_folder=undefined` — one constant for every
/// container on every host — which the spec's "unique among other dev containers on the
/// same Docker host" (`parity/spec/c95ffeed/devcontainer-id-variable.md`) rules out.
fn container_only_substitution_context(
    anchor: &Path,
    id_label: &[String],
) -> Result<SubstitutionContext> {
    let mut context = SubstitutionContext::without_workspace(anchor)?;
    let id_labels = deacon_core::container::ContainerSelector::parse_labels(id_label)?;
    if !id_labels.is_empty() {
        context.devcontainer_id = deacon_core::container::compute_dev_container_id(&id_labels);
        context.resolve_devcontainer_id = true;
    }
    Ok(context)
}

/// What `execute_lifecycle_commands` needs to know about the document it runs.
struct LoadedDocument<'a> {
    /// The hash of the configuration **as loaded**.
    config_hash: &'a str,
    /// The document's path, named in a failed substitution's message; `None` in
    /// container-only mode.
    path: Option<&'a Path>,
    /// `--secrets-file` values, laid over the hooks' environment last.
    secrets: &'a IndexMap<String, String>,
    /// What the hooks' `${devcontainerId}` is computed from once the container is
    /// found; `None` in container-only mode, whose context already holds its answer
    /// (#765).
    identity: Option<HookIdentity<'a>>,
}

/// The inputs to the hooks' `${devcontainerId}` outside container-only mode (#959).
#[derive(Debug, Clone, Copy)]
struct HookIdentity<'a> {
    /// `--id-label` pairs, which replace the default label set outright.
    id_labels: &'a [(String, String)],
    /// The IDENTITY document, the one `up` stamped as `devcontainer.config_file`.
    config_file: Option<&'a Path>,
}

/// The hooks' substitution context with `${devcontainerId}` computed from the label set
/// the reference hashes for a FOUND container (#959): `--id-label` when given, else
/// `devcontainer.local_folder` plus `devcontainer.config_file` — the pair `up` stamped
/// and hashed into the container's `containerEnv` — dropping the config half when the
/// container carries no such label. See
/// [`crate::commands::shared::identity::devcontainer_id_labels_for_found_container`],
/// the same rule `read-configuration` follows (#938).
///
/// The context used to keep `SubstitutionContext::new`'s workspace-only hash, so a hook
/// run by `run-user-commands` saw a different id from the one the same hook saw under
/// `up`, and from the container's own `containerEnv`.
fn with_found_container_id(
    base: &SubstitutionContext,
    identity: HookIdentity<'_>,
    workspace_folder: &Path,
    container_labels: &std::collections::HashMap<String, String>,
) -> SubstitutionContext {
    let mut context = base.clone();
    match crate::commands::shared::identity::devcontainer_id_labels_for_found_container(
        identity.id_labels,
        Some(workspace_folder),
        identity.config_file,
        container_labels,
    ) {
        Some(labels) => {
            context.devcontainer_id = deacon_core::container::compute_dev_container_id(&labels)
        }
        None => context.resolve_devcontainer_id = false,
    }
    context
}

/// Names the secrets but never prints their values: this struct is a field of the
/// `execute_lifecycle_commands` span, and `--no-redact` would otherwise put every
/// value in the debug log.
impl std::fmt::Debug for LoadedDocument<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedDocument")
            .field("config_hash", &self.config_hash)
            .field("path", &self.path)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .field("identity", &self.identity)
            .finish()
    }
}

/// Execute lifecycle commands in the container
///
/// `document.config_hash` is the hash of the configuration **as loaded** (see the call
/// site): it is stamped on every lifecycle marker this run writes so `up`'s
/// config-drift detection survives a `run-user-commands` invocation (#372).
#[allow(clippy::too_many_arguments)]
#[instrument(skip(
    container_info,
    config,
    workspace_folder,
    substitution_context,
    args,
    cli,
    document
))]
async fn execute_lifecycle_commands(
    container_id: &str,
    container_info: Option<deacon_core::docker::ContainerInfo>,
    config: &DevContainerConfig,
    workspace_folder: &Path,
    substitution_context: &SubstitutionContext,
    args: &RunUserCommandsArgs,
    cli: &CliRuntime,
    document: LoadedDocument<'_>,
) -> Result<RunOutcome> {
    info!("Executing lifecycle commands in container");
    let LoadedDocument {
        config_hash,
        path: config_file,
        secrets,
        identity,
    } = document;

    // Determine the container workspace folder = the lifecycle cwd. Prefer the
    // RUNNING container's ACTUAL workspace bind-mount over host-side re-derivation
    // (a host-side guess from `--mount-workspace-git-root` disagrees with the mount
    // whenever the flag differs from the one `up` was given); a
    // Compose config without an explicit workspaceFolder resolves to `/` (the
    // reference default), not the single-container `/workspaces/<basename>` the
    // service never mounts (#294/#295).
    let mounts = container_info
        .as_ref()
        .map(|info| info.mounts.clone())
        .unwrap_or_default();

    // The hooks' `${devcontainerId}` follows the container just found (#959).
    let found_container_context = match (identity, container_info.as_ref()) {
        (Some(identity), Some(info)) => Some(with_found_container_id(
            substitution_context,
            identity,
            workspace_folder,
            &info.labels,
        )),
        _ => None,
    };
    let substitution_context = found_container_context
        .as_ref()
        .unwrap_or(substitution_context);

    // #405: fold the running container's `devcontainer.metadata` label into the
    // workspace config, exactly as `exec` does — otherwise a `remoteUser`,
    // `remoteEnv` or lifecycle hook contributed only by that metadata is
    // silently ignored here while `up` and `exec` honor it. The reference CLI
    // 0.87.0 runs its user commands with all three applied (measured).
    //
    // The label is read off the CONTAINER inspect, not the image (#527), and
    // the composition it reports decides who owns the lifecycle record: on a
    // container carrying this workspace's identity labels the label IS the
    // record (image + Feature + config entries), so this pass must not also
    // resolve the Features itself.
    let (merged_config, metadata_composition) = match container_info.as_ref() {
        Some(info) => {
            let resolved =
                crate::commands::shared::container_metadata::resolve_config_against_container(
                    info,
                    config.clone(),
                    substitution_context,
                );
            (resolved.config, resolved.composition)
        }
        None => (
            config.clone(),
            crate::commands::shared::container_metadata::MetadataComposition::Layered,
        ),
    };
    let config = &merged_config;

    // The reference's `containerSubstitute` pass runs here, over the merged
    // configuration, and fails on a `${containerEnv}` that names no variable before any
    // hook runs (#930, MEASURED at oracle 0.93.0: exit 1, the sentence as the result
    // document's `message` and `description`). Nothing to look up in without an
    // inspect.
    if let Some(info) = container_info.as_ref().filter(|info| !info.env.is_empty()) {
        crate::commands::shared::container_substitution::ensure_container_lookups_name_a_variable(
            config,
            workspace_folder,
            &info.env,
            config_file,
        )?;
    }

    // `None` means the target has no workspace at all — a container this deacon did
    // not create, named with `--container-id`. The reference's rule there is
    // `remoteCwd = remoteWorkspaceFolder || homeFolder`; deriving `/workspaces/<x>`
    // anyway made every hook fail with rc 127, and a non-blocking phase reported
    // success over it (#655).
    let resolved_workspace_folder = crate::commands::shared::resolve_container_cwd(
        config,
        workspace_folder,
        &mounts,
        args.mount_workspace_git_root,
        args.mount_git_worktree_common_dir,
    );
    let container_workspace_folder = match resolved_workspace_folder.clone() {
        Some(folder) => folder,
        None => {
            debug!(
                "Container has no workspace folder; using the container user's home as the lifecycle cwd"
            );
            deacon_core::container_env_probe::resolve_home_folder(
                cli,
                container_id,
                config
                    .effective_remote_user()
                    .or_else(|| config.effective_container_user())
                    .as_deref(),
                &config
                    .container_env()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
            .await
        }
    };

    // containerEnv < --remote-env < config remoteEnv < secrets, the reference's layering.
    let lifecycle_env = lifecycle_environment(config, &args.remote_env, secrets);
    let wait_for = config_wait_for_phase(config, args.strictness)?;

    // Create container lifecycle configuration
    let lifecycle_config = ContainerLifecycleConfig {
        prior_probe: None,
        // The inspect taken above, after the container's last start (this command
        // never starts it), so the markers need no inspect of their own.
        prior_inspect: container_info.clone(),
        capture_output: false,
        container_id: container_id.to_string(),
        user: config
            .effective_remote_user()
            .or_else(|| config.effective_container_user()),
        // `${containerWorkspaceFolder}` is the WORKSPACE, not the cwd — so it stays
        // absent when the target has none, leaving the token literal rather than
        // resolving it to a home directory that is not a workspace (#513 set the
        // contract; #655 is what first produced a cwd with no workspace behind it).
        substitution_workspace_folder: resolved_workspace_folder,
        container_workspace_folder,
        // Where the authored-order map (#394) stops, deliberately: the lifecycle
        // environment becomes `docker exec -e K=V` flags — order carries no meaning
        // there — and it is merged with the unordered userEnvProbe result anyway.
        // Nothing downstream of this point serializes the map, so the ordering the
        // label and the compose override depend on is not lost here. The map itself
        // is the #405 layering (remoteEnv over containerEnv) built above.
        container_env: lifecycle_env.into_iter().collect(),
        skip_post_create: args.skip_post_create,
        skip_non_blocking_commands: args.skip_non_blocking_commands,
        non_blocking_timeout: Duration::from_secs(300), // 5 minutes default timeout
        // The merged configuration's `userEnvProbe` (container metadata included),
        // else `--default-user-env-probe`: the reference's `getUserEnvProb` (#964).
        user_env_probe: config
            .effective_user_env_probe()
            .unwrap_or(args.default_user_env_probe),
        cache_folder: args.container_data_folder.clone(),
        user_data_folder: args.user_data_folder.clone(),
        // Per FR-006: force_pty toggle only applies to 'up' workflow lifecycle exec,
        // not to run-user-commands which is a separate entry point
        force_pty: false,
        // Installed between postCreate and postStart, as the reference does here.
        dotfiles: dotfiles_for_run(args, wait_for),
        is_prebuild: args.prebuild,
        // #372: stamp the SAME hash `up` records. Markers are shared (keyed on the
        // workspace hash only), so a `None` here would erase `up`'s drift detection.
        config_hash: Some(config_hash.to_string()),
    };

    // Resolve declared features (fail-fast) so feature-contributed lifecycle
    // commands are aggregated alongside the config's, matching `up`. Local
    // feature paths (`./`, `../`, `/abs`) resolve relative to the config's
    // directory. If a declared feature cannot be resolved (missing local path,
    // OCI fetch error, dependency cycle), we propagate the error rather than
    // silently running a partial set of hooks.
    //
    // SKIPPED entirely on a container whose metadata label is the complete
    // record (#527): that label already carries one entry per INSTALLED
    // Feature, so resolving the declared set here would queue every Feature
    // hook a second time. The reference skips it for the same reason — its
    // complete-record branch never touches `featuresConfig`. Skipping the
    // resolution also skips its fail-fast, which is correct on this path: the
    // Features are already installed, so what the config declares NOW cannot
    // change what runs.
    let config_dir = if let Some(cfg) = args.config_path.as_deref() {
        if cfg.is_dir() {
            cfg.to_path_buf()
        } else {
            cfg.parent().unwrap_or(workspace_folder).to_path_buf()
        }
    } else {
        let dc = workspace_folder.join(".devcontainer");
        if dc.is_dir() {
            dc
        } else {
            workspace_folder.to_path_buf()
        }
    };
    let resolved_features = if metadata_composition.suppresses_caller_features() {
        debug!(
            "Container metadata label is the complete lifecycle record; \
             skipping Feature resolution so its hooks are not queued twice (#527)"
        );
        Vec::new()
    } else {
        let fetcher = deacon_core::oci::default_fetcher()
            .context("Failed to initialize OCI feature fetcher")?;
        let resolved = crate::commands::shared::feature_resolver::resolve_features_ordered(
            config,
            &config_dir,
            workspace_folder,
            &fetcher,
        )
        .await
        .context("Failed to resolve features for lifecycle command aggregation")?;
        if !resolved.is_empty() {
            debug!(
                feature_count = resolved.len(),
                "Aggregating feature-contributed lifecycle commands"
            );
        }
        resolved
    };

    // Build lifecycle commands: feature-contributed commands (in install order)
    // first, then the config's command, per `aggregate_lifecycle_commands` —
    // identical to the `up` flow.
    let mut commands = ContainerLifecycleCommands::new();

    // initializeCommand is intentionally omitted: it is a host-side command that
    // runs before container creation and belongs only to the `up` workflow.

    // How far this run gets. Computed ONCE, here, and used for two things: the
    // `result` field of the success document (#635) and the `postStart` gate below
    // (#637). Deriving both from one decision is what keeps them from disagreeing —
    // before this, `--stop-for-personalization` was parsed and dropped, so `postStart`
    // and `postAttach` ran anyway and nothing a caller could read said so.
    let outcome = run_outcome(
        args.skip_non_blocking_commands,
        wait_for,
        args.prebuild,
        args.stop_for_personalization,
    );

    // Aggregate a phase's commands (features + config); `None` when empty.
    let aggregate = |phase: LifecyclePhase| -> Result<Option<LifecycleCommandList>> {
        let list = aggregate_lifecycle_commands(phase, &resolved_features, config)?;
        Ok((!list.commands.is_empty()).then_some(list))
    };

    // Phase 1: onCreate (container)
    if should_queue_phase_for_wait_for(
        args.skip_non_blocking_commands,
        wait_for,
        LifecyclePhase::OnCreate,
    ) {
        if let Some(list) = aggregate(LifecyclePhase::OnCreate)? {
            commands = commands.with_on_create(list);
        }
    }

    // Phase 2: updateContent (container)
    if should_queue_phase_for_wait_for(
        args.skip_non_blocking_commands,
        wait_for,
        LifecyclePhase::UpdateContent,
    ) {
        if let Some(list) = aggregate(LifecyclePhase::UpdateContent)? {
            commands = commands.with_update_content(list);
        }
    }

    // Phase 3: postCreate (container, can be skipped)
    // In prebuild mode the run stops after updateContent (postCreate, dotfiles,
    // postStart, postAttach are all skipped — see InvocationMode::Prebuild in
    // core::lifecycle and the `up` parity path), so gate postCreate onward on
    // `!args.prebuild` in addition to `--skip-post-create`.
    if !args.skip_post_create
        && !args.prebuild
        && should_queue_phase_for_wait_for(
            args.skip_non_blocking_commands,
            wait_for,
            LifecyclePhase::PostCreate,
        )
    {
        if let Some(list) = aggregate(LifecyclePhase::PostCreate)? {
            commands = commands.with_post_create(list);
        }
    }

    // Phase 4: postStart (container, non-blocking, can be skipped).
    // Also skipped in prebuild mode (stops after updateContent), and under
    // `--stop-for-personalization`, which stops the run right here so dotfiles /
    // personalization can be applied before the attach-time hooks fire (#637).
    if outcome != RunOutcome::StopForPersonalization
        && !args.prebuild
        && should_queue_phase_for_wait_for(
            args.skip_non_blocking_commands,
            wait_for,
            LifecyclePhase::PostStart,
        )
    {
        if let Some(list) = aggregate(LifecyclePhase::PostStart)? {
            commands = commands.with_post_start(list);
        }

        // Phase 5: postAttach (container, non-blocking, can be skipped)
        if !args.skip_post_attach
            && should_queue_phase_for_wait_for(
                args.skip_non_blocking_commands,
                wait_for,
                LifecyclePhase::PostAttach,
            )
        {
            if let Some(list) = aggregate(LifecyclePhase::PostAttach)? {
                commands = commands.with_post_attach(list);
            }
        }
    }

    // Execute lifecycle commands with progress callback, against the SELECTED
    // runtime (docker/podman) rather than a hardcoded docker client.
    //
    // A queued phase is not necessarily a phase that runs: the executor skips any
    // hook (and the dotfiles install) the container has already completed, using
    // the reference CLI's in-container markers (#895), so a second invocation
    // re-runs only `postAttachCommand` — and `postStartCommand` after a restart.
    let result = execute_container_lifecycle_with_progress_callback_and_docker(
        &lifecycle_config,
        &commands,
        substitution_context,
        cli,
        Some(crate::commands::shared::progress::make_progress_callback(
            &args.progress_tracker,
        )),
    )
    .await;

    // Return result
    let mut result = result?;

    debug!(
        "User commands execution completed: {} blocking phases executed, {} non-blocking phases queued",
        result.phases.len(),
        result.non_blocking_phases.len()
    );

    // #73: actually execute the non-blocking phases (postStart, postAttach)
    // inside the container — not just log that we "would". The upstream
    // reference CLI fires both phases before returning, so any flag/file
    // side effects must be observable to the next `docker exec`. Previously
    // deacon stopped at the log line and the side effects never landed.
    //
    // Phases are filtered to queue-or-skip *before* execution based on
    // --skip-non-blocking-commands (see should_queue_phase_for_wait_for
    // above), so an empty `non_blocking_phases` here means we have nothing
    // to do.
    //
    // One phase at a time, and a failure ENDS the run (#895 surfaced this): the
    // reference runs `postStartCommand` and `postAttachCommand` in sequence like
    // every other hook, and a failing one exits 1 with "Skipping any further
    // user-provided commands". The shared runner logs a failed non-blocking phase
    // and carries on, which is `up`'s contract; it is not this command's, whose
    // whole job is running these hooks.
    if !result.non_blocking_phases.is_empty() {
        debug!(
            "Executing {} non-blocking phase(s) synchronously",
            result.non_blocking_phases.len()
        );
        for spec in std::mem::take(&mut result.non_blocking_phases) {
            let phase = spec.phase;
            let mut single = deacon_core::container_lifecycle::ContainerLifecycleResult::new();
            single.non_blocking_phases.push(spec);
            let ran = single
                .execute_non_blocking_phases_sync_with_callback(
                    cli,
                    Some(crate::commands::shared::progress::make_progress_callback(
                        &args.progress_tracker,
                    )),
                )
                .await
                .context("Non-blocking lifecycle phase execution failed")?;
            let failed = !ran.background_errors.is_empty()
                || ran.phases.iter().any(|phase_result| !phase_result.success);
            if failed {
                let detail = ran.background_errors.join("; ");
                return Err(anyhow::anyhow!(
                    "{}Command failed{}{}. Skipping any further user-provided commands.",
                    phase.as_str(),
                    if detail.is_empty() { "" } else { ": " },
                    detail
                ));
            }
        }
    }

    info!("Lifecycle commands execution completed");
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every cell of the reference's chain, and the ORDER between the early stops is
    /// what the table is really pinning: three of these rows have two flags asking to
    /// stop at different points, and only one of the two answers is the reference's.
    #[test]
    fn run_outcome_transcribes_the_references_chain() {
        use LifecyclePhase::*;
        use RunOutcome::*;

        // (skip_non_blocking, waitFor, prebuild, stop_for_personalization) -> result
        let table: &[(bool, LifecyclePhase, bool, bool, RunOutcome)] = &[
            // Nothing asked for an early stop.
            (false, UpdateContent, false, false, Done),
            (false, PostAttach, false, false, Done),
            // One flag at a time.
            (true, Initialize, false, false, SkipNonBlocking),
            (true, OnCreate, false, false, SkipNonBlocking),
            (true, UpdateContent, false, false, SkipNonBlocking),
            (true, PostCreate, false, false, SkipNonBlocking),
            (true, PostStart, false, false, SkipNonBlocking),
            (false, UpdateContent, true, false, Prebuild),
            (false, UpdateContent, false, true, StopForPersonalization),
            // `waitFor: postAttachCommand` cuts nothing off — there is no checkpoint
            // after postStart, so the run reaches the end and reports `done`.
            (true, PostAttach, false, false, Done),
            // Two flags, different stopping points. `--skip-non-blocking-commands`
            // wins over `--prebuild` only when it cuts off EARLIER than prebuild does.
            (true, UpdateContent, true, false, SkipNonBlocking),
            (true, PostCreate, true, false, Prebuild),
            (true, PostStart, true, false, Prebuild),
            // `--prebuild` stops before personalization is ever reached.
            (false, UpdateContent, true, true, Prebuild),
            // `--stop-for-personalization` sits after postCreate, so a skip that cuts
            // off at or before postCreate wins; one that cuts off at postStart loses.
            (true, UpdateContent, false, true, SkipNonBlocking),
            (true, PostCreate, false, true, SkipNonBlocking),
            (true, PostStart, false, true, StopForPersonalization),
        ];

        for &(skip, wait_for, prebuild, personalize, expected) in table {
            assert_eq!(
                run_outcome(skip, wait_for, prebuild, personalize),
                expected,
                "skip_non_blocking={skip}, waitFor={wait_for:?}, prebuild={prebuild}, \
                 stop_for_personalization={personalize}"
            );
        }
    }

    /// #930: a lookup that names no variable is reported as the reference reports it,
    /// with its sentence as both fields and no `Configuration error: ` prefix.
    #[test]
    fn a_variable_name_missing_is_the_whole_error_document() {
        let err = anyhow::Error::from(deacon_core::errors::DeaconError::Config(
            deacon_core::errors::ConfigError::VariableNameMissing {
                token: "${containerEnv}".to_string(),
                file: Some(".devcontainer.json".to_string()),
            },
        ))
        .context("while running user commands");
        let sentence = "'${containerEnv}' in .devcontainer.json can not be resolved because \
                        no environment variable name is given.";
        let document = error_document(&err);
        assert_eq!(document.message, sentence);
        assert_eq!(document.description, sentence);
    }

    /// The success document is the reference's, field for field (#635).
    #[test]
    fn success_document_matches_the_reference_shape() {
        let document = RunUserCommandsSuccess {
            outcome: "success",
            result: RunOutcome::Done.as_str(),
        };
        assert_eq!(
            serde_json::to_string(&document).unwrap(),
            r#"{"outcome":"success","result":"done"}"#
        );
    }

    /// A failure document carries the outermost context as `message` and the cause
    /// chain as `description`; with no chain to draw on, both say the same thing
    /// rather than one of them being empty (which is what the reference emits).
    #[test]
    fn error_document_splits_the_cause_chain() {
        let bare = error_document(&anyhow::anyhow!("Dev container not found."));
        assert_eq!(bare.outcome, "error");
        assert_eq!(bare.message, "Dev container not found.");
        assert_eq!(bare.description, "Dev container not found.");

        let chained = error_document(
            &anyhow::anyhow!("Configuration file not found: /ws/.devcontainer/devcontainer.json")
                .context("Configuration error"),
        );
        assert_eq!(chained.message, "Configuration error");
        assert_eq!(
            chained.description,
            "Configuration file not found: /ws/.devcontainer/devcontainer.json"
        );
    }

    fn args_for_dotfiles(repository: Option<&str>) -> RunUserCommandsArgs {
        let progress_tracker: Option<deacon_core::progress::ProgressTracker> = None;
        RunUserCommandsArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            skip_post_create: false,
            skip_post_attach: false,
            skip_non_blocking_commands: false,
            prebuild: false,
            stop_for_personalization: false,
            container_id: None,
            id_label: vec![],
            remote_env: IndexMap::new(),
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            dotfiles_repository: repository.map(str::to_string),
            dotfiles_install_command: Some("setup.sh".to_string()),
            dotfiles_target_path: Some("~/dots".to_string()),
            workspace_folder: None,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: vec![],
            secrets_files: vec![],
            redaction_config: deacon_core::redaction::RedactionConfig::default(),
            secret_registry: deacon_core::redaction::SecretRegistry::new(),
            progress_tracker: std::sync::Arc::new(std::sync::Mutex::new(progress_tracker)),
            docker_path: "docker".to_string(),
            docker_compose_path: "docker-compose".to_string(),
            docker_args: Vec::new(),
            container_data_folder: None,
            user_data_folder: None,
            default_user_env_probe:
                deacon_core::container_env_probe::ContainerProbeMode::LoginInteractiveShell,
        }
    }

    /// #894: the reference's `/.+=.*/` — a name is required, the value may be empty
    /// or contain `=`, and a repeated name keeps its last value.
    #[test]
    fn remote_env_accepts_what_the_reference_accepts() {
        let env = parse_cli_remote_env(&[
            "FOO=bar".to_string(),
            "EMPTY=".to_string(),
            "EQ=a=b".to_string(),
            "FOO=last".to_string(),
        ])
        .unwrap();
        let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(pairs, vec![("FOO", "last"), ("EMPTY", ""), ("EQ", "a=b")]);
    }

    /// #894: both shapes the reference refuses, with its own sentence.
    #[test]
    fn remote_env_rejects_what_the_reference_rejects() {
        for bad in ["NOEQ", "=value", ""] {
            let err = parse_cli_remote_env(&[bad.to_string()]).unwrap_err();
            assert_eq!(
                err.to_string(),
                "Unmatched argument format: remote-env must match <name>=<value>",
                "{bad:?}"
            );
        }
    }

    /// #894: containerEnv < --remote-env < config remoteEnv (measured at 0.92.0:
    /// the configuration wins a name both set).
    #[test]
    fn config_remote_env_wins_over_cli_remote_env_which_wins_over_container_env() {
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "containerEnv": {"CE": "container", "SHADOWED": "container"},
            "remoteEnv": {"BOTH": "config", "NULLED": null}
        }))
        .unwrap();
        let mut cli = IndexMap::new();
        cli.insert("BOTH".to_string(), "cli".to_string());
        cli.insert("CLIONLY".to_string(), "x".to_string());
        cli.insert("SHADOWED".to_string(), "cli".to_string());

        let env = lifecycle_environment(&config, &cli, &IndexMap::new());
        assert_eq!(env.get("BOTH").map(String::as_str), Some("config"));
        assert_eq!(env.get("CLIONLY").map(String::as_str), Some("x"));
        assert_eq!(env.get("SHADOWED").map(String::as_str), Some("cli"));
        assert_eq!(env.get("CE").map(String::as_str), Some("container"));
        // The reference interpolates an authored `null` into the string `null` (#932).
        assert_eq!(env.get("NULLED").map(String::as_str), Some("null"));
    }

    /// #1003: `--secrets-file` values sit ABOVE every other layer — `remoteEnv`,
    /// `--remote-env` and `containerEnv` — as the reference's
    /// `{ ...remoteEnv, ...secrets }` puts them (measured at oracle 0.93.0).
    #[test]
    fn secrets_win_over_remote_env_cli_remote_env_and_container_env() {
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "containerEnv": {"CE": "container", "KEEP": "container"},
            "remoteEnv": {"BOTH": "config"}
        }))
        .unwrap();
        let mut cli = IndexMap::new();
        cli.insert("CLIONLY".to_string(), "cli".to_string());
        let mut secrets = IndexMap::new();
        for name in ["BOTH", "CLIONLY", "CE", "SECRET1"] {
            secrets.insert(name.to_string(), format!("secret-{name}"));
        }

        let env = lifecycle_environment(&config, &cli, &secrets);
        assert_eq!(env.get("BOTH").map(String::as_str), Some("secret-BOTH"));
        assert_eq!(
            env.get("CLIONLY").map(String::as_str),
            Some("secret-CLIONLY")
        );
        assert_eq!(env.get("CE").map(String::as_str), Some("secret-CE"));
        assert_eq!(
            env.get("SECRET1").map(String::as_str),
            Some("secret-SECRET1")
        );
        assert_eq!(env.get("KEEP").map(String::as_str), Some("container"));
    }

    /// #894: dotfiles are installed only on a run that gets past postCreate.
    #[test]
    fn dotfiles_are_installed_only_on_a_run_that_passes_post_create() {
        let configured = dotfiles_for_run(
            &args_for_dotfiles(Some("owner/dots")),
            LifecyclePhase::UpdateContent,
        )
        .expect("a plain run installs dotfiles");
        assert_eq!(configured.repository.as_deref(), Some("owner/dots"));
        assert_eq!(configured.install_command.as_deref(), Some("setup.sh"));
        assert_eq!(configured.target_path.as_deref(), Some("~/dots"));

        assert!(
            dotfiles_for_run(&args_for_dotfiles(None), LifecyclePhase::UpdateContent).is_none()
        );

        let mut prebuild = args_for_dotfiles(Some("owner/dots"));
        prebuild.prebuild = true;
        assert!(dotfiles_for_run(&prebuild, LifecyclePhase::UpdateContent).is_none());

        // --skip-non-blocking-commands stops at waitFor: before the dotfiles for any
        // phase up to postCreate, after them from postStart on.
        let mut skip = args_for_dotfiles(Some("owner/dots"));
        skip.skip_non_blocking_commands = true;
        for phase in [
            LifecyclePhase::OnCreate,
            LifecyclePhase::UpdateContent,
            LifecyclePhase::PostCreate,
        ] {
            assert!(dotfiles_for_run(&skip, phase).is_none(), "{phase:?}");
        }
        assert!(dotfiles_for_run(&skip, LifecyclePhase::PostStart).is_some());

        // --stop-for-personalization stops AFTER the dotfiles.
        let mut personalize = args_for_dotfiles(Some("owner/dots"));
        personalize.stop_for_personalization = true;
        assert!(dotfiles_for_run(&personalize, LifecyclePhase::UpdateContent).is_some());
    }

    #[test]
    fn test_run_user_commands_args_defaults() {
        // For this simple args test, we don't need a real tracker.
        // Use None to avoid filesystem side effects from progress cache initialization.
        let progress_tracker: Option<deacon_core::progress::ProgressTracker> = None;
        let progress_tracker = std::sync::Arc::new(std::sync::Mutex::new(progress_tracker));

        let args = RunUserCommandsArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            skip_post_create: false,
            skip_post_attach: false,
            skip_non_blocking_commands: false,
            prebuild: false,
            stop_for_personalization: false,
            container_id: None,
            id_label: vec![],
            remote_env: IndexMap::new(),
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            dotfiles_repository: None,
            dotfiles_install_command: None,
            dotfiles_target_path: None,
            workspace_folder: None,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: vec![],
            secrets_files: vec![],
            redaction_config: deacon_core::redaction::RedactionConfig::default(),
            secret_registry: deacon_core::redaction::SecretRegistry::new(),
            progress_tracker,
            docker_path: "docker".to_string(),
            docker_compose_path: "docker-compose".to_string(),
            docker_args: Vec::new(),
            container_data_folder: None,
            user_data_folder: None,
            default_user_env_probe:
                deacon_core::container_env_probe::ContainerProbeMode::LoginInteractiveShell,
        };

        assert!(!args.skip_post_create);
        assert!(!args.skip_non_blocking_commands);
        assert!(!args.prebuild);
    }

    /// Confirms the new container-selection fields round-trip through the args
    /// struct. The functional precedence (container_id > id_label > workspace)
    /// is exercised end-to-end by the smoke_run_user_commands suite.
    #[test]
    fn test_run_user_commands_args_container_selection_fields() {
        let progress_tracker: Option<deacon_core::progress::ProgressTracker> = None;
        let progress_tracker = std::sync::Arc::new(std::sync::Mutex::new(progress_tracker));

        let args = RunUserCommandsArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            skip_post_create: false,
            skip_post_attach: false,
            skip_non_blocking_commands: false,
            prebuild: false,
            stop_for_personalization: false,
            container_id: Some("deadbeef".to_string()),
            id_label: vec!["devcontainer.local_folder=/x".to_string()],
            remote_env: IndexMap::new(),
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            dotfiles_repository: None,
            dotfiles_install_command: None,
            dotfiles_target_path: None,
            workspace_folder: None,
            config_path: None,
            override_config_path: None,
            cli_merge_paths: vec![],
            secrets_files: vec![],
            redaction_config: deacon_core::redaction::RedactionConfig::default(),
            secret_registry: deacon_core::redaction::SecretRegistry::new(),
            progress_tracker,
            docker_path: "docker".to_string(),
            docker_compose_path: "docker-compose".to_string(),
            docker_args: Vec::new(),
            container_data_folder: None,
            user_data_folder: None,
            default_user_env_probe:
                deacon_core::container_env_probe::ContainerProbeMode::LoginInteractiveShell,
        };

        assert_eq!(args.container_id.as_deref(), Some("deadbeef"));
        assert_eq!(args.id_label.len(), 1);
    }

    fn substitute(context: &SubstitutionContext, value: &str) -> String {
        let mut report = deacon_core::variable::SubstitutionReport::new();
        deacon_core::variable::VariableSubstitution::substitute_string(value, context, &mut report)
    }

    /// #765: with no workspace named, the cwd anchor must not leak into any token.
    #[test]
    fn container_only_context_leaves_workspace_tokens_literal() {
        let anchor = tempfile::tempdir().unwrap();
        let context = container_only_substitution_context(anchor.path(), &[]).unwrap();

        for token in [
            "${localWorkspaceFolder}",
            "${localWorkspaceFolderBasename}",
            "${devcontainerId}",
        ] {
            assert_eq!(substitute(&context, token), token);
        }
    }

    /// #959: once the container is found, the hooks' `${devcontainerId}` is the hash
    /// `up` stamped — `{local_folder, config_file}` — not the workspace label alone;
    /// `--id-label` replaces the pair; a container without the config-file label
    /// drops that half.
    #[test]
    fn found_container_id_hashes_the_pair_up_stamped() {
        use deacon_core::container::{
            LABEL_CONFIG_FILE, LABEL_LOCAL_FOLDER, compute_dev_container_id,
        };
        let ws = tempfile::tempdir().unwrap();
        let workspace = ws.path();
        let config_file = workspace.join(".devcontainer/devcontainer.json");
        let base = SubstitutionContext::new(workspace).unwrap();
        let local = (
            LABEL_LOCAL_FOLDER.to_string(),
            deacon_core::label_path::for_path(workspace),
        );
        let config_label = (
            LABEL_CONFIG_FILE.to_string(),
            deacon_core::label_path::for_path(&config_file),
        );
        let stamped: std::collections::HashMap<String, String> =
            [local.clone(), config_label.clone()].into_iter().collect();
        let no_labels: Vec<(String, String)> = Vec::new();
        let cli = vec![("probe".to_string(), "959".to_string())];
        let identity = |id_labels| HookIdentity {
            id_labels,
            config_file: Some(config_file.as_path()),
        };

        let found = with_found_container_id(&base, identity(&no_labels), workspace, &stamped);
        assert_eq!(
            found.devcontainer_id,
            compute_dev_container_id(&[local.clone(), config_label])
        );
        assert_ne!(
            found.devcontainer_id, base.devcontainer_id,
            "the workspace-only hash is not what `up` stamped"
        );
        assert!(found.resolve_devcontainer_id);

        let unlabelled: std::collections::HashMap<String, String> =
            [local.clone()].into_iter().collect();
        let found = with_found_container_id(&base, identity(&no_labels), workspace, &unlabelled);
        assert_eq!(found.devcontainer_id, compute_dev_container_id(&[local]));

        let found = with_found_container_id(&base, identity(&cli), workspace, &stamped);
        assert_eq!(found.devcontainer_id, compute_dev_container_id(&cli));
    }

    /// #765: `--id-label` identifies the container, so `${devcontainerId}` is the hash
    /// of exactly those labels — what the reference computes from the same input.
    #[test]
    fn container_only_context_derives_devcontainer_id_from_the_callers_id_labels() {
        let anchor = tempfile::tempdir().unwrap();
        let context =
            container_only_substitution_context(anchor.path(), &["probe=765".to_string()]).unwrap();

        assert_eq!(
            substitute(&context, "${devcontainerId}"),
            deacon_core::container::compute_dev_container_id(&[(
                "probe".to_string(),
                "765".to_string()
            )])
        );
        assert_eq!(
            substitute(&context, "${localWorkspaceFolder}"),
            "${localWorkspaceFolder}",
            "an id-label names a container, not a workspace"
        );
    }
}

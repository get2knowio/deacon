//! Up command implementation
//!
//! Implements the `deacon up` subcommand for starting development containers.
//! Supports both traditional container workflows and Docker Compose workflows.
//!
//! ## Module Organization
//!
//! This module is organized into focused submodules:
//! - `args` - Arguments and validation (UpArgs, NormalizedUpInput, NormalizedMount, etc.)
//! - `result` - Response types (UpSuccess, UpError, UpResult, UpContainerInfo)
//! - `merged_config` - Configuration merging logic
//! - `image_build` - Docker image building from Dockerfile
//! - `features_build` - Feature image building with BuildKit
//! - `compose` - Docker Compose flow
//! - `container` - Single container flow
//! - `lifecycle` - Lifecycle command execution
//! - `ports` - Port event handling
//! - `helpers` - Utility functions

mod args;
pub(crate) mod compose;
mod container;
// `dotfiles` module deleted: dotfiles execution is now integrated into
// `deacon_core::container_lifecycle::execute_dotfiles_in_container`, which
// runs in the spec-correct `postCreate -> dotfiles -> postStart` slot.
pub(crate) mod features_build;
mod forward;
mod helpers;
mod image_build;
mod lifecycle;
pub(crate) mod merged_config;
mod ports;
mod result;
#[cfg(test)]
mod tests;

// Re-export public types from submodules
#[allow(unused_imports)]
pub use args::{BuildkitMode, MountType, NormalizedMount, NormalizedUpInput, UpArgs};
#[allow(unused_imports)]
pub use result::{
    EffectiveMount, FailedWithContainer, UpContainerInfo, UpError, UpResult, UpSuccess,
};

// Re-export NormalizedRemoteEnv from shared module
#[allow(unused_imports)]
pub use crate::commands::shared::NormalizedRemoteEnv;

use crate::commands::shared::lockfile::{LockfilePolicy, ensure_lockfile_usable};
use crate::commands::shared::{
    ConfigLoadArgs, ConfigLoadResult, canonical_reconnect_identity, load_config,
};
use anyhow::Result;
use deacon_core::IndexMap;
use deacon_core::container::ContainerSelector;
use deacon_core::errors::DeaconError;
use deacon_core::features::{FeatureMergeConfig, FeatureMerger};
use deacon_core::host_ca::{CorporateCaSet, HOST_CA_BUNDLE_PATH, discover_corporate_set};
use deacon_core::runtime::ContainerRuntimeImpl;
use deacon_core::secrets::SecretsCollection;
use deacon_core::state::StateManager;
use tracing::{debug, info, instrument, warn};

// The cwd default and the reasoning for materializing it at the command boundary
// live on `shared::workspace::resolve_workspace_folder` (#610, #615).
use crate::commands::shared::workspace::resolve_workspace_folder;

// Internal imports from submodules
use crate::commands::shared::disallowed_features::check_for_disallowed_features;
use args::{build_options_from_args, normalize_and_validate_args, parse_remote_env_vars};
use compose::execute_compose_up;
use container::execute_container_up;
use helpers::discover_id_labels_from_config;
use image_build::{build_image_from_config, extract_build_config_from_devcontainer};
use merged_config::merge_image_metadata_into_config;

/// Environment variable name for controlling PTY allocation in JSON log mode.
/// When set to truthy values (true/1/yes, case-insensitive), forces PTY allocation
/// for lifecycle exec commands during `deacon up` when JSON logging is active.
pub(crate) const ENV_FORCE_TTY_IF_JSON: &str = "DEACON_FORCE_TTY_IF_JSON";

/// Starts development containers for the current workspace according to the resolved devcontainer configuration.
///
/// This is the top-level entry point for the `up` command. It:
/// - Resolves the workspace folder, defaulting to the current directory when
///   `--workspace-folder` is absent (see [`resolve_workspace_folder`]).
/// - Loads or discovers the devcontainer configuration (from `args.config_path` or `args.workspace_folder`).
/// - Validates host requirements (unless skipped via flags).
/// - Optionally merges CLI-provided feature modifications into the effective configuration.
/// - Creates a workspace container identity and initializes state tracking.
/// - Delegates to either the Docker Compose flow or the single-container flow depending on the configuration.
/// - Emits progress events to the optional shared progress tracker and logs a final metrics summary when available.
///
/// Returns Ok(()) on success; errors returned by configuration loading, host-requirements validation,
/// feature merging, container/compose operations, or state management are propagated.
///
/// # Examples
///
/// ```no_run
/// use std::path::PathBuf;
/// use tokio::runtime::Runtime;
/// use deacon::commands::up::UpArgs;
///
/// // Construct minimal arguments for a workspace at the current directory.
/// let mut args = UpArgs::default();
/// args.workspace_folder = Some(PathBuf::from("."));
///
/// let rt = Runtime::new().unwrap();
/// rt.block_on(async {
///     let _ = deacon::commands::up::execute_up(args).await;
/// });
/// ```
#[instrument(skip(args))]
pub async fn execute_up(args: UpArgs) -> Result<UpContainerInfo> {
    debug!("Starting up command execution");
    debug!("Up args: {:?}", args);

    // Spec parity (#67): `--mount-workspace-git-root` controls only the *mount
    // source* for the default workspace bind mount. Discovery of
    // `.devcontainer/devcontainer.json` and `${localWorkspaceFolder}` substitution
    // stay anchored at THIS path, so running deacon against a sub-project inside a
    // larger git repository does not silently load the enclosing repo's
    // configuration. The git-root walk happens later, only when constructing the
    // workspace mount source in `execute_container_up`.
    let mut args = args;
    args.workspace_folder = Some(resolve_workspace_folder(args.workspace_folder.clone())?);

    // Step 1: Validate and normalize inputs (fail-fast before any runtime operations)
    let _normalized = normalize_and_validate_args(&args)?;
    debug!("Args validated and normalized successfully");

    // Create runtime based on args. Goes through the shared resolver so BOTH
    // knobs reach it: `RuntimeFactory::create_runtime` takes no path, so `up`
    // used to honor `--runtime` and silently drop `--docker-path` (#692).
    let runtime = crate::commands::shared::resolve_runtime(
        args.runtime,
        &args.docker_path,
        &args.docker_args,
    )
    .await;
    debug!("Using container runtime: {}", runtime.runtime_name());

    // Step 2: Resolve effective GPU mode if detect mode is requested
    let effective_gpu_mode = if args.gpu_mode == deacon_core::gpu::GpuMode::Detect {
        debug!("GPU mode is 'detect', probing for GPU capability");
        // Asked of the resolved binary, not of a name: `runtime_name()` is the
        // literal "docker", which on a `--docker-path` run probed whatever
        // `docker` was on PATH instead of the runtime this `up` uses (#780).
        let gpu_capability = runtime.cli_docker().detect_gpu_capability().await;

        if gpu_capability.available {
            info!(
                "GPU runtime '{}' detected, proceeding with GPU acceleration",
                gpu_capability.runtime_name.as_deref().unwrap_or("unknown")
            );
            deacon_core::gpu::GpuMode::All
        } else {
            // Emit warning once per invocation
            if let Some(error) = gpu_capability.probe_error {
                warn!(
                    "GPU detection failed: {}. Proceeding without GPU acceleration.",
                    error
                );
            } else {
                // `detect` is best-effort by design ("use a GPU if one is
                // present, otherwise proceed without"). Finding none is the
                // expected outcome on a GPU-less host, not a problem the user
                // must act on, so this is informational rather than a warning.
                // (A probe *error* above stays at warn — that's an actual
                // malfunction, not a clean negative result.)
                info!(
                    "GPU mode 'detect' specified but no GPU runtime found. Proceeding without GPU acceleration."
                );
            }
            deacon_core::gpu::GpuMode::None
        }
    } else {
        // Use the mode as-is for 'all' or 'none'
        args.gpu_mode
    };

    // Replace the gpu_mode in args with the effective mode
    let mut args = args;
    args.gpu_mode = effective_gpu_mode;

    execute_up_with_runtime(args, runtime).await
}

/// Execute up command with a specific runtime implementation
#[instrument(skip(args, runtime))]
pub(crate) async fn execute_up_with_runtime(
    args: UpArgs,
    runtime: ContainerRuntimeImpl,
) -> Result<UpContainerInfo> {
    debug!("Starting up command execution");
    debug!("Up args: {:?}", args);

    // Parsed BEFORE the load, because `${devcontainerId}` is resolved during it
    // and is computed from these labels when they are given (#670). The parse is
    // pure, so doing it early costs nothing and the later reuse below is the same
    // value.
    let parsed_labels = ContainerSelector::parse_labels(&args.id_label).map_err(|err| {
        DeaconError::Config(deacon_core::errors::ConfigError::Validation {
            message: err.to_string(),
        })
    })?;

    // Load configuration with shared resolution (workspace/config/override/secrets)
    let ConfigLoadResult {
        mut config,
        raw_config,
        workspace_folder,
        config_path,
        ..
    } = load_config(ConfigLoadArgs {
        workspace_folder: args.workspace_folder.as_deref(),
        config_path: args.config_path.as_deref(),
        settings_merge_paths: &args.settings_merge_paths,
        cli_merge_paths: &args.cli_merge_paths,
        override_config_path: args.override_config_path.as_deref(),
        secrets_files: &args.secrets_files,
        resolve_devcontainer_id: true,
        id_labels: &parsed_labels,
    })
    .await?;

    debug!("Loaded configuration: {:?}", config.name);

    // Container identity must be reproducible by `exec` / `run-user-commands`
    // (#187). Those commands resolve `up`'s container by hashing the config
    // exactly as loaded — so the label hash MUST be derived from the
    // as-loaded config, BEFORE any of up's runtime mutations: CLI `--mount`,
    // image-metadata merge, feature merge, variable substitution, and
    // especially the Dockerfile build (which replaces `build` with a
    // `deacon-build:<hash>` image). Hashing the post-build/post-substitution
    // config stamps a `devcontainer.configHash` label that `exec` can never
    // reproduce, breaking `up` ↔ `exec` reconnection for Dockerfile configs.
    //
    // This is NOT the same thing as `raw_config` (which the create paths stamp into
    // the `devcontainer.metadata` label, #373): identity must hash a form both `up`
    // and `exec` can reproduce, and `load_config` substitutes before either sees it,
    // so the identity snapshot is taken post-substitution. `raw_config` is
    // pre-substitution on purpose — the label travels with the image, so it must
    // keep `${localWorkspaceFolder}` rather than bake in this machine's paths.
    let identity_config = config.clone();

    // Apply feature merging if CLI features are provided.
    //
    // This MUST precede the frozen-lockfile gate below (#569). The reference
    // consults `--frozen-lockfile` only inside `writeLockfile` (`mQ`), reached
    // from the single caller `generateFeaturesConfig` (`UQ`), whose early return
    // tests `userFeaturesToArray` (`xQ`) — and `xQ` takes the UNION of the
    // configuration's Features and `additionalFeatures`:
    //
    // ```js
    // function xQ(A, e) {
    //   if (!Object.keys(A.features || {}).length && !Object.keys(e || {}).length) return;
    //   …
    // }
    // ```
    //
    // Running the merge first is what hands `ensure_lockfile_usable` that union,
    // so the gate fires exactly where the reference's early return does. With
    // the merge downstream of the gate, a configuration that declared no
    // Features but received them via `--additional-features` slipped past the
    // pre-build refusal and deacon built the Feature-extended image before
    // refusing from the post-resolution check — the reference touches the daemon
    // zero times (measured at oracle 0.87.0). `build` already ordered these two
    // this way and was already correct; this makes `up` agree.
    //
    // It is also after the `identity_config` snapshot above, so the container
    // identity still hashes the as-loaded configuration.
    if args.additional_features.is_some() || args.feature_install_order.is_some() {
        // Say plainly that the overlay was dropped, so a caller passing both flags is
        // never left wondering where its Features went.
        if args.ignore_additional_features && args.additional_features.is_some() {
            info!(
                "--ignore-additional-features enabled: CLI-provided features \
                 (--additional-features) will be ignored. Only features declared in \
                 devcontainer.json will be used."
            );
        }

        let merge_config = FeatureMergeConfig::new(
            args.additional_features.clone(),
            args.prefer_cli_features,
            args.feature_install_order.clone(),
            args.ignore_additional_features,
        );

        // Merge features
        config.features = Some(FeatureMerger::merge_features(
            config.features(),
            &merge_config,
        )?);
        debug!("Applied feature merging");

        // Update override feature install order if provided
        if let Some(effective_order) = FeatureMerger::get_effective_install_order(
            config.override_feature_install_order.as_ref(),
            &merge_config,
        )? {
            config.override_feature_install_order = Some(effective_order);
            debug!("Updated feature install order");
        }
    }

    // The disallowed-Features gate, downstream of the merge so it sees the set a
    // run would actually install — the configuration's Features UNION
    // `--additional-features`, which is what the reference gates (#675). Gating
    // the pre-merge configuration let a caller walk past it by moving the
    // Feature to the command line. Still upstream of every registry, daemon and
    // host-hook operation, which is where the reference refuses from.
    check_for_disallowed_features(
        config.features(),
        args.control_manifest.as_ref(),
        &deacon_core::progress::get_cache_dir()?,
    )
    .await?;
    debug!("Validated features - no disallowed features found");

    // Frozen-lockfile pre-build refusal (graduated in 1.0). Shared with `build`
    // (#556) so both subcommands refuse at the same point, with the same
    // upstream-aligned strings, and both leave the workspace untouched.
    //
    // `config.features()` is the MERGED set as of #569 — see the merge above.
    ensure_lockfile_usable(
        LockfilePolicy::from_flags(args.no_lockfile, args.frozen_lockfile),
        &config_path,
        config.features(),
    )
    .await?;

    // T006: Prepare build options from CLI args for threading through Dockerfile and feature builds
    let build_options = build_options_from_args(&args);
    if build_options.requires_buildkit() {
        debug!(
            "Build options require BuildKit: cache_from={:?}, cache_to={:?}, builder={:?}",
            build_options.cache_from, build_options.cache_to, build_options.builder
        );
    } else if !build_options.is_default() {
        debug!(
            "Build options set (no BuildKit required): no_cache={}",
            build_options.no_cache
        );
    }
    // T007: build_options is passed to Dockerfile builds below
    // T008: build_options is passed to feature builds via execute_container_up

    // Apply CLI mounts to configuration mounts so runtime receives them
    if !args.mount.is_empty() {
        let mut mounts = config.mounts().to_vec();
        for mount_str in &args.mount {
            // Already validated earlier; parse again to normalize and re-emit
            if let Ok(mount) = NormalizedMount::parse(mount_str) {
                mounts.push(serde_json::Value::String(mount.to_spec_string()));
            }
        }
        config.mounts = Some(mounts);
    }

    // T029: Merge image metadata into configuration
    config = merge_image_metadata_into_config(config, workspace_folder.as_path()).await?;
    debug!("Merged image metadata into configuration");

    // Apply CLI remote env overrides on top of config (used for container creation and lifecycle)
    // Using IndexMap to preserve CLI argument order per spec
    let mut cli_remote_env: IndexMap<String, String> = IndexMap::new();
    for env in parse_remote_env_vars(&args.remote_env)? {
        cli_remote_env.insert(env.name.clone(), env.value.clone());
        config
            .remote_env
            .get_or_insert_default()
            .insert(env.name.clone(), Some(env.value.clone()));
    }

    // Secrets files populate remote env for lifecycle and are redacted downstream.
    let secrets_collection = if !args.secrets_files.is_empty() {
        Some(SecretsCollection::load_from_files(&args.secrets_files)?)
    } else {
        None
    };
    if let Some(secrets) = &secrets_collection {
        // Publish into the process registry (shared with the logging writer).
        // The collection's private registry is not what host logs scan.
        // Gated on redaction being enabled so `--no-redact` still surfaces
        // raw values for debugging.
        if args.redaction_config.enabled {
            secrets.register_into(&args.secret_registry);
        }
        for (key, value) in secrets.as_env_vars() {
            cli_remote_env
                .entry(key.clone())
                .or_insert_with(|| value.clone());
            config
                .remote_env
                .get_or_insert_default()
                .entry(key.clone())
                .or_insert_with(|| Some(value.clone()));
        }
    }

    // Apply updateRemoteUserUID default when not specified in config
    if config.update_remote_user_uid.is_none() {
        if let Some(mode) = &args.update_remote_user_uid_default {
            let normalized = mode.to_ascii_lowercase();
            let value = match normalized.as_str() {
                "on" => Some(true),
                "off" | "never" => Some(false),
                _ => None,
            };
            if let Some(v) = value {
                config.update_remote_user_uid = Some(v);
            }
        }
    }

    // Apply data folders to config metadata
    if let Some(ref container_data) = args.container_data_folder {
        config
            .container_env
            .get_or_insert_default()
            .entry("DEACON_CONTAINER_DATA_FOLDER".to_string())
            .or_insert(container_data.display().to_string());
    }
    if let Some(ref container_system_data) = args.container_system_data_folder {
        config
            .container_env
            .get_or_insert_default()
            .entry("DEACON_CONTAINER_SYSTEM_DATA_FOLDER".to_string())
            .or_insert(container_system_data.display().to_string());
    }
    if let Some(ref user_data) = args.user_data_folder {
        config
            .remote_env
            .get_or_insert_default()
            .entry("DEACON_USER_DATA_FOLDER".to_string())
            .or_insert(Some(user_data.display().to_string()));
    }
    if let Some(ref session_data) = args.container_session_data_folder {
        config
            .container_env
            .get_or_insert_default()
            .entry("DEACON_CONTAINER_SESSION_DATA_FOLDER".to_string())
            .or_insert(session_data.display().to_string());
    }

    if args.force_tty_if_json {
        config
            .container_env
            .get_or_insert_default()
            .entry(ENV_FORCE_TTY_IF_JSON.to_string())
            .or_insert_with(|| "true".to_string());
    }

    // T029: Discover id-labels from configuration if not provided via CLI.
    // `parsed_labels` was resolved before the config load (it feeds
    // `${devcontainerId}` there, #670); this is the same value.
    let discovered_labels =
        discover_id_labels_from_config(&parsed_labels, workspace_folder.as_path(), &config);
    debug!("Discovered id-labels: {:?}", discovered_labels);

    let cache_folder = args
        .container_data_folder
        .clone()
        .or(args.user_data_folder.clone());

    // Validate host requirements if specified in configuration
    if let Some(host_requirements) = &config.host_requirements {
        debug!("Validating host requirements");
        let mut evaluator = deacon_core::host_requirements::HostRequirementsEvaluator::new();

        let gpu_available = Some(args.gpu_mode == deacon_core::gpu::GpuMode::All);

        // hostRequirements are advisory per the containers.dev spec: the
        // evaluator warns when they are not met and proceeds (it never errors).
        // `--ignore-host-requirements` downgrades that warning to a debug log.
        match evaluator.validate_requirements_with_gpu_availability(
            host_requirements,
            Some(workspace_folder.as_path()),
            args.ignore_host_requirements,
            gpu_available,
        ) {
            Ok(evaluation) => {
                if evaluation.requirements_met {
                    debug!("Host requirements validation passed");
                }
                debug!("Host evaluation: {:?}", evaluation);
            }
            Err(e) => {
                return Err(e.into());
            }
        }
    } else {
        debug!("No host requirements specified in configuration");
    }

    // Apply variable substitution prior to runtime operations (workspaceMount, mounts, runArgs, env, lifecycle)
    {
        use deacon_core::variable::SubstitutionContext;
        let substitution_context = SubstitutionContext::new(workspace_folder.as_path())?;
        let (substituted, _report) = config.apply_variable_substitution(&substitution_context);
        config = substituted;
    }

    // Build image from Dockerfile if needed (when no image specified but build object present)
    // T007: Pass build_options to apply cache-from/cache-to/buildx settings
    //
    // With Features declared, this build is deliberately NOT run here: the Feature
    // stage is spliced onto the end of the user's own Dockerfile and both are built
    // in one BuildKit invocation further down. Building the base to a daemon-local
    // tag first and then `FROM`-ing it is what forced deacon to pin the
    // docker-driver builder, since no other driver can read that store (#391/#595).
    let features_declared = config
        .features()
        .as_object()
        .is_some_and(|features| !features.is_empty());
    let mut deferred_dockerfile_build = None;
    if config.image.is_none() && !config.uses_compose() {
        if let Some(build_config) = extract_build_config_from_devcontainer(&config, &config_path)? {
            if features_declared {
                debug!(
                    "Deferring the Dockerfile build so the Feature stage can be built with it \
                     in one invocation"
                );
                deferred_dockerfile_build = Some(build_config);
            } else {
                info!("Building image from Dockerfile configuration");
                let built_image_id = {
                    // Pause the spinner so the build's streaming renderer owns stderr.
                    let _pause = crate::commands::shared::progress::SpinnerPause::new(
                        &args.progress_tracker,
                    );
                    build_image_from_config(&build_config, &build_options, &runtime.cli_docker())
                        .await?
                };

                // Update config to use the built image
                config.image = Some(built_image_id.clone());
                info!("Successfully built image: {}", built_image_id);
            }
        }
    }

    // Create container identity for state tracking and labels. Built from the
    // as-loaded `identity_config` (see snapshot above) so the stamped labels
    // are reproducible by `exec`/`run-user-commands`/`down` (#187). The custom
    // name and config-file path are part of the durable identity, so attach
    // them here and thread the result into the create path (both the
    // single-container and compose flavors) rather than recomputing.
    // Host-CA discovery (016, US2/US3). Resolve the corporate set once — from a
    // machine-owner-only activation (FR-015) — and reuse it for both build-time
    // (generated Dockerfile RUN) and runtime (exec_with_stdin) injection. An
    // empty set means "enabled but nothing to inject" → proceed without it.
    let host_ca_set: Option<CorporateCaSet> = if args.host_ca_activation.is_enabled() {
        let span = tracing::info_span!("ca.discover", mode = args.host_ca_activation.mode_str());
        let _guard = span.enter();
        let set = discover_corporate_set(&args.host_ca_activation)?;
        if set.is_empty() { None } else { Some(set) }
    } else {
        None
    };

    let identity = canonical_reconnect_identity(
        workspace_folder.as_path(),
        &identity_config,
        args.container_name.clone(),
        Some(config_path.as_path()),
    );
    // Stamp informational CA labels (016, T029) so exec/run-user-commands can
    // re-apply the CA env vars on reconnect. These do NOT feed the identity
    // hashes (already computed) and do not affect the label selector.
    let identity = match &host_ca_set {
        Some(set) => identity.with_host_ca(HOST_CA_BUNDLE_PATH, &set.subjects),
        None => identity,
    }
    .with_additional_labels(&discovered_labels)
    // `--id-label` REPLACES the identity set behind `${devcontainerId}`, as it
    // does in the reference (`spec-node/utils.ts:682-687`); with none given the
    // default `{local_folder, config_file}` pair stands (#670). Distinct from
    // `with_additional_labels` above, which decides what is STAMPED — the
    // reference conflates them only because it carries one list.
    .with_id_labels(&parsed_labels);
    let workspace_hash = identity.workspace_hash.clone();

    // Initialize state manager
    let mut state_manager = StateManager::new()?;

    // Set by either path the moment it has a container in hand, so a failure
    // after that point can name it in the error document (#843).
    let mut container_in_hand: Option<String> = None;

    // Check if this is a compose-based configuration
    let outcome = if config.uses_compose() {
        execute_compose_up(
            &config,
            &raw_config,
            &identity,
            workspace_folder.as_path(),
            &args,
            &mut state_manager,
            &workspace_hash,
            &cli_remote_env,
            config_path.as_path(),
            &runtime,
            &cache_folder,
            host_ca_set.as_ref(),
            &mut container_in_hand,
        )
        .await
    } else {
        execute_container_up(
            &config,
            &raw_config,
            &identity,
            workspace_folder.as_path(),
            &args,
            &mut state_manager,
            &workspace_hash,
            &cli_remote_env,
            &runtime,
            config_path.as_path(),
            &cache_folder,
            &build_options,
            host_ca_set.as_ref(),
            deferred_dockerfile_build.as_ref(),
            &mut container_in_hand,
        )
        .await
    };
    let container_info = outcome.map_err(|error| match container_in_hand {
        Some(container_id) => FailedWithContainer::wrap(error, container_id),
        None => error,
    })?;

    // Output final metrics summary in debug mode
    if let Ok(tracker_guard) = args.progress_tracker.lock() {
        if let Some(tracker) = tracker_guard.as_ref() {
            if let Some(metrics_summary) = tracker.metrics_summary() {
                debug!("Final metrics summary: {:?}", metrics_summary);
            }
        }
    }

    Ok(container_info)
}

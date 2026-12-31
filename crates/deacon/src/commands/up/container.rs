//! Single container flow for the up command.
//!
//! This module contains:
//! - `execute_container_up` - Main single container up execution
//! - `handle_container_shutdown` - Shutdown handling for single container

use super::args::UpArgs;
use super::features_build::{build_image_with_features, build_image_with_features_from_dockerfile};
use super::helpers::handle_lockfile_post_build;
use super::lifecycle::{HostTrustArgs, execute_initialize_command, execute_lifecycle_commands};
use super::merged_config::{
    build_merged_configuration_with_options, inspect_for_merged_configuration,
};
use super::ports::handle_container_port_events;
use super::result::UpContainerInfo;
use crate::commands::shared::resolve_env_and_user_with_inspect;
use anyhow::{Context, Result};
use deacon_core::IndexMap;
use deacon_core::build::BuildOptions;
use deacon_core::config::DevContainerConfig;
use deacon_core::container::ContainerIdentity;
use deacon_core::docker::{Docker, DockerLifecycle};
use deacon_core::errors::{DeaconError, DockerError};
use deacon_core::features::{
    build_entrypoint_chain, generate_wrapper_script, merge_security_options,
};
use deacon_core::host_ca::{
    CorporateCaSet, HOST_CA_BUNDLE_PATH, apply_ca_env_vars, inject_runtime,
};
use deacon_core::mount::merge_mounts;
use deacon_core::runtime::ContainerRuntimeImpl;
use deacon_core::state::{ContainerState, StateManager};
use std::path::{Path, PathBuf};
use tracing::{debug, info, instrument, warn};

/// Start and manage a single traditional development container for the given workspace.
///
/// This function ensures Docker is available, creates or reuses a container (deterministically
/// named from the workspace and config), emits progress events when a shared progress tracker
/// is provided, records timing metrics, saves runtime state for later shutdown handling, and
/// runs configured user-mapping and lifecycle commands. Optionally emits port events and
/// performs the configured shutdown action.
///
/// The function returns an error if Docker is unreachable, container creation/start fails,
/// state persistence fails, or any lifecycle/post-create actions fail; errors are propagated
/// through the returned `Result`.
///
/// Parameters:
/// - `workspace_hash`: identifier used to persist workspace-specific runtime state.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
/// // Setup `config`, `workspace_folder`, `args`, and `state_manager` according to your test harness.
/// // Then call the async function from a Tokio runtime:
/// // tokio::runtime::Runtime::new().unwrap().block_on(async {
/// //     let cli_remote_env = std::collections::HashMap::new();
/// //     execute_container_up(
/// //         &config,
/// //         &workspace_folder,
/// //         &args,
/// //         &mut state_manager,
/// //         &workspace_hash,
/// //         &cli_remote_env,
/// //         &runtime,
/// //     )
/// //     .await
/// //     .unwrap();
/// // });
/// ```
#[instrument(skip_all)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_container_up(
    config: &DevContainerConfig,
    raw_config: &DevContainerConfig,
    identity: &ContainerIdentity,
    workspace_folder: &Path,
    args: &UpArgs,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    cli_remote_env: &IndexMap<String, String>,
    runtime: &ContainerRuntimeImpl,
    config_path: &Path,
    cache_folder: &Option<PathBuf>,
    build_options: &BuildOptions,
    host_ca_set: Option<&CorporateCaSet>,
    // The Dockerfile shape's build description, present whenever the configuration
    // is Dockerfile-based. Nothing has been built yet: it is built only when no
    // existing container is found (#882), and with Features declared the Feature
    // stage is spliced into the user's own Dockerfile and both built in a single
    // BuildKit invocation (#595).
    dockerfile_build: Option<&crate::commands::up::image_build::BuildConfig>,
    // Receives the container's id as soon as one is created or found, so the
    // caller can name it in the error document of a later failure (#843).
    container_in_hand: &mut Option<String>,
) -> Result<UpContainerInfo> {
    debug!("Starting traditional development container");

    // Merge CLI forward_ports into config
    let mut config = config.clone();

    // Host-CA injection (016, T028): synthesize the six CA env vars into the
    // container environment at create time, insert-if-absent so user
    // containerEnv values win (FR-024). The canonical bundle is written by the
    // runtime install step below; these vars point at it.
    if host_ca_set.is_some() {
        apply_ca_env_vars(
            config.container_env.get_or_insert_default(),
            HOST_CA_BUNDLE_PATH,
        );
    }

    // Warn if workspace_mount_consistency is specified but workspace_mount is already defined
    if config.workspace_mount.is_some() && args.workspace_mount_consistency.is_some() {
        tracing::warn!(
            "workspace_mount_consistency specified but workspace_mount is already defined in config; CLI option will be ignored"
        );
    }

    // Apply workspace mount consistency when using default workspace mount.
    //
    // We keep the behavior tight: only inject `config.workspace_mount` here
    // when the user explicitly requested a consistency mode. Container
    // identity (computed later) hashes the entire config — so injecting a
    // mount string here that depends on host paths would change the
    // workspace+config hash and break `deacon up` ↔ `deacon exec`
    // reconnection. The default mount (without consistency) is built later
    // by `Docker::create_container` from the `workspace_path` argument; #67
    // re-anchors that argument to the git root via `workspace_mount_source`
    // below.
    if config.workspace_mount.is_none() {
        if let Some(ref consistency) = args.workspace_mount_consistency {
            let target_path = config.workspace_folder.clone().unwrap_or_else(|| {
                format!(
                    "/workspaces/{}",
                    workspace_folder
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("workspace")
                )
            });
            let source_path = deacon_core::workspace::absolutize(workspace_folder)
                .display()
                .to_string();
            config.workspace_mount = Some(format!(
                "type=bind,{},{},consistency={}",
                deacon_core::mount::format_mount_field("source", &source_path),
                deacon_core::mount::format_mount_field("target", &target_path),
                consistency
            ));
        }
    }

    // Spec parity (#67): the workspace mount *source* is the enclosing git
    // root when `--mount-workspace-git-root=true` (default), so git
    // operations inside the container work even when the user passes a
    // sub-project directory as `--workspace-folder`. Discovery already used
    // the user's path (above, in `load_config`) — this only affects the
    // bind mount source. When git-root walking is disabled, fall back to
    // the canonicalized workspace folder.
    let workspace_mount_source: PathBuf = if args.mount_workspace_git_root {
        if deacon_core::workspace::find_git_repository_root(workspace_folder)?.is_none() {
            info!(
                "Git root requested (--mount-workspace-git-root) but no git repository found at '{}'. Using workspace folder for the workspace mount source.",
                workspace_folder.display()
            );
        }
        deacon_core::workspace::resolve_workspace_root(workspace_folder)?
    } else {
        deacon_core::workspace::absolutize(workspace_folder)
    };

    // `--mount-git-worktree-common-dir` (#664): a worktree created with relative paths has a
    // `.git` file whose `gitdir:` only resolves container-side if the worktree and the common
    // dir keep their host arrangement, so the workspace mount moves up to the nearest common
    // ancestor and the common dir is mounted beside it. Gated on `--mount-workspace-git-root`,
    // exactly as the reference gates it.
    let worktree_common_dir = (args.mount_workspace_git_root && args.mount_git_worktree_common_dir)
        .then(|| deacon_core::workspace::resolve_git_worktree_common_dir(&workspace_mount_source))
        .flatten();
    if let Some(ref worktree) = worktree_common_dir {
        debug!(
            container_mount_folder = %worktree.container_mount_folder,
            host_common_dir = %worktree.host_common_dir.display(),
            container_common_dir = %worktree.container_common_dir,
            "Mounting the git worktree common dir"
        );
        if config.workspace_mount.is_none() {
            config.workspace_mount = Some(format!(
                "type=bind,{},{}",
                deacon_core::mount::format_mount_field(
                    "source",
                    &workspace_mount_source.display().to_string()
                ),
                deacon_core::mount::format_mount_field("target", &worktree.container_mount_folder),
            ));
        }
        if config.workspace_folder.is_none() {
            config.workspace_folder = Some(
                deacon_core::workspace::container_workspace_folder_for_worktree(
                    workspace_folder,
                    None,
                    args.mount_workspace_git_root,
                    Some(worktree),
                ),
            );
        }
    }

    if !args.forward_ports.is_empty() {
        use deacon_core::config::PortSpec;
        debug!(
            "Adding {} CLI forward ports to config",
            args.forward_ports.len()
        );
        for port_str in &args.forward_ports {
            // Parse port specification using shared parser
            match PortSpec::parse(port_str) {
                Ok(port_spec) => {
                    config.forward_ports.get_or_insert_default().push(port_spec);
                }
                Err(err) => {
                    warn!(
                        "Skipping invalid port specification '{}': {}",
                        port_str, err
                    );
                }
            }
        }
    }

    // Initialize progress tracking
    let emit_progress_event =
        crate::commands::shared::progress::make_progress_callback(&args.progress_tracker);

    // Container identity (deterministic naming + labels, incl. the
    // spec-mandated `devcontainer.config_file` label, #68) is computed by the
    // caller from the as-loaded config and passed in, so the stamped
    // `devcontainer.configHash` is reproducible by `exec`/`run-user-commands`
    // (#187). It must NOT be recomputed from the post-mutation `config` here
    // (CLI `--mount`, forward-ports, and the Dockerfile-built image would all
    // perturb the hash and break `up` ↔ `exec` reconnection).
    debug!("Container identity: {:?}", identity);

    // Initialize Docker client
    let docker = runtime;

    // Execute initializeCommand on host before any container operations
    if let Some(ref initialize) = config.initialize_command {
        let trust_args = HostTrustArgs {
            trust_workspace: args.trust_workspace,
            trust_workspace_persist: args.trust_workspace_persist,
            workspace_trust: args.workspace_trust,
            user_data_folder: args.user_data_folder.as_deref(),
        };
        // FR-020a: bypass the workspace-trust gate only when the effective
        // command is owner-authored (from a user-data profile fragment).
        let author_trusted = super::lifecycle::initialize_command_author_trusted(
            config.initialize_command.is_some(),
            &args.settings_merge_paths,
            &args.cli_merge_paths,
            args.user_data_folder.as_deref(),
        )
        .await;
        execute_initialize_command(
            initialize,
            workspace_folder,
            &args.progress_tracker,
            trust_args,
            author_trusted,
        )
        .await?;
    }

    // Check Docker availability after host-side initialization
    docker.ping().await?;

    // Look for the workspace's existing container BEFORE building anything (#882). The
    // reference does exactly this (`openDockerfileDevContainer`): find the container by
    // its id labels, and if there is one, start it and read its configuration from its
    // own `devcontainer.metadata` label; build only when there is none. The id labels are
    // the workspace folder and the configuration's document, which an edit to the
    // document does not change, so an edited configuration REATTACHES to the existing
    // container rather than provisioning a new one — the reference's behavior, and the
    // maintainer's ruling of 2026-12-21 reversing the 2026-08-02 recreate.
    // `--remove-existing-container` is how a user asks for the rebuild.
    let existing = if args.remove_existing_container {
        remove_existing_containers(docker, identity).await?;
        None
    } else {
        find_existing_container(docker, identity).await?
    };

    // On a reattach, the lookup that found the container is carried forward; on both
    // paths, so is the inspect that describes the container after its last start (the
    // reattach's, or the create's running check). Nothing below asks the runtime again
    // for what it already said: warm `up` used to inspect the container six times and
    // list the workspace twice, and cold `up` inspected it three more times after the
    // running check (for the image id, `Config.Env` and `Config.User`).
    let mut reattach_lookup: Option<deacon_core::container::IdLabelLookup> = None;
    let post_start_inspect: deacon_core::docker::ContainerInfo;
    let (container_result, config, resolved_features, auto_forward_declared) = match existing {
        Some(found) => {
            *container_in_hand = Some(found.existing.id.clone());
            let (container_result, config, inspect) =
                reattach_existing_container(docker, &found, config, identity, workspace_folder)
                    .await?;
            post_start_inspect = inspect;
            reattach_lookup = Some(found.lookup);
            let auto_forward_declared: Vec<String> = if args.auto_forward {
                crate::commands::up::forward::declared_port_specs(&config, &[])
            } else {
                Vec::new()
            };
            // The container's own label is the complete lifecycle record (image, Feature
            // and configuration entries), so the Features are NOT resolved again here:
            // doing so would queue every Feature hook twice (#527).
            (container_result, config, None, auto_forward_declared)
        }
        None => {
            // No container yet: build what the configuration describes, then create it.
            //
            // A Dockerfile configuration without Features builds its image here; one WITH
            // Features builds base and Feature stage together further down (#595).
            if !config
                .features()
                .as_object()
                .is_some_and(|features| !features.is_empty())
            {
                if let Some(build_config) = dockerfile_build {
                    // The reference inspects the Dockerfile's base image before it
                    // builds, and fails the run on `scratch` (#916) or on a base it
                    // cannot inspect or pull (#929) — before it has built or created
                    // anything.
                    let dockerfile_content = tokio::fs::read_to_string(&build_config.dockerfile)
                        .await
                        .with_context(|| {
                            format!("Failed to read Dockerfile '{}'", build_config.dockerfile)
                        })?;
                    let global_buildx_args =
                        deacon_core::build_platform::resolve_global_buildx_args(
                            &runtime.cli_docker(),
                            None,
                        )
                        .await
                        .context(
                            "Failed to resolve the build platform for the Dockerfile's FROM",
                        )?;
                    super::merged_config::require_base_image(
                        &runtime.cli_docker(),
                        deacon_core::dockerfile_utils::resolve_base_image(
                            &dockerfile_content,
                            &build_config.build_args,
                            build_config.target.as_deref(),
                            &global_buildx_args,
                        )
                        .as_deref(),
                    )
                    .await?;
                    info!("Building image from Dockerfile configuration");
                    let built_image_id = {
                        // Pause the spinner so the build's streaming renderer owns stderr.
                        let _pause = crate::commands::shared::progress::SpinnerPause::new(
                            &args.progress_tracker,
                        );
                        super::image_build::build_image_from_config(
                            build_config,
                            &build_config.dockerfile_build_options(build_options),
                            &runtime.cli_docker(),
                        )
                        .await
                        .map_err(|e| {
                            super::result::describe_build_failure(
                                e,
                                super::result::BuildStage::IMAGE,
                            )
                        })?
                    };
                    info!("Successfully built image: {}", built_image_id);
                    config.image = Some(built_image_id);
                }
            }

            // Emit container create begin event
            emit_progress_event(deacon_core::progress::ProgressEvent::ContainerCreateBegin {
                id: deacon_core::progress::ProgressTracker::next_event_id(),
                timestamp: deacon_core::progress::ProgressTracker::current_timestamp(),
                name: identity
                    .name
                    .clone()
                    .unwrap_or_else(|| "unnamed".to_string()),
                image: config
                    .image
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            })?;

            let container_start_time = std::time::Instant::now();

            // T016: Feature-driven image extension with BuildKit/cache options
            // Features have already been merged into config.features via FeatureMerger (see lines 1088-1107)
            //
            // Per specs/001-up-gap-spec/ User Story 2:
            // - Features should extend the base image using BuildKit before container creation
            // - Cache options (--cache-from, --cache-to) should be passed to build process
            // - Feature metadata should be merged into final configuration

            // Install features if present in configuration
            let resolved_features = if config
                .features()
                .as_object()
                .map(|o| !o.is_empty())
                .unwrap_or(false)
            {
                info!("Features detected in configuration - building feature-extended image");

                // Pass build_options to propagate cache-from/cache-to/buildx settings per spec (data-model.md).
                // `config_path` anchors local feature references (#69). Pause the
                // interactive spinner for the build so its streaming renderer owns stderr
                // (otherwise the steady-tick spinner clobbers the build progress).
                let lockfile_policy = crate::commands::shared::lockfile::LockfilePolicy::from_flags(
                    args.no_lockfile,
                    args.frozen_lockfile,
                );
                // BuildKit, or the reference's classic fallback when `--buildkit never` was
                // passed or the runtime has no buildx (#783). Decided before anything is
                // downloaded, because the classic builder refuses some inputs up front.
                let feature_builder = super::features_build::resolve_feature_builder(
                    &runtime.cli_docker(),
                    args.buildkit.as_ref(),
                )
                .await;
                // The classic builder cannot export a cache. The reference drops
                // `--cache-to` there and exits 0, so by default deacon does too and
                // warns once (#916); under `--strict` the option is kept, and
                // `classic_feature_build_option_args` refuses it before anything is
                // downloaded, as it always did.
                let without_cache_to;
                let build_options = match (feature_builder, &build_options.cache_to) {
                    (super::features_build::FeatureBuilder::Classic { why }, Some(_))
                        if args
                            .strictness
                            .tolerate(format!(
                                "dropping --cache-to: this Feature build runs on the classic \
                                 builder ({why}), which cannot honour it; nothing will be \
                                 cached, and the reference drops it the same way. Build with \
                                 BuildKit to use --cache-to, or pass --strict to refuse it"
                            ))
                            .is_ok() =>
                    {
                        without_cache_to = BuildOptions {
                            cache_to: None,
                            ..build_options.clone()
                        };
                        &without_cache_to
                    }
                    _ => build_options,
                };
                let feature_build = {
                    let _pause = crate::commands::shared::progress::SpinnerPause::new(
                        &args.progress_tracker,
                    );
                    match dockerfile_build {
                        // Dockerfile shape: base + Features in ONE build, with the Feature
                        // stage spliced onto the end of the user's own document. deacon used
                        // to build the Dockerfile to a daemon-local tag and then `FROM` it —
                        // which only a docker-driver builder could resolve, so the Feature
                        // build had to pin one and override whatever the user selected
                        // (#391/#595).
                        Some(build_config) => {
                            let dockerfile_content =
                                tokio::fs::read_to_string(&build_config.dockerfile)
                                    .await
                                    .with_context(|| {
                                        format!(
                                            "Failed to read Dockerfile '{}'",
                                            build_config.dockerfile
                                        )
                                    })?;
                            let (staged_content, base_stage) =
                        super::features_build::base_stage_for_features(
                            &dockerfile_content,
                            build_config.target.as_deref(),
                        )
                        .with_context(|| {
                            format!(
                                "Failed to locate a base stage in Dockerfile '{}' to install \
                                 Features on",
                                build_config.dockerfile
                            )
                        })?;
                            let context_path = build_config
                                .context_folder
                                .join(&build_config.context)
                                .canonicalize()
                                .context("Failed to resolve build context path")?;
                            // `build.args` and `build.options` used to ride the separate base
                            // build; with one invocation they have to arrive with the rest.
                            let mut extra_build_args: Vec<String> = Vec::new();
                            for (key, value) in &build_config.build_args {
                                extra_build_args.push("--build-arg".to_string());
                                extra_build_args.push(format!("{}={}", key, value));
                            }
                            extra_build_args.extend(build_config.options.iter().cloned());
                            let dockerfile_build_options =
                                build_config.dockerfile_build_options(build_options);
                            build_image_with_features_from_dockerfile(
                                &config,
                                identity,
                                &staged_content,
                                &base_stage,
                                &context_path,
                                config_path,
                                build_config.target.as_deref(),
                                Some(&dockerfile_build_options),
                                host_ca_set,
                                &runtime.cli_docker(),
                                feature_builder,
                                lockfile_policy,
                                // `up` records `devcontainer.metadata` on the CONTAINER it
                                // creates, not on this image.
                                None,
                                &extra_build_args,
                                args.control_manifest.as_ref(),
                            )
                            .await
                            .with_context(|| "Failed to build feature-extended image")
                            .map_err(|e| {
                                super::result::describe_build_failure(
                                    e,
                                    super::result::BuildStage::IMAGE,
                                )
                            })?
                        }
                        None => build_image_with_features(
                            &config,
                            identity,
                            workspace_folder,
                            config_path,
                            Some(build_options),
                            host_ca_set,
                            &runtime.cli_docker(),
                            feature_builder,
                            lockfile_policy,
                            None,
                            args.control_manifest.as_ref(),
                            // `deacon-devcontainer-features:<hash>`; the reference's
                            // single-container name is a different one (`…-features`).
                            None,
                        )
                        .await
                        .with_context(|| "Failed to build feature-extended image")?,
                    }
                };

                // Feature-contributed `containerEnv` merges in BELOW the configuration's own.
                //
                // `extend` was overwriting, so a variable declared in BOTH the devcontainer.json
                // and a Feature took the FEATURE's value. Per the spec's merge logic the
                // devcontainer.json is applied last and wins over Feature/image metadata, and the
                // pinned reference does exactly that: for a configuration setting
                // `containerEnv.CONF_LAYER` and a Feature setting the same key, oracle 0.87.0
                // produces the configuration's value and deacon produced the Feature's (measured,
                // 024 US5). Ordering AMONG features is unaffected — `combined_env` is already
                // built in install order so a later Feature wins there.
                for (key, value) in feature_build.combined_env {
                    config
                        .container_env
                        .get_or_insert_default()
                        .entry(key)
                        .or_insert(value);
                }

                config.image = Some(feature_build.image_tag.clone());
                info!(
                    "Updated config to use feature-extended image: {}",
                    feature_build.image_tag
                );

                // Lockfile graduation (PR-4b): write the freshly-built lockfile to disk
                // (or byte-compare it in `--frozen-lockfile` mode). Runs only when
                // features were actually resolved; with no features there is nothing
                // to lock.
                handle_lockfile_post_build(args, config_path, &feature_build.lockfile).await?;

                Some(feature_build.resolved_features)
            } else {
                None
            };

            // Spec parity (#70): merge the image's `devcontainer.metadata` LABEL into
            // the user config as the lower-precedence layer so containerEnv /
            // remoteUser / lifecycle entries baked into the image actually contribute
            // to the final configuration. For plain `image:` configs without features
            // the image may not be local yet; the helper pulls it first (#840), so the
            // first `up` on a cold image store merges exactly what the second would.
            let mut image_info = None;
            let mut image_info_ref = None;
            if let Some(image_ref) = config.image.clone() {
                let (merged, info) = super::merged_config::merge_image_metadata_and_inspect(
                    docker, &image_ref, config,
                )
                .await?;
                config = merged;
                image_info = Some(info);
                image_info_ref = Some(image_ref);
            }

            // Merge security options from config and features
            debug!("Merging security options from config and features");
            let merged_security =
                merge_security_options(&config, resolved_features.as_deref().unwrap_or(&[]));
            debug!(
                privileged = merged_security.privileged,
                init = merged_security.init,
                cap_add_count = merged_security.cap_add.len(),
                security_opt_count = merged_security.security_opt.len(),
                "Merged security options from config and features"
            );
            if !merged_security.cap_add.is_empty() {
                debug!(
                    cap_add = ?merged_security.cap_add,
                    "Merged capabilities"
                );
            }
            if !merged_security.security_opt.is_empty() {
                debug!(
                    security_opt = ?merged_security.security_opt,
                    "Merged security options"
                );
            }

            // Merge mounts from config and features
            let feature_mount_count: usize = resolved_features
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|f| f.metadata.mounts.len())
                .sum();
            let config_mount_count = config.mounts().len();

            debug!(
                feature_mounts = feature_mount_count,
                config_mounts = config_mount_count,
                "Merging mounts from config and features"
            );

            // Per #122, feature mounts must run through the same substitution
            // context the config uses so tokens like `${devcontainerId}` resolve
            // before docker sees them. Build a context anchored to the user's
            // workspace folder; `devcontainerId` is the spec-defined hash of the
            // container's id-labels (matches read-configuration's path at
            // `read_configuration.rs:1185`).
            let mount_substitution_context = {
                let mut ctx = deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
                let id_labels: Vec<(String, String)> = identity.id_hash_labels();
                ctx.devcontainer_id = deacon_core::container::compute_dev_container_id(&id_labels);
                ctx
            };
            let merged_mounts = merge_mounts(
                config.mounts(),
                resolved_features.as_deref().unwrap_or(&[]),
                Some(&mount_substitution_context),
            )
            .with_context(|| "Failed to merge mounts from config and features")?;

            info!(
                feature_mounts = feature_mount_count,
                config_mounts = config_mount_count,
                merged_mount_count = merged_mounts.mounts.len(),
                "Merged mounts from config and features"
            );

            if !merged_mounts.mounts.is_empty() {
                debug!(
                    mounts = ?merged_mounts.mounts,
                    "Merged mount specifications"
                );
            }

            // Build entrypoint chain from features and config
            // DevContainerConfig does not currently have an entrypoint field; pass None for config entrypoint.
            //
            // Per #124, feature entrypoints may legally reference `${devcontainerId}`
            // etc.; substitute before chaining so the Docker `--entrypoint` arg
            // doesn't see literal `${...}`.
            let features_owned: Vec<deacon_core::features::ResolvedFeature>;
            let features_slice: &[deacon_core::features::ResolvedFeature] =
                if let Some(features) = resolved_features.as_deref() {
                    let mut report = deacon_core::variable::SubstitutionReport::new();
                    features_owned = features
                        .iter()
                        .map(|f| {
                            let mut new_f = f.clone();
                            if let Some(ref ep) = f.metadata.entrypoint {
                                new_f.metadata.entrypoint = Some(
                                    deacon_core::variable::VariableSubstitution::substitute_string(
                                        ep,
                                        &mount_substitution_context,
                                        &mut report,
                                    ),
                                );
                            }
                            new_f
                        })
                        .collect();
                    &features_owned
                } else {
                    &[]
                };
            let entrypoint_chain = build_entrypoint_chain(features_slice, None);

            // T044: Log entrypoint chain decision
            match &entrypoint_chain {
                deacon_core::features::EntrypointChain::None => {
                    debug!(
                        feature_count = features_slice.len(),
                        "No entrypoints found in features or config"
                    );
                }
                deacon_core::features::EntrypointChain::Single(path) => {
                    info!(
                        entrypoint = %path,
                        feature_count = features_slice.len(),
                        "Single entrypoint from features, no wrapper needed"
                    );
                }
                deacon_core::features::EntrypointChain::Chained {
                    wrapper_path,
                    entrypoints,
                } => {
                    info!(
                        wrapper_path = %wrapper_path,
                        entrypoint_count = entrypoints.len(),
                        feature_count = features_slice.len(),
                        "Multiple entrypoints detected, wrapper script required"
                    );
                    for (i, ep) in entrypoints.iter().enumerate() {
                        debug!(index = i, entrypoint = %ep, "Chained entrypoint");
                    }
                }
            }

            // For the Chained variant, generate the wrapper script and write it to a persistent
            // location on the host, then add a bind mount so it is available inside the container.
            // The script lives in the host user-data folder
            // (`~/.deacon/entrypoints/<workspace_hash>/`) — keyed by the stable workspace hash so
            // the bind-mounted path survives container restarts — rather than inside the project
            // (`<workspace>/.devcontainer/.deacon/`), so `up` leaves no stray files in the repo (#280).
            let mut merged_mounts = merged_mounts;
            if let Some(ref worktree) = worktree_common_dir {
                merged_mounts
                    .mounts
                    .push(worktree.additional_mount_string());
            }
            if let deacon_core::features::EntrypointChain::Chained {
                ref wrapper_path,
                ref entrypoints,
            } = entrypoint_chain
            {
                let script_content = generate_wrapper_script(entrypoints);
                debug!(
                    wrapper_path = %wrapper_path,
                    script_length = script_content.len(),
                    "Generated entrypoint wrapper script"
                );

                // Write wrapper script to a persistent location in the user-data folder so the
                // bind-mounted path remains valid across container restarts.
                let wrapper_dir =
                    deacon_core::trust::user_data_root(args.user_data_folder.as_deref())
                        .context("Failed to resolve user-data folder for entrypoint wrapper")?
                        .join("entrypoints")
                        .join(&identity.workspace_hash);
                tokio::fs::create_dir_all(&wrapper_dir)
                    .await
                    .context("Failed to create entrypoints directory for entrypoint wrapper")?;

                let wrapper_host_path = wrapper_dir.join("entrypoint-wrapper.sh");
                tokio::fs::write(&wrapper_host_path, script_content.as_bytes())
                    .await
                    .with_context(|| {
                        format!(
                            "Failed to write entrypoint wrapper script to '{}'",
                            wrapper_host_path.display()
                        )
                    })?;

                // Make the script executable
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let perms = std::fs::Permissions::from_mode(0o755);
                    tokio::fs::set_permissions(&wrapper_host_path, perms)
                        .await
                        .with_context(|| {
                            format!(
                                "Failed to set executable permissions on wrapper script '{}'",
                                wrapper_host_path.display()
                            )
                        })?;
                }

                // Add a bind mount from the host file to the wrapper path inside the container
                let host_path = wrapper_host_path.display().to_string();
                let mount_spec = format!(
                    "type=bind,{},{},readonly",
                    deacon_core::mount::format_mount_field("source", &host_path),
                    deacon_core::mount::format_mount_field("target", wrapper_path)
                );
                debug!(
                    host_path = %host_path,
                    container_path = %wrapper_path,
                    "Adding bind mount for entrypoint wrapper script"
                );
                merged_mounts.mounts.push(mount_spec);
            }

            // GPU access for the container about to be created: probed only when the
            // configuration's `hostRequirements.gpu` asks, and only here on the create
            // path, as the reference's `GU` does (reattach keeps what the container was
            // created with).
            let gpu_mode = deacon_core::gpu::resolve_gpu_request(
                docker,
                args.gpu_mode,
                deacon_core::gpu::GpuRequirement::classify(
                    config
                        .host_requirements
                        .as_ref()
                        .and_then(|hr| hr.gpu.as_ref()),
                ),
                args.ignore_host_requirements,
            )
            .await;

            // When `--auto-forward` is set, declared ports are routed to the detached
            // forwarder and must NOT also be statically `-p` published, so Docker and
            // the daemon never contend for the same host port (FR-006). Capture the
            // declared specs first (for the forwarder), then publish via a config clone
            // with the ports stripped — the unmodified `config` is still used for the
            // result/report so the stdout contract is unchanged (FR-010).
            let auto_forward_declared: Vec<String> = if args.auto_forward {
                crate::commands::up::forward::declared_port_specs(&config, &[])
            } else {
                Vec::new()
            };
            // When replacing an existing container, reap its forwarder first so its
            // host ports are released before the replacement's forwarder allocates
            // (FR-014). No-op when no forwarder marker exists.
            if args.remove_existing_container {
                crate::commands::up::forward::reap_existing_forwarders(
                    docker,
                    identity,
                    args.user_data_folder.as_deref(),
                )
                .await;
            }

            let stripped_config;
            let config_for_create: &DevContainerConfig = if args.auto_forward {
                let mut c = config.clone();
                c.forward_ports = None;
                c.app_port = None;
                stripped_config = c;
                &stripped_config
            } else {
                &config
            };

            // #322: stamp the merged `devcontainer.metadata` on the container so config
            // that lives only in devcontainer.json (esp. `remoteEnv`) survives on the
            // container and is recoverable by exec/read-configuration/set-up without the
            // workspace — matching the reference CLI. Informational label; never feeds
            // `devcontainerId` (see `ContainerIdentity::id_hash_labels`).
            //
            // `raw_config` is the configuration as authored: before variable substitution
            // and before the image-metadata merge (#373). The former keeps `${…}` templates
            // intact, as the reference records them; the latter keeps the base image's own
            // entries from being duplicated into the config entry — they are already present
            // as separate, earlier entries in the same array.
            let create_identity_owned;
            let create_identity: &ContainerIdentity = match config.image.as_deref() {
                Some(image_ref) => {
                    match super::merged_config::build_container_metadata_label(
                        docker,
                        image_ref,
                        // The inspect the metadata merge took of this same image; nothing
                        // has built over it since.
                        image_info
                            .as_ref()
                            .filter(|_| image_info_ref.as_deref() == Some(image_ref)),
                        raw_config,
                        resolved_features.as_deref().unwrap_or(&[]),
                        super::merged_config::config_entry_omissions(
                            args.omit_config_remote_env_from_metadata,
                        ),
                    )
                    .await
                    {
                        Some(json) => {
                            create_identity_owned = identity.clone().with_metadata_label(json);
                            &create_identity_owned
                        }
                        None => identity,
                    }
                }
                None => identity,
            };

            // `updateRemoteUserUID` (#1044): build the `-uid` image and create the container
            // from it, as the reference does right before `spawnDevContainer`
            // (`singleContainer.ts:42`). The image is final here and the configuration has
            // its metadata merged; the label above was read from the image the remap builds
            // ON, which the `-uid` image inherits unchanged. A failed build fails `up` before
            // anything is created.
            let uid_config;
            let config_for_create: &DevContainerConfig = match config.image.as_deref() {
                Some(image_ref) => {
                    let run_args_user = deacon_core::user_mapping::find_user_arg(config.run_args())
                        .or_else(|| config.container_user.clone());
                    match super::helpers::update_remote_user_uid(
                        &runtime.cli_docker(),
                        &config,
                        args,
                        image_ref,
                        image_info.as_ref(),
                        run_args_user.as_deref(),
                        workspace_folder,
                    )
                    .await?
                    {
                        Some(uid_image) => {
                            let mut c = config_for_create.clone();
                            c.image = Some(uid_image);
                            uid_config = c;
                            &uid_config
                        }
                        None => config_for_create,
                    }
                }
                None => config_for_create,
            };

            // Create container using DockerLifecycle trait.
            //
            // We pass `workspace_mount_source` (#67), not the raw workspace folder,
            // so the default workspace bind mount inside
            // `Docker::create_container` sources from the git root when
            // `--mount-workspace-git-root=true`. Container identity has already
            // been computed from the user's workspace folder above, so this only
            // affects the bind mount and not workspace+config hashing.
            let container_result = docker
                .up(
                    create_identity,
                    config_for_create,
                    &workspace_mount_source,
                    gpu_mode,
                    &merged_security,
                    &merged_mounts,
                    &entrypoint_chain,
                )
                .await;

            let container_duration = container_start_time.elapsed();
            let container_success = container_result.is_ok();
            let container_id = container_result
                .as_ref()
                .ok()
                .map(|(r, _)| r.container_id.clone());

            // Emit container create end event
            emit_progress_event(deacon_core::progress::ProgressEvent::ContainerCreateEnd {
                id: deacon_core::progress::ProgressTracker::next_event_id(),
                timestamp: deacon_core::progress::ProgressTracker::current_timestamp(),
                name: identity
                    .name
                    .clone()
                    .unwrap_or_else(|| "unnamed".to_string()),
                duration_ms: container_duration.as_millis() as u64,
                success: container_success,
                container_id,
            })?;

            // Record metrics
            if let Ok(tracker_guard) = args.progress_tracker.lock() {
                if let Some(tracker) = tracker_guard.as_ref() {
                    tracker.record_duration("container.create", container_duration);
                }
            }

            let (container_result, inspect) = container_result?;
            post_start_inspect = inspect;
            *container_in_hand = Some(container_result.container_id.clone());
            (
                container_result,
                config,
                resolved_features,
                auto_forward_declared,
            )
        }
    };

    if args.expect_existing_container && !container_result.reused {
        return Err(DeaconError::Docker(DockerError::ContainerNotFound {
            id: identity
                .name
                .clone()
                .unwrap_or_else(|| container_result.container_id.clone()),
        })
        .into());
    }

    debug!(
        "Container {} {} (image: {})",
        if container_result.reused {
            "reused"
        } else {
            "created"
        },
        container_result.container_id,
        container_result.image_id
    );

    // #371: whatever container this `up` REATTACHED to is the workspace's live generation,
    // so every OTHER container of this document that is still running was provisioned
    // before it. Since #882 an edited document reattaches rather than creating a
    // generation, so this sweeps up generations an older deacon created (they carry the
    // same id labels, which is how the lookup listed them).
    //
    // Deliberately run on every reattach, not only after a configuration change. Editing a
    // document and editing it back reuses the first generation rather than creating a
    // third, and that round trip would otherwise leave two containers running.
    //
    // Stopped, not removed (maintainer ruling 2026-08-07): ports and memory are released,
    // container-local state and volumes survive so a generation can be recovered with
    // `docker start`. `--remove-existing-container` remains the explicit removal path.
    // The stopped generations keep their in-container lifecycle markers, so one brought
    // back with `docker start` does not re-run its create-time hooks. Reattach created nothing, so the workspace listing that found
    // the container is still the whole candidate set and is swept instead of listing the
    // workspace again (#963).
    //
    // Not run on the CREATE path, as the reference runs no sweep at all. There the
    // id-label lookup has already listed this workspace and found no container of this
    // document (or `--remove-existing-container` removed every one it found, stopping
    // the rest of a removed Compose primary's project), and the sweep selects candidates
    // by those same labels, so it had nothing left to stop.
    //
    // The sweep is scoped to this document on every path, `--override-config` included
    // (#978). That flag used to widen it to the whole workspace, which stopped the
    // containers of OTHER documents — a sibling `--config` document's, which the
    // reference leaves running, and an `--override-config` container from a deacon
    // before #884 (released in v0.6.0-rc.3), which carries the override file as its
    // `devcontainer.config_file`. Both are left running now; `deacon down --all` stops
    // every container of the workspace.
    if let Some(lookup) = reattach_lookup.as_ref() {
        deacon_core::container::stop_superseded_containers_in_listing(
            docker,
            identity,
            deacon_core::container::CurrentContainer {
                container_id: Some(&container_result.container_id),
                compose_project: None,
            },
            lookup,
        )
        .await;
    }

    // Host-CA runtime injection (016, T026): stream the corporate bundle into
    // the running container and install it into the distro trust store BEFORE
    // any lifecycle hook runs, so onCreate/postCreate network calls trust the
    // proxy CA. Runs only when discovery produced a non-empty set; degrades to
    // env-var-only (already-set vars) on unsupported distro / non-root.
    if let Some(set) = host_ca_set {
        let _ = inject_runtime(runtime, &container_result.container_id, set).await?;
    }

    // Save container state for shutdown tracking
    let container_state = ContainerState {
        container_id: container_result.container_id.clone(),
        container_name: identity.name.clone(),
        image_id: container_result.image_id.clone(),
        shutdown_action: config.shutdown_action.clone(),
    };

    state_manager.save_container_state(workspace_hash, container_state)?;
    debug!(
        "Saved container state for workspace hash: {}",
        workspace_hash
    );

    // The reference's two one-time root patches, at the same point it applies them: after
    // the container is up, before the probe and before any lifecycle hook. First
    // `/etc/environment` gets the container's own `Config.Env` (#965) — never `remoteEnv`
    // — then `/etc/profile` is patched so the probe's login shell keeps the container's
    // PATH instead of the distribution's default (#844). Marker-guarded, so a reattach is
    // a no-op. `Config.Env` comes from the inspect taken after the container's last start
    // (the reattach's, or the create's running check), as does the probe's: neither path
    // makes an engine call for it.
    crate::commands::shared::etc_environment::apply_etc_patches(
        runtime,
        &container_result.container_id,
        args.container_system_data_folder.as_deref(),
        &post_start_inspect.env_list,
    )
    .await?;

    let config_user = config
        .remote_user
        .clone()
        .or_else(|| config.container_user.clone());
    let env_user_resolution = resolve_env_and_user_with_inspect(
        runtime,
        &container_result.container_id,
        None,
        config_user.clone(),
        config
            .effective_user_env_probe()
            .unwrap_or(args.default_user_env_probe),
        Some(config.remote_env()),
        cli_remote_env,
        cache_folder.as_deref(),
        Some(&post_start_inspect),
    )
    .await;

    // The reference's `containerSubstitute` runs here, over the whole configuration,
    // and fails the run on a `${containerEnv}` that names no variable (#916). An
    // empty map means the inspect failed; there is nothing to look anything up in.
    if !env_user_resolution.container_env.is_empty() {
        crate::commands::shared::container_substitution::ensure_container_lookups_name_a_variable(
            &config,
            workspace_folder,
            &env_user_resolution.container_env,
            Some(config_path),
        )?;
    }

    // #944: no host-side completion markers are read or cleared here. Which create-time
    // hooks and whether the dotfiles already ran is decided per container by the
    // reference's in-container markers (`core::container_markers`, #895), which record
    // the container's `Created` time. A new container — after `docker rm -f`,
    // `down --remove` or `--remove-existing-container` — has none, so everything runs
    // again; a reattached container keeps them, so a second `up` skips them, whatever
    // configuration the container was created from (#882). The host markers under
    // `~/.deacon/state/<workspace hash>/` were keyed by workspace and outlived the
    // container, so a brand-new container skipped its create-time hooks and dotfiles.

    // Execute lifecycle commands if not skipped
    // Pass resolved features for lifecycle command aggregation (feature commands execute before config)
    execute_lifecycle_commands(
        &container_result.container_id,
        &config,
        workspace_folder,
        args,
        env_user_resolution.effective_env.clone(),
        env_user_resolution.effective_user.clone(),
        cache_folder,
        resolved_features.as_deref().unwrap_or(&[]),
        Some(&identity.config_hash),
        runtime,
        // Host-side derivation is correct here: `up` created this container and
        // injected its workspace mount, so the derived path is the mounted one.
        None,
        env_user_resolution.probe.clone(),
        // Taken after the container's last start (see `reattach_existing_container`
        // and `DockerLifecycle::up`), as the `postStartCommand` marker requires.
        Some(post_start_inspect.clone()),
    )
    .await?;

    // Handle port events if requested
    if args.ports_events {
        handle_container_port_events(
            &container_result.container_id,
            &config,
            runtime,
            &args.redaction_config,
            &args.secret_registry,
            args.auto_forward,
            args.browser_setting.as_deref(),
        )
        .await?;
    }

    // Start the detached port forwarder if requested. Best-effort: a failure
    // warns but never fails `up` (FR-002, FR-025).
    if args.auto_forward {
        crate::commands::up::forward::spawn_or_adopt(
            args,
            &container_result.container_id,
            workspace_folder,
            config_path,
            &auto_forward_declared,
        )
        .await;
    }

    // Handle shutdown if requested
    if args.shutdown {
        handle_container_shutdown(
            &config,
            &container_result.container_id,
            state_manager,
            workspace_hash,
            runtime,
        )
        .await?;
    }

    info!("Traditional container up completed successfully");

    // Collect container information for JSON output. The same rule as the
    // Compose path, from one helper (#842).
    let remote_user = super::helpers::reported_remote_user(
        env_user_resolution
            .effective_user
            .as_deref()
            .or(config_user.as_deref()),
        &post_start_inspect,
    );

    // Spec default for the container workspace folder is
    // `/workspaces/${localWorkspaceFolderBasename}` (not a bare `/workspaces`).
    // Mirror the actual bind-mount target built in `Docker::create_container`,
    // which uses the basename of `workspace_mount_source` (the git-root mount
    // source under `--mount-workspace-git-root`), so the reported value always
    // matches what is really mounted inside the container.
    let remote_workspace_folder = super::helpers::default_remote_workspace_folder(
        workspace_folder,
        config.workspace_folder.as_deref(),
        args.mount_workspace_git_root,
    );

    // The document `up` reports gets the reference CLI's `containerSubstitute`
    // pass (#608): `config` up to here is the pass-1 configuration, resolved
    // BEFORE the container existed, so every `${containerEnv:*}` in it is still
    // a template. `resolve_env_and_user` already probed this container, so the
    // raw container environment is in hand and no second inspect is needed.
    // Applied to BOTH blocks, since `mergedConfiguration` is derived from the
    // same configuration and had the identical gap.
    let reported_config = if args.include_configuration || args.include_merged_configuration {
        crate::commands::shared::container_substitution::container_substituted_config(
            &config,
            workspace_folder,
            &deacon_core::container::compute_dev_container_id(&identity.id_hash_labels()),
            // An empty map means the inspect inside `resolve_env_and_user` failed
            // (it warns and carries on); pass `None` so the templates survive
            // rather than every one of them resolving to an empty string.
            Some(&env_user_resolution.container_env).filter(|env| !env.is_empty()),
            &remote_workspace_folder,
        )
    } else {
        config.clone()
    };

    // Serialize configuration if requested
    let configuration = if args.include_configuration {
        Some(serde_json::to_value(&reported_config)?)
    } else {
        None
    };

    let merged_configuration = if args.include_merged_configuration {
        // Use shared helper with injected runtime
        let options = inspect_for_merged_configuration(
            docker,
            &post_start_inspect,
            reported_config.image.as_deref(),
            None, // Single container, no service context
            resolved_features,
        )
        .await;
        Some(build_merged_configuration_with_options(
            &reported_config,
            config_path,
            options,
        )?)
    } else {
        None
    };

    Ok(UpContainerInfo {
        container_id: container_result.container_id.clone(),
        remote_user,
        remote_workspace_folder,
        compose_project_name: None,
        // Single container flow doesn't use compose profiles or external volumes
        effective_mounts: None,
        effective_env: None,
        profiles_applied: None,
        external_volumes_preserved: None,
        configuration,
        merged_configuration,
        injected_ca_subjects: host_ca_set.map(|s| s.subjects.clone()).unwrap_or_default(),
    })
}

/// Handle shutdown for container configurations
#[instrument(skip(config, state_manager))]
pub(crate) async fn handle_container_shutdown(
    config: &DevContainerConfig,
    container_id: &str,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    runtime: &ContainerRuntimeImpl,
) -> Result<()> {
    debug!("Handling shutdown for container: {}", container_id);

    let shutdown_action = config.shutdown_action.as_deref().unwrap_or("stopContainer");

    match shutdown_action {
        "none" => {
            debug!("Shutdown action is 'none', leaving container running");
        }
        "stopContainer" => {
            debug!("Stopping container due to shutdown action");
            let docker = runtime;
            docker.stop_container(container_id, Some(30)).await?;
            state_manager.remove_workspace_state(workspace_hash);
            info!("Container stopped and removed from state");
        }
        _ => {
            warn!(
                "Unknown shutdown action '{}', leaving container running",
                shutdown_action
            );
        }
    }

    Ok(())
}

/// The workspace's existing container for `up`, if it has one (#882).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExistingContainer {
    id: String,
    /// The `devcontainer.configHash` it was created with, when it carries one.
    config_hash: Option<String>,
}

/// The container [`find_existing_container`] chose, with what the lookup learned about
/// it on the way.
struct FoundContainer {
    existing: ExistingContainer,
    /// The lookup's inspect of `existing`, taken BEFORE any start.
    inspect: deacon_core::docker::ContainerInfo,
    /// The lookup itself: the workspace listing and every inspect it made.
    lookup: deacon_core::container::IdLabelLookup,
}

/// Find the container this `up` should start instead of creating one: the one whose id
/// labels (`devcontainer.local_folder` + `devcontainer.config_file`) name this workspace
/// and document, running or stopped. See [`pick_existing_container`] for the choice.
async fn find_existing_container(
    docker: &ContainerRuntimeImpl,
    identity: &ContainerIdentity,
) -> Result<Option<FoundContainer>> {
    let Some(lookup) = deacon_core::container::lookup_by_id_labels(
        docker,
        identity,
        deacon_core::container::IdLabelStates::AnyButRemoving,
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(existing) = pick_existing_container(lookup.matches.clone(), &identity.config_hash)
    else {
        return Ok(None);
    };
    let Some(inspect) = lookup.inspected.get(&existing.id).cloned() else {
        // Every match was inspected to become one; this cannot happen, and if it did the
        // container would be reported missing exactly as a failed re-inspect reports it.
        return Err(DeaconError::Docker(DockerError::ContainerNotFound {
            id: existing.id.clone(),
        })
        .into());
    };
    Ok(Some(FoundContainer {
        existing,
        inspect,
        lookup,
    }))
}

/// `--remove-existing-container`: remove every container the id labels name, whatever
/// configuration created it, so the one this `up` creates replaces it (#882). The
/// reference removes the container its id-label lookup found. This is the only removal:
/// the create that follows looks nothing up (see [`DockerLifecycle::up`]).
async fn remove_existing_containers(
    docker: &ContainerRuntimeImpl,
    identity: &ContainerIdentity,
) -> Result<()> {
    use deacon_core::container::ContainerOps;
    let found = deacon_core::container::find_by_id_labels(
        docker,
        identity,
        deacon_core::container::IdLabelStates::AnyButRemoving,
    )
    .await?
    .unwrap_or_default();
    for existing in found {
        // A Compose primary takes its project with it: its `depends_on` sidecars carry
        // none of deacon's labels, so once the primary is gone nothing else could find
        // them and they would stay running, holding the project network (#551). They are
        // stopped, not removed — only what the user named is removed (ruling 2026-08-07).
        let project = docker
            .inspect_container(&existing.id)
            .await?
            .and_then(|info| {
                info.labels
                    .get(deacon_core::container::LABEL_COMPOSE_PROJECT)
                    .cloned()
            })
            .filter(|project| !project.is_empty());
        info!(container_id = %existing.id, "Removing existing container");
        docker.remove_container(&existing.id).await?;
        if let Some(project) = project {
            let selector = format!(
                "{}={}",
                deacon_core::container::LABEL_COMPOSE_PROJECT,
                project
            );
            for member in docker.list_containers(Some(&selector)).await? {
                if member.state == "running" {
                    info!(
                        container_id = %member.id,
                        compose_project = %project,
                        "Stopping the rest of the removed container's Compose project"
                    );
                    docker.stop_container(&member.id, None).await?;
                }
            }
        }
    }
    Ok(())
}

/// Choose among the containers the id labels name, which arrive newest first.
///
/// The reference takes the first one the daemon lists. An older deacon could leave
/// several (it created a new container per configuration edit and stopped the previous
/// one), so the choice is narrowed first: a running one before a stopped one, and among
/// those one created from the current configuration before an older one. Within that,
/// the newest, as the reference does.
fn pick_existing_container(
    found: Vec<deacon_core::container::IdLabelMatch>,
    current_config_hash: &str,
) -> Option<ExistingContainer> {
    let rank = |m: &deacon_core::container::IdLabelMatch| {
        (
            m.running,
            m.config_hash.as_deref() == Some(current_config_hash),
        )
    };
    // `max_by_key` keeps the LAST maximum; reverse so ties go to the newest.
    let chosen = found.into_iter().rev().max_by_key(|m| rank(m))?;
    Some(ExistingContainer {
        id: chosen.id,
        config_hash: chosen.config_hash,
    })
}

/// Start the existing container and resolve the configuration against it, without
/// building anything (#882). The reference's reattach: `startExistingContainer`, then
/// the configuration merged with the container's own `devcontainer.metadata` label —
/// the record of what the container was actually built with.
///
/// Returns the inspect that describes the container from here on: the lookup's own when
/// the container was already running (nothing was started, so nothing moved), else the
/// one taken after the start. That is the only inspect the `postStartCommand` marker may
/// be keyed on.
async fn reattach_existing_container(
    docker: &ContainerRuntimeImpl,
    found: &FoundContainer,
    config: DevContainerConfig,
    identity: &ContainerIdentity,
    workspace_folder: &Path,
) -> Result<(
    deacon_core::container::ContainerResult,
    DevContainerConfig,
    deacon_core::docker::ContainerInfo,
)> {
    let existing = &found.existing;
    info!(
        container_id = %existing.id,
        "Found the workspace's existing container; starting it without building"
    );
    if existing.config_hash.is_none() {
        debug!(
            container_id = %existing.id,
            "The existing container carries no configHash label (deacon did not create it)"
        );
    }
    if deacon_core::container::config_hash_is_stale(
        existing.config_hash.as_deref(),
        &identity.config_hash,
    ) {
        warn!(
            container_id = %existing.id,
            "The existing container was created from an earlier version of this \
             configuration; run `deacon up --remove-existing-container` to rebuild it \
             with the changes"
        );
    }
    let (container_result, info) =
        deacon_core::docker::start_inspected_container(docker, &existing.id, found.inspect.clone())
            .await?;
    let substitution_context = deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
    let resolved = crate::commands::shared::container_metadata::resolve_config_against_container(
        &info,
        config,
        &substitution_context,
    );
    Ok((container_result, resolved.config, info))
}

#[cfg(test)]
mod existing_container_tests {
    use super::{ExistingContainer, pick_existing_container};
    use deacon_core::container::IdLabelMatch;

    fn m(id: &str, hash: Option<&str>, running: bool) -> IdLabelMatch {
        IdLabelMatch {
            id: id.to_string(),
            config_hash: hash.map(str::to_string),
            running,
            compose_project: None,
            compose_service: None,
            compose_config_files: None,
        }
    }

    fn picked(found: Vec<IdLabelMatch>) -> Option<String> {
        pick_existing_container(found, "current0").map(|c| c.id)
    }

    /// Nothing carries the id labels: `up` creates a container.
    #[test]
    fn none_found_picks_nothing() {
        assert_eq!(picked(vec![]), None);
    }

    /// #882's case: the one container was created before the document was edited. It is
    /// THE container — started again, not replaced — and its old hash travels with it so
    /// `up` can say the configuration changed.
    #[test]
    fn a_container_from_an_earlier_configuration_is_reattached() {
        assert_eq!(
            pick_existing_container(vec![m("old", Some("earlier0"), false)], "current0"),
            Some(ExistingContainer {
                id: "old".to_string(),
                config_hash: Some("earlier0".to_string()),
            })
        );
    }

    /// Generations an older deacon left behind: the running one wins over a newer
    /// stopped one.
    #[test]
    fn a_running_container_wins_over_a_newer_stopped_one() {
        assert_eq!(
            picked(vec![
                m("newer-stopped", Some("current0"), false),
                m("older-running", Some("earlier0"), true),
            ]),
            Some("older-running".to_string())
        );
    }

    /// Among stopped generations, the one built from the current configuration wins —
    /// editing a document and editing it back returns to the original container.
    #[test]
    fn among_stopped_ones_the_current_configuration_wins() {
        assert_eq!(
            picked(vec![
                m("newest", Some("earlier0"), false),
                m("matching", Some("current0"), false),
            ]),
            Some("matching".to_string())
        );
    }

    /// Otherwise the newest, which is what the reference's first-listed choice is.
    #[test]
    fn ties_go_to_the_newest() {
        assert_eq!(
            picked(vec![
                m("newest", Some("a0000000"), false),
                m("older", Some("b0000000"), false),
            ]),
            Some("newest".to_string())
        );
    }
}

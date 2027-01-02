//! Docker Compose flow for the up command.
//!
//! This module contains:
//! - `execute_compose_up` - Main compose up execution
//! - `execute_compose_lifecycle` - Full lifecycle phase set for compose, through
//!   the same engine the single-container path uses
//! - `handle_compose_shutdown` - Shutdown handling for compose

use super::args::{MountType, NormalizedMount, UpArgs};
use super::features_build::{
    FEATURE_TARGET_STAGE, FeatureBuildOutput, base_stage_for_features, buildkit_disabled,
    classic_feature_build_option_args, prepare_dockerfile_feature_build,
};
use super::helpers::handle_lockfile_post_build;
use super::lifecycle::{HostTrustArgs, execute_initialize_command};
use super::merged_config::{
    build_merged_configuration_with_options, inspect_for_merged_configuration,
};
use super::ports::handle_port_events;
use super::result::{EffectiveMount, UpContainerInfo};
use crate::commands::shared::lockfile::LockfilePolicy;
use anyhow::{Context, Result};
use deacon_core::IndexMap;
use deacon_core::compose::{
    ComposeBuildOverlay, ComposeManager, ComposeProject, FeatureBuildLayer, ServiceBuildPlan,
    ServiceBuildSection, ServiceShape, SynthesizedServiceBuild,
};
use deacon_core::compose_overrides::OverrideFolder;
use deacon_core::config::DevContainerConfig;
use deacon_core::container::ContainerIdentity;
use deacon_core::dockerfile_generator::push_inline_cache_build_arg;
use deacon_core::errors::{DeaconError, DockerError};
use deacon_core::host_ca::{CA_ENV_VARS, CorporateCaSet, HOST_CA_BUNDLE_PATH, inject_runtime};
use deacon_core::runtime::ContainerRuntimeImpl;
use deacon_core::start_event::{StartEventFilter, StartEventWatch};
use deacon_core::state::{ComposeState, StateManager};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{debug, info, instrument, warn};

/// Resolve the primary service container ID, retrying with capped exponential backoff
/// to absorb the brief window between `docker compose up` returning and the
/// container appearing in `docker compose ps`. Shared by the host-CA injection
/// step (before post-create) and the final result assembly.
///
/// The per-attempt delay is CAPPED. Uncapped doubling reached a 51-second single sleep and
/// ~102 s in total — absurd for absorbing a startup race, and newly reachable since T117
/// made deacon honor `overrideCommand`'s compose default: a service whose declared command
/// exits now legitimately produces no running container, and a user should not wait 102 s to
/// be told so. The capped schedule still covers ~13 s of startup jitter.
///
/// The exhaustion message names that cause, because it is by far the most likely one and it
/// has a one-line remedy.
async fn resolve_primary_container_id_with_retry(
    compose_manager: &ComposeManager,
    project: &ComposeProject,
) -> Result<String> {
    let mut attempts = 0;
    const MAX_ATTEMPTS: u32 = 10;
    const INITIAL_DELAY_MS: u64 = 100;
    const MAX_DELAY_MS: u64 = 2_000;

    loop {
        match compose_manager.get_primary_container_id(project).await? {
            Some(id) => break Ok(id),
            None if attempts < MAX_ATTEMPTS => {
                attempts += 1;
                let delay = Duration::from_millis(
                    INITIAL_DELAY_MS
                        .saturating_mul(2u64.saturating_pow(attempts - 1))
                        .min(MAX_DELAY_MS),
                );
                debug!(
                    "Waiting for container to be ready, attempt {}/{}, waiting {:?}",
                    attempts, MAX_ATTEMPTS, delay
                );
                tokio::time::sleep(delay).await;
            }
            None => {
                break Err(anyhow::anyhow!(
                    "No running container for compose service '{}' after starting the project \
                     (tried {} times). The most common cause is that the service's own command \
                     exited: on the compose path `overrideCommand` defaults to false, so the \
                     declared command runs and the container lives only as long as it does. \
                     Set \"overrideCommand\": true in devcontainer.json to keep the container \
                     alive instead.",
                    project.service,
                    MAX_ATTEMPTS
                ));
            }
        }
    }
}

/// Execute up for Docker Compose configurations
#[allow(clippy::needless_borrows_for_generic_args)] // config borrowed twice for serialization
#[allow(clippy::too_many_arguments)]
#[instrument(skip(
    config,
    raw_config,
    workspace_folder,
    args,
    state_manager,
    effective_env,
    runtime
))]
pub(crate) async fn execute_compose_up(
    config: &DevContainerConfig,
    raw_config: &DevContainerConfig,
    identity: &ContainerIdentity,
    workspace_folder: &Path,
    args: &UpArgs,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    effective_env: &IndexMap<String, String>,
    config_path: &Path,
    runtime: &ContainerRuntimeImpl,
    cache_folder: &Option<PathBuf>,
    host_ca_set: Option<&CorporateCaSet>,
    // Receives the primary service container's full id as soon as one is found
    // or started, so the caller can name it in the error document of a later
    // failure (#843).
    container_in_hand: &mut Option<String>,
) -> Result<UpContainerInfo> {
    debug!("Starting Docker Compose project");

    // Build options (cache flags + the resolved build-output mode) for the
    // feature-extended image builds below. Previously this path passed `None`,
    // which (a) ignored cache-from/cache-to/no-cache and (b) defaulted the build
    // output to Plain — so on a TTY the compose feature build dumped the raw
    // BuildKit firehose instead of the compact per-step view. Mirror the
    // single-container path (container.rs), which threads these through.
    let build_options = super::args::build_options_from_args(args);

    // The compose CLIENT must be the RESOLVED runtime binary, not the raw
    // `--docker-path` flag (#710). `binary_for` maps an untouched default to the
    // flavor's own name, so under `--runtime podman` with no explicit path
    // `args.docker_path` is still the literal "docker" — and every compose call
    // made with it ran `docker compose`, building the service image into DOCKER's
    // store while deacon reported success against podman. `runtime` is already
    // resolved here; take the binary from it.
    let runtime_cli = runtime.cli_docker();
    let runtime_bin = runtime_cli.runtime_path().to_string();
    // `--buildkit never` (or `DOCKER_BUILDKIT=0`) reaches Compose too. It used to
    // be parsed and then ignored on this path, so every Compose build ran on
    // BuildKit regardless. Every Compose invocation now carries `DOCKER_BUILDKIT=0`,
    // and the Feature build below stages its content as an image, since the
    // classic builder has no named build contexts.
    let buildkit_off = buildkit_disabled(args.buildkit.as_ref());
    // The override files `up` layers over the project's own (#1080) are persisted in
    // `--user-data-folder`, else the reference's temp cache folder, as the reference
    // persists them, so a later `up` can reuse them on reattach.
    let compose_manager = ComposeManager::for_runtime(&runtime_cli)
        .with_classic_builder(buildkit_off.is_some())
        .with_strictness(args.strictness)
        .with_override_folder(OverrideFolder::for_user_data_folder(
            args.user_data_folder.as_deref(),
        ));
    // Compose files resolve relative to the directory containing devcontainer.json
    // (the `.devcontainer` dir for the standard layout), not the workspace folder.
    let config_dir = config_path.parent().unwrap_or(workspace_folder);
    // `--env-file`s go in up front: they participate in resolving an authored
    // `name: ${VAR}` (#572), so a project created without them could land on a
    // different name than the one `exec`/`down` compute later.
    let mut project = compose_manager
        .create_project(config, workspace_folder, config_dir, &args.env_file)
        .await?;

    // #883: does this workspace's dev container already exist in that project? Found by
    // the id labels its primary service container carries, and counted only when it
    // belongs to the project just resolved — the reference looks a project up by name
    // (`findComposeContainer`), so a container left in a project under another name (an
    // older deacon's, or one a different `COMPOSE_PROJECT_NAME` chose) is not this
    // project's and is neither adopted nor reattached (#997). Such a container is a
    // superseded generation, which `stop_superseded_containers` below deals with.
    let existing_project = deacon_core::container::find_compose_project_by_id_labels(
        runtime,
        identity,
        &project.name,
        &project.service,
    )
    .await?;
    if let Some(existing) = &existing_project {
        if existing.config_hash.is_none() {
            debug!(
                project = %existing.project,
                "The existing Compose project carries no configHash label (deacon did not \
                 create it)"
            );
        }
        if !args.remove_existing_container
            && deacon_core::container::config_hash_is_stale(
                existing.config_hash.as_deref(),
                &identity.config_hash,
            )
        {
            warn!(
                project = %existing.project,
                "The existing Compose project was created from an earlier version of this \
                 configuration; run `deacon up --remove-existing-container` to rebuild it \
                 with the changes"
            );
        }
    }

    // Spec parity (#100): stamp the same deacon identity labels the
    // single-container path uses onto every compose service. Without these, VS
    // Code Dev Containers reconnect / `docker ps --filter
    // label=devcontainer.local_folder=<abs>` / `deacon exec --id-label` all
    // miss compose-managed containers. The identity is the canonical
    // (as-loaded) one computed by the caller (#187) — it must NOT be rebuilt
    // from the post-substitution `config` here, or the stamped `configHash`
    // could drift from what `exec`/`down` compute.
    for (key, value) in identity.labels() {
        project.deacon_labels.insert(key, value);
    }

    // Apply default workspace mount for Compose when consistency is provided
    // Per FR-001: workspace_mount_consistency MUST apply to both Docker and Compose outputs
    // This mirrors the Docker behavior in execute_docker_up().
    //
    // Spec parity (#67): when `--mount-workspace-git-root` is true, the
    // mount *source* walks up to the enclosing git root so git operations
    // inside the container work; otherwise the user's workspace folder.
    // Discovery has already used the user's path by this point.
    let mut additional_mounts = Vec::new();
    if args.workspace_mount_consistency.is_some() {
        let mount_source = if args.mount_workspace_git_root {
            deacon_core::workspace::resolve_workspace_root(workspace_folder)?
        } else {
            workspace_folder.to_path_buf()
        };
        let target_path = config.workspace_folder.clone().unwrap_or_else(|| {
            format!(
                "/workspaces/{}",
                mount_source
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("workspace")
            )
        });

        additional_mounts.push(deacon_core::compose::ComposeMount {
            mount_type: "bind".to_string(),
            source: mount_source.display().to_string(),
            target: target_path,
            read_only: false,
            consistency: args.workspace_mount_consistency.clone(),
        });
        debug!(
            "Added default workspace mount for Compose with consistency: {:?}",
            args.workspace_mount_consistency
        );
    }

    // `devcontainer.json` `mounts` (#266) and feature-contributed `mounts`
    // (#272) are folded into `additional_mounts` further below, AFTER
    // features are resolved (`feature_build`) — `merge_mounts` needs the
    // resolved features to fold their `mounts` in, mirroring the
    // single-container path (up/container.rs).

    // Apply `containerEnv` (config) + remote env (CLI, higher precedence) to
    // compose services. `config.container_env` was never read here at all —
    // only CLI `--remote-env` reached the compose service, unlike the
    // single-container path where `create_container` (docker.rs) reads
    // `config.container_env` directly. Found via the #267 parity suite.
    let mut merged_container_env: IndexMap<String, String> = IndexMap::new();
    // `config.container_env` is an `IndexMap` (#394), so iterating it yields the
    // order the author wrote. This used to insert in sorted-key order to work
    // around the `HashMap` it was — deterministic run-to-run, but still not the
    // authored order the reference renders. The sort is redundant now, and
    // keeping it would silently re-order what the author wrote.
    for (key, value) in config.container_env() {
        merged_container_env.insert(key.clone(), value.clone());
    }
    for (key, value) in effective_env {
        merged_container_env.insert(key.clone(), value.clone());
    }
    if !merged_container_env.is_empty() {
        project.additional_env = merged_container_env;
    }

    // Host-CA env (016, T028): synthesize the six CA env vars into the primary
    // service environment, insert-if-absent so user remoteEnv/containerEnv win
    // (FR-024). Applied after the user env above so user values take precedence.
    if host_ca_set.is_some() {
        for name in CA_ENV_VARS {
            project
                .additional_env
                .entry(name.to_string())
                .or_insert_with(|| HOST_CA_BUNDLE_PATH.to_string());
        }
    }

    // Mount/env injection is handled by ComposeManager::start_project(), which writes
    // ComposeProject::generate_injection_override()'s document to a persisted start
    // override file and passes it with `-f` (#1080).

    // Populate profiles from compose config.
    // Per spec §7: detect profiles for services in runServices and pass them
    // via --profile flags to all compose commands.
    // Uses `docker compose config --format json` (same pattern as external volumes).
    if let Err(e) = compose_manager.populate_profiles(&mut project).await {
        debug!(
            "Could not detect compose profiles (Docker may be unavailable): {}",
            e
        );
    }

    // Populate external volumes from compose config.
    // This enables tracking which volumes are external for validation and preservation.
    // Per spec: external volumes must not be replaced or mutated by injection.
    // Note: This operation requires Docker - if unavailable, we continue without
    // external volume information as this is non-blocking for the core up workflow.
    if let Err(e) = compose_manager
        .populate_external_volumes(&mut project)
        .await
    {
        debug!(
            "Could not populate external volumes (Docker may be unavailable): {}",
            e
        );
    }

    debug!("Created compose project: {:?}", project.name);

    // If we expect an existing project, fail fast when it's not running.
    if args.expect_existing_container {
        match compose_manager.is_project_running(&project).await {
            Ok(true) => { /* ok */ }
            Ok(false) => {
                return Err(DeaconError::Docker(DockerError::ContainerNotFound {
                    id: project.name.clone(),
                })
                .into());
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Is the project already running? Then there is nothing to start, but the rest of
    // `up` still happens, as in the reference, which skips only `startContainer` for a
    // running container and goes on to `setupInContainer` (`dockerCompose.ts`,
    // `_openDockerComposeDevContainer`): `initializeCommand`, the user-env probe and the
    // marker-gated lifecycle, where completed hooks are skipped and `postAttachCommand` and
    // any hook an earlier `up` deferred run (#968). Returning early here also skipped the
    // state save `down` relies on (#941).
    let already_running = !args.remove_existing_container
        && match compose_manager.is_project_running(&project).await {
            Ok(running) => running,
            Err(e) => {
                warn!(
                    "Failed to determine compose project state (continuing): {}",
                    e
                );
                false
            }
        };
    if already_running {
        debug!("Compose project {} is already running", project.name);
    }

    // Execute initializeCommand on host before starting compose operations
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

    // Remove the existing project's containers if requested, so the `up` below creates
    // fresh ones. Named volumes are kept: they hold data, and the project name is
    // unchanged, so the fresh project sees them. This used to STOP the
    // project, which `compose up` then simply started again whenever the rendered
    // project had not changed (#883).
    if args.remove_existing_container {
        debug!("Removing existing compose project containers");
        if let Err(e) = compose_manager.down_project(&project).await {
            warn!("Failed to remove existing project: {}", e);
        }
        // No host markers to clear (#944): the fresh containers carry no in-container
        // lifecycle markers, so their create-time hooks run.
    }

    // #883: the workspace already has this project and it is not all running, so start
    // it again — the reference's `up -d --no-recreate` — and build, render and create
    // nothing. Every step of the `else` arm is creation work: Features, the metadata
    // label, mounts, the rendered override and `compose up`, none of which may reach
    // containers that already exist. The configuration is resolved against the primary
    // container's own `devcontainer.metadata` label, as the single-container reattach
    // does (#882) — through `resolve_config_against_container`, which knows that a label
    // deacon stamped already holds the configuration's own entry. Folding it with
    // `merge_inspected_container_metadata` instead ran every configuration hook twice.
    // `merged_metadata` is `true` so the post-start fold below is skipped.
    let reattached =
        (existing_project.is_some() || already_running) && !args.remove_existing_container;
    let (feature_build, merged_config, merged_metadata, primary_inspect) = if reattached {
        if already_running {
            info!(
                project = %project.name,
                "Found the workspace's existing Compose project running; reattaching to it"
            );
        } else {
            info!(
                project = %project.name,
                "Found the workspace's existing Compose project; starting it without building"
            );
            // The override files the container was created with, read from its
            // `config_files` label, when they are all still on disk (#1080): the
            // reference's `checkForPersistedFile`. Reused, they recompose the project
            // exactly as it was created; missing, nothing is rendered in their place.
            let persisted = deacon_core::compose_overrides::persisted_overrides_for_reattach(
                existing_project
                    .as_ref()
                    .and_then(|existing| existing.config_files.as_deref()),
            )
            .await;
            compose_manager
                .start_existing_project(&project, persisted.as_deref())
                .await?;
        }
        // One inspect, after the start: it canonicalizes the id and is everything read
        // about the container from here on.
        let info = super::helpers::inspect_full_container(
            runtime,
            &resolve_primary_container_id_with_retry(&compose_manager, &project).await?,
        )
        .await?;
        let primary_container_id = info.id.clone();
        *container_in_hand = Some(primary_container_id.clone());
        let substitution_context =
            deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
        let resolved =
            crate::commands::shared::container_metadata::resolve_config_against_container(
                &info,
                config.clone(),
                &substitution_context,
            );
        (None, resolved.config, true, info)
    } else {
        // Bead 14a + 14b: when features are declared, install them by building a
        // feature-extended image and rewriting the target service's `image:` via
        // the existing injection override. Both the `image:` shape (14a) and the
        // `build:` shape (14b — user-authored Dockerfile + context) are supported.
        // Future work (per spec): thread resolved_features into merged_configuration.
        // Pause the interactive spinner around the feature build so the build's
        // streaming renderer owns stderr (otherwise the steady-tick spinner clobbers
        // the build progress).
        // A `build:` service with no Features is built by `compose up` itself, but the
        // reference inspects its base image first, as for every build, and fails the
        // run when that base cannot be inspected or pulled (#929) — before it creates
        // anything. With Features, `prepare_dockerfile_feature_build` does the same. An
        // `image:` service is obtained by `merge_image_metadata_and_inspect` below.
        // The image a Features-free `build:` service is built as, and the base image its
        // Dockerfile resolves to (#943). The base is where the configuration's metadata is
        // read from: the built image carries the configuration's own entry too, so folding
        // ITS label would count that entry twice.
        let mut built_service: Option<(String, Option<String>)> = None;
        // The build override the service was built with (#1080), which `compose up`
        // is composed with too, as the reference composes it.
        let mut build_override: Option<std::path::PathBuf> = None;
        // The configuration before any image metadata is folded in, for the re-resolution
        // against the created container below.
        let unmerged_config = config;
        if !config
            .features()
            .as_object()
            .is_some_and(|features| !features.is_empty())
        {
            let plan = compose_manager
                .get_command(&project)
                .extract_service_build_plan(&project.service)
                .await?;
            if let Some(plan) = plan.filter(|plan| plan.build.is_some()) {
                let base = crate::commands::build::resolve_compose_base_image(
                    &runtime.cli_docker(),
                    &plan,
                    &project,
                    config_path,
                    None,
                )
                .await?;
                super::merged_config::require_base_image(&runtime.cli_docker(), base.as_deref())
                    .await?;
                // Build the service BEFORE `compose up`, as the reference does for every
                // service (`buildAndExtendDockerCompose` runs `docker compose build` unless it
                // is reattaching). `compose up` would build a missing image itself, but the
                // image has to exist beforehand: `updateRemoteUserUID` builds its `-uid` image
                // FROM it (#1044), and its metadata is merged below like an `image:`
                // service's. It also means `--build-no-cache` reaches the builder (#933) and
                // an edited Dockerfile is rebuilt rather than an existing image reused.
                //
                // The image is built WITH its `devcontainer.metadata` label (#943): the base
                // image's entries plus the configuration's, as the reference writes them in the
                // `LABEL` of the stage it adds to the service's Dockerfile
                // (`containerFeatures.ts`, `getImageBuildOptions`) — and so does deacon: the
                // override names that document (`write_label_stage_dockerfile`), never a
                // `build.labels` value, which `buildx bake` would interpolate a second time.
                // `devcontainer.metadata` is left off when there is nothing to record, where the
                // reference writes no `LABEL`; deacon's own `org.deacon.localFolder` is always
                // written, so this service's image is always built through the label stage.
                // The container inherits it: the reference stamps no label of its own on a
                // `build:` service's container.
                let metadata_label = crate::commands::build::compose_metadata_label(
                    &runtime.cli_docker(),
                    base.as_deref(),
                    raw_config,
                    super::merged_config::config_entry_omissions(
                        args.omit_config_remote_env_from_metadata,
                    ),
                )
                .await;
                let local_folder_label = identity.image_local_folder_label();
                let label_stage =
                    match &plan.build {
                        Some(build) => write_label_stage_dockerfile(
                            &project,
                            build,
                            metadata_label.as_deref(),
                            local_folder_label.as_deref(),
                            &crate::commands::shared::feature_resolver::feature_staging_dst_folder(
                                &format!("{}-compose-{}", workspace_hash, project.service),
                            ),
                            // Podman runs its compose provider with
                            // `DOCKER_BUILDKIT=0` (#719).
                            runtime_cli.is_podman() || buildkit_off.is_some(),
                        )
                        .await?,
                        _ => None,
                    };
                let overlay = ComposeBuildOverlay {
                    service: &project.service,
                    synthesized_build: None,
                    feature_layer: match (&label_stage, &plan.build) {
                        (Some(stage), Some(build)) => Some(label_stage_layer(stage, build)),
                        _ => None,
                    },
                };
                let override_yaml = overlay.to_yaml();
                let no_cache = if args.build_no_cache {
                    vec!["--no-cache".to_string()]
                } else {
                    Vec::new()
                };
                // Stream Compose's build output to stderr (#1094): the reference sends
                // it to its log at Info level (`print: 'continuous'`), so the builder's
                // own failing-step lines appear ahead of the generic "An error occurred
                // building the Docker Compose images." Capturing it without a sink
                // discarded the cause. stdout stays the single result document.
                let _pause =
                    crate::commands::shared::progress::SpinnerPause::new(&args.progress_tracker);
                let renderer = crate::ui::build_render::BuildRenderer::for_captured_mode(
                    build_options.output_mode,
                    Vec::<&str>::new(),
                );
                let build_result = compose_manager
                    .build_service_with_override(
                        &project,
                        &project.service,
                        override_yaml.as_deref(),
                        &no_cache,
                        Some(&renderer),
                    )
                    .await;
                renderer.finish(build_result.is_ok());
                build_override = build_result
                    .with_context(|| {
                        format!("Failed to build Compose service '{}'", project.service)
                    })
                    .map_err(|e| {
                        super::result::describe_build_failure(
                            e,
                            super::result::BuildStage::COMPOSE_IMAGES,
                        )
                    })?;
                built_service =
                    Some((plan.built_image_name(&project.name, &project.service), base));
            }
        }

        let feature_build = {
            let _pause =
                crate::commands::shared::progress::SpinnerPause::new(&args.progress_tracker);
            install_features_for_compose(
                config,
                &compose_manager,
                &mut project,
                workspace_folder,
                config_path,
                workspace_hash,
                Some(&build_options),
                host_ca_set,
                &runtime.cli_docker(),
                buildkit_off,
                LockfilePolicy::from_flags(args.no_lockfile, args.frozen_lockfile),
                args.control_manifest.as_ref(),
            )
            .await
            .map_err(|e| {
                super::result::describe_build_failure(e, super::result::BuildStage::COMPOSE_IMAGES)
            })?
        };

        // Fold feature-contributed `containerEnv` into the compose service environment,
        // BELOW the configuration's own and the CLI's (already inserted above).
        //
        // The compose path never read `feature_build.combined_env` at all, so a Feature
        // declaring `containerEnv` had it baked into the feature-extended image but never
        // into the service's `environment:` block — while the single-container path applies
        // it in `up/container.rs`. `bhv-up-container-env-merge-precedence` is stated over
        // "the created container", not over one container shape, so the two paths disagreeing
        // is a nonconformance on this one. Must run here (after `feature_build`), the same
        // constraint the feature-`mounts` merge below is placed for.
        //
        // `or_insert` (never `insert`) is the precedence: configuration and CLI values
        // already present win the conflict, matching the single-container fix from 024 US5.
        // Keys are applied in sorted order so the rendered override block stays
        // deterministic run-to-run. Unlike `config.container_env` above — an `IndexMap`
        // carrying the order the AUTHOR wrote since #394 — this map is Feature-contributed
        // and is still a `HashMap`, so sorting is the only order available to it.
        if let Some(ref fb) = feature_build {
            let mut feature_env_keys: Vec<&String> = fb.combined_env.keys().collect();
            feature_env_keys.sort();
            for key in feature_env_keys {
                project
                    .additional_env
                    .entry(key.clone())
                    .or_insert_with(|| fb.combined_env[key].clone());
            }
        }

        // Lockfile graduation (PR-4b): mirror the single-container flow — write
        // the lockfile to disk, or byte-compare it in `--frozen-lockfile` mode.
        // Only runs when features were actually built (the compose path returns
        // `None` when no features are declared).
        if let Some(ref fb) = feature_build {
            handle_lockfile_post_build(args, config_path, &fb.lockfile).await?;
        }

        // The image the primary service container will actually RUN: the
        // feature-extended tag when Features were built, else the service's own
        // `image:`. Two things below need it — the `devcontainer.metadata` label
        // deacon stamps (#322) and the image-metadata merge (#448) — so it is
        // resolved once here rather than probed twice.
        let effective_image = match project
            .service_image_override
            .clone()
            .or_else(|| built_service.as_ref().map(|(built, _)| built.clone()))
        {
            Some(img) => Some(img),
            None => match compose_manager
                .get_command(&project)
                .extract_service_shape(&project.service)
                .await
            {
                Ok(ServiceShape::Image(img)) => Some(img),
                _ => None,
            },
        };

        // Spec parity (#448): fold the service image's `devcontainer.metadata` LABEL
        // into the configuration, at lower precedence than the user's
        // devcontainer.json — the SAME merge, at the same point in the flow (image
        // ready, before lifecycle and env resolution), that the single-container
        // path performs at `up/container.rs`. `merge_image_metadata_and_inspect`
        // stays the one implementation; there is no compose-specific re-reader.
        //
        // Without this a `remoteUser`, `remoteEnv` or lifecycle hook contributed
        // only by the service image was honored by `up`'s single-container path and
        // by every later `exec` / `run-user-commands` attach (#405), and silently
        // dropped by a compose `up`'s own lifecycle run. Measured against the pinned
        // reference CLI 0.87.0, which applies all three on the compose path.
        //
        // It runs BEFORE the label stamp below because it is what obtains the image:
        // a service `image:` that is not in the local store yet is pulled here
        // (#840), so the stamp reads the image's own entries too, instead of seeing
        // a cold store and recording none of them.
        //
        // `raw_config` — the pre-substitution config the stamped LABEL is built from
        // (#437) — is deliberately NOT merged into: the label records what the author
        // wrote, not what the image contributed.
        let (merged_config, effective_image_info) = match effective_image.as_deref() {
            // A Features-free `build:` service: before the container exists, the metadata
            // comes from the base image, as the reference's `imageBuildInfo.metadata` does,
            // and the built image is only inspected (#943); its own label already holds the
            // configuration's entry. After the start, the container's label is what counts
            // (see the re-resolution below).
            Some(img) if built_service.is_some() => {
                let base = built_service.as_ref().and_then(|(_, base)| base.as_deref());
                let merged = match base {
                    Some(base) => {
                        super::merged_config::merge_image_metadata_and_inspect(
                            &runtime.cli_docker(),
                            base,
                            config.clone(),
                        )
                        .await?
                        .0
                    }
                    None => config.clone(),
                };
                let info =
                    super::merged_config::inspect_or_pull_image(&runtime.cli_docker(), img).await?;
                (merged, Some(info))
            }
            Some(img) => {
                let (merged, info) = super::merged_config::merge_image_metadata_and_inspect(
                    &runtime.cli_docker(),
                    img,
                    config.clone(),
                )
                .await?;
                (merged, Some(info))
            }
            None => (config.clone(), None),
        };
        let config = &merged_config;

        // #322: stamp the merged `devcontainer.metadata` on the compose service
        // container too (via `deacon_labels`, applied by the injection override), so
        // config living only in devcontainer.json — esp. `remoteEnv` — survives and
        // is recoverable by exec/read-configuration/set-up `--container-id`, exactly
        // like the single-container path.
        //
        // Not for a Features-free `build:` service, whose container inherits the label its
        // image was just built with (#943), as the reference's does.
        if let Some(img) = effective_image
            .as_deref()
            .filter(|_| built_service.is_none())
        {
            if let Some(json) = super::merged_config::build_container_metadata_label(
                &runtime.cli_docker(),
                img,
                // The inspect the merge above just took of this same image.
                effective_image_info.as_ref(),
                raw_config,
                feature_build
                    .as_ref()
                    .map(|fb| fb.resolved_features.as_slice())
                    .unwrap_or(&[]),
                super::merged_config::config_entry_omissions(
                    args.omit_config_remote_env_from_metadata,
                ),
            )
            .await
            {
                project.deacon_labels.insert(
                    deacon_core::container::LABEL_DEVCONTAINER_METADATA.to_string(),
                    json,
                );
            }
        }

        // `updateRemoteUserUID` (#1044): build the `-uid` image and point the service at it
        // through the injection override's `image:`, as the reference does
        // (`dockerCompose.ts:413`). Only here, on the path that creates the project: a
        // reattach (above) builds nothing, as the reference's `noBuild` skips it. The
        // run user it falls back to is the service's own `user:`.
        if let Some(img) = effective_image.as_deref() {
            let service_user = compose_manager
                .get_command(&project)
                .extract_service_user(&project.service)
                .await
                .with_context(|| {
                    format!(
                        "Failed to read the `user` of Compose service '{}'",
                        project.service
                    )
                })?;
            if let Some(uid_image) = super::helpers::update_remote_user_uid(
                &runtime.cli_docker(),
                config,
                args,
                img,
                effective_image_info.as_ref(),
                service_user.as_deref(),
                workspace_folder,
            )
            .await?
            {
                project.service_image_override = Some(uid_image);
            }
        }

        // Apply `devcontainer.json` `mounts` (#266) and feature-contributed
        // `mounts` (#272) to the compose project. Run through `merge_mounts` in a
        // single call — same as the single-container path (up/container.rs) —
        // so config-vs-feature precedence and target-based dedup happen exactly
        // once. Must run here (after `feature_build`) so `resolved_features` is
        // available. Precedence overall: workspace < feature < config < CLI.
        let resolved_features_for_mounts: &[deacon_core::features::ResolvedFeature] = feature_build
            .as_ref()
            .map(|fb| fb.resolved_features.as_slice())
            .unwrap_or(&[]);
        if !config.mounts().is_empty() || !resolved_features_for_mounts.is_empty() {
            let mount_substitution_context = {
                let mut ctx = deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
                let id_labels: Vec<(String, String)> = identity.id_hash_labels();
                ctx.devcontainer_id = deacon_core::container::compute_dev_container_id(&id_labels);
                ctx
            };
            let merged_config_mounts = deacon_core::mount::merge_mounts(
                config.mounts(),
                resolved_features_for_mounts,
                Some(&mount_substitution_context),
            )
            .with_context(|| "Failed to merge devcontainer.json + feature mounts for compose")?;
            for mount_str in &merged_config_mounts.mounts {
                let mount = NormalizedMount::parse(mount_str).with_context(|| {
                    format!(
                        "Invalid mount specification in devcontainer.json/feature: {}",
                        mount_str
                    )
                })?;
                additional_mounts.push(normalized_mount_to_compose_mount(&mount));
            }
        }

        // Apply CLI mounts to compose project
        // Per CLAUDE.md: No silent fallbacks - fail fast on invalid mounts
        for mount_str in &args.mount {
            let mount = NormalizedMount::parse(mount_str)
                .with_context(|| format!("Invalid mount specification: {}", mount_str))?;
            additional_mounts.push(normalized_mount_to_compose_mount(&mount));
        }

        // Dedupe by target, last-wins, so later sources (feature, config, then
        // CLI) can override the workspace-consistency mount or each other for the
        // same target path — mirrors `merge_mounts`' union-by-target semantics
        // (`mount.rs`), which `generate_injection_override` does NOT do on its
        // own; it renders every `additional_mounts` entry verbatim.
        if !additional_mounts.is_empty() {
            project.additional_mounts = dedupe_compose_mounts_by_target(additional_mounts);
        }

        // Start the compose project. Properties Compose mode ignores (`runArgs`,
        // `appPort`, `workspaceMount`) were reported when the configuration was read
        // (`config_schema`, #1023).

        // What the merged configuration asks of the primary service's container —
        // `privileged`, `init`, `capAdd`, `securityOpt` from the configuration and every
        // Feature, the Features' entrypoints, and `containerUser` as the service's
        // `user:` (`dockerCompose.ts:525`, image metadata included) — rendered into the override exactly as
        // the reference renders `mergedConfig`'s into its own (`dockerCompose.ts:534-573`).
        // The same merge the single-container path applies (`up/container.rs`).
        let service_options = compose_service_options(
            config,
            feature_build
                .as_ref()
                .map(|fb| fb.resolved_features.as_slice())
                .unwrap_or(&[]),
            workspace_folder,
            identity,
        )?;

        // GPU access for the primary service about to be created: probed only when the
        // configuration's `hostRequirements.gpu` asks, as the reference's `IU` does when it
        // renders the creating override, and requested through that override's
        // `deploy.resources.reservations.devices` (`compose up` has no `--gpus` flag).
        let gpu_mode = deacon_core::gpu::resolve_gpu_request(
            runtime,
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

        // Subscribe to the runtime's `start` events BEFORE `compose up`, and block on the
        // primary service's own start after it — the reference's shape at
        // `dockerCompose.ts:359`, where `startEventSeen` is opened ahead of the up and
        // `await started` gates everything downstream, including the container-id lookup
        // itself.
        //
        // Matched by label rather than by id because there is no id yet: the container this
        // waits for is the one `compose up` is about to create. The two labels are Compose's
        // own, and are the pair the reference matches on.
        //
        // Reaching this line means a container is actually going to start: an
        // already-running project took the reattach branch above. See
        // `start_event` for the bound on the wait and why expiring is a warning rather than a
        // failure.
        let start_watch = StartEventWatch::open_or_warn(
            &runtime_bin,
            runtime_cli.global_args(),
            runtime_cli.is_podman(),
            StartEventFilter::for_labels(vec![
                (
                    "com.docker.compose.project".to_string(),
                    project.name.clone(),
                ),
                (
                    "com.docker.compose.service".to_string(),
                    project.service.clone(),
                ),
            ]),
            "compose primary service",
        )
        .await;

        let build_override = build_override.as_deref().or_else(|| {
            feature_build
                .as_ref()
                .and_then(|fb| fb.compose_build_override.as_deref())
        });
        compose_manager
            .start_project(&project, gpu_mode, &service_options, build_override)
            .await?;

        if let Some(watch) = start_watch {
            watch.wait_and_log().await;
        }

        info!("Compose project {} started successfully", project.name);

        // The primary service container's id, resolved once here and reused by
        // everything downstream that needs it — the host-CA injection (016, T027), the
        // lifecycle run below, and the result assembly. The retry absorbs the window
        // between `docker compose up` returning and the container appearing in
        // `docker compose ps`.
        //
        // The `updateRemoteUserUID` remap (#462) no longer happens here: since #1044 it is
        // the `-uid` image the service was created from, built above.
        //
        // `compose ps` reports the 12-character short id. It is canonicalized to the
        // full id here, once, so the result document names the container the way
        // the single-container path and the reference both do (#842).
        // The inspect that canonicalizes it is kept too, for everything read about the
        // container below (its labels, `Config.Env`, `Config.User`, mounts and the
        // `postStartCommand` marker's `State.StartedAt`): nothing below starts the
        // container again, so one inspect taken after `compose up` describes it.
        let primary_inspect = super::helpers::inspect_full_container(
            runtime,
            &resolve_primary_container_id_with_retry(&compose_manager, &project).await?,
        )
        .await?;
        *container_in_hand = Some(primary_inspect.id.clone());

        // A Features-free `build:` service (#943): what the lifecycle and the result
        // document go by is the label the CREATED container carries, as the reference
        // reads it (`getImageMetadataFromContainer`, after `startContainer`). That is the
        // label the service was just built with, or, when the configuration contributed
        // nothing to record and no label was written, whatever the image inherited — the
        // Dockerfile's own `LABEL` included. The pre-create merge from the base image above
        // served the `-uid` remap only, as the reference's `imageMetadata` does. The
        // container carries the workspace identity labels, so its label is read as the
        // complete record it is, and the configuration's own hooks are not queued twice.
        let merged_config = if built_service.is_some() {
            let substitution_context =
                deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
            crate::commands::shared::container_metadata::resolve_config_against_container(
                &primary_inspect,
                unmerged_config.clone(),
                &substitution_context,
            )
            .config
        } else {
            merged_config
        };
        (
            feature_build,
            merged_config,
            effective_image.is_some(),
            primary_inspect,
        )
    };
    let primary_container_id = primary_inspect.id.clone();
    let config = &merged_config;

    // #842: a service whose image was not known before `compose up` — a `build:`
    // service declaring no Features, which Compose itself builds — had nothing
    // merged above, so its image's `devcontainer.metadata` (a `remoteUser`, a
    // `remoteEnv`, lifecycle hooks) reached neither the lifecycle run nor the
    // result document. The container inherits the image's labels; read them now,
    // before the user mapping and every hook, as the reference does after it
    // starts the project. Skipped whenever the merge above ran, which would fold
    // the same entries twice.
    let post_start_config;
    let config = if !merged_metadata {
        post_start_config = super::merged_config::merge_inspected_container_metadata(
            &primary_inspect,
            config.clone(),
        );
        &post_start_config
    } else {
        config
    };

    // #371, compose half. The project name carries no configuration hash (#997), so an
    // edited configuration reattaches to the project the workspace already has, and a
    // second generation arises only from a project under another name (an older
    // deacon's, a different `COMPOSE_PROJECT_NAME`) or one another document brought up.
    // The project reached here — created, started again or found running — is the
    // workspace's live generation, so anything else this workspace still has live belongs
    // to a superseded generation (an edit, then an edit back, restores the original
    // project name and leaves the intermediate generation running).
    // Sweeping by project — not by deacon's own labels — is what reaches compose's
    // dependency services, which carry no `devcontainer.*` labels of ours; see
    // `stop_superseded_containers`. Stopped, not removed, per the same ruling.
    deacon_core::container::stop_superseded_containers(
        runtime,
        identity,
        deacon_core::container::CurrentContainer {
            container_id: Some(&primary_container_id),
            compose_project: Some(&project.name),
        },
    )
    .await;

    // Both are done once, when the container is created; a reattach finds them done,
    // as the single-container reattach does (#882, #883).
    if !reattached {
        if let Some(set) = host_ca_set {
            let _ = inject_runtime(runtime, &primary_container_id, set).await?;
        }
    }

    // Save compose state for shutdown tracking
    let compose_state = ComposeState {
        project_name: project.name.clone(),
        service_name: project.service.clone(),
        base_path: project.base_path.to_string_lossy().to_string(),
        compose_files: project
            .compose_files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        shutdown_action: config.shutdown_action.clone(),
    };

    state_manager.save_compose_state(workspace_hash, compose_state)?;
    debug!("Saved compose state for workspace hash: {}", workspace_hash);

    // Run the FULL lifecycle phase set through the same machinery the
    // single-container path uses (#460). This replaced a compose-local exec that
    // ran `postCreateCommand` only in its STRING form and queued no other phase,
    // so an array/object hook, an `onCreate`/`updateContent`/`postStart`/
    // `postAttach` hook, a Feature-contributed hook, and the phase markers were
    // all silently dropped on compose while `up`'s single-container path ran
    // them. There is one lifecycle engine (`up::lifecycle::execute_lifecycle_commands`
    // → `deacon_core::container_lifecycle`); the compose path is now a caller of
    // it, not a second implementation.
    //
    // The `--skip-post-create` guard that used to wrap this call is deliberately
    // gone even though that flag now defers EVERY phase (#476): the decision belongs
    // to `InvocationContext::should_skip_phase`, so compose and the single-container
    // path answer it the same way, and a second copy here could only drift. It also
    // keeps the flag from suppressing the compose-side work that is not a hook
    // (state save, port forwarding) the way a call-site gate would.
    execute_compose_lifecycle(
        &primary_container_id,
        config,
        identity,
        workspace_folder,
        args,
        &runtime_cli,
        effective_env,
        cache_folder,
        feature_build
            .as_ref()
            .map(|fb| fb.resolved_features.as_slice())
            .unwrap_or(&[]),
        reattached,
        &primary_inspect,
    )
    .await?;

    // Handle port forwarding and events
    if args.ports_events {
        handle_port_events(
            config,
            &project,
            &args.redaction_config,
            &args.secret_registry,
            &runtime_cli,
            args.auto_forward,
            args.browser_setting.as_deref(),
        )
        .await?;
    }

    // Handle shutdown if requested
    if args.shutdown {
        handle_compose_shutdown(
            config,
            &project,
            state_manager,
            workspace_hash,
            &runtime_cli,
        )
        .await?;
    }

    // Collect container information for JSON output. Already resolved (with
    // backoff) for the lifecycle run above.
    let container_id = primary_container_id;

    // Start the detached port forwarder for the primary service container if
    // requested. Declared `"service:port"` specs relay over the compose network
    // to the named service; auto-detection stays scoped to the primary service
    // (FR-023). Best-effort (FR-002, FR-025).
    if args.auto_forward {
        let declared = super::forward::declared_port_specs(config, &args.forward_ports);
        super::forward::spawn_or_adopt(
            args,
            &container_id,
            workspace_folder,
            config_path,
            &declared,
        )
        .await;
    }

    // The same rule as the single-container path, from one helper (#842).
    let remote_user = super::helpers::reported_remote_user(
        config
            .effective_remote_user()
            .or_else(|| config.effective_container_user())
            .as_deref(),
        &primary_inspect,
    );

    // Spec default is `/workspaces/${localWorkspaceFolderBasename}`, not a bare
    // `/workspaces`.
    let remote_workspace_folder = super::helpers::default_remote_workspace_folder(
        workspace_folder,
        config.workspace_folder.as_deref(),
        args.mount_workspace_git_root,
    );

    // Reported document gets the container-aware substitution pass (#608) —
    // same rule as the single-container path.
    let reported_config = if args.include_configuration || args.include_merged_configuration {
        crate::commands::shared::container_substitution::container_substituted_config(
            config,
            workspace_folder,
            &deacon_core::container::compute_dev_container_id(&identity.id_hash_labels()),
            Some(&primary_inspect.env),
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
        // Use shared helper with injected runtime (respects --docker-path)
        let options = inspect_for_merged_configuration(
            runtime,
            &primary_inspect,
            reported_config.image.as_deref(),
            Some(project.service.clone()),
            None, // Features not yet supported for compose flow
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

    // Capture effective mounts from compose project
    let effective_mounts = if project.additional_mounts.is_empty() {
        None
    } else {
        Some(
            project
                .additional_mounts
                .iter()
                .map(|m| {
                    let mut options = Vec::new();
                    if m.read_only {
                        options.push("ro".to_string());
                    }
                    if let Some(ref consistency) = m.consistency {
                        options.push(format!("consistency={}", consistency));
                    }
                    EffectiveMount {
                        source: m.source.clone(),
                        target: m.target.clone(),
                        options,
                    }
                })
                .collect(),
        )
    };

    // Capture effective env from compose project
    let effective_env = if project.additional_env.is_empty() {
        None
    } else {
        Some(
            project
                .additional_env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<HashMap<_, _>>(),
        )
    };

    // Capture profiles applied
    let profiles_applied = if project.profiles.is_empty() {
        None
    } else {
        Some(project.profiles.clone())
    };

    // Capture external volumes preserved
    let external_volumes_preserved = if project.external_volumes.is_empty() {
        None
    } else {
        Some(project.external_volumes.clone())
    };

    Ok(UpContainerInfo {
        container_id,
        remote_user,
        remote_workspace_folder,
        compose_project_name: Some(project.name.clone()),
        effective_mounts,
        effective_env,
        profiles_applied,
        external_volumes_preserved,
        configuration,
        merged_configuration,
        injected_ca_subjects: host_ca_set.map(|s| s.subjects.clone()).unwrap_or_default(),
    })
}

/// Run the full lifecycle phase set against a compose project's primary service
/// container, through the ONE lifecycle implementation
/// (`up::lifecycle::execute_lifecycle_commands`).
///
/// This is a caller of the shared engine, not a second engine: phase set and
/// ordering, every command form (string / array / object), Feature-contributed
/// commands, `--skip-post-create` / `--skip-non-blocking-commands` /
/// `--prebuild` / `waitFor` semantics, dotfiles and the `.devcontainer-state`
/// phase markers all come from there and are identical to the single-container
/// path. Everything this function owns is the two inputs that path resolves
/// differently: the lifecycle **user/env**, and the lifecycle **cwd**.
///
/// `config` is the configuration AFTER the service image's `devcontainer.metadata`
/// has been folded in (#448), so a `remoteUser`, `remoteEnv` or lifecycle hook
/// contributed only by the image reaches these phases exactly as it does on the
/// single-container path.
#[allow(clippy::too_many_arguments)]
#[instrument(skip(
    config,
    identity,
    args,
    cli_remote_env,
    resolved_features,
    primary_inspect
))]
async fn execute_compose_lifecycle(
    container_id: &str,
    config: &DevContainerConfig,
    identity: &ContainerIdentity,
    workspace_folder: &Path,
    args: &UpArgs,
    runtime_cli: &deacon_core::docker::CliRuntime,
    cli_remote_env: &IndexMap<String, String>,
    cache_folder: &Option<PathBuf>,
    resolved_features: &[deacon_core::features::ResolvedFeature],
    // The project was started again rather than created (#883).
    reattached: bool,
    // The primary container's inspect, taken after the project's last start.
    primary_inspect: &deacon_core::docker::ContainerInfo,
) -> Result<()> {
    debug!(
        "Executing lifecycle phases in compose container: {}",
        container_id
    );

    // Exec against the SAME CLI that created this compose project. That is the
    // invariant; what satisfies it changed in #710.
    //
    // This used to read `args.docker_path`, and the comment here recorded WHY:
    // on the Podman lane `--runtime podman` left `--docker-path` at its `docker`
    // default, so `docker compose` created the project in the DOCKER daemon and a
    // `podman exec` against it failed with `no container with name or ID … found`.
    // That was a compensation for the compose client ignoring the resolved
    // runtime — the "separate question" this comment used to defer is the bug
    // #710 fixed. `ComposeManager` is now built with `runtime_bin`, so following
    // the raw flag here would re-open the same split from the other side.
    //
    // `CliRuntime::with_runtime_path` still derives the flavor from the binary
    // name, so this client stays Podman-shaped when `runtime_bin` names podman.
    // The `--docker-arg` values travel with it, as they do with every client.
    let compose_runtime = ContainerRuntimeImpl::Docker(
        deacon_core::runtime::DockerRuntime::with_path(runtime_cli.runtime_path().to_string()),
    )
    .with_global_args(runtime_cli.global_args().to_vec());
    let runtime = &compose_runtime;

    // Resolve the hook's user and environment through the SAME shared helper the
    // single-container `up`, `exec` and `run-user-commands` use (CLAUDE.md
    // principle 6): probe → config `remoteEnv` → CLI `--remote-env`, with
    // `remoteUser` (else `containerUser`) as the exec user (#448).
    // The reference's one-time `/etc/environment` (#965) and `/etc/profile` (#844)
    // patches, before the probe and the hooks, exactly as on the single-container path.
    // The inspect they need, which the probe, the mount lookup and the completion markers
    // below share, is the one the caller took after the project's last start.
    crate::commands::shared::etc_environment::apply_etc_patches(
        runtime,
        container_id,
        args.container_system_data_folder.as_deref(),
        &primary_inspect.env_list,
    )
    .await?;

    let env_user = crate::commands::shared::env_user::resolve_env_and_user_with_inspect(
        runtime,
        container_id,
        None,
        config
            .effective_remote_user()
            .or_else(|| config.effective_container_user()),
        config
            .effective_user_env_probe()
            .unwrap_or(args.default_user_env_probe),
        Some(config.remote_env()),
        cli_remote_env,
        cache_folder.as_deref(),
        Some(primary_inspect),
    )
    .await;

    // The reference's `containerSubstitute` runs here, over the whole configuration,
    // and fails the run on a `${containerEnv}` that names no variable (#916).
    if !env_user.container_env.is_empty() {
        crate::commands::shared::container_substitution::ensure_container_lookups_name_a_variable(
            config,
            workspace_folder,
            &env_user.container_env,
            identity.config_file.as_deref(),
        )?;
    }

    // The lifecycle cwd, resolved against the RUNNING container rather than
    // derived host-side. deacon injects no workspace bind mount for compose (the
    // user's compose file provides it, or does not), so the single-container
    // derivation `/workspaces/<basename>` can name a directory the service never
    // mounts — and the core executor's `docker exec -w` hard-fails on a missing
    // cwd. `resolve_container_cwd` reads the container's actual mounts and falls
    // back to `/` for a compose config with no explicit `workspaceFolder`, which
    // is the reference's effective compose workspace (#294/#295).
    let mounts = primary_inspect.mounts.clone();
    // Always `Some` here: a compose config with no explicit `workspaceFolder` takes
    // the `/` branch. The fallback keeps that guarantee visible rather than implied.
    let container_workspace_folder = crate::commands::shared::resolve_container_cwd(
        config,
        workspace_folder,
        &mounts,
        args.mount_workspace_git_root,
        args.mount_git_worktree_common_dir,
    )
    .unwrap_or_else(|| "/".to_string());

    // #944: no host-side completion markers. The primary container's in-container
    // markers (#895) decide what has already run, so a reattach skips the create-time
    // hooks whatever document the project was created from (#883), and a recreated
    // project runs them again.
    super::lifecycle::execute_lifecycle_commands(
        container_id,
        config,
        workspace_folder,
        args,
        env_user.effective_env,
        env_user.effective_user,
        cache_folder,
        resolved_features,
        Some(&identity.config_hash),
        runtime,
        Some(container_workspace_folder),
        env_user.probe,
        // Taken after the project's last start, as the `postStartCommand` marker requires.
        Some(primary_inspect.clone()),
    )
    .await
}

/// Bead 14a + 14b: install features into a compose-based devcontainer.
///
/// Workflow when `config.features` is non-empty:
/// 1. Inspect the target service's shape via `docker compose config --format json`.
/// 2. For `image:` services, the base document is the reference's one-`FROM`
///    `FROM <image> AS dev_container_auto_added_stage_label`, built through
///    Compose over an empty context and tagged `vsc-<folder>-<sha256>` (#1082).
/// 3. For `build:` services, resolve `dockerfile` and `context` paths
///    relative to the compose file's directory (NOT the workspace), read the
///    user's Dockerfile, rewrite its final `FROM` to carry a stable alias via
///    `ensure_dockerfile_has_final_stage_name`, then build it through Compose
///    with the Feature stage appended (#629).
/// 4. In both cases, set `project.service_image_override` so the existing
///    injection override rewrites the target service's `image:` line to point
///    at the extended tag.
#[allow(clippy::too_many_arguments)]
#[instrument(skip(config, compose_manager, project, workspace_folder))]
async fn install_features_for_compose(
    config: &DevContainerConfig,
    compose_manager: &ComposeManager,
    project: &mut ComposeProject,
    workspace_folder: &Path,
    config_path: &Path,
    workspace_hash: &str,
    build_options: Option<&deacon_core::build::BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    buildkit_off: Option<&'static str>,
    lockfile_policy: LockfilePolicy,
    control_manifest: Option<&deacon_core::control_manifest::ControlManifestSource>,
) -> Result<Option<FeatureBuildOutput>> {
    let output = match resolve_compose_feature_image(
        config,
        compose_manager,
        project,
        workspace_folder,
        config_path,
        workspace_hash,
        build_options,
        host_ca_set,
        cli,
        buildkit_off,
        lockfile_policy,
        // `up` never publishes what it builds, so its images always carry the label.
        true,
        // `up` records `devcontainer.metadata` on the CONTAINER it creates, not on
        // this intermediate image, so it asks for no label here.
        None,
        control_manifest,
    )
    .await?
    {
        Some(o) => o,
        None => return Ok(None),
    };

    // `up` rewrites the target service's `image:` line to the extended tag so
    // the container runs with features installed.
    //
    // NOT qualified for the runtime, and #706 is the reason it must not be.
    // Prefixing `localhost/` here — podman's repository for locally built images,
    // and what the reference does for its `BASE_IMAGE` build-arg — was MEASURED to
    // break this path rather than fix it. A compose `image:` field is resolved by
    // the COMPOSE CLIENT, not by podman's short-name logic, and podman delegates
    // compose to `docker-compose` (its own `podman version` reports the provider:
    // `containers-storage docker-compose`). docker-compose parses `localhost/foo`
    // as registry host `localhost` and dials it:
    //
    // ```text
    // app Error Get "http://localhost/v2/": dial tcp [::1]:80: connect: connection refused
    // ```
    //
    // The reference's idiom does not transfer because its target is different: a
    // build-arg consumed by `podman build`, not a document key consumed by Compose.
    // See the `up`/compose row in parity/SPEC_STATUS.md for the open diagnosis.
    project.service_image_override = Some(output.image_tag.clone());
    Ok(Some(output))
}

/// Resolve (and build) the feature-extended image for a compose service, without
/// mutating the project. Shared by `up` (which then sets
/// `service_image_override` to run the extended image) and `build` (which tags
/// the produced image for the user and writes the lockfile). Returns `None` when
/// the config declares no features.
///
/// `buildkit_off` is [`buildkit_disabled`]'s answer for this invocation, and the
/// caller must have built `compose_manager` with
/// `with_classic_builder(buildkit_off.is_some())`, so the Compose build this runs
/// is on the builder the Feature layer is prepared for.
///
/// Both arms are built by Compose with a build override, as the reference builds
/// them (#629 for `build:`, #1082 for `image:`), so neither refuses because the
/// runtime has no buildx (#783's Compose half): Compose's built-in BuildKit client
/// serves the named build contexts. Only when BuildKit is switched off does it
/// build on the classic builder, with the content staged as an image.
#[allow(clippy::too_many_arguments)]
#[instrument(skip(
    config,
    compose_manager,
    project,
    workspace_folder,
    metadata_raw_config
))]
pub(crate) async fn resolve_compose_feature_image(
    config: &DevContainerConfig,
    compose_manager: &ComposeManager,
    project: &ComposeProject,
    workspace_folder: &Path,
    config_path: &Path,
    workspace_hash: &str,
    build_options: Option<&deacon_core::build::BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    buildkit_off: Option<&'static str>,
    lockfile_policy: LockfilePolicy,
    label_built_images: bool,
    metadata_raw_config: Option<super::features_build::MetadataLabelSource<'_>>,
    control_manifest: Option<&deacon_core::control_manifest::ControlManifestSource>,
) -> Result<Option<FeatureBuildOutput>> {
    // Nothing to install when features is missing or an empty object.
    let features_obj = match config.features().as_object() {
        Some(o) if !o.is_empty() => o,
        _ => {
            debug!("No features declared on compose config; skipping feature build");
            return Ok(None);
        }
    };
    debug!(
        feature_count = features_obj.len(),
        service = %project.service,
        "Resolving compose service shape for feature install"
    );

    // The uncollapsed view, because the `build:` arm needs the service's own
    // `build.args` to resolve a `FROM $ARG` (#629) and `ServiceShape` does not
    // carry them. The `image:`-wins routing below reproduces `ServiceShape`'s
    // collapse exactly, so which arm a service takes is unchanged.
    let plan = compose_manager
        .get_command(project)
        .extract_service_build_plan(&project.service)
        .await
        .with_context(|| {
            format!(
                "Failed to resolve compose service '{}' shape via `docker compose config`",
                project.service
            )
        })?;

    // Compose-flavored identity, namespaced by workspace+service so the staging
    // paths and content images it names do not collide with the single-container
    // path. The `image:` arm's produced image is named after the reference instead.
    let mut identity = ContainerIdentity::new(workspace_folder, config);
    identity.workspace_hash = format!("{}-compose-{}", workspace_hash, project.service);
    identity.label_built_images = label_built_images;

    let plan = plan.ok_or_else(|| {
        DeaconError::Runtime(format!(
            "Compose service '{}' not found in resolved compose config",
            project.service
        ))
    })?;

    let base = match (&plan.image, &plan.build) {
        // An authored `image:` wins over a `build:` alongside it, as it did when
        // this routed on `ServiceShape`.
        (Some(base_image), _) => ComposeFeatureBase::Image(base_image),
        (None, Some(build)) => ComposeFeatureBase::Build(build),
        (None, None) => {
            return Err(DeaconError::Runtime(format!(
                "Compose service '{}' has neither `image:` nor `build:`; cannot \
                 install features against an undefined base",
                project.service
            ))
            .into());
        }
    };
    // Boxed: inlining this future into `up`/`build` dispatch overflows the
    // compiler query depth on the MSRV toolchain.
    let output = Box::pin(build_compose_service_with_features(
        config,
        compose_manager,
        project,
        &plan,
        base,
        &identity,
        workspace_folder,
        config_path,
        build_options,
        host_ca_set,
        cli,
        buildkit_off,
        lockfile_policy,
        metadata_raw_config,
        control_manifest,
    ))
    .await?;

    info!(
        service = %project.service,
        extended_image = %output.image_tag,
        feature_count = output.resolved_features.len(),
        "Feature-extended image ready"
    );

    Ok(Some(output))
}

/// Where a `build:` service's build context and Dockerfile are, as Compose resolves
/// them: `build.context` relative to the directory of the compose file, and
/// `build.dockerfile` relative to the CONTEXT — NOT the workspace folder. When
/// multiple compose files are stacked, the first one's directory is used (`docker
/// compose` itself returns paths as if they were declared in the primary file).
fn service_dockerfile_path(
    project: &ComposeProject,
    build: &ServiceBuildSection,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let compose_dir = project
        .compose_files
        .first()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| project.base_path.clone());
    // Default context to `.` per compose schema.
    let context_path = resolve_compose_path(&compose_dir, build.context.as_deref().unwrap_or("."));
    // Default dockerfile to `Dockerfile` relative to the *context*.
    let dockerfile_path = resolve_compose_path(
        &context_path,
        build.dockerfile.as_deref().unwrap_or("Dockerfile"),
    );
    (context_path, dockerfile_path)
}

/// The file name the reference gives the document it builds a Compose service
/// from (`dockerCompose.ts`, `buildAndExtendDockerCompose`).
const LABEL_STAGE_DOCKERFILE: &str = "Dockerfile-with-features";

/// Write the reference's Features-free `Dockerfile-with-features` for a `build:`
/// service into `dir` and return its path, or `None` when there is no label to
/// record; [`label_stage_layer`] names it in the build override. Its labels are
/// `devcontainer.metadata` (`label_json`, left off when empty, as the reference
/// leaves it off) and deacon's own `org.deacon.localFolder` (`local_folder_label`,
/// [`ContainerIdentity::image_local_folder_label`]), which is deacon-only.
///
/// The document is the service's own Dockerfile with the stage the build stops at
/// named (its `build.target`, else the final stage, aliased if unnamed), followed
/// by one stage on top of it that carries only the `LABEL`s
/// — the reference's `getImageBuildOptions` (`containerFeatures.ts`), which it
/// builds for every `build:` service it labels. The reference names the base
/// through a `_DEV_CONTAINERS_BASE_IMAGE` build-arg; deacon names the stage
/// literally, as its Feature stage does, so the override need not carry an
/// `args:` key that Compose would merge into the author's (#629).
///
/// The label is the reason this exists. It cannot ride the override's
/// `build.labels`: Compose hands the build to `docker buildx bake`, which
/// interpolates the values a second time, and a `$` in the configuration as
/// authored then fails the build (see [`ComposeBuildOverlay`]).
///
/// On BuildKit, `dir` is also declared as a named build context
/// ([`LabelStage::contexts`]), for the reason #743 gave the Feature document one:
/// a Compose `build.dockerfile:` outside every declared context is a local read
/// `buildx bake` gates behind an `fs.read` entitlement, so Compose v2 (which hands
/// the build to bake) refuses it with `additional privileges requested`. The
/// reference declares nothing here and fails exactly so (#745); the context is
/// what makes the same document build. The classic builder
/// (`classic_builder`: `--buildkit never` / `DOCKER_BUILDKIT=0`, and always on
/// Podman, whose external compose provider runs with `DOCKER_BUILDKIT=0`, #719)
/// reads the file itself and rejects any additional context, so it gets none.
pub(crate) async fn write_label_stage_dockerfile(
    project: &ComposeProject,
    build: &ServiceBuildSection,
    label_json: Option<&str>,
    local_folder_label: Option<&str>,
    dir: &Path,
    classic_builder: bool,
) -> Result<Option<LabelStage>> {
    let instructions: Vec<String> = label_json
        .and_then(super::features_build::metadata_label_instruction)
        .into_iter()
        .chain(local_folder_label.and_then(super::features_build::local_folder_label_instruction))
        .collect();
    if instructions.is_empty() {
        return Ok(None);
    }
    let instruction = instructions.join("\n");
    let (_, dockerfile_path) = service_dockerfile_path(project, build);
    let content = tokio::fs::read_to_string(&dockerfile_path)
        .await
        .with_context(|| {
            format!(
                "Failed to read Dockerfile for compose service '{}' at {}",
                project.service,
                dockerfile_path.display()
            )
        })?;
    let (staged_content, base_stage) = base_stage_for_features(&content, build.target.as_deref())
        .with_context(|| {
        format!(
            "Failed to parse Dockerfile for compose service '{}' at {}",
            project.service,
            dockerfile_path.display()
        )
    })?;
    let mut document = staged_content;
    if !document.ends_with('\n') {
        document.push('\n');
    }
    document.push_str(&format!(
        "\nFROM {base_stage} AS {FEATURE_TARGET_STAGE}\n{instruction}\n"
    ));
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    let path = dir.join(LABEL_STAGE_DOCKERFILE);
    tokio::fs::write(&path, document.as_bytes())
        .await
        .with_context(|| format!("Failed to write {}", path.display()))?;
    debug!(
        dockerfile = %path.display(),
        "Wrote the devcontainer.metadata label stage for compose service '{}'",
        project.service
    );
    let contexts = if classic_builder {
        Vec::new()
    } else {
        vec![(LABEL_STAGE_CONTEXT.to_string(), dir.display().to_string())]
    };
    Ok(Some(LabelStage {
        dockerfile: path,
        contexts,
    }))
}

/// The named build context [`write_label_stage_dockerfile`] declares over the
/// directory holding its document. It is the name the Feature build gives the
/// same directory (`features_build::prepare_feature_layer`); the label stage
/// itself mounts nothing from it — declaring it is what grants the read.
const LABEL_STAGE_CONTEXT: &str = "dev_containers_feature_content_source";

/// A document [`write_label_stage_dockerfile`] wrote, and the build contexts the
/// override must declare for Compose to be allowed to read it.
#[derive(Debug)]
pub(crate) struct LabelStage {
    /// The `Dockerfile-with-features` to build the service from.
    pub dockerfile: PathBuf,
    /// `(name, path)` contexts covering [`Self::dockerfile`]'s directory; empty on
    /// the classic builder.
    pub contexts: Vec<(String, String)>,
}

/// The build-override layer naming a document [`write_label_stage_dockerfile`]
/// wrote. `target:` is named only when the service declared one of its own, as the
/// reference does; otherwise the label stage is the document's last and the build
/// ends there anyway.
pub(crate) fn label_stage_layer<'a>(
    stage: &'a LabelStage,
    build: &ServiceBuildSection,
) -> FeatureBuildLayer<'a> {
    FeatureBuildLayer {
        dockerfile: &stage.dockerfile,
        target: build.target.is_some().then_some(FEATURE_TARGET_STAGE),
        additional_contexts: &stage.contexts,
        cache_from: &[],
        cache_to: None,
        platform: None,
    }
}

/// The base a Compose service's Feature layer installs on.
enum ComposeFeatureBase<'a> {
    /// The service builds a Dockerfile of its own (`build:`).
    Build(&'a ServiceBuildSection),
    /// The service names only an image to pull (`image:`).
    Image(&'a str),
}

/// The stage name the reference gives an `image:` service's one-`FROM` base
/// document (`dockerCompose.ts`, `buildAndExtendDockerCompose`: `baseName`).
const IMAGE_SERVICE_BASE_STAGE: &str = "dev_container_auto_added_stage_label";

/// The base document the reference writes for an `image:` service extended with
/// Features: `FROM <image> AS dev_container_auto_added_stage_label` and a newline
/// (`dockerCompose.ts`, `buildAndExtendDockerCompose`, `if (!dockerfile)`).
fn image_service_base_dockerfile(image: &str) -> String {
    format!("FROM {image} AS {IMAGE_SERVICE_BASE_STAGE}\n")
}

/// Install the configuration's Features into a Compose service, by letting
/// COMPOSE drive the build — for a `build:` service and an `image:` service alike.
///
/// deacon prepares the merged base + Feature Dockerfile and hands Compose a
/// build override (a persisted file, #1080) naming only what it adds — the document to build, the stage to
/// stop at, and the named contexts the install stage mounts. Compose still
/// resolves the service, so its `build.context`, `build.args`, `build.labels` and
/// every other key the author wrote keep applying by construction.
///
/// Building it OUTSIDE Compose is what dropped them: a direct `docker buildx
/// build` sees only what deacon thought to forward, and `build.args` were not
/// forwarded — an `ARG` the service declared reached the reference's image and not
/// deacon's, invisibly, since both builds report success ([#629]). Enumerating the
/// keys would fix `args` and leave the next one to be discovered the same way.
/// This is also the reference CLI's own shape.
///
/// An `image:` service has no Dockerfile and no context, so the base document is
/// the reference's one-`FROM` [`image_service_base_dockerfile`], built over the
/// reference's empty context folder, and the override also names the image to
/// tag: `vsc-<folder>-<sha256>`, the reference's `getFolderImageName` (#265). Its
/// own `image:` is the pulled base, which a build must not clobber. This used to
/// be built outside Compose with the single-container builder, so the primary
/// container's `com.docker.compose.project.config_files` named no build override
/// where the reference's names one (#1082).
///
/// The produced image of a `build:` service is the one Compose names — the
/// service's authored `image:`, else `<project>-<service>` — not a deacon-private
/// tag, which is again what the reference produces.
///
/// [#629]: https://github.com/get2knowio/deacon/issues/629
#[allow(clippy::too_many_arguments)]
async fn build_compose_service_with_features(
    config: &DevContainerConfig,
    compose_manager: &ComposeManager,
    project: &ComposeProject,
    plan: &ServiceBuildPlan,
    base: ComposeFeatureBase<'_>,
    identity: &ContainerIdentity,
    workspace_folder: &Path,
    config_path: &Path,
    build_options: Option<&deacon_core::build::BuildOptions>,
    host_ca_set: Option<&CorporateCaSet>,
    cli: &deacon_core::docker::CliRuntime,
    buildkit_off: Option<&'static str>,
    lockfile_policy: LockfilePolicy,
    metadata_raw_config: Option<super::features_build::MetadataLabelSource<'_>>,
    control_manifest: Option<&deacon_core::control_manifest::ControlManifestSource>,
) -> Result<FeatureBuildOutput> {
    // No buildx probe here. Compose builds this service, and Compose does not
    // need buildx: without the plugin it builds with its own BuildKit client,
    // which serves the named build contexts below. MEASURED on docker 29.9.2 with
    // Compose 2.40.3 and the buildx plugin removed: the reference and deacon both
    // build the Feature into the image. deacon used to refuse here with
    // `BuildKit is required for feature installation` (#783's Compose half).
    //
    // With BuildKit switched off (`buildkit_off`), Compose runs with
    // `DOCKER_BUILDKIT=0` and builds on the classic builder, which has no named
    // build contexts. What that builder cannot honour is refused now, before any
    // Feature is downloaded, for the same reasons as the single-container path.
    if let Some(why) = buildkit_off {
        classic_feature_build_option_args(why, build_options, host_ca_set)?;
    }

    // The base document, the stage the Features install on, the service's own
    // `build.target` and `build.args`, and how to name the base in a diagnostic.
    let (staged_content, base_stage, service_target, declared_build_args, base_desc) = match base {
        ComposeFeatureBase::Build(build) => {
            let (context_path, dockerfile_path) = service_dockerfile_path(project, build);

            info!(
                service = %project.service,
                context = %context_path.display(),
                dockerfile = %dockerfile_path.display(),
                target = ?build.target,
                "Building feature-extended image for compose service (build: shape)"
            );

            let dockerfile_content = tokio::fs::read_to_string(&dockerfile_path)
                .await
                .with_context(|| {
                    format!(
                        "Failed to read Dockerfile for compose service '{}' at {}",
                        project.service,
                        dockerfile_path.display()
                    )
                })?;

            // The stage the Features install on: the service's `build.target` when
            // it declares one — that is the image the author asked for — else the
            // document's final stage, aliased if unnamed.
            let (staged_content, base_stage) =
                base_stage_for_features(&dockerfile_content, build.target.as_deref())
                    .with_context(|| {
                        format!(
                            "Failed to parse Dockerfile for compose service '{}' at {}",
                            project.service,
                            dockerfile_path.display()
                        )
                    })?;

            let declared_build_args: HashMap<String, String> = build
                .args
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            (
                staged_content,
                base_stage,
                build.target.as_deref(),
                declared_build_args,
                format!("Dockerfile {}", dockerfile_path.display()),
            )
        }
        ComposeFeatureBase::Image(image) => {
            info!(
                service = %project.service,
                base_image = %image,
                "Building feature-extended image for compose service (image: shape)"
            );
            (
                image_service_base_dockerfile(image),
                IMAGE_SERVICE_BASE_STAGE.to_string(),
                None,
                HashMap::new(),
                format!("image {image}"),
            )
        }
    };
    let is_image_service = matches!(base, ComposeFeatureBase::Image(_));

    let prepared_build = prepare_dockerfile_feature_build(
        config,
        identity,
        &staged_content,
        &base_stage,
        config_path,
        service_target,
        &declared_build_args,
        host_ca_set,
        cli,
        lockfile_policy,
        metadata_raw_config,
        control_manifest,
        // Podman runs its external compose provider with `DOCKER_BUILDKIT=0`, which
        // pins docker-compose to the classic builder — no additional build contexts,
        // so the Feature content has to arrive as an image instead (#719). This is
        // the reference's own switch (`dockerCompose.ts:191`, `!params.isPodman`),
        // and it is scoped to COMPOSE: the single-container podman path builds with
        // `podman build` directly and keeps its build contexts. `buildkit_off`
        // pins docker-compose to the classic builder the same way, with
        // `DOCKER_BUILDKIT=0` on the invocation.
        //
        // The merged Dockerfile stays inside the content directory (#743). The
        // classic builder does not gate that read, so the placement is harmless.
        if cli.is_podman() || buildkit_off.is_some() {
            Some(cli)
        } else {
            None
        },
        build_options.is_some_and(|o| o.omit_syntax_directive),
        build_options.and_then(|o| o.platform.as_deref()),
    )
    .await
    .with_context(|| {
        format!(
            "Failed to prepare the feature layer for compose service '{}' using {}",
            project.service, base_desc
        )
    })?;
    // `devcontainer.metadata` is a `LABEL` at the end of the Feature stage, where the
    // reference writes it (`#{devcontainerMetadata}` in its Feature Dockerfile), and
    // NOT a `build.labels` value in the override: Compose hands the build to `buildx
    // bake`, which interpolates the override's values a second time and fails on the
    // `${devcontainerId}` a Feature's metadata carries (see `ComposeBuildOverlay`).
    if let Some(label) = &prepared_build.metadata_label {
        super::features_build::append_metadata_label_instruction(
            &prepared_build.dockerfile_path,
            label,
        )
        .await?;
    }
    // deacon's own `org.deacon.localFolder`, in the same document for the same reason.
    if let Some(instruction) = identity
        .image_local_folder_label()
        .as_deref()
        .and_then(super::features_build::local_folder_label_instruction)
    {
        super::features_build::append_dockerfile_instruction(
            &prepared_build.dockerfile_path,
            &instruction,
        )
        .await?;
    }

    let default_options = deacon_core::build::BuildOptions::default();
    let options = build_options.unwrap_or(&default_options);
    // An `image:` service builds nothing of its own, so the override supplies the
    // image to tag and the (empty) context, as the reference's does.
    let image_service_build = if is_image_service {
        Some((
            // The reference's name for this image, `vsc-<folder>-<sha256>` (#265): its
            // override for an `image:` service with Features writes exactly this, and
            // on reusing a stopped container it re-derives the name and inspects it. A
            // container deacon created under any other name is one the reference finds
            // and then fails on (`docker pull vsc-…`). Keyed on the workspace folder
            // alone, as there, so `up` and `build` produce the same name.
            deacon_core::reference_image_name::workspace_image_name(workspace_folder),
            compose_manager
                .empty_build_context_dir()
                .await
                .with_context(|| {
                    format!(
                        "Failed to create the empty build context for compose service '{}'",
                        project.service
                    )
                })?,
        ))
    } else {
        None
    };
    let overlay = ComposeBuildOverlay {
        service: &project.service,
        synthesized_build: image_service_build
            .as_ref()
            .map(|(image_name, context_dir)| {
                SynthesizedServiceBuild {
                    image_name,
                    context_dir,
                    // The Feature layer names the document.
                    dockerfile: None,
                }
            }),
        feature_layer: Some(FeatureBuildLayer {
            dockerfile: &prepared_build.dockerfile_path,
            // A `build:` service may name a `target` of its own, which would stop
            // the build short of the Features. An `image:` service's document ends
            // at the Feature stage, and the reference names no `target:` for it.
            target: (!is_image_service).then_some(FEATURE_TARGET_STAGE),
            additional_contexts: &prepared_build.prepared.build_contexts,
            cache_from: &options.cache_from,
            cache_to: options.cache_to.as_deref(),
            platform: options.platform.as_deref(),
        }),
    };
    let override_yaml = overlay.to_yaml();
    if let Some(yaml) = &override_yaml {
        debug!("Compose feature-build override:\n{}", yaml);
    }

    // What has no place in the document: flags `docker compose build` takes itself.
    //
    // `BUILDKIT_INLINE_CACHE` rides the invocation, not an `args:` key in the
    // override. The reference writes that build-arg into its override when
    // BuildKit is on (`dockerCompose.ts`). Putting `args:` in this override
    // would also be a merge of the service's own build args, which this
    // document is deliberately not (#629). The classic builder (podman,
    // `--buildkit never`) does not get the arg, and neither does a
    // `type=inline` cache export.
    let mut extra_args = Vec::new();
    if buildkit_off.is_none() && !cli.is_podman() {
        push_inline_cache_build_arg(&mut extra_args, options.cache_to.as_deref());
    }
    if options.no_cache {
        extra_args.push("--no-cache".to_string());
    }
    if let Some(builder) = &options.builder {
        extra_args.push("--builder".to_string());
        extra_args.push(builder.clone());
    }

    let renderer = crate::ui::build_render::BuildRenderer::for_captured_mode(
        options.output_mode,
        prepared_build
            .prepared
            .resolved_features
            .iter()
            .map(|f| f.id.as_str()),
    );
    let build_result = compose_manager
        .build_service_with_override(
            project,
            &project.service,
            override_yaml.as_deref(),
            &extra_args,
            Some(&renderer),
        )
        .await;
    renderer.finish(build_result.is_ok());
    // Before the `?` below, so a FAILED compose build reclaims its staged content
    // image too — that is the path the leak would otherwise hide on (#719).
    crate::commands::up::features_build::drop_feature_content_image(
        cli,
        prepared_build.prepared.feature_content_image.as_deref(),
    )
    .await;
    let compose_build_override = build_result.with_context(|| {
        format!(
            "Failed to build feature-extended image for compose service '{}' \
             using {}",
            project.service, base_desc
        )
    })?;

    let image_tag = match image_service_build {
        Some((image_name, _)) => image_name,
        None => plan.built_image_name(&project.name, &project.service),
    };
    info!(
        service = %project.service,
        image = %image_tag,
        "Compose built the feature-extended service image"
    );

    Ok(FeatureBuildOutput {
        image_tag,
        combined_env: prepared_build.prepared.combined_env,
        resolved_features: prepared_build.prepared.resolved_features,
        lockfile: prepared_build.prepared.lockfile,
        metadata_label: prepared_build.metadata_label,
        compose_build_override,
    })
}

/// Resolve a path expressed in a compose file relative to the compose file's
/// directory (or its `context` for Dockerfile resolution). Absolute inputs are
/// returned unchanged. Centralized here so the `build:` arm and any unit tests
/// share the same compose-semantic resolution.
fn resolve_compose_path(base: &Path, candidate: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(candidate);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Map a validated CLI/config mount into the compose project's mount shape.
/// Shared by the `devcontainer.json` `mounts` (#266) and CLI `--mount` loops
/// in [`execute_compose_up`] so both normalize identically.
fn normalized_mount_to_compose_mount(
    mount: &NormalizedMount,
) -> deacon_core::compose::ComposeMount {
    deacon_core::compose::ComposeMount {
        mount_type: match mount.mount_type {
            MountType::Bind => "bind".to_string(),
            MountType::Volume => "volume".to_string(),
            MountType::Tmpfs => "tmpfs".to_string(),
        },
        source: mount.source.clone(),
        target: mount.target.clone(),
        read_only: mount.read_only,
        consistency: mount.consistency.clone(),
    }
}

/// The [`ComposeServiceOptions`](deacon_core::compose::ComposeServiceOptions) for the
/// primary service: the configuration's and the Features' security settings merged by
/// [`merge_security_options`](deacon_core::features::merge_security_options), and the
/// Features' entrypoints in installation order, with `${devcontainerId}` and the other
/// variables substituted as the single-container path substitutes them (#124).
fn compose_service_options(
    config: &DevContainerConfig,
    features: &[deacon_core::features::ResolvedFeature],
    workspace_folder: &Path,
    identity: &deacon_core::container::ContainerIdentity,
) -> Result<deacon_core::compose::ComposeServiceOptions> {
    let security = deacon_core::features::merge_security_options(config, features);
    let mut entrypoints = Vec::new();
    if features.iter().any(|f| f.metadata.entrypoint.is_some()) {
        let mut ctx = deacon_core::variable::SubstitutionContext::new(workspace_folder)?;
        ctx.devcontainer_id =
            deacon_core::container::compute_dev_container_id(&identity.id_hash_labels());
        let mut report = deacon_core::variable::SubstitutionReport::new();
        for feature in features {
            if let Some(ep) = feature.metadata.entrypoint.as_deref() {
                entrypoints.push(
                    deacon_core::variable::VariableSubstitution::substitute_string(
                        ep,
                        &ctx,
                        &mut report,
                    ),
                );
            }
        }
    }
    Ok(deacon_core::compose::ComposeServiceOptions {
        privileged: security.privileged,
        init: security.init,
        cap_add: security.cap_add,
        security_opt: security.security_opt,
        entrypoints,
        // `${user ? … : ''}`: an empty string writes nothing, as any other falsy value.
        user: config
            .effective_container_user()
            .filter(|user| !user.is_empty()),
    })
}

/// Dedupe compose mounts by target path, last-wins, preserving each target's
/// original position. Mirrors `merge_mounts`' union-by-target semantics
/// (`deacon_core::mount`), which `generate_injection_override` does NOT apply
/// on its own — it renders every `additional_mounts` entry verbatim. Without
/// this, a later mount source (config, then CLI) for the same target would be
/// appended alongside the earlier one instead of overriding it.
fn dedupe_compose_mounts_by_target(
    mounts: Vec<deacon_core::compose::ComposeMount>,
) -> Vec<deacon_core::compose::ComposeMount> {
    let mut by_target: IndexMap<String, deacon_core::compose::ComposeMount> = IndexMap::new();
    for mount in mounts {
        by_target.insert(mount.target.clone(), mount);
    }
    by_target.into_values().collect()
}

/// Handle shutdown for compose configurations
#[instrument(skip(config, state_manager, runtime_cli))]
pub(crate) async fn handle_compose_shutdown(
    config: &DevContainerConfig,
    project: &ComposeProject,
    state_manager: &mut StateManager,
    workspace_hash: &str,
    runtime_cli: &deacon_core::docker::CliRuntime,
) -> Result<()> {
    debug!("Handling shutdown for compose project: {}", project.name);

    let shutdown_action = config.shutdown_action.as_deref().unwrap_or("stopCompose");

    match shutdown_action {
        "none" => {
            debug!("Shutdown action is 'none', leaving compose project running");
        }
        "stopCompose" => {
            debug!("Stopping compose project due to shutdown action");
            let compose_manager = ComposeManager::for_runtime(runtime_cli);
            compose_manager.stop_project(project).await?;
            state_manager.remove_workspace_state(workspace_hash);
            info!("Compose project stopped and removed from state");
        }
        _ => {
            warn!(
                "Unknown shutdown action '{}', leaving compose project running",
                shutdown_action
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_in(dir: &Path) -> ComposeProject {
        ComposeProject {
            name: "ws".to_string(),
            base_path: dir.to_path_buf(),
            compose_files: vec![dir.join("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: None,
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        }
    }

    /// `devcontainer.metadata` reaches a Compose-built image as a `LABEL` in the
    /// Dockerfile the build override names — never as a `build.labels` value in the
    /// override itself, which `docker buildx bake` (Compose's builder) interpolates
    /// a second time: the `$${devcontainerId}` a docker-in-docker Feature's metadata
    /// carries then failed the build with `Unknown variable`. The label stage sits
    /// on top of the stage the service's own `target` names, with `$` escaped for
    /// the Dockerfile so it is not expanded there either.
    #[tokio::test]
    async fn the_metadata_label_is_a_dockerfile_label_and_not_in_the_compose_document() {
        let ws = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        tokio::fs::write(
            ws.path().join("Dockerfile"),
            "FROM alpine:3.20 AS desired\nRUN true\nFROM alpine:3.20 AS after\n",
        )
        .await
        .unwrap();
        let project = project_in(ws.path());
        let build = ServiceBuildSection {
            context: Some(".".to_string()),
            target: Some("desired".to_string()),
            ..Default::default()
        };
        let label = r#"[{"mounts":["source=dind-${devcontainerId},target=/var/lib/docker,type=volume"]},{"remoteEnv":{"T":"$TEST"}}]"#;

        let stage =
            write_label_stage_dockerfile(&project, &build, Some(label), None, out.path(), false)
                .await
                .unwrap()
                .expect("a label to record writes a document");
        let document = tokio::fs::read_to_string(&stage.dockerfile).await.unwrap();
        assert!(
            document.ends_with(concat!(
                "\nFROM desired AS dev_containers_target_stage\n",
                r#"LABEL devcontainer.metadata="[{\"mounts\":[\"source=dind-\${devcontainerId},target=/var/lib/docker,type=volume\"]},{\"remoteEnv\":{\"T\":\"\$TEST\"}}]""#,
                "\n",
            )),
            "the label stage ends the document, on the service's target: {document}"
        );
        assert!(document.starts_with("FROM alpine:3.20 AS desired\n"));

        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(label_stage_layer(&stage, &build)),
        };
        let yaml = overlay.to_yaml().expect("the override names the document");
        assert!(
            !yaml.contains("labels") && !yaml.contains("devcontainer.metadata"),
            "the label must not ride the Compose document: {yaml}"
        );
        assert!(yaml.contains("Dockerfile-with-features"), "{yaml}");
        assert!(
            yaml.contains("target: \"dev_containers_target_stage\""),
            "{yaml}"
        );
    }

    /// deacon's `org.deacon.localFolder` rides the label stage as a `LABEL` too, after
    /// the metadata one — and on its own writes the stage, since every image deacon
    /// builds names the workspace it was built for. It never rides the Compose document.
    #[tokio::test]
    async fn the_local_folder_label_is_a_dockerfile_label_in_the_label_stage() {
        let ws = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        tokio::fs::write(ws.path().join("Dockerfile"), "FROM alpine:3.20\n")
            .await
            .unwrap();
        let project = project_in(ws.path());
        let build = ServiceBuildSection {
            context: Some(".".to_string()),
            ..Default::default()
        };
        let folder = "org.deacon.localFolder=/work/ws";

        let both = write_label_stage_dockerfile(
            &project,
            &build,
            Some(r#"[{"remoteUser":"u"}]"#),
            Some(folder),
            out.path(),
            false,
        )
        .await
        .unwrap()
        .expect("labels to record write a document");
        let document = tokio::fs::read_to_string(&both.dockerfile).await.unwrap();
        assert!(
            document.ends_with(concat!(
                "AS dev_containers_target_stage\n",
                r#"LABEL devcontainer.metadata="[{\"remoteUser\":\"u\"}]""#,
                "\n",
                r#"LABEL org.deacon.localFolder="/work/ws""#,
                "\n",
            )),
            "{document}"
        );

        let alone = write_label_stage_dockerfile(
            &project,
            &build,
            Some("[]"),
            Some(folder),
            out.path(),
            false,
        )
        .await
        .unwrap()
        .expect("the folder label alone still writes the stage");
        let document = tokio::fs::read_to_string(&alone.dockerfile).await.unwrap();
        assert!(
            document.ends_with("LABEL org.deacon.localFolder=\"/work/ws\"\n")
                && !document.contains("devcontainer.metadata"),
            "{document}"
        );
        let yaml = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(label_stage_layer(&alone, &build)),
        }
        .to_yaml()
        .expect("the override names the document");
        assert!(!yaml.contains("org.deacon"), "{yaml}");
    }

    /// Nothing to record, no document: the plain build runs, as the reference writes
    /// no `LABEL`.
    #[tokio::test]
    async fn an_empty_label_writes_no_label_stage() {
        let ws = tempfile::tempdir().unwrap();
        let project = project_in(ws.path());
        let written = write_label_stage_dockerfile(
            &project,
            &ServiceBuildSection::default(),
            Some("[]"),
            None,
            ws.path(),
            false,
        )
        .await
        .unwrap();
        assert!(written.is_none());
    }

    /// The directory holding the label-stage document is declared as a named build
    /// context, so Compose v2 — which hands the build to `docker buildx bake` — may
    /// read a `build.dockerfile:` that lies outside the service's own context. Without
    /// it bake refuses with `additional privileges requested: pass
    /// "--allow=fs.read=…/Dockerfile-with-features"`, and every Features-free `build:`
    /// service failed to build there (#1092 regression; the reference fails the same
    /// way, #745). The Feature document has the same need and the same answer (#743).
    #[tokio::test]
    async fn the_label_stage_document_sits_inside_a_declared_build_context() {
        let ws = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        tokio::fs::write(ws.path().join("Dockerfile"), "FROM alpine:3.20\n")
            .await
            .unwrap();
        let project = project_in(ws.path());
        let build = ServiceBuildSection {
            context: Some(".".to_string()),
            ..Default::default()
        };
        let stage = write_label_stage_dockerfile(
            &project,
            &build,
            Some(r#"[{"remoteUser":"u"}]"#),
            None,
            out.path(),
            false,
        )
        .await
        .unwrap()
        .expect("a label to record writes a document");

        let parent = stage
            .dockerfile
            .parent()
            .expect("the document has a directory")
            .display()
            .to_string();
        assert_eq!(
            stage.contexts,
            vec![(LABEL_STAGE_CONTEXT.to_string(), parent.clone())],
            "the document's own directory must be a declared context"
        );

        let yaml = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(label_stage_layer(&stage, &build)),
        }
        .to_yaml()
        .expect("the override names the document");
        assert!(yaml.contains("additional_contexts:"), "{yaml}");
        // The override is YAML, which escapes the backslashes of a Windows path.
        let parent_in_yaml = parent.replace('\\', "\\\\");
        assert!(
            yaml.contains(&format!("{LABEL_STAGE_CONTEXT}={parent_in_yaml}")),
            "the override declares the document's directory: {yaml}"
        );
    }

    /// The classic builder reads the Dockerfile itself and rejects any additional
    /// context (`the classic builder doesn't support additional contexts`), so on
    /// `--buildkit never` / `DOCKER_BUILDKIT=0` the label stage declares none.
    #[tokio::test]
    async fn the_label_stage_declares_no_context_on_the_classic_builder() {
        let ws = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        tokio::fs::write(ws.path().join("Dockerfile"), "FROM alpine:3.20\n")
            .await
            .unwrap();
        let project = project_in(ws.path());
        let build = ServiceBuildSection::default();
        let stage = write_label_stage_dockerfile(
            &project,
            &build,
            Some(r#"[{"remoteUser":"u"}]"#),
            None,
            out.path(),
            true,
        )
        .await
        .unwrap()
        .expect("a label to record writes a document");
        assert!(stage.contexts.is_empty(), "{:?}", stage.contexts);
        let yaml = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(label_stage_layer(&stage, &build)),
        }
        .to_yaml()
        .expect("the override names the document");
        assert!(!yaml.contains("additional_contexts"), "{yaml}");
    }

    /// A service with no `target` of its own gets none from the override either: the
    /// label stage is the document's last, and the reference names no `target:`.
    #[test]
    fn the_label_stage_names_a_target_only_for_a_service_that_has_one() {
        let stage = LabelStage {
            dockerfile: PathBuf::from("/tmp/d"),
            contexts: Vec::new(),
        };
        assert_eq!(
            label_stage_layer(&stage, &ServiceBuildSection::default()).target,
            None
        );
    }

    /// The primary service gets what the configuration AND every Feature ask of its
    /// container — `privileged` from a Feature, `capAdd` unioned, `init` from the
    /// configuration — and the Features' entrypoints in installation order with
    /// `${devcontainerId}` substituted, as the reference's `mergedConfig` gives them
    /// to its override (`dockerCompose.ts:524-573`).
    #[test]
    fn compose_service_options_merge_the_configuration_and_the_features() {
        use deacon_core::features::{FeatureMetadata, ResolvedFeature};
        let temp = tempfile::tempdir().unwrap();
        let config = DevContainerConfig {
            init: Some(true),
            cap_add: Some(vec!["SYS_PTRACE".to_string()]),
            ..Default::default()
        };
        let feature = |id: &str, metadata: FeatureMetadata| ResolvedFeature {
            options_form: Default::default(),
            id: id.to_string(),
            source: format!("ghcr.io/x/{id}:1"),
            options: HashMap::new(),
            metadata,
        };
        let features = vec![
            feature(
                "dind",
                FeatureMetadata {
                    id: "dind".to_string(),
                    privileged: Some(true),
                    cap_add: vec!["net_admin".to_string(), "SYS_PTRACE".to_string()],
                    entrypoint: Some("/usr/local/share/docker-init.sh".to_string()),
                    ..Default::default()
                },
            ),
            feature(
                "plain",
                FeatureMetadata {
                    id: "plain".to_string(),
                    ..Default::default()
                },
            ),
            feature(
                "second",
                FeatureMetadata {
                    id: "second".to_string(),
                    entrypoint: Some("/opt/${devcontainerId}/init.sh".to_string()),
                    ..Default::default()
                },
            ),
        ];
        let identity = ContainerIdentity::new(temp.path(), &config);
        let options = compose_service_options(&config, &features, temp.path(), &identity).unwrap();
        assert!(options.privileged);
        assert!(options.init);
        assert_eq!(options.cap_add, ["SYS_PTRACE", "NET_ADMIN"]);
        assert!(options.security_opt.is_empty());
        let id = deacon_core::container::compute_dev_container_id(&identity.id_hash_labels());
        assert_eq!(
            options.entrypoints,
            [
                "/usr/local/share/docker-init.sh".to_string(),
                format!("/opt/{id}/init.sh"),
            ]
        );

        let none =
            compose_service_options(&DevContainerConfig::default(), &[], temp.path(), &identity)
                .unwrap();
        assert_eq!(none, deacon_core::compose::ComposeServiceOptions::default());
    }

    /// The primary service's `user:` is the merged configuration's `containerUser` as the
    /// reference reads it (`dockerCompose.ts:525`, `mergedConfig.containerUser`): a typed
    /// string, a set-aside truthy value stringified (#1121), and nothing for an unset or
    /// falsy one (`${user ? … : ''}`).
    #[test]
    fn compose_service_options_take_the_container_user() {
        let temp = tempfile::tempdir().unwrap();
        let user_of = |config: DevContainerConfig| {
            let identity = ContainerIdentity::new(temp.path(), &config);
            compose_service_options(&config, &[], temp.path(), &identity)
                .unwrap()
                .user
        };
        assert_eq!(user_of(DevContainerConfig::default()), None);
        assert_eq!(
            user_of(DevContainerConfig {
                container_user: Some("vscode".to_string()),
                ..Default::default()
            })
            .as_deref(),
            Some("vscode")
        );
        // An empty string is falsy to the reference's `user ?` test.
        assert_eq!(
            user_of(DevContainerConfig {
                container_user: Some(String::new()),
                ..Default::default()
            }),
            None
        );
        let set_aside = |value: serde_json::Value| DevContainerConfig {
            extra: [("containerUser".to_string(), value)].into_iter().collect(),
            ..Default::default()
        };
        assert_eq!(
            user_of(set_aside(serde_json::json!(1000))).as_deref(),
            Some("1000")
        );
        assert_eq!(user_of(set_aside(serde_json::json!(0))), None);
        assert_eq!(user_of(set_aside(serde_json::json!(false))), None);
    }

    /// A service that declares its own `user:` is overridden: the override's `user:` is
    /// the configuration's `containerUser` whatever the service says, and the override is
    /// the last `-f` Compose reads, so it wins — the reference's order (`dockerCompose.ts`
    /// :419-426 push the start override after the user's files). With no `containerUser`
    /// the override says nothing and the service's own `user:` stands.
    #[test]
    fn the_container_user_overrides_a_service_user() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join("docker-compose.yml"),
            "services:\n  app:\n    image: alpine:3.20\n    user: root\n",
        )
        .unwrap();
        let project = project_in(temp.path());
        let render = |config: DevContainerConfig| {
            let identity = ContainerIdentity::new(temp.path(), &config);
            let options = compose_service_options(&config, &[], temp.path(), &identity).unwrap();
            project
                .generate_injection_override_with_options(
                    None,
                    false,
                    &options,
                    deacon_core::strict::Strictness::default(),
                )
                .unwrap()
        };
        let yaml = render(DevContainerConfig {
            container_user: Some("node".to_string()),
            ..Default::default()
        });
        assert!(yaml.contains("    user: node\n"), "{yaml}");
        assert!(!yaml.contains("user: root"), "{yaml}");
        let yaml = render(DevContainerConfig::default());
        assert!(!yaml.contains("user:"), "{yaml}");
    }

    /// Bead 14b: confirms compose `build.context` and `build.dockerfile` paths
    /// resolve relative to the compose file's directory, not the workspace.
    /// This is the subtle compose semantic the issue called out for a focused
    /// test: a workspace-relative resolution would have produced the wrong
    /// path on stacked compose files in a subdirectory.
    #[test]
    fn resolve_compose_path_relative_joins_base() {
        let base = std::path::Path::new("/repo/compose-dir");
        let p = resolve_compose_path(base, "Dockerfile.dev");
        assert_eq!(
            p,
            std::path::PathBuf::from("/repo/compose-dir/Dockerfile.dev")
        );
    }

    #[test]
    fn resolve_compose_path_dot_returns_base_itself() {
        let base = std::path::Path::new("/repo/compose-dir");
        let p = resolve_compose_path(base, ".");
        // PathBuf::join with "." appends a dot component but compose treats it
        // semantically as the base; this is fine for downstream `-f` and
        // context arguments which accept either form. We assert the literal
        // join result so any change to that contract is observable.
        assert_eq!(p, std::path::PathBuf::from("/repo/compose-dir/."));
    }

    #[test]
    fn resolve_compose_path_subdir_is_joined() {
        let base = std::path::Path::new("/repo/compose-dir");
        let p = resolve_compose_path(base, "build/Dockerfile");
        assert_eq!(
            p,
            std::path::PathBuf::from("/repo/compose-dir/build/Dockerfile")
        );
    }

    #[test]
    fn resolve_compose_path_absolute_unchanged() {
        let base = std::path::Path::new("/repo/compose-dir");
        let p = resolve_compose_path(base, "/absolute/Dockerfile");
        assert_eq!(p, std::path::PathBuf::from("/absolute/Dockerfile"));
    }

    #[test]
    fn resolve_compose_path_parent_traversal_kept_relative() {
        // Compose allows `../sibling` as a context; we preserve it verbatim and
        // let the OS resolve it during `docker buildx build`.
        let base = std::path::Path::new("/repo/compose-dir");
        let p = resolve_compose_path(base, "../sibling");
        assert_eq!(p, std::path::PathBuf::from("/repo/compose-dir/../sibling"));
    }

    /// #266: `merge_mounts` normalizes both string and object `config.mounts`
    /// forms to Docker CLI mount-string format; `normalized_mount_to_compose_mount`
    /// must map either form's parsed result into `ComposeMount` identically.
    #[test]
    fn config_mounts_string_and_object_forms_normalize_identically() {
        let string_mount =
            serde_json::json!("source=/host/a,target=/container/a,type=bind,readonly");
        let object_mount = serde_json::json!({
            "source": "/host/b",
            "target": "/container/b",
            "type": "volume"
        });

        let merged = deacon_core::mount::merge_mounts(&[string_mount, object_mount], &[], None)
            .expect("merge_mounts should accept both string and object config mount forms");

        let compose_mounts: Vec<_> = merged
            .mounts
            .iter()
            .map(|s| {
                let parsed = NormalizedMount::parse(s).expect("normalized mount string reparses");
                normalized_mount_to_compose_mount(&parsed)
            })
            .collect();

        let a = compose_mounts
            .iter()
            .find(|m| m.target == "/container/a")
            .expect("string-form mount present");
        assert_eq!(a.mount_type, "bind");
        assert_eq!(a.source, "/host/a");
        assert!(a.read_only);

        let b = compose_mounts
            .iter()
            .find(|m| m.target == "/container/b")
            .expect("object-form mount present");
        assert_eq!(b.mount_type, "volume");
        assert_eq!(b.source, "/host/b");
        assert!(!b.read_only);
    }

    #[test]
    fn config_mounts_tmpfs_string_form_normalizes_without_source() {
        let merged = deacon_core::mount::merge_mounts(
            &[serde_json::json!("type=tmpfs,target=/mnt/config-tmp")],
            &[],
            None,
        )
        .expect("merge_mounts should accept tmpfs mount string");

        assert_eq!(merged.mounts.len(), 1);
        let parsed =
            NormalizedMount::parse(&merged.mounts[0]).expect("normalized mount string reparses");
        let compose_mount = normalized_mount_to_compose_mount(&parsed);

        assert_eq!(compose_mount.mount_type, "tmpfs");
        assert!(compose_mount.source.is_empty());
        assert_eq!(compose_mount.target, "/mnt/config-tmp");
    }

    #[test]
    fn config_mounts_tmpfs_destination_key_normalizes_without_source() {
        // #293: the reference CLI accepts `type=tmpfs,destination=…` (Docker's
        // `destination`/`dst` alias for `target`) with no `source`. The config
        // string is normalized by `merge_mounts` before it reaches the compose
        // `NormalizedMount::parse`, so the alias must survive the round trip.
        let merged = deacon_core::mount::merge_mounts(
            &[serde_json::json!("type=tmpfs,destination=/mnt/config-tmp")],
            &[],
            None,
        )
        .expect("merge_mounts should accept tmpfs mount with destination key");

        assert_eq!(merged.mounts.len(), 1);
        let parsed =
            NormalizedMount::parse(&merged.mounts[0]).expect("normalized mount string reparses");
        let compose_mount = normalized_mount_to_compose_mount(&parsed);

        assert_eq!(compose_mount.mount_type, "tmpfs");
        assert!(compose_mount.source.is_empty());
        assert_eq!(compose_mount.target, "/mnt/config-tmp");
    }

    /// #266: when config and CLI mounts target the same path, the later
    /// source (CLI, appended after config) must win — matching
    /// `merge_mounts`' "config overrides features" precedence extended one
    /// level further ("CLI overrides config").
    #[test]
    fn dedupe_compose_mounts_by_target_last_wins() {
        let workspace_mount = deacon_core::compose::ComposeMount {
            mount_type: "bind".to_string(),
            source: "/host/workspace".to_string(),
            target: "/workspaces/app".to_string(),
            read_only: false,
            consistency: None,
        };
        let config_mount = deacon_core::compose::ComposeMount {
            mount_type: "bind".to_string(),
            source: "/host/config-src".to_string(),
            target: "/data".to_string(),
            read_only: false,
            consistency: None,
        };
        let cli_mount = deacon_core::compose::ComposeMount {
            mount_type: "volume".to_string(),
            source: "cli-vol".to_string(),
            target: "/data".to_string(),
            read_only: true,
            consistency: None,
        };

        let deduped = dedupe_compose_mounts_by_target(vec![
            workspace_mount.clone(),
            config_mount,
            cli_mount.clone(),
        ]);

        assert_eq!(deduped.len(), 2, "targets /workspaces/app and /data only");
        let workspace_result = deduped
            .iter()
            .find(|m| m.target == "/workspaces/app")
            .expect("workspace mount preserved");
        assert_eq!(workspace_result.source, workspace_mount.source);

        let data_result = deduped
            .iter()
            .find(|m| m.target == "/data")
            .expect("deduped /data mount present");
        assert_eq!(
            data_result.source, cli_mount.source,
            "CLI mount must win over config mount for the same target"
        );
        assert_eq!(data_result.mount_type, "volume");
        assert!(data_result.read_only);
    }
}

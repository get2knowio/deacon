use deacon_core::IndexMap;
use deacon_core::container_env_probe::{ContainerEnvironmentProber, ContainerProbeMode};
use deacon_core::docker::Docker;
use std::collections::HashMap;
use tracing::warn;

/// Result of resolving effective environment variables and user for in-container execution.
#[derive(Debug, Clone)]
pub struct EnvUserResolution {
    pub effective_env: HashMap<String, String>,
    pub effective_user: Option<String>,
    /// Probed container environment, before merging with config remoteEnv / CLI overrides.
    /// Callers may use this for runtime behavior that depends on user shell startup.
    ///
    /// Verbatim from the probe, `PATH` included, as the reference reports it. That the
    /// probe's login shell KEEPS the container's `PATH` rather than replacing it with the
    /// distribution default is the job of the one-time `/etc/profile` patch `up` applies
    /// (`shared::etc_profile`, #844), not of anything done to the value here.
    pub probed_env: HashMap<String, String>,
    /// The probe this resolution ran, for a later consumer in the same invocation
    /// (`up`'s lifecycle hooks) to reuse instead of probing again. `None` when
    /// probing was off or failed.
    pub probe: Option<deacon_core::container_env_probe::PriorProbe>,
    /// Raw container environment from container inspect (`Config.Env`), before userEnvProbe.
    /// This is the canonical source for `${containerEnv:VAR}` substitutions.
    pub container_env: HashMap<String, String>,
}

/// Resolve the effective environment and user by probing the container (when enabled) and
/// merging configuration + CLI overrides.
///
/// Merge order matches the exec specification and is shared with the up lifecycle path:
/// probed shell environment → config `remoteEnv` → CLI `--remote-env` entries.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_env_and_user<D: Docker>(
    docker_client: &D,
    container_id: &str,
    cli_user: Option<String>,
    config_remote_user: Option<String>,
    probe_mode: ContainerProbeMode,
    config_remote_env: Option<&IndexMap<String, Option<String>>>,
    cli_env: &IndexMap<String, String>,
    cache_folder: Option<&std::path::Path>,
) -> EnvUserResolution {
    resolve_env_and_user_with_inspect(
        docker_client,
        container_id,
        cli_user,
        config_remote_user,
        probe_mode,
        config_remote_env,
        cli_env,
        cache_folder,
        None,
    )
    .await
}

/// [`resolve_env_and_user`], reading `Config.Env` from an inspect of the container the
/// caller already holds instead of a new one when `inspected` is `Some`. The variables
/// are fixed at create time, so any inspect of this container will do.
#[allow(clippy::too_many_arguments)]
pub async fn resolve_env_and_user_with_inspect<D: Docker>(
    docker_client: &D,
    container_id: &str,
    cli_user: Option<String>,
    config_remote_user: Option<String>,
    probe_mode: ContainerProbeMode,
    config_remote_env: Option<&IndexMap<String, Option<String>>>,
    cli_env: &IndexMap<String, String>,
    cache_folder: Option<&std::path::Path>,
    inspected: Option<&deacon_core::docker::ContainerInfo>,
) -> EnvUserResolution {
    let effective_user = cli_user.or(config_remote_user);

    let mut probed_env = HashMap::new();
    let mut probe = None;
    let mut container_env = HashMap::new();

    let inspect = match inspected {
        Some(info) => Ok(Some(info.clone())),
        None => docker_client.inspect_container(container_id).await,
    };
    match inspect {
        Ok(Some(info)) => {
            container_env = info.env;
        }
        Ok(None) => {
            warn!(
                "Container '{}' not found during env resolution",
                container_id
            );
        }
        Err(error) => {
            warn!(
                "Container inspect failed while reading base container env: {}",
                error
            );
        }
    }

    if probe_mode != ContainerProbeMode::None {
        let prober = ContainerEnvironmentProber::new();
        match prober
            .probe_container_environment(
                docker_client,
                container_id,
                probe_mode,
                effective_user.as_deref(),
                cache_folder,
            )
            .await
        {
            Ok(result) => {
                probe = deacon_core::container_env_probe::PriorProbe::from_result(
                    effective_user.as_deref(),
                    probe_mode,
                    &result,
                );
                probed_env = result.env_vars;
            }
            Err(error) => {
                warn!("Container environment probe failed: {}", error);
            }
        }
    }

    let prober = ContainerEnvironmentProber::new();
    let substitution_source = if container_env.is_empty() {
        &probed_env
    } else {
        &container_env
    };
    let effective_env =
        prober.build_effective_env(&probed_env, substitution_source, config_remote_env, cli_env);

    EnvUserResolution {
        effective_env,
        effective_user,
        probed_env,
        probe,
        container_env,
    }
}

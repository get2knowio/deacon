//! Shared helpers for command implementations.

use deacon_core::runtime::{ContainerRuntimeImpl, RuntimeFactory, RuntimeKind};

/// Select the container runtime for a consumer command.
///
/// This is the ONE place a runtime is chosen. It honors both knobs, which used to
/// be honored by different subsets of the commands (#692): `--runtime` /
/// `DEACON_CONTAINER_RUNTIME` picks the flavor, `--docker-path` /
/// `DEACON_DOCKER_PATH` picks the binary, and with no explicit flavor the BINARY
/// decides — the reference has no runtime flag and detects podman exactly that
/// way. When nothing was chosen and there is no `docker` on `PATH`, podman is used
/// if present; the decision itself lives in [`RuntimeFactory::resolve`] so `doctor`
/// makes the same one.
///
/// Every command that talks to a container MUST select its runtime here.
/// Hardcoding `CliDocker::new()` ignores BOTH knobs, so the command talks to
/// docker while the container lives in podman → "No such container" / "No
/// running container found"; `RuntimeFactory::create_runtime` honors the flavor
/// but drops the path, so `--docker-path` silently does nothing. `build` did the
/// first and `up` the second.
///
/// `docker_args` (`--docker-arg`) ride on the runtime it returns, so every
/// invocation the runtime makes — the flavor probe here included — carries them
/// ahead of its subcommand. A caller that spawns the binary some other way must
/// take them from [`deacon_core::docker::CliRuntime::global_args`].
///
/// `docker_compose_path` (`--docker-compose-path`) rides on it too: it is the
/// standalone Compose every Compose client built from the runtime
/// ([`deacon_core::compose::ComposeManager::for_runtime`]) falls back to when the
/// runtime has no `compose` plugin. A command that runs no Compose passes
/// [`deacon_core::compose::DEFAULT_COMPOSE_PATH`].
///
/// Both paths arrive already absolute when they are paths ([`crate::cli::Cli::absolutize_config_paths`]),
/// so every call runs the same binary whatever directory it is spawned in (#951).
pub(crate) async fn resolve_runtime(
    cli_runtime: Option<RuntimeKind>,
    docker_path: &str,
    docker_compose_path: &str,
    docker_args: &[String],
) -> ContainerRuntimeImpl {
    let (kind, binary) = RuntimeFactory::resolve(cli_runtime, docker_path, docker_args).await;
    RuntimeFactory::create_runtime_with_path(kind, &binary)
        .with_global_args(docker_args.to_vec())
        .with_compose_path(docker_compose_path.to_string())
}

pub(crate) mod build_resolution;
pub mod config_loader;
pub mod container_metadata;
pub(crate) mod container_substitution;
pub(crate) mod disallowed_features;
pub mod env_user;
pub mod etc_environment;
pub mod etc_profile;
pub mod feature_resolver;
pub mod host_ca;
pub mod identity;
pub(crate) mod lockfile;
pub mod profile;
pub mod progress;
pub mod remote_env;
pub mod secrets;
pub(crate) mod stdout_document;
pub mod terminal;
pub mod workspace;

pub use config_loader::{ConfigLoadArgs, ConfigLoadResult, load_config};
pub use env_user::{resolve_env_and_user, resolve_env_and_user_with_inspect};
pub use identity::canonical_reconnect_identity;
pub use remote_env::NormalizedRemoteEnv;
pub use terminal::TerminalDimensions;
pub use workspace::{derive_container_workspace_folder, resolve_container_cwd};

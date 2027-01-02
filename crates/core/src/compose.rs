//! Docker Compose integration
//!
//! This module handles Docker Compose-based development containers,
//! including service management, project detection, and container lifecycle.

use crate::config::DevContainerConfig;
use crate::errors::{ConfigError, DockerError, Result};
use crate::strict::Strictness;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tracing::{debug, instrument, warn};

/// Docker Compose project information
///
/// `Debug` is implemented by hand and prints `additional_env` as variable NAMES
/// only: it is the merged `containerEnv`, whose values can be substituted host
/// credentials, and a project is recorded as a span field by most
/// [`ComposeManager`] methods (#999).
#[derive(Clone)]
pub struct ComposeProject {
    /// Project name (derived from directory name or compose project name)
    pub name: String,
    /// Base directory containing compose files
    pub base_path: PathBuf,
    /// Compose files in order
    pub compose_files: Vec<PathBuf>,
    /// Primary service name
    pub service: String,
    /// Additional services to run
    pub run_services: Vec<String>,
    /// Environment files to pass to docker compose
    pub env_files: Vec<PathBuf>,
    /// Additional mounts to apply to the primary service
    /// Includes workspace mounts (with optional consistency) and CLI --mount flags
    pub additional_mounts: Vec<ComposeMount>,
    /// Profiles to activate for this project
    /// Automatically derived from runServices profiles
    pub profiles: Vec<String>,
    /// Additional environment variables to inject into primary service
    pub additional_env: IndexMap<String, String>,
    /// External volume names that must remain referenced (not replaced by injection)
    /// Per spec: these volumes should surface compose errors if missing, not bind fallback
    pub external_volumes: Vec<String>,
    /// Whether the primary service's command should be overridden with a keep-alive
    /// command so the container stays running through the full lifecycle.
    /// `None` follows the spec default (treated as true). `Some(false)` runs the
    /// service's natural command.
    pub override_command: Option<bool>,
    /// When `Some`, replaces the primary service's `image:` in the injection override.
    /// Set by the compose-features pipeline (bead 14a) after building a feature-extended
    /// image, so the subsequent `docker compose up` runs the extended image instead of
    /// the original `image:` declared in the compose file.
    pub service_image_override: Option<String>,
    /// Deacon-applied container labels — emitted into the injection
    /// overlay under each service's `labels:` block so every container
    /// in the project (primary + runServices) carries the spec-mandated
    /// `devcontainer.local_folder`, `devcontainer.config_file`, etc.
    /// Per #100. Populated by the up flow from
    /// `ContainerIdentity::labels()`.
    pub deacon_labels: IndexMap<String, String>,
}

impl std::fmt::Debug for ComposeProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComposeProject")
            .field("name", &self.name)
            .field("base_path", &self.base_path)
            .field("compose_files", &self.compose_files)
            .field("service", &self.service)
            .field("run_services", &self.run_services)
            .field("env_files", &self.env_files)
            .field("additional_mounts", &self.additional_mounts)
            .field("profiles", &self.profiles)
            .field(
                "additional_env",
                &crate::redaction::env_var_names(self.additional_env.keys()),
            )
            .field("external_volumes", &self.external_volumes)
            .field("override_command", &self.override_command)
            .field("service_image_override", &self.service_image_override)
            .field("deacon_labels", &self.deacon_labels)
            .finish()
    }
}

/// Mount specification for Docker Compose volumes
///
/// Used to inject additional volume mounts into Compose services during
/// container startup. Supports workspace mounts with consistency options.
#[derive(Debug, Clone)]
pub struct ComposeMount {
    /// Mount type (bind, volume or tmpfs)
    pub mount_type: String,
    /// Source path or volume name. Empty when the mount has no source: a tmpfs,
    /// or a `volume` ANONYMOUS volume (#617).
    pub source: String,
    /// Target path in container
    pub target: String,
    /// Whether the mount is read-only (adds `:ro` suffix to the volume)
    pub read_only: bool,
    /// Mount consistency option (cached, consistent, delegated)
    /// Only applicable to bind mounts on macOS for performance tuning
    pub consistency: Option<String>,
}

/// Docker Compose service information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComposeService {
    /// Service name
    pub name: String,
    /// Container ID (if running)
    pub container_id: Option<String>,
    /// Service image
    pub image: Option<String>,
    /// Service state
    pub state: String,
    /// Service status
    pub status: String,
}

/// The standalone Compose executable used when the runtime has no `compose`
/// plugin and `--docker-compose-path` was not given — the reference's default.
pub const DEFAULT_COMPOSE_PATH: &str = "docker-compose";

/// How Compose is invoked for a run: the program, and the arguments that precede
/// Compose's own (`<docker-arg>… compose` for the plugin, nothing for a
/// standalone executable).
///
/// Chosen once per run by [`select_compose_cli`], with the reference's rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeCli {
    program: String,
    leading_args: Vec<String>,
    version: String,
}

impl ComposeCli {
    /// The Compose plugin of `docker_path`: `<docker_path> <docker_args>… compose`.
    pub fn plugin(docker_path: &str, docker_args: &[String]) -> Self {
        let mut leading_args = docker_args.to_vec();
        leading_args.push("compose".to_string());
        Self {
            program: docker_path.to_string(),
            leading_args,
            version: String::new(),
        }
    }

    /// A standalone Compose executable, run with no leading arguments. The
    /// reference does not hand it the `--docker-arg` values either: they are the
    /// Docker CLI's own options, and `docker-compose` is not the Docker CLI.
    pub fn standalone(compose_path: &str) -> Self {
        Self {
            program: compose_path.to_string(),
            leading_args: Vec::new(),
            version: String::new(),
        }
    }

    /// The program this runs.
    pub fn program(&self) -> &str {
        &self.program
    }

    /// Whether this is the runtime's `compose` plugin rather than a standalone executable.
    pub fn uses_plugin(&self) -> bool {
        self.leading_args.last().map(String::as_str) == Some("compose")
    }

    /// What `version --short` reported when this was selected; empty for a
    /// [`ComposeCli`] built directly rather than by [`select_compose_cli`].
    pub fn version(&self) -> &str {
        &self.version
    }

    /// A command for this Compose with its leading arguments in place; the caller
    /// appends Compose's own.
    pub fn command(&self) -> tokio::process::Command {
        crate::runtime_cli::command(&self.program, &self.leading_args)
    }
}

/// One selection per `(docker, docker args, compose)` triple per process: the
/// reference memoizes its choice for the run (`dockerComposeCLIConfig`), so a run
/// that issues many Compose calls probes once.
type ComposeSelectionKey = (String, Vec<String>, String);

static COMPOSE_SELECTIONS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<ComposeSelectionKey, ComposeCli>>,
> = std::sync::LazyLock::new(Default::default);

/// Choose how to run Compose, as the reference does (`dockerComposeCLIConfig`,
/// `src/spec-node/dockerCompose.ts`): run `<docker_path> <docker_args>… compose
/// version --short`; if that fails, run `<compose_path> version --short` and use
/// `compose_path` with no `compose` subcommand. If both fail, Compose is not
/// available and the error names both attempts.
///
/// There is no podman special case, in the reference or here: under podman
/// `docker_path` is the podman binary, so the plugin probe is `podman compose
/// version --short`, and the fallback is the same `--docker-compose-path`.
///
/// The decision is made once per process for each triple and reused; a failure is
/// not remembered, so a later call probes again.
pub async fn select_compose_cli(
    docker_path: &str,
    docker_args: &[String],
    compose_path: &str,
) -> Result<ComposeCli> {
    let key = (
        docker_path.to_string(),
        docker_args.to_vec(),
        compose_path.to_string(),
    );
    if let Some(selected) = COMPOSE_SELECTIONS
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).cloned())
    {
        return Ok(selected);
    }

    let plugin = ComposeCli::plugin(docker_path, docker_args);
    let selected = match compose_version_short(&plugin).await {
        Ok(version) => ComposeCli { version, ..plugin },
        Err(plugin_error) => {
            debug!(
                "`{docker_path} compose version --short` failed ({plugin_error}); \
                 falling back to `{compose_path}`"
            );
            let standalone = ComposeCli::standalone(compose_path);
            match compose_version_short(&standalone).await {
                Ok(version) => ComposeCli {
                    version,
                    ..standalone
                },
                Err(standalone_error) => {
                    return Err(DockerError::CLIError(format!(
                        "Docker Compose is not available: `{docker_path} compose version \
                         --short` failed ({plugin_error}), and so did `{compose_path} version \
                         --short` ({standalone_error})"
                    ))
                    .into());
                }
            }
        }
    };
    debug!(
        "Docker Compose version: {} (via `{}`{})",
        selected.version,
        selected.program,
        if selected.uses_plugin() {
            " compose"
        } else {
            ""
        }
    );
    if let Ok(mut cache) = COMPOSE_SELECTIONS.lock() {
        cache.insert(key, selected.clone());
    }
    Ok(selected)
}

/// Run `<cli> version --short` and return its trimmed stdout, or why it failed.
async fn compose_version_short(cli: &ComposeCli) -> std::result::Result<String, String> {
    let mut command = cli.command();
    command
        .args(["version", "--short"])
        .stdin(std::process::Stdio::null());
    let output = command.output().await.map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        Err(if stderr.is_empty() {
            output.status.to_string()
        } else {
            format!("{}: {stderr}", output.status)
        })
    }
}

/// Docker Compose command builder
#[derive(Debug)]
pub struct ComposeCommand {
    /// Docker binary path
    docker_path: String,
    /// The standalone Compose executable to fall back to when `docker_path`
    /// has no `compose` plugin; see [`select_compose_cli`].
    compose_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before `compose`;
    /// see [`crate::runtime_cli`].
    docker_args: Vec<String>,
    /// Compose files
    compose_files: Vec<PathBuf>,
    /// Project name
    project_name: Option<String>,
    /// Base directory
    base_path: PathBuf,
    /// Environment files
    env_files: Vec<PathBuf>,
    /// Profiles to activate
    profiles: Vec<String>,
    /// Run Compose's builds on the classic (non-BuildKit) builder; see
    /// [`ComposeManager::with_classic_builder`].
    classic_builder: bool,
    /// The manager's record of the documents `config --format json` rendered; see
    /// [`Self::rendered_config`]. `None` renders every time.
    rendered_configs: Option<RenderedConfigs>,
}

/// The `docker compose … config --format json` documents one [`ComposeManager`] has
/// rendered, by the exact invocation that rendered each (program, every argument,
/// the environment it set, the working directory).
///
/// `up` reads the rendered document for the external volumes, the profiles, the
/// service's shape, its build plan, its `user:` and its entrypoint — six separate
/// renders of one unchanged document, each a full Compose start-up (about 0.1 s
/// apiece). The reference renders it twice. The invocation is the key, so a project
/// whose files, env-files, name or profiles differ renders afresh; deacon writes none
/// of a project's own files during a run, and its persisted override files
/// ([`crate::compose_overrides`]) are never part of a cached render.
pub type RenderedConfigs = std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>;

/// Everything that decides what `command` does: its program, its arguments, the
/// environment it sets and removes, and its working directory.
fn invocation_key(command: &tokio::process::Command) -> String {
    let std = command.as_std();
    format!(
        "{:?}\0{:?}\0{:?}\0{:?}",
        std.get_program(),
        std.get_args().collect::<Vec<_>>(),
        std.get_envs().collect::<Vec<_>>(),
        std.get_current_dir()
    )
}

/// Buildx knob that suppresses the default provenance/SBOM attestations.
///
/// Deacon needs a cached rebuild to be identity-preserving; the attestation is a
/// fresh manifest per build and defeats that. See the note in
/// `build_command_with_overrides` for the measurement (#700).
const NO_DEFAULT_ATTESTATIONS: &str = "BUILDX_NO_DEFAULT_ATTESTATIONS";

impl ComposeCommand {
    /// Create a new compose command builder
    pub fn new(base_path: PathBuf, compose_files: Vec<PathBuf>) -> Self {
        Self {
            docker_path: "docker".to_string(),
            compose_path: DEFAULT_COMPOSE_PATH.to_string(),
            docker_args: Vec::new(),
            compose_files,
            project_name: None,
            base_path,
            env_files: Vec::new(),
            profiles: Vec::new(),
            classic_builder: false,
            rendered_configs: None,
        }
    }

    /// Reuse `cache` for this command's rendered-config reads; see
    /// [`RenderedConfigs`].
    pub fn with_rendered_configs(mut self, cache: RenderedConfigs) -> Self {
        self.rendered_configs = Some(cache);
        self
    }

    /// `config --format json`: the project's resolved document, rendered once per
    /// distinct invocation for the manager that built this command (see
    /// [`RenderedConfigs`]). A failed render is not recorded.
    pub async fn rendered_config(&self) -> Result<String> {
        const ARGS: &[&str] = &["config", "--format", "json"];
        let Some(cache) = &self.rendered_configs else {
            return self.execute(ARGS).await;
        };
        let key = invocation_key(&self.build_command(ARGS));
        if let Some(rendered) = cache.lock().ok().and_then(|c| c.get(&key).cloned()) {
            debug!("Reusing the rendered compose configuration");
            return Ok(rendered);
        }
        let rendered = self.execute(ARGS).await?;
        if let Ok(mut c) = cache.lock() {
            c.insert(key, rendered.clone());
        }
        Ok(rendered)
    }

    /// Set custom docker binary path
    pub fn with_docker_path(mut self, docker_path: String) -> Self {
        self.docker_path = docker_path;
        self
    }

    /// The standalone Compose executable (`--docker-compose-path`) to run when
    /// `docker_path` has no `compose` plugin; see [`select_compose_cli`].
    pub fn with_compose_path(mut self, compose_path: String) -> Self {
        self.compose_path = compose_path;
        self
    }

    /// Global Docker CLI arguments (`--docker-arg`) for every invocation. They go
    /// BEFORE `compose` — `docker <args> compose …` — because they are the Docker
    /// CLI's own options, which the Compose plugin inherits; that is where the
    /// reference puts them (measured at 0.92.0: `docker -H <host> compose …`).
    pub fn with_docker_args(mut self, docker_args: Vec<String>) -> Self {
        self.docker_args = docker_args;
        self
    }

    /// Run every invocation with `DOCKER_BUILDKIT=0`, which puts the builds
    /// Compose performs on the classic builder; see
    /// [`ComposeManager::with_classic_builder`].
    pub fn with_classic_builder(mut self, classic_builder: bool) -> Self {
        self.classic_builder = classic_builder;
        self
    }

    /// Set project name
    pub fn with_project_name(mut self, project_name: String) -> Self {
        self.project_name = Some(project_name);
        self
    }

    /// Set environment files
    pub fn with_env_files(mut self, env_files: Vec<PathBuf>) -> Self {
        self.env_files = env_files;
        self
    }

    /// Set profiles to activate
    ///
    /// Per FR-005: The up workflow must respect compose profiles
    pub fn with_profiles(mut self, profiles: Vec<String>) -> Self {
        self.profiles = profiles;
        self
    }

    /// Build docker compose command with given arguments, as it runs through the
    /// runtime's `compose` plugin.
    ///
    /// Returns a `tokio::process::Command` for async-safe process spawning.
    /// For test inspection (e.g., `get_args()`), use `.as_std().get_args()`.
    /// The `execute*` methods do not use this: they first choose between the
    /// plugin and `--docker-compose-path` ([`select_compose_cli`]).
    pub fn build_command(&self, args: &[&str]) -> tokio::process::Command {
        let plugin = ComposeCli::plugin(&self.docker_path, &self.docker_args);
        self.build_command_with_overrides(&plugin, args, &[])
    }

    /// The Compose this command runs through, chosen once per run; see
    /// [`select_compose_cli`].
    pub async fn compose_cli(&self) -> Result<ComposeCli> {
        select_compose_cli(&self.docker_path, &self.docker_args, &self.compose_path).await
    }

    /// The one place a `docker compose` argv is assembled.
    ///
    /// `overrides` are deacon's own override files ([`crate::compose_overrides`]),
    /// passed with `-f <path>` after the project's own compose files so they layer
    /// LAST (compose merges files in the order they are given), as the reference
    /// passes them. Both the buffered [`Self::execute_with_overrides`] and the
    /// streaming [`Self::execute_streamed_with_overrides`] route through here so the
    /// two cannot drift.
    fn build_command_with_overrides(
        &self,
        cli: &ComposeCli,
        args: &[&str],
        overrides: &[PathBuf],
    ) -> tokio::process::Command {
        let mut command = cli.command();

        // `--buildkit never` reaching Compose. `DOCKER_BUILDKIT=0` is the switch
        // Compose itself reads to build with the classic builder; set on every
        // invocation rather than on `build` alone, because `up` can build too.
        if self.classic_builder {
            command.env("DOCKER_BUILDKIT", "0");
        }

        // A cached rebuild must produce the SAME image, or Compose replaces the
        // container it is running (#700).
        //
        // BuildKit attaches a fresh provenance attestation to every build, and
        // that changes the image ID even when nothing else does. MEASURED on two
        // consecutive fully-cached builds of one Dockerfile: layers identical,
        // config identical, `created` identical — and the IDs still differed,
        // `99483d1aab35` then `519839eb5424`. With attestations off both builds
        // produced `c0b6b3e6d519`. Compose keys container recreation on the
        // service's image, so the churn silently discarded a stopped
        // devcontainer's filesystem on the next `up`.
        //
        // Scoped to `build`: it is the only subcommand this affects, and the
        // narrow scope keeps it away from anything that publishes an image, where
        // provenance is worth having. An explicit user setting always wins.
        if args.first() == Some(&"build") && std::env::var_os(NO_DEFAULT_ATTESTATIONS).is_none() {
            command.env(NO_DEFAULT_ATTESTATIONS, "1");
        }

        // Add compose files
        for file in &self.compose_files {
            command.arg("-f").arg(file);
        }

        // deacon's override files, layered after the project's own files.
        for file in overrides {
            command.arg("-f").arg(file);
        }

        // Add environment files
        for file in &self.env_files {
            command.arg("--env-file").arg(file);
        }

        // Add project name if specified
        if let Some(ref project_name) = self.project_name {
            command.arg("-p").arg(project_name);
        }

        // Add profiles if specified (per FR-005)
        for profile in &self.profiles {
            command.arg("--profile").arg(profile);
        }

        // Add arguments
        command.args(args);

        // Set working directory
        command.current_dir(&self.base_path);

        command
    }

    /// Execute compose command and return output
    #[instrument(skip(self))]
    pub async fn execute(&self, args: &[&str]) -> Result<String> {
        self.execute_with_overrides(args, &[]).await
    }

    /// Execute a compose command composed with deacon's override files as well as the
    /// project's own (see [`Self::build_command_with_overrides`]).
    ///
    /// Uses `tokio::process::Command` for async-safe process spawning per CLAUDE.md:
    /// "Async code MUST avoid blocking calls (std::process::Command::output, blocking file IO)."
    #[instrument(skip(self))]
    pub async fn execute_with_overrides(
        &self,
        args: &[&str],
        overrides: &[PathBuf],
    ) -> Result<String> {
        use std::process::Stdio;

        let cli = self.compose_cli().await?;
        let mut command = self.build_command_with_overrides(&cli, args, overrides);

        debug!(
            "Executing docker compose command: {}{} {} {} {}",
            cli.program(),
            if cli.uses_plugin() { " compose" } else { "" },
            self.compose_files
                .iter()
                .map(|f| format!("-f {}", f.display()))
                .collect::<Vec<_>>()
                .join(" "),
            overrides
                .iter()
                .map(|f| format!("-f {}", f.display()))
                .collect::<Vec<_>>()
                .join(" "),
            args.join(" ")
        );

        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let rendered = crate::runtime_cli::render(command.as_std());
        let child = command.spawn().map_err(|e| {
            DockerError::CLIError(format!("Failed to execute docker compose command: {}", e))
        })?;

        let output = child.wait_with_output().await.map_err(|e| {
            DockerError::CLIError(format!("Failed to wait for docker compose command: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(compose_failure(args, rendered, &stderr).into());
        }

        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in docker compose output: {}", e))
        })?;

        Ok(stdout)
    }

    /// Execute a compose command, streaming its stderr (where `docker compose
    /// build` writes BuildKit progress) line-by-line to `sink` as it arrives.
    ///
    /// Mirrors [`Self::execute`] but reuses the shared build-output streaming path
    /// ([`crate::docker_retry::stream_captured_child`]) so `deacon build`'s
    /// compose-service build renders like the other build paths. Returns captured
    /// stdout on success.
    #[instrument(skip(self, sink))]
    pub async fn execute_streamed(
        &self,
        args: &[&str],
        sink: Option<&dyn crate::docker_retry::BuildLineSink>,
    ) -> Result<String> {
        self.execute_streamed_with_overrides(args, sink, &[]).await
    }

    /// [`Self::execute_streamed`] composed with deacon's override files.
    ///
    /// `deacon build` needs both halves at once: the override names the document
    /// whose `LABEL` writes the `devcontainer.metadata` the produced image must be
    /// built with, and the sink renders BuildKit's progress like every other build
    /// path.
    #[instrument(skip(self, sink))]
    pub async fn execute_streamed_with_overrides(
        &self,
        args: &[&str],
        sink: Option<&dyn crate::docker_retry::BuildLineSink>,
        overrides: &[PathBuf],
    ) -> Result<String> {
        use std::process::Stdio;

        if let Some(sink) = sink {
            sink.reset();
        }

        let cli = self.compose_cli().await?;
        let mut command = self.build_command_with_overrides(&cli, args, overrides);
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let rendered = crate::runtime_cli::render(command.as_std());
        let child = command.spawn().map_err(|e| {
            DockerError::CLIError(format!("Failed to execute docker compose command: {}", e))
        })?;

        let output = crate::docker_retry::stream_captured_child(child, sink)
            .await
            .map_err(|e| DockerError::CLIError(format!("docker compose I/O error: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(compose_failure(args, rendered, &stderr).into());
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Start services
    #[instrument(skip(self))]
    pub async fn up(&self, services: &[String], detached: bool) -> Result<String> {
        self.up_with_overrides(services, detached, false, &[]).await
    }

    /// Start services, composed with deacon's override files (the build override,
    /// then the start override that injects mounts, environment and labels into the
    /// primary service). `no_recreate` adds `--no-recreate`, which is how the
    /// reference starts a project that already has containers.
    #[instrument(skip(self))]
    pub async fn up_with_overrides(
        &self,
        services: &[String],
        detached: bool,
        no_recreate: bool,
        overrides: &[PathBuf],
    ) -> Result<String> {
        let mut args = vec!["up"];
        if detached {
            args.push("-d");
        }
        if no_recreate {
            args.push("--no-recreate");
        }

        // No `--gpus` here: `docker compose up` has no such flag ("unknown flag: --gpus").
        // A GPU is requested in the injected override instead (`start_project`).
        args.extend(services.iter().map(|s| s.as_str()));
        self.execute_with_overrides(&args, overrides).await
    }

    /// Stop and remove containers
    #[instrument(skip(self))]
    pub async fn down(&self) -> Result<String> {
        self.execute(&["down"]).await
    }

    /// Stop containers without removing them (`docker compose stop`).
    #[instrument(skip(self))]
    pub async fn stop(&self) -> Result<String> {
        self.execute(&["stop"]).await
    }

    /// Start the project's existing containers without creating or recreating any
    /// (`docker compose start`).
    #[instrument(skip(self))]
    pub async fn start(&self) -> Result<String> {
        self.execute(&["start"]).await
    }

    /// Stop and remove containers with additional flags
    #[instrument(skip(self))]
    pub async fn down_with_flags(&self, flags: &[&str]) -> Result<String> {
        let mut args = vec!["down"];
        args.extend(flags);
        self.execute(&args).await
    }

    /// List services with their status
    #[instrument(skip(self))]
    pub async fn ps(&self) -> Result<Vec<ComposeService>> {
        let output = self.execute(&["ps", "--format", "json"]).await?;
        self.parse_ps_output(&output)
    }

    /// Parse docker compose ps JSON output
    fn parse_ps_output(&self, json_output: &str) -> Result<Vec<ComposeService>> {
        if json_output.trim().is_empty() {
            return Ok(Vec::new());
        }

        let services: Vec<serde_json::Value> = json_output
            .trim()
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| {
                DockerError::CLIError(format!("Failed to parse compose ps JSON: {}", e))
            })?;

        let mut result = Vec::new();
        for service in services {
            let compose_service = ComposeService {
                name: service
                    .get("Service")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                container_id: service
                    .get("ID")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                image: service
                    .get("Image")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                state: service
                    .get("State")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                status: service
                    .get("Status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
            };
            result.push(compose_service);
        }

        Ok(result)
    }

    /// Extract external volumes from compose configuration.
    ///
    /// Uses `docker compose config --format json` to get the merged configuration
    /// and extracts volume names that are marked as external.
    ///
    /// Per the spec (data-model.md): External volumes are those with `external: true`
    /// or `external: { name: "..." }` in the compose configuration. These must remain
    /// intact and not be replaced by injection logic.
    ///
    /// # Returns
    ///
    /// A list of external volume names. Returns an empty list if no volumes are defined
    /// or if none are marked as external.
    ///
    /// # Errors
    ///
    /// Returns an error if the docker compose config command fails to execute or
    /// produces invalid JSON output.
    #[instrument(skip(self))]
    pub async fn extract_external_volumes(&self) -> Result<Vec<String>> {
        let output = self.rendered_config().await?;
        parse_external_volumes_from_config(&output)
    }

    /// Extract profiles for target services from compose configuration.
    ///
    /// Uses `docker compose config --format json` to get the merged configuration
    /// and extracts the `profiles` arrays for the specified target services.
    ///
    /// Per spec §7: `docker compose config` returns the full resolved config
    /// including all services regardless of active profiles.
    #[instrument(skip(self))]
    pub async fn extract_service_profiles(
        &self,
        target_services: &[String],
    ) -> Result<Vec<String>> {
        let output = self.rendered_config().await?;
        parse_service_profiles_from_config(&output, target_services)
    }

    /// Inspect a compose service's "shape" — whether it provides an `image:`,
    /// a `build:` block, or neither — to decide how features should be installed.
    ///
    /// Per bead 14a, only the `image:` shape is supported today; `build:` returns
    /// `ServiceShape::Build` so callers can emit a clear "deferred to bead 14b"
    /// error without crashing.
    #[instrument(skip(self))]
    pub async fn extract_service_shape(&self, service_name: &str) -> Result<ServiceShape> {
        let output = self.rendered_config().await?;
        parse_service_shape_from_config(&output, service_name)
    }

    /// Read a service's `image:` / `build:` declarations without the `image:`-wins
    /// collapse [`Self::extract_service_shape`] applies — see [`ServiceBuildPlan`]
    /// for why `deacon build` needs the uncollapsed view. `Ok(None)` when the
    /// service is not in the resolved document.
    #[instrument(skip(self))]
    pub async fn extract_service_build_plan(
        &self,
        service_name: &str,
    ) -> Result<Option<ServiceBuildPlan>> {
        let output = self.rendered_config().await?;
        parse_service_build_plan(&output, service_name)
    }

    /// The service's `user:`, as the rendered compose config reports it (`Ok(None)` when
    /// it declares none, or when the service is absent). The reference's `service.user`,
    /// which `updateRemoteUserUID` falls back to after `remoteUser` (`dockerCompose.ts:413`).
    pub async fn extract_service_user(&self, service_name: &str) -> Result<Option<String>> {
        let output = self.rendered_config().await?;
        parse_service_user_from_config(&output, service_name)
    }

    /// The primary service's **declared** entrypoint, as the rendered compose config
    /// reports it (`Ok(None)` when it declares none, or when the service is absent).
    ///
    /// Needed because deacon's keep-alive is injected as an `entrypoint:` that PREPENDS to
    /// the declared one rather than replacing it (T117, see
    /// [`ComposeProject::keepalive_entrypoint`]) — so the declared value has to be read
    /// before the override can be written. The rendered config is used, not the raw compose
    /// file, so `extends`/multi-file merging and interpolation are already applied.
    pub async fn extract_service_entrypoint(
        &self,
        service_name: &str,
    ) -> Result<Option<Vec<String>>> {
        let output = self.rendered_config().await?;
        parse_service_entrypoint_from_config(&output, service_name)
    }
}

/// The error a failed `docker compose <args>` invocation is reported as.
///
/// A failed `build` is a [`DockerError::BuildFailed`] naming the command, which `up`
/// reports as the reference does, `Command failed: <cmd> <args>` (#1062). Every other
/// subcommand keeps its `CLIError`; the text is the same either way.
fn compose_failure(args: &[&str], rendered: String, stderr: &str) -> DockerError {
    let detail = format!("Docker compose command failed: {}", stderr);
    if args.first() == Some(&"build") {
        DockerError::BuildFailed {
            command: rendered,
            detail,
        }
    } else {
        DockerError::CLIError(detail)
    }
}

/// Parse the `user:` of `service_name` out of `docker compose config --format json` output.
/// A number (`user: 1000`, which YAML reads as an integer) is reported as its digits.
fn parse_service_user_from_config(json_output: &str, service_name: &str) -> Result<Option<String>> {
    if json_output.trim().is_empty() {
        return Ok(None);
    }
    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;
    Ok(
        match config
            .get("services")
            .and_then(|s| s.get(service_name))
            .and_then(|s| s.get("user"))
        {
            Some(serde_json::Value::String(user)) => Some(user.clone()),
            Some(serde_json::Value::Number(n)) => Some(n.to_string()),
            _ => None,
        },
    )
}

/// Parse the declared `entrypoint` of `service_name` out of `docker compose config --format
/// json` output. Accepts both compose forms — a string (shell form) and an array (exec form)
/// — and normalizes to an argv vector.
fn parse_service_entrypoint_from_config(
    json_output: &str,
    service_name: &str,
) -> Result<Option<Vec<String>>> {
    if json_output.trim().is_empty() {
        return Ok(None);
    }
    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;
    let Some(entrypoint) = config
        .get("services")
        .and_then(|s| s.as_object())
        .and_then(|s| s.get(service_name))
        .and_then(|s| s.get("entrypoint"))
    else {
        return Ok(None);
    };
    match entrypoint {
        // Shell form: compose passes it to `/bin/sh -c`, so preserve that framing rather
        // than word-splitting it here (splitting would break quoted arguments).
        serde_json::Value::String(s) if !s.trim().is_empty() => Ok(Some(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            s.clone(),
        ])),
        serde_json::Value::Array(items) => {
            let argv: Vec<String> = items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            Ok(if argv.is_empty() { None } else { Some(argv) })
        }
        _ => Ok(None),
    }
}

/// The image name Compose gives a built service when the service authors no
/// `image:` of its own.
///
/// Compose v2 joins the project and service names with a hyphen (v1 used an
/// underscore); deacon requires v2, so the hyphen form is the only one produced.
pub fn default_service_image_name(project_name: &str, service: &str) -> String {
    format!("{}-{}", project_name, service)
}

/// A synthesized `build:` section for a service that declares only an `image:`.
///
/// Compose builds nothing for such a service, so there is no build for a label to
/// ride and no image but the pulled base to report. The reference CLI answers this
/// by supplying BOTH halves — a one-`FROM` Dockerfile over the service's own image,
/// and an `image:` naming the result — and that is what this carries.
///
/// The `image:` override is not optional cosmetics: without it Compose would tag
/// the build result with the service's authored `image:`, CLOBBERING the pulled
/// base (`alpine:3.19` would come to mean this workspace's derived image on the
/// host). That is why the reference sets `overrideImageName` on exactly this shape.
#[derive(Debug, Clone)]
pub struct SynthesizedServiceBuild<'a> {
    /// Name to build and tag as, replacing the service's authored `image:`.
    pub image_name: &'a str,
    /// Directory holding the synthesized Dockerfile — and nothing else, so the
    /// build context stays empty.
    pub context_dir: &'a Path,
    /// Its filename within `context_dir`, or `None` when the overlay's
    /// [`FeatureBuildLayer`] names the document instead — an `image:` service
    /// extended with Features builds the merged Feature document over an EMPTY
    /// context, as the reference does (`dockerCompose.ts`,
    /// `buildAndExtendDockerCompose`: `context: <persistedFolder>/empty-folder`).
    pub dockerfile: Option<&'a str>,
}

/// The generated document deacon builds INSTEAD of the service's own Dockerfile:
/// the Feature-install document when the configuration declares Features, and
/// otherwise the reference's Features-free one, whose only addition is the stage
/// carrying the `devcontainer.metadata` `LABEL` (`containerFeatures.ts`,
/// `getImageBuildOptions`).
///
/// It is the author's Dockerfile with a stage appended, written
/// outside the workspace and named by absolute path — so Compose keeps resolving
/// the service's own `context`, `args`, `labels` and everything else the author
/// wrote, and only the document being built changes. That is the reference CLI's
/// own shape (its `Dockerfile-with-features` arrives the same way), and it is why
/// its `build.args` were never at risk of being dropped ([#629]).
///
/// [#629]: https://github.com/get2knowio/deacon/issues/629
#[derive(Debug, Clone)]
pub struct FeatureBuildLayer<'a> {
    /// Absolute path to the merged base + Feature Dockerfile. Outside the build
    /// context on purpose; BuildKit reads it from the client either way.
    pub dockerfile: &'a Path,
    /// The stage the Feature layer ends at. Named explicitly for a `build:`
    /// service because the author may have declared a `build.target` of their
    /// own, which would otherwise stop the build before the Features are
    /// installed. `None` for an `image:` service, whose merged document ends at
    /// the Feature stage and which the reference builds with no `target:`.
    pub target: Option<&'a str>,
    /// `name=path` build contexts the install stage's `RUN --mount`s resolve
    /// against, as `(name, path)` pairs.
    pub additional_contexts: &'a [(String, String)],
    /// Cache sources/destination for this build. They ride the document because
    /// `docker compose build` has no `--cache-from` / `--cache-to` flag.
    pub cache_from: &'a [String],
    /// See [`Self::cache_from`].
    pub cache_to: Option<&'a str>,
    /// Target platform, for the same reason.
    pub platform: Option<&'a str>,
}

/// What `deacon build` layers over a Compose project so the produced image carries
/// what the reference's does.
///
/// There is deliberately no `labels:` key here. `devcontainer.metadata` reaches the
/// image as a `LABEL` instruction in the Dockerfile the overlay names — the
/// reference's own shape (`getDevcontainerMetadataLabel`, `imageMetadata.ts`) —
/// because a value in the Compose document is interpolated TWICE: once by Compose
/// reading the file, and again by `docker buildx bake`, to which Compose hands the
/// build as a JSON document on stdin. A `$`-doubled `$${devcontainerId}` survives
/// the first pass and fails the second (`-.json: Unknown variable; There is no
/// variable named "devcontainerId"`), so a label riding `build.labels` cannot
/// carry the configuration as authored.
#[derive(Debug, Clone)]
pub struct ComposeBuildOverlay<'a> {
    /// The service being built.
    pub service: &'a str,
    /// Set only for an `image:`-shaped service; see [`SynthesizedServiceBuild`].
    pub synthesized_build: Option<SynthesizedServiceBuild<'a>>,
    /// Set when the configuration declares Features, or when a Features-free
    /// `build:` service's label stage is built; see [`FeatureBuildLayer`].
    pub feature_layer: Option<FeatureBuildLayer<'a>>,
}

impl ComposeBuildOverlay<'_> {
    /// Render the overlay as a compose document, or `None` when it would say
    /// nothing — in which case the caller should run the plain build rather than
    /// pipe an empty override.
    #[must_use = "the rendered override should be passed to compose build"]
    pub fn to_yaml(&self) -> Option<String> {
        if self.synthesized_build.is_none() && self.feature_layer.is_none() {
            return None;
        }

        let mut yaml = String::from("services:\n");
        yaml.push_str(&format!("  {}:\n", self.service));

        if let Some(synth) = &self.synthesized_build {
            // Not `escape_compose_value`: an image reference carries no `$` that
            // Compose should pass through, matching `generate_injection_override`.
            yaml.push_str(&format!(
                "    image: {}\n",
                escape_yaml_value(synth.image_name)
            ));
        }

        yaml.push_str("    build:\n");
        let context_line = |synth: &SynthesizedServiceBuild<'_>| {
            format!(
                "      context: {}\n",
                escape_compose_value(&synth.context_dir.display().to_string())
            )
        };
        if let (Some(synth), None) = (&self.synthesized_build, &self.feature_layer) {
            yaml.push_str(&context_line(synth));
            if let Some(dockerfile) = synth.dockerfile {
                yaml.push_str(&format!(
                    "      dockerfile: {}\n",
                    escape_compose_value(dockerfile)
                ));
            }
        }
        if let Some(layer) = &self.feature_layer {
            // The reference's key order (`dockerCompose.ts`,
            // `buildAndExtendDockerCompose`): `dockerfile`, `target` when the
            // service names one, then the `context` an `image:` service lacks.
            yaml.push_str(&format!(
                "      dockerfile: {}\n",
                escape_compose_value(&layer.dockerfile.display().to_string())
            ));
            if let Some(target) = layer.target {
                yaml.push_str(&format!("      target: {}\n", escape_compose_value(target)));
            }
            if let Some(synth) = &self.synthesized_build {
                yaml.push_str(&context_line(synth));
            }
            if !layer.additional_contexts.is_empty() {
                yaml.push_str("      additional_contexts:\n");
                for (name, path) in layer.additional_contexts {
                    yaml.push_str(&format!(
                        "        - {}\n",
                        escape_compose_value(&format!("{}={}", name, path))
                    ));
                }
            }
            if !layer.cache_from.is_empty() {
                yaml.push_str("      cache_from:\n");
                for source in layer.cache_from {
                    yaml.push_str(&format!("        - {}\n", escape_compose_value(source)));
                }
            }
            if let Some(cache_to) = layer.cache_to {
                yaml.push_str("      cache_to:\n");
                yaml.push_str(&format!("        - {}\n", escape_compose_value(cache_to)));
            }
            if let Some(platform) = layer.platform {
                yaml.push_str("      platforms:\n");
                yaml.push_str(&format!("        - {}\n", escape_compose_value(platform)));
            }
        }
        Some(yaml)
    }
}

/// Shape of a compose service relevant to the features-install pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceShape {
    /// Service declares an `image:` to pull. The String is the resolved image
    /// reference from `docker compose config`.
    Image(String),
    /// Service declares a `build:` block. Field values are best-effort; future
    /// bead 14b will parse the referenced Dockerfile.
    Build {
        context: Option<String>,
        dockerfile: Option<String>,
        target: Option<String>,
    },
    /// Service exists but has neither `image:` nor `build:` — this is invalid for
    /// our purposes (compose itself would also reject it for `up`).
    Neither,
    /// The named service was not found in the resolved compose config.
    NotFound,
}

/// Parse external volumes from docker compose config JSON output.
///
/// This function extracts volume names that are marked as external from the
/// compose configuration. It handles both formats:
/// - `external: true` - Simple boolean form
/// - `external: { name: "actual-volume-name" }` - Object form with explicit name
///
/// # Arguments
///
/// * `json_output` - The JSON output from `docker compose config --format json`
///
/// # Returns
///
/// A list of external volume names. For the object form with `name`, the actual
/// external volume name is used. For the simple boolean form, the key name from
/// the volumes section is used.
fn parse_external_volumes_from_config(json_output: &str) -> Result<Vec<String>> {
    if json_output.trim().is_empty() {
        return Ok(Vec::new());
    }

    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;

    let mut external_volumes = Vec::new();

    if let Some(volumes) = config.get("volumes").and_then(|v| v.as_object()) {
        for (volume_name, volume_config) in volumes {
            // Check if the volume is marked as external
            if let Some(external) = volume_config.get("external") {
                if external.as_bool() == Some(true) {
                    // Simple form: external: true
                    external_volumes.push(volume_name.clone());
                    debug!("Found external volume (simple form): {}", volume_name);
                } else if external.is_object() {
                    // Object form: external: { name: "..." }
                    // In this case, the external volume name might differ from the key
                    if let Some(external_name) = external.get("name").and_then(|n| n.as_str()) {
                        external_volumes.push(external_name.to_string());
                        debug!(
                            "Found external volume (object form): {} -> {}",
                            volume_name, external_name
                        );
                    } else {
                        // external is an object but no name specified, use the key name
                        external_volumes.push(volume_name.clone());
                        debug!(
                            "Found external volume (object form, no name): {}",
                            volume_name
                        );
                    }
                }
            }
        }
    }

    debug!(
        "Extracted {} external volumes from compose config",
        external_volumes.len()
    );
    Ok(external_volumes)
}

/// Read the resolved project name out of `docker compose config --format json` output.
///
/// `None` when the document carries no non-empty `name` — the reference tests
/// `composeConfig?.name` for truthiness and falls through to its directory rule.
fn parse_project_name_from_config(json_output: &str) -> Result<Option<String>> {
    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;

    Ok(config
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string))
}

/// Parse service profiles from docker compose config JSON output.
///
/// Extracts the `profiles` arrays from services that match the target
/// service names. Returns a deduplicated list of profile names preserving
/// first-seen order.
///
/// Uses the same `docker compose config --format json` output pattern as
/// `parse_external_volumes_from_config`, avoiding a separate YAML parsing
/// dependency.
///
/// # Arguments
///
/// * `json_output` - The JSON output from `docker compose config --format json`
/// * `target_services` - Service names to collect profiles for (primary + runServices)
fn parse_service_profiles_from_config(
    json_output: &str,
    target_services: &[String],
) -> Result<Vec<String>> {
    if json_output.trim().is_empty() {
        return Ok(Vec::new());
    }

    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;

    let mut seen = std::collections::HashSet::new();
    let mut profiles = Vec::new();

    if let Some(services) = config.get("services").and_then(|s| s.as_object()) {
        for target in target_services {
            if let Some(service_def) = services.get(target) {
                if let Some(service_profiles) =
                    service_def.get("profiles").and_then(|p| p.as_array())
                {
                    for profile_val in service_profiles {
                        if let Some(profile_name) = profile_val.as_str() {
                            if seen.insert(profile_name.to_string()) {
                                profiles.push(profile_name.to_string());
                                debug!("Found profile '{}' for service '{}'", profile_name, target);
                            }
                        }
                    }
                }
            }
        }
    }

    debug!(
        "Extracted {} profiles from compose config for services {:?}",
        profiles.len(),
        target_services
    );
    Ok(profiles)
}

/// Parse a single service's shape (image: vs build:) from the resolved compose config JSON.
///
/// Decision rule:
/// - `image:` present (string) → `ServiceShape::Image`. Per compose semantics, even when both
///   `image:` and `build:` are set, `image:` is what `compose pull` would use as the published
///   tag; for feature installation we always extend the image side.
/// - `build:` present (object or string) → `ServiceShape::Build` with best-effort field extraction.
///   `build:` may be a shorthand string (the build context) per compose schema, in which case
///   we capture it as context and leave dockerfile/target unset.
/// - Neither → `ServiceShape::Neither`.
/// - Service key missing → `ServiceShape::NotFound`.
fn parse_service_shape_from_config(json_output: &str, service_name: &str) -> Result<ServiceShape> {
    let Some(plan) = parse_service_build_plan(json_output, service_name)? else {
        return Ok(ServiceShape::NotFound);
    };
    Ok(match (plan.image, plan.build) {
        (Some(image), _) => ServiceShape::Image(image),
        (None, Some(build)) => ServiceShape::Build {
            context: build.context,
            dockerfile: build.dockerfile,
            target: build.target,
        },
        (None, None) => ServiceShape::Neither,
    })
}

/// A service's `build:` section as the resolved compose config spells it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServiceBuildSection {
    pub context: Option<String>,
    pub dockerfile: Option<String>,
    pub target: Option<String>,
    /// The service's `build.args`. Compose applies them itself, so nothing has to
    /// forward them — they are read so that a `FROM $ARG` or `USER $ARG` in the
    /// Dockerfile resolves against the values the build will really use. An entry
    /// with no value declares a passthrough from the environment and carries
    /// nothing to substitute, so it is not recorded.
    pub args: BTreeMap<String, String>,
}

/// A service's build-relevant declarations, WITHOUT the `image:`-wins collapse
/// [`ServiceShape`] applies.
///
/// That collapse is right for the feature-install pipeline, which extends the
/// image side either way, and wrong for deciding whether Compose BUILDS anything:
/// a service declaring both `image:` and `build:` is built by Compose and tagged
/// with the authored `image:`, so treating it as image-only would replace a real
/// build with a synthesized one-`FROM` stand-in. Both views come from one parse so
/// they cannot disagree about the document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServiceBuildPlan {
    /// The service's authored `image:`, if any.
    pub image: Option<String>,
    /// Its `build:` section, if any.
    pub build: Option<ServiceBuildSection>,
}

impl ServiceBuildPlan {
    /// The image reference `docker compose build` tags this service's result with:
    /// its authored `image:` when it has one, else Compose's `<project>-<service>`
    /// default.
    pub fn built_image_name(&self, project_name: &str, service: &str) -> String {
        self.image
            .clone()
            .unwrap_or_else(|| default_service_image_name(project_name, service))
    }
}

/// Parse one service's `image:` / `build:` declarations out of the resolved
/// compose config JSON. `Ok(None)` when the service is not in the document.
///
/// `build:` may be a shorthand string (the build context) per the compose schema,
/// in which case it is captured as `context` with the other fields unset.
fn parse_service_build_plan(
    json_output: &str,
    service_name: &str,
) -> Result<Option<ServiceBuildPlan>> {
    if json_output.trim().is_empty() {
        return Ok(None);
    }

    let config: serde_json::Value = serde_json::from_str(json_output).map_err(|e| {
        DockerError::CLIError(format!("Failed to parse compose config JSON: {}", e))
    })?;

    let Some(service) = config
        .get("services")
        .and_then(|s| s.as_object())
        .and_then(|s| s.get(service_name))
    else {
        return Ok(None);
    };

    let image = service
        .get("image")
        .and_then(|v| v.as_str())
        .map(String::from);

    let build = match service.get("build") {
        Some(serde_json::Value::String(context)) => Some(ServiceBuildSection {
            context: Some(context.clone()),
            ..Default::default()
        }),
        Some(serde_json::Value::Object(obj)) => Some(ServiceBuildSection {
            context: obj
                .get("context")
                .and_then(|v| v.as_str())
                .map(String::from),
            dockerfile: obj
                .get("dockerfile")
                .and_then(|v| v.as_str())
                .map(String::from),
            target: obj.get("target").and_then(|v| v.as_str()).map(String::from),
            args: obj
                .get("args")
                .and_then(|v| v.as_object())
                .map(|args| {
                    args.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default(),
        }),
        _ => None,
    };

    Ok(Some(ServiceBuildPlan { image, build }))
}

/// Docker Compose manager
pub struct ComposeManager {
    /// Docker binary path
    docker_path: String,
    /// The standalone Compose executable (`--docker-compose-path`) to fall back to;
    /// see [`select_compose_cli`].
    compose_path: String,
    /// Global Docker CLI arguments (`--docker-arg`) for every invocation.
    docker_args: Vec<String>,
    /// Whether Compose builds on the classic builder (`DOCKER_BUILDKIT=0`).
    classic_builder: bool,
    /// How the primary service's `environment:` is rendered into the injected
    /// override (#996); see [`ComposeProject::generate_injection_override_with_options`].
    strictness: Strictness,
    /// The rendered configurations this manager's commands have read; see
    /// [`RenderedConfigs`].
    rendered_configs: RenderedConfigs,
    /// Where the override files this manager writes are persisted; see
    /// [`Self::with_override_folder`].
    override_folder: Option<crate::compose_overrides::OverrideFolder>,
}

impl ComposeManager {
    /// Create a new compose manager
    pub fn new() -> Self {
        Self {
            docker_path: "docker".to_string(),
            compose_path: DEFAULT_COMPOSE_PATH.to_string(),
            docker_args: Vec::new(),
            classic_builder: false,
            strictness: Strictness::default(),
            rendered_configs: RenderedConfigs::default(),
            override_folder: None,
        }
    }

    /// Create a new compose manager with custom docker path
    pub fn with_docker_path(docker_path: String) -> Self {
        Self {
            docker_path,
            compose_path: DEFAULT_COMPOSE_PATH.to_string(),
            docker_args: Vec::new(),
            classic_builder: false,
            strictness: Strictness::default(),
            rendered_configs: RenderedConfigs::default(),
            override_folder: None,
        }
    }

    /// A manager that drives `cli`'s binary with `cli`'s global arguments and
    /// Compose fallback — the way to build one from a resolved runtime, so none of
    /// the three can be dropped.
    pub fn for_runtime(cli: &crate::docker::CliRuntime) -> Self {
        Self::with_docker_path(cli.runtime_path().to_string())
            .with_compose_path(cli.compose_path().to_string())
            .with_docker_args(cli.global_args().to_vec())
    }

    /// The standalone Compose executable (`--docker-compose-path`) this manager's
    /// commands fall back to when the runtime has no `compose` plugin; see
    /// [`select_compose_cli`].
    #[must_use]
    pub fn with_compose_path(mut self, compose_path: String) -> Self {
        self.compose_path = compose_path;
        self
    }

    /// Global Docker CLI arguments (`--docker-arg`) for every invocation this
    /// manager issues, `compose` and otherwise; see [`ComposeCommand::with_docker_args`].
    #[must_use]
    pub fn with_docker_args(mut self, docker_args: Vec<String>) -> Self {
        self.docker_args = docker_args;
        self
    }

    /// Render the injected override's `environment:` for `strictness` (#996): the
    /// reference's form by default, real line breaks kept under `--strict`. See
    /// [`ComposeProject::generate_injection_override_with_options`].
    #[must_use]
    pub fn with_strictness(mut self, strictness: Strictness) -> Self {
        self.strictness = strictness;
        self
    }

    /// Make every Compose invocation this manager issues build on the classic
    /// (non-BuildKit) builder, by running it with `DOCKER_BUILDKIT=0`.
    ///
    /// This is how `--buildkit never` reaches a Compose configuration. Compose
    /// has no flag for it; the environment variable is the switch Compose reads.
    /// A build on that builder has no named build contexts, so a caller that
    /// sets this must also stage Feature content as an image.
    pub fn with_classic_builder(mut self, classic_builder: bool) -> Self {
        self.classic_builder = classic_builder;
        self
    }

    /// Persist the override files this manager writes (a build override, a start
    /// override) in `folder`, as the reference persists them in its
    /// `persistedFolder` (#1080). Required by every method that writes one; a
    /// manager without it refuses to compose with an override rather than invent a
    /// location.
    #[must_use]
    pub fn with_override_folder(
        mut self,
        folder: crate::compose_overrides::OverrideFolder,
    ) -> Self {
        self.override_folder = Some(folder);
        self
    }

    fn override_folder(&self) -> Result<&crate::compose_overrides::OverrideFolder> {
        self.override_folder.as_ref().ok_or_else(|| {
            crate::errors::DeaconError::Internal(crate::errors::InternalError::Generic {
                message: "a Compose override was written by a manager with no override folder"
                    .to_string(),
            })
        })
    }

    /// The empty build context an `image:` service extended with Features is built
    /// over, in this manager's override folder (#1082); see
    /// [`crate::compose_overrides::OverrideFolder::empty_context_dir`].
    pub async fn empty_build_context_dir(&self) -> Result<PathBuf> {
        self.override_folder()?.empty_context_dir().await
    }

    /// Whether [`Self::with_classic_builder`] selected the classic builder.
    pub fn classic_builder(&self) -> bool {
        self.classic_builder
    }

    /// Create a compose project from configuration.
    ///
    /// `env_files` are the `--env-file` paths the caller will run Compose with. They are
    /// stored on the project AND used while resolving the project name, because a
    /// `--env-file` replaces Compose's default `.env` discovery and therefore changes
    /// the name Compose resolves (an authored `name: ${VAR}`, or a `COMPOSE_PROJECT_NAME`). Taking them as a parameter
    /// rather than letting callers assign the field afterwards is deliberate: `up`,
    /// `exec` and `down` must all land on the SAME project name, and a name resolved
    /// before the env files were attached would not.
    ///
    /// This is `async` because the project name is resolved by asking Compose for its
    /// configuration first, as the reference CLI does (see [`derive_project_name`]).
    #[instrument(skip(self, config))]
    pub async fn create_project(
        &self,
        config: &DevContainerConfig,
        base_path: &Path,
        config_dir: &Path,
        env_files: &[PathBuf],
    ) -> Result<ComposeProject> {
        let mut project = Self::create_project_with_name(
            config,
            base_path,
            config_dir,
            env_files,
            String::new(),
        )?;

        // `COMPOSE_PROJECT_NAME` is COMPOSE's environment variable, not a deacon flag, so
        // the CLAUDE.md rule that flag-backed vars must be declared with clap's `env =`
        // does not reach it — there is no `--project-name` flag on deacon to back it. It is
        // read here, at the single seam where a project name is resolved, and threaded
        // down as a parameter so the resolution stays testable (`unsafe_code = "deny"`
        // rules out `set_var` in a unit test).
        let process_env_project_name = std::env::var("COMPOSE_PROJECT_NAME").ok();

        project.name = derive_project_name(
            self,
            base_path,
            &project.compose_files,
            env_files,
            process_env_project_name.as_deref(),
        )
        .await?;
        Ok(project)
    }

    /// [`Self::create_project`] for a caller that already knows the project name: resolves
    /// the compose files and assembles the project, spawning nothing.
    pub fn create_project_with_name(
        config: &DevContainerConfig,
        base_path: &Path,
        config_dir: &Path,
        env_files: &[PathBuf],
        name: String,
    ) -> Result<ComposeProject> {
        // Check if docker_compose_file is specified
        if config.docker_compose_file.is_none() {
            return Err(ConfigError::Validation {
                message: "Configuration does not specify Docker Compose setup".to_string(),
            }
            .into());
        }

        let compose_files = config.get_compose_files();
        if compose_files.is_empty() {
            return Err(ConfigError::Validation {
                message: "No Docker Compose files specified".to_string(),
            }
            .into());
        }

        let service = config
            .service
            .as_ref()
            .ok_or_else(|| ConfigError::Validation {
                message: "No service specified for compose project".to_string(),
            })?;

        // Resolve compose file paths relative to the directory containing
        // devcontainer.json (`config_dir`), per the containers.dev spec
        // ("relative to the devcontainer.json file") and the reference CLI.
        // For the standard `.devcontainer/docker-compose.yml` layout this is the
        // `.devcontainer` dir, NOT the workspace folder. The project name and
        // working dir still derive from `base_path` (the workspace folder).
        let mut resolved_files = Vec::new();
        for file in &compose_files {
            // Absolutized (never canonicalized, #665): every Compose invocation runs
            // with `current_dir(base_path)`, so a `-f` still relative to deacon's own
            // working directory would be read against the workspace instead (#920).
            let file_path = crate::workspace::absolutize(&if Path::new(file).is_absolute() {
                PathBuf::from(file)
            } else {
                config_dir.join(file)
            });

            if !file_path.exists() {
                warn!("Compose file does not exist: {}", file_path.display());
            }

            resolved_files.push(file_path);
        }

        Ok(ComposeProject {
            name,
            base_path: base_path.to_path_buf(),
            compose_files: resolved_files,
            service: service.clone(),
            run_services: config.run_services().to_vec(),
            env_files: env_files.to_vec(),
            additional_mounts: Vec::new(), // Will be populated from CLI --mount flags
            profiles: Vec::new(),          // Will be populated from service profiles
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(), // Will be populated via populate_external_volumes()
            override_command: config.override_command,
            service_image_override: None,
            deacon_labels: IndexMap::new(), // Populated by the up flow from ContainerIdentity (#100)
        })
    }

    /// Populate external volumes for a compose project.
    ///
    /// This method uses `docker compose config --format json` to extract external
    /// volume declarations from the compose configuration files. The extracted
    /// volume names are stored in the project's `external_volumes` field.
    ///
    /// Per the spec (data-model.md): External volumes must remain intact and
    /// not be replaced or mutated by injection logic. This method enables
    /// tracking which volumes are external for validation and preservation.
    ///
    /// # Arguments
    ///
    /// * `project` - The compose project to populate external volumes for
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` on success. The project's `external_volumes` field
    /// is modified in-place.
    ///
    /// # Errors
    ///
    /// Returns an error if the docker compose config command fails to execute.
    /// This may happen if:
    /// - Docker is not available
    /// - The compose files are invalid
    /// - Variable substitution fails
    ///
    /// # Note
    ///
    /// This operation requires Docker to be available and may fail in
    /// environments without Docker. Callers should handle errors gracefully
    /// and potentially continue without external volume information if
    /// Docker is unavailable.
    #[instrument(skip(self))]
    pub async fn populate_external_volumes(&self, project: &mut ComposeProject) -> Result<()> {
        let command = self.get_command(project);
        let external_volumes = command.extract_external_volumes().await?;
        project.external_volumes = external_volumes;
        debug!(
            "Populated {} external volumes for project {}",
            project.external_volumes.len(),
            project.name
        );
        Ok(())
    }

    /// Populate profiles for a compose project from compose configuration.
    ///
    /// Uses `docker compose config --format json` to find which profiles are
    /// associated with the services that need to run (primary service + runServices).
    /// The collected profiles are then set on the project so that all
    /// subsequent compose commands include the appropriate `--profile` flags.
    ///
    /// Per spec §7: The up workflow must resolve compose config including profiles,
    /// and pass `--profile *` for each required profile to `docker compose up -d`.
    ///
    /// # Errors
    ///
    /// Returns an error if the docker compose config command fails.
    /// This requires Docker to be available.
    #[instrument(skip(self))]
    pub async fn populate_profiles(&self, project: &mut ComposeProject) -> Result<()> {
        let target_services = project.get_all_services();
        let command = self.get_command(project);
        let profiles = command.extract_service_profiles(&target_services).await?;
        project.profiles = profiles;
        debug!(
            "Populated {} profiles for project {}: {:?}",
            project.profiles.len(),
            project.name,
            project.profiles
        );
        Ok(())
    }

    /// Get compose command for a project
    ///
    /// Per T005: Threads profiles, env-files, and project naming through all compose invocations
    pub fn get_command(&self, project: &ComposeProject) -> ComposeCommand {
        ComposeCommand::new(project.base_path.clone(), project.compose_files.clone())
            .with_docker_path(self.docker_path.clone())
            .with_compose_path(self.compose_path.clone())
            .with_docker_args(self.docker_args.clone())
            .with_project_name(project.name.clone())
            .with_env_files(project.env_files.clone())
            .with_profiles(project.profiles.clone())
            .with_classic_builder(self.classic_builder)
            .with_rendered_configs(self.rendered_configs.clone())
    }

    /// Check if project containers are running
    #[instrument(skip(self))]
    pub async fn is_project_running(&self, project: &ComposeProject) -> Result<bool> {
        let command = self.get_command(project);
        let services = command.ps().await?;

        // Get all services that should be running (primary + run_services)
        let all_services = project.get_all_services();

        // Check if all required services are running
        let running_services: Vec<String> = services
            .iter()
            .filter(|s| s.state == "running")
            .map(|s| s.name.clone())
            .collect();

        let all_running = all_services
            .iter()
            .all(|service| running_services.contains(service));

        debug!(
            "Project {} all services {:?} running: {} (running services: {:?})",
            project.name, all_services, all_running, running_services
        );

        Ok(all_running)
    }

    /// Start compose project
    ///
    /// Per FR-001/FR-002: injects mounts and env into the primary service through
    /// the start override, persisted as a `docker-compose.devcontainer.containerFeatures-…`
    /// file in the manager's override folder and passed with `-f` after
    /// `build_override` (the file the service was just built with, if any), as the
    /// reference composes its `up` (#1080).
    #[instrument(skip(self))]
    pub async fn start_project(
        &self,
        project: &ComposeProject,
        gpu_mode: crate::gpu::GpuMode,
        service_options: &ComposeServiceOptions,
        build_override: Option<&Path>,
    ) -> Result<()> {
        let command = self.get_command(project);
        // Per spec, `runServices` defaults to all services: an empty selection
        // means we pass no service names to `compose up`, so Compose starts
        // every service. An explicit `runServices` scopes the up to
        // primary ∪ runServices.
        let services = project.up_service_selection();

        debug!(
            "Starting compose project {} with services: {:?} (empty = all), gpu_mode: {:?}",
            project.name, services, gpu_mode
        );

        // Read the service's DECLARED entrypoint before writing the override: deacon's
        // keep-alive prepends to it rather than replacing it (T117), so it has to be in
        // hand. A failure to read is not fatal — the wrapper alone still keeps the container
        // alive and still execs the declared COMMAND, so the fallback degrades to "a
        // declared entrypoint is not preserved" rather than to "nothing runs".
        let service_entrypoint = match command.extract_service_entrypoint(&project.service).await {
            Ok(ep) => ep,
            Err(e) => {
                warn!(
                    "Could not read declared entrypoint for compose service '{}': {}. \
                     Proceeding without preserving it.",
                    project.service, e
                );
                None
            }
        };

        if gpu_mode == crate::gpu::GpuMode::Detect {
            // Resolved on the create path by `gpu::resolve_gpu_request`; reaching here
            // unresolved is a caller bug, and requesting nothing is the safe reading.
            warn!(
                "GpuMode::Detect passed to start_project - this indicates a bug. Skipping GPU request."
            );
        }
        // Generate injection override if we have mounts or env to inject. A GPU is requested
        // here, in the document, because `compose up` takes no `--gpus` flag.
        if !self.strictness.is_strict()
            && let Some(message) = project.line_break_warning()
        {
            warn!("{message}");
        }
        if !self.strictness.is_strict()
            && let Some(message) =
                crate::keepalive::compose_entrypoint_warning(&service_options.entrypoints)
        {
            warn!("{message}");
        }
        let injection_override = project.generate_injection_override_with_options(
            service_entrypoint.as_deref(),
            gpu_mode == crate::gpu::GpuMode::All,
            service_options,
            self.strictness,
        );

        let mut overrides: Vec<PathBuf> =
            build_override.map(Path::to_path_buf).into_iter().collect();
        if let Some(yaml) = injection_override.as_deref() {
            overrides.push(self.override_folder()?.write_start_override(yaml).await?);
        }
        command
            .up_with_overrides(&services, true, false, &overrides)
            .await?;

        debug!("Compose project {} started successfully", project.name);
        Ok(())
    }

    /// Start an existing compose project's containers again, creating and recreating
    /// nothing (#883).
    ///
    /// This is how `up` reattaches to a stopped project. `persisted_overrides` are the
    /// override files the primary container was created with, when they are all still
    /// on disk ([`crate::compose_overrides::persisted_overrides_for_reattach`]): the
    /// project is then composed with them and started with `up -d --no-recreate`, as
    /// the reference restores them "from persisted storage" (#1080). Without them the
    /// containers are started with `start`, which renders nothing, so nothing about the
    /// edited configuration — a new image, new environment — can reach the containers
    /// the workspace already has.
    #[instrument(skip(self))]
    pub async fn start_existing_project(
        &self,
        project: &ComposeProject,
        persisted_overrides: Option<&[PathBuf]>,
    ) -> Result<()> {
        let command = self.get_command(project);
        match persisted_overrides {
            Some(overrides) => {
                command
                    .up_with_overrides(&project.up_service_selection(), true, true, overrides)
                    .await?;
            }
            None => {
                command.start().await?;
            }
        }
        debug!("Compose project {} started again", project.name);
        Ok(())
    }

    /// Stop compose project
    #[instrument(skip(self))]
    pub async fn stop_project(&self, project: &ComposeProject) -> Result<()> {
        let command = self.get_command(project);

        debug!("Stopping compose project {}", project.name);

        // `docker compose stop` — stop the services but keep the containers so
        // `down` (the default `stopCompose` action, without `--remove`) mirrors
        // single-container `down`: stopped-but-present, resumable on next `up`.
        // Removal is reserved for `down --remove` (-> down_project).
        command.stop().await?;

        debug!("Compose project {} stopped successfully", project.name);
        Ok(())
    }

    /// Stop and remove compose project containers
    #[instrument(skip(self))]
    pub async fn down_project(&self, project: &ComposeProject) -> Result<()> {
        let command = self.get_command(project);

        debug!("Stopping and removing compose project {}", project.name);

        // Use down without --volumes to preserve volumes
        command.down_with_flags(&[]).await?;

        debug!(
            "Compose project {} stopped and removed successfully",
            project.name
        );
        Ok(())
    }

    /// Stop and remove compose project containers including volumes
    #[instrument(skip(self))]
    pub async fn down_project_with_volumes(&self, project: &ComposeProject) -> Result<()> {
        let command = self.get_command(project);

        debug!(
            "Stopping and removing compose project {} with volumes",
            project.name
        );

        // Use down with --volumes to remove named volumes as well
        command.down_with_flags(&["--volumes"]).await?;

        debug!(
            "Compose project {} stopped and removed with volumes successfully",
            project.name
        );
        Ok(())
    }

    /// Build a specific service in a Docker Compose project.
    ///
    /// This method executes `docker compose build <service>` to build the specified
    /// service defined in the project's compose configuration.
    ///
    /// # Arguments
    ///
    /// * `project` - The compose project containing the service
    /// * `service` - Name of the service to build
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The docker compose command fails to execute
    /// - The service does not exist in the project
    /// - The build process fails
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use deacon_core::compose::{ComposeManager, ComposeProject};
    /// # use indexmap::IndexMap;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let manager = ComposeManager::new();
    /// let project = ComposeProject {
    ///     name: "my-project".to_string(),
    ///     base_path: PathBuf::from("/path/to/project"),
    ///     compose_files: vec![PathBuf::from("docker-compose.yml")],
    ///     service: "web".to_string(),
    ///     run_services: Vec::new(),
    ///     env_files: Vec::new(),
    ///     additional_mounts: Vec::new(),
    ///     profiles: Vec::new(),
    ///     additional_env: IndexMap::new(),
    ///     external_volumes: Vec::new(),
    ///     override_command: Some(false),
    ///     service_image_override: None,
    ///     deacon_labels: IndexMap::new(),
    /// };
    ///
    /// manager.build_service(&project, "web", None).await?;
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip(self, sink))]
    pub async fn build_service(
        &self,
        project: &ComposeProject,
        service: &str,
        sink: Option<&dyn crate::docker_retry::BuildLineSink>,
    ) -> Result<()> {
        self.build_service_with_override(project, service, None, &[], sink)
            .await
            .map(|_| ())
    }

    /// [`Self::build_service`] with a build override layered over the project's own
    /// files.
    ///
    /// The override is persisted as a `docker-compose.devcontainer.build-<ms>.yml` file
    /// in the manager's override folder and passed with `-f`, as the reference does
    /// (#1080); its path is returned so `up` can compose the project's `up` with the
    /// same file. `None` when there was no override to write.
    ///
    /// This is how `deacon build` gets a `devcontainer.metadata` label onto the
    /// image a Compose build produces (#628): the override names a Dockerfile whose
    /// `LABEL` instruction writes it, never a `build.labels` value (see
    /// [`ComposeBuildOverlay`]). The label has to be an INPUT to the build: a
    /// label cannot be added by retagging, and adding one afterwards would mean a
    /// second build `FROM` a daemon-local tag, which #595 forbids.
    ///
    /// Overriding rather than replacing is deliberate, and is the reference CLI's
    /// own shape: Compose still resolves the service, so its `build.context`,
    /// `build.args` and everything else the author wrote keep applying, and only
    /// the keys the overlay names are added. That is also what puts the
    /// Feature-installing build on this path (#629) — enumerating the author's
    /// keys is what dropped them.
    ///
    /// `extra_args` are flags for `docker compose build` itself (`--no-cache`,
    /// `--builder`), for the settings that have no place in the document.
    #[instrument(skip(self, sink, override_yaml))]
    pub async fn build_service_with_override(
        &self,
        project: &ComposeProject,
        service: &str,
        override_yaml: Option<&str>,
        extra_args: &[String],
        sink: Option<&dyn crate::docker_retry::BuildLineSink>,
    ) -> Result<Option<PathBuf>> {
        let command = self.get_command(project);
        let override_file = match override_yaml {
            Some(yaml) => Some(self.override_folder()?.write_build_override(yaml).await?),
            None => None,
        };

        debug!(
            "Building compose project {} service {} (override: {})",
            project.name,
            service,
            override_yaml.is_some()
        );

        let mut args: Vec<&str> = vec!["build"];
        args.extend(extra_args.iter().map(String::as_str));
        args.push(service);
        command
            .execute_streamed_with_overrides(&args, sink, override_file.as_slice())
            .await?;

        debug!(
            "Compose project {} service {} built successfully",
            project.name, service
        );
        Ok(override_file)
    }

    /// Resolve the image reference `docker compose build` tags a service's build
    /// result with.
    ///
    /// Compose names the built image after the service's own `image:` when one is
    /// authored, and otherwise after its `<project>-<service>` default. Callers
    /// that need to hang additional tags off the produced image (`deacon build
    /// --image-name`, #619) must resolve that reference rather than assume the
    /// default, which is why the `image:` case is read back out of
    /// `docker compose config` instead of guessed.
    #[instrument(skip(self))]
    pub async fn resolve_service_image_name(
        &self,
        project: &ComposeProject,
        service: &str,
    ) -> Result<String> {
        let shape = self
            .get_command(project)
            .extract_service_shape(service)
            .await?;
        Ok(match shape {
            ServiceShape::Image(image) => image,
            _ => default_service_image_name(&project.name, service),
        })
    }

    /// Validate that a service exists in a Docker Compose project configuration.
    ///
    /// This method queries the compose configuration to determine if a service
    /// with the given name is defined in the project.
    ///
    /// # Arguments
    ///
    /// * `project` - The compose project to check
    /// * `service` - Name of the service to validate
    ///
    /// # Returns
    ///
    /// Returns `Ok(true)` if the service exists, `Ok(false)` if it doesn't.
    ///
    /// # Errors
    ///
    /// Returns an error if the docker compose command fails to execute.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use deacon_core::compose::{ComposeManager, ComposeProject};
    /// # use indexmap::IndexMap;
    /// # use std::path::PathBuf;
    /// # async fn example() -> anyhow::Result<()> {
    /// let manager = ComposeManager::new();
    /// let project = ComposeProject {
    ///     name: "my-project".to_string(),
    ///     base_path: PathBuf::from("/path/to/project"),
    ///     compose_files: vec![PathBuf::from("docker-compose.yml")],
    ///     service: "web".to_string(),
    ///     run_services: Vec::new(),
    ///     env_files: Vec::new(),
    ///     additional_mounts: Vec::new(),
    ///     profiles: Vec::new(),
    ///     additional_env: IndexMap::new(),
    ///     external_volumes: Vec::new(),
    ///     override_command: Some(false),
    ///     service_image_override: None,
    ///     deacon_labels: IndexMap::new(),
    /// };
    ///
    /// if manager.validate_service_exists(&project, "web").await? {
    ///     println!("Service 'web' exists in the project");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip(self))]
    pub async fn validate_service_exists(
        &self,
        project: &ComposeProject,
        service: &str,
    ) -> Result<bool> {
        let command = self.get_command(project);

        // Use docker compose config --services to list all available services
        let output = command.execute(&["config", "--services"]).await?;

        let services: Vec<String> = output
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        debug!(
            "Found services in compose project {}: {:?}",
            project.name, services
        );

        Ok(services.contains(&service.to_string()))
    }

    /// Get primary service container ID
    #[instrument(skip(self))]
    pub async fn get_primary_container_id(
        &self,
        project: &ComposeProject,
    ) -> Result<Option<String>> {
        let command = self.get_command(project);
        let services = command.ps().await?;

        let primary_service = services.iter().find(|s| s.name == project.service);

        match primary_service {
            Some(service) => {
                debug!(
                    "Found primary service container: {} -> {:?}",
                    service.name, service.container_id
                );
                Ok(service.container_id.clone())
            }
            None => {
                debug!(
                    "Primary service {} not found in running services",
                    project.service
                );
                Ok(None)
            }
        }
    }

    /// Get container IDs for all services in the project
    #[instrument(skip(self))]
    pub async fn get_all_container_ids(
        &self,
        project: &ComposeProject,
    ) -> Result<std::collections::HashMap<String, String>> {
        let command = self.get_command(project);
        let services = command.ps().await?;

        let mut container_ids = std::collections::HashMap::new();

        for service in services.iter() {
            if let Some(ref container_id) = service.container_id {
                container_ids.insert(service.name.clone(), container_id.clone());
                debug!(
                    "Found service container: {} -> {}",
                    service.name, container_id
                );
            }
        }

        debug!("Found {} service containers total", container_ids.len());
        Ok(container_ids)
    }
}

impl Default for ComposeManager {
    fn default() -> Self {
        Self::new()
    }
}

/// What the merged configuration — `devcontainer.json` plus every installed
/// Feature — asks of the primary service's container, beyond mounts and
/// environment: the reference renders all of it into the override it hands
/// `docker compose up` (`dockerCompose.ts` 0.93.0, `getDockerComposeOverride`,
/// :534 and :556-573). A Feature such as `docker-in-docker` depends on it: its
/// `privileged: true` and its `entrypoint` (which starts the inner daemon) are
/// how it works at all (#1065).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeServiceOptions {
    /// `privileged: true`, when the configuration or any Feature asks for it.
    pub privileged: bool,
    /// `init: true`, when the configuration or any Feature asks for it.
    pub init: bool,
    /// `user:`, the merged configuration's `containerUser` as the reference reads it
    /// (`dockerCompose.ts:525`, `mergedConfig.containerUser`), written only when it is
    /// truthy (`:563`). It overrides the service's own `user:`: the start override is the
    /// last file Compose reads.
    pub user: Option<String>,
    /// `cap_add:`, the union of the configuration's and the Features' `capAdd`.
    pub cap_add: Vec<String>,
    /// `security_opt:`, the union of the configuration's and the Features' `securityOpt`.
    pub security_opt: Vec<String>,
    /// The Features' `entrypoint`s, in installation order, run by the keep-alive
    /// wrapper ahead of the service's own entrypoint and command.
    pub entrypoints: Vec<String>,
}

impl ComposeProject {
    /// The names, in order, of the injected variables whose value holds a line break
    /// that the default rendering does not deliver as authored (#996): a newline (sent
    /// as the two characters `\n`), or a carriage return or U+0085 (folded to a space).
    pub fn env_names_with_line_breaks(&self) -> Vec<&str> {
        self.additional_env
            .iter()
            .filter(|(_, v)| v.contains(['\n', '\r', '\u{85}']))
            .map(|(k, _)| k.as_str())
            .collect()
    }

    /// The ONE default-mode warning naming every variable whose line breaks the
    /// reference's rendering changes, recommending `--strict` (#996, the #969 pattern);
    /// `None` when there is none. Names only — the values can be substituted host
    /// credentials (#999).
    pub fn line_break_warning(&self) -> Option<String> {
        let names = self.env_names_with_line_breaks();
        if names.is_empty() {
            return None;
        }
        let (noun, verb) = if names.len() == 1 {
            ("variable", "contains")
        } else {
            ("variables", "contain")
        };
        Some(format!(
            "Environment {noun} {} {verb} a line break: on the Docker Compose path a newline \
             reaches the container as the two characters \\n and a carriage return as a \
             space, as with the reference CLI. Use --strict (or DEACON_STRICT=1) to keep \
             the line breaks.",
            names.join(", ")
        ))
    }

    /// Get all services to start (primary + run services)
    pub fn get_all_services(&self) -> Vec<String> {
        let mut services = vec![self.service.clone()];
        services.extend(self.run_services.clone());
        services
    }

    /// Service names to pass to `docker compose up`.
    ///
    /// Per the containers.dev spec, `runServices` *"defaults to all services"*.
    /// When `run_services` is empty (unset) we return an empty list so that
    /// Compose brings up **all** services in the project — this mirrors the
    /// reference `@devcontainers/cli`, which omits service arguments to `up`
    /// when `runServices` is undefined. When `run_services` is set we scope to
    /// the explicit selection (primary service ∪ `runServices`) via
    /// [`Self::get_all_services`].
    pub fn up_service_selection(&self) -> Vec<String> {
        if self.run_services.is_empty() {
            Vec::new()
        } else {
            self.get_all_services()
        }
    }

    /// Generate the start override's YAML for mount/env injection.
    ///
    /// Per FR-001/FR-002: Apply CLI mounts and remote env to the primary service.
    /// [`ComposeManager::start_project`] persists the document as a
    /// `docker-compose.devcontainer.containerFeatures-…` file (#1080).
    ///
    /// **External Volume Preservation (FR-004, T010)**:
    /// This override only adds volumes to the service definition - it does NOT
    /// define or modify top-level volume declarations. External volumes declared
    /// in the original compose files remain intact, and missing external volumes
    /// will surface as compose errors (not silently replaced with bind mounts).
    ///
    /// The `entrypoint:` line injected into the compose override: the reference's keep-alive
    /// script ([`crate::keepalive::compose_entrypoint_line`]), followed by the service's own
    /// declared entrypoint (when it has one).
    ///
    /// # Why the entrypoint and not the command
    ///
    /// A devcontainer must stay alive long enough for lifecycle hooks and `exec` to attach,
    /// AND — on the compose path, per `overrideCommand`'s default of `false` — must still run
    /// the service's declared command. Putting the keep-alive in `command` cannot do both:
    /// it discards the command it replaces (T117). The reference's shape:
    ///
    /// ```text
    /// entrypoint = ["/bin/sh", "-c", <script>, "-"] ++ <declared entrypoint>
    /// command    = <declared command>          (or [] when overrideCommand: true)
    /// ```
    ///
    /// Docker appends `Cmd` to `Entrypoint` as arguments, so inside the script `"$@"` is
    /// the declared entrypoint followed by the declared command:
    ///
    /// - **declared command** → `exec "$@"` runs it, replacing the shell. The container
    ///   lives exactly as long as the service's own process.
    /// - **nothing declared** → `"$@"` is empty, `exec` is a no-op, and the
    ///   `while sleep 1 & wait $!` loop keeps the container alive; `trap "exit 0" 15` ends
    ///   it promptly on `docker stop`.
    /// - **declared entrypoint** → it is prepended-to, never replaced, so a multi-stage
    ///   entrypoint (tini, a wrapper script) still receives the command as its args.
    ///
    /// `"-"` occupies `$0` so the first real argument lands in `$1`.
    fn keepalive_entrypoint(
        service_entrypoint: Option<&[String]>,
        feature_entrypoints: &[String],
        strictness: Strictness,
    ) -> String {
        crate::keepalive::compose_entrypoint_line(
            feature_entrypoints,
            service_entrypoint.unwrap_or(&[]),
            strictness,
        )
    }

    /// Returns None only when there is nothing at all to inject.
    ///
    /// `service_entrypoint` is the primary service's **declared** entrypoint as the
    /// rendered compose config reports it ([`ComposeCommand::extract_service_entrypoint`]),
    /// or `None` when it declares none. It is prepended-to rather than replaced — see
    /// [`Self::keepalive_entrypoint`].
    #[must_use = "injection override should be passed to compose up"]
    pub fn generate_injection_override(
        &self,
        service_entrypoint: Option<&[String]>,
    ) -> Option<String> {
        self.generate_injection_override_with_gpu(service_entrypoint, false)
    }

    /// [`generate_injection_override`](Self::generate_injection_override), plus — when
    /// `request_gpu` is set — the reference's GPU reservation on the primary service
    /// (`devContainersSpecCLI.js` 0.93.0, `IU`):
    ///
    /// ```yaml
    ///     deploy:
    ///       resources:
    ///         reservations:
    ///           devices:
    ///             - capabilities: [gpu]
    /// ```
    pub fn generate_injection_override_with_gpu(
        &self,
        service_entrypoint: Option<&[String]>,
        request_gpu: bool,
    ) -> Option<String> {
        self.generate_injection_override_with_options(
            service_entrypoint,
            request_gpu,
            &ComposeServiceOptions::default(),
            Strictness::default(),
        )
    }

    /// [`generate_injection_override_with_gpu`](Self::generate_injection_override_with_gpu),
    /// plus what the merged configuration asks of the primary service's container
    /// ([`ComposeServiceOptions`]): `init`, `privileged`, `cap_add`, `security_opt`, and
    /// the Features' entrypoints in the keep-alive wrapper; and the primary service's `environment:` rendered for `strictness` (#996).
    ///
    /// - [`Strictness::Reference`] (the default) writes each variable as the reference
    ///   CLI does (`dockerCompose.ts` 0.93.0, `getDockerComposeOverride`, :566-567): see
    ///   [`reference_env_item`]. A real newline in a value reaches the container as the
    ///   two characters `\n`, and a carriage return is folded by the YAML parser.
    /// - [`Strictness::Strict`] writes each as a double-quoted YAML scalar
    ///   ([`escape_compose_value`]), so the container receives the value's bytes as
    ///   authored, line breaks included — what the single-container path delivers.
    pub fn generate_injection_override_with_options(
        &self,
        service_entrypoint: Option<&[String]>,
        request_gpu: bool,
        options: &ComposeServiceOptions,
        strictness: Strictness,
    ) -> Option<String> {
        // Spec default for `overrideCommand` is `true` for an image/Dockerfile and
        // **`false` when referencing a Docker Compose file** (devcontainerjson-reference.md,
        // which spells out the reason: "Set to `false` if the default command must run for
        // the container to function properly"). This function is only ever reached for
        // compose, so the default here is `false`.
        //
        // It read `unwrap_or(true)` until T117, so deacon replaced the service's declared
        // command with its keep-alive and the service's own process never ran. Measured
        // against pinned oracle 0.87.0: a service whose command creates a marker file and
        // then sleeps produces the marker under the reference and not under deacon. The
        // defect was invisible for the ubiquitous `command: ["sleep", "infinity"]` idiom,
        // which is why every compose fixture in the suite passed.
        let override_cmd = self.override_command.unwrap_or(false);

        // The keep-alive entrypoint is ALWAYS injected (see `keepalive_entrypoint`), so the
        // override is never empty on the compose path. The early return survives only for
        // callers that construct a project for inspection rather than for `up`.
        // Service names, volume names and mount paths: written raw by default, as the
        // reference writes them (`dockerCompose.ts` 0.93.0, :555-578), so the document is
        // the reference's byte for byte. Under `--strict` each goes through the one
        // escaper as a double-quoted scalar, so a path holding `: `, ` #` or a leading
        // `*`/`&` still means what it says instead of rendering a broken or different
        // document. Never `$`-doubled: Compose interpolates these in the reference too.
        let scalar = |value: &str| -> String {
            if strictness.is_strict() {
                escape_yaml_value(value)
            } else {
                value.to_string()
            }
        };

        let mut yaml = String::from("services:\n");
        yaml.push_str(&format!("  {}:\n", scalar(&self.service)));

        if let Some(ref image) = self.service_image_override {
            // Quote the image tag so reserved characters (':' is the separator
            // for tags) don't confuse the YAML parser.
            // Same rule as every other scalar here: a hand-rolled `"…"` that
            // escapes only `"` leaves a backslash to be reinterpreted by the YAML
            // parser (#609). Route it through the one escaper. NOT
            // `escape_compose_value` — an image reference is not `$`-doubled.
            yaml.push_str(&format!("    image: {}\n", escape_yaml_value(image)));
        }

        yaml.push_str(&Self::keepalive_entrypoint(
            service_entrypoint,
            &options.entrypoints,
            strictness,
        ));

        if override_cmd {
            // `overrideCommand: true` on the compose path means "do NOT run the service's
            // default command". The reference expresses that by CLEARING the command so the
            // entrypoint wrapper's `exec "$@"` has nothing to exec and falls through to the
            // keep-alive loop — measured: with `overrideCommand: true` the reference leaves
            // the same entrypoint in place and reports `Cmd: []`. Emptying the command is
            // therefore the whole of the override; the keep-alive itself lives in the
            // entrypoint either way.
            yaml.push_str("    command: []\n");
        }

        if options.init {
            yaml.push_str("    init: true\n");
        }
        // After `init:` and before `environment:`, as the reference orders it
        // (`dockerCompose.ts:562-564`): raw by default — so a numeric user renders as the
        // YAML integer Compose rejects, as it rejects the reference's — and a quoted
        // scalar under `--strict`, which makes it the string it names.
        if let Some(user) = options.user.as_deref() {
            yaml.push_str(&format!("    user: {}\n", scalar(user)));
        }
        if options.privileged {
            yaml.push_str("    privileged: true\n");
        }
        if !options.cap_add.is_empty() {
            yaml.push_str("    cap_add:\n");
            for cap in &options.cap_add {
                yaml.push_str(&format!("      - {}\n", escape_compose_value(cap)));
            }
        }
        if !options.security_opt.is_empty() {
            yaml.push_str("    security_opt:\n");
            for opt in &options.security_opt {
                yaml.push_str(&format!("      - {}\n", escape_compose_value(opt)));
            }
        }

        if !self.additional_env.is_empty() {
            yaml.push_str("    environment:\n");
            // IndexMap preserves insertion order - no sorting needed
            for (key, value) in &self.additional_env {
                if strictness.is_strict() {
                    let escaped = escape_compose_value(value);
                    yaml.push_str(&format!("      {}: {}\n", key, escaped));
                } else {
                    yaml.push_str(&format!("      - {}\n", reference_env_item(key, value)));
                }
            }
        }

        if !self.additional_mounts.is_empty() {
            yaml.push_str("    volumes:\n");
            for mount in &self.additional_mounts {
                if mount.mount_type == "tmpfs" {
                    yaml.push_str("      - type: tmpfs\n");
                    yaml.push_str(&format!("        target: {}\n", scalar(&mount.target)));
                    if mount.read_only {
                        yaml.push_str("        read_only: true\n");
                    }
                    continue;
                }

                // A `type=volume` mount with no source is an ANONYMOUS volume
                // (#617). The compose SHORT form cannot express it — `- /target`
                // reads as a target-only entry, and adding any option turns the
                // first field back into a source (`- /target:ro` means
                // source=/target, target=ro) — so emit the long form, which says
                // exactly this and nothing else.
                if mount.mount_type == "volume" && mount.source.is_empty() {
                    yaml.push_str("      - type: volume\n");
                    yaml.push_str(&format!("        target: {}\n", scalar(&mount.target)));
                    if mount.read_only {
                        yaml.push_str("        read_only: true\n");
                    }
                    continue;
                }

                let mut mount_str = format!("{}:{}", mount.source, mount.target);
                // Build options suffix: ro and/or consistency
                // Docker Compose short-form: source:target:options
                // Options can be comma-separated: :ro,cached or just :cached
                let mut options = Vec::new();
                if mount.read_only {
                    options.push("ro");
                }
                if let Some(ref consistency) = mount.consistency {
                    options.push(consistency);
                }
                if !options.is_empty() {
                    mount_str.push(':');
                    mount_str.push_str(&options.join(","));
                }
                yaml.push_str(&format!("      - {}\n", scalar(&mount_str)));
            }
        }

        if request_gpu {
            yaml.push_str(
                "    deploy:\n      resources:\n        reservations:\n          devices:\n            - capabilities: [gpu]\n",
            );
        }

        // Per #100: emit deacon labels on the primary service plus every
        // run_services entry, so external tooling (VS Code Dev
        // Containers reconnect, `docker ps --filter`, `deacon exec
        // --id-label`) finds compose-managed containers via the
        // standard `devcontainer.*` keys.
        if !self.deacon_labels.is_empty() {
            yaml.push_str("    labels:\n");
            for (key, value) in &self.deacon_labels {
                let escaped = escape_compose_value(value);
                yaml.push_str(&format!("      {}: {}\n", key, escaped));
            }
            for svc in &self.run_services {
                // Skip the primary service: it already has a full block above
                // (with image/command/labels). `runServices` commonly lists the
                // primary service alongside the others, and emitting it again
                // here produces a duplicate YAML mapping key ("mapping key
                // <svc> already defined") that docker compose rejects.
                if svc == &self.service {
                    continue;
                }
                yaml.push_str(&format!("  {}:\n", scalar(svc)));
                yaml.push_str("    labels:\n");
                for (key, value) in &self.deacon_labels {
                    let escaped = escape_compose_value(value);
                    yaml.push_str(&format!("      {}: {}\n", key, escaped));
                }
            }
        }

        // Named-volume mounts (e.g. a feature-contributed `type=volume`
        // mount, #272) must be declared under the compose file's top-level
        // `volumes:` key, or `docker compose up` rejects the project with
        // "refers to undefined volume …: invalid compose project". Compose
        // deep-merges `volumes:` across override files, so declaring an
        // already-known volume here as an empty mapping is a harmless no-op
        // (the base file's `external`/driver settings win); for a genuinely
        // new volume, this is what makes the reference valid. This is a
        // top-level (not per-service) YAML key, so it must sit outside the
        // `services:` block built above.
        //
        // An ANONYMOUS volume (`type=volume` with no source, #617) has no name to
        // declare — Compose creates it per-container — so it is skipped here; a
        // blank key would produce an invalid `volumes:` mapping.
        let mut new_volume_names: Vec<&str> = Vec::new();
        for mount in &self.additional_mounts {
            if mount.mount_type == "volume"
                && !mount.source.is_empty()
                && !new_volume_names.contains(&mount.source.as_str())
            {
                new_volume_names.push(&mount.source);
            }
        }
        if !new_volume_names.is_empty() {
            yaml.push_str("volumes:\n");
            for name in &new_volume_names {
                yaml.push_str(&format!("  {}: {{}}\n", scalar(name)));
            }
        }

        debug!(
            "Generated compose injection override for service '{}': {} env vars, {} mounts, {} labels, {} volumes, override_command={}",
            self.service,
            self.additional_env.len(),
            self.additional_mounts.len(),
            self.deacon_labels.len(),
            new_volume_names.len(),
            override_cmd,
        );

        Some(yaml)
    }

    /// Merge CLI remote environment with existing environment entries.
    ///
    /// Per the spec (FR-002, research.md Decision 3):
    /// - CLI/remote env entries override duplicate keys from env-files/service defaults
    /// - Non-conflicting keys remain untouched
    /// - Returns merged IndexMap with CLI values taking precedence
    ///
    /// # Arguments
    /// * `service_env` - Environment variables from compose service definition
    /// * `env_file_env` - Environment variables from env-files
    /// * `cli_env` - CLI-provided remote environment entries (highest precedence)
    ///
    /// # Returns
    /// Merged IndexMap with CLI precedence: CLI > env-files > service defaults
    pub fn merge_env_with_cli_precedence(
        service_env: &IndexMap<String, String>,
        env_file_env: &IndexMap<String, String>,
        cli_env: &IndexMap<String, String>,
    ) -> IndexMap<String, String> {
        let mut merged = IndexMap::new();

        // Layer 1: Service defaults (lowest precedence)
        for (key, value) in service_env {
            merged.insert(key.clone(), value.clone());
        }

        // Layer 2: Env-file values (override service defaults)
        for (key, value) in env_file_env {
            merged.insert(key.clone(), value.clone());
        }

        // Layer 3: CLI/remote env (highest precedence)
        for (key, value) in cli_env {
            merged.insert(key.clone(), value.clone());
        }

        debug!(
            "Merged env: {} service defaults + {} env-file + {} CLI = {} total",
            service_env.len(),
            env_file_env.len(),
            cli_env.len(),
            merged.len()
        );

        merged
    }

    /// Apply additional mounts and environment to this project.
    ///
    /// This method prepares the project for compose up by:
    /// 1. Setting additional mounts for the primary service
    /// 2. Merging CLI environment with precedence over defaults
    ///
    /// Per the spec, injection targets only the primary service.
    pub fn with_injection(
        mut self,
        additional_mounts: Vec<ComposeMount>,
        cli_env: IndexMap<String, String>,
    ) -> Self {
        self.additional_mounts = additional_mounts;
        self.additional_env = cli_env;
        self
    }
}

/// One `environment:` list item exactly as the reference CLI writes it
/// (`dockerCompose.ts` 0.93.0, :566-567):
///
/// ```text
/// - '${key}=${String(v).replace(/\n/g, '\\n').replace(/\$/g, '$$$$').replace(/'/g, "''")}'
/// ```
///
/// A single-quoted YAML scalar: every newline becomes the two characters `\n`, `$` is
/// doubled for Compose's interpolation, `'` is doubled for YAML, and nothing else is
/// touched — the key not at all. The rest is left to the YAML parser, as in the
/// reference, and that is MEASURED (oracle 0.93.0, Compose v5.7.1) rather than reasoned
/// about: a tab, a backslash, DEL and U+2028 arrive verbatim; a carriage return or U+0085
/// is folded to one space together with the blanks after it (`a\r  b` → `a b`); and a C0
/// control character such as 0x01 makes Compose reject the document
/// (`yaml: control characters are not allowed`), failing `up` as it fails the reference's.
fn reference_env_item(key: &str, value: &str) -> String {
    let value = value
        .replace('\n', "\\n")
        .replace('$', "$$")
        .replace('\'', "''");
    format!("'{key}={value}'")
}

/// Escape a value for the generated compose override.
///
/// Docker Compose interpolates `${…}` in every file it reads, so a `$` that must
/// reach Docker verbatim has to be doubled (`$$`) — the same escape the keep-alive
/// `wait $$!` above already spells out by hand. Without it Compose expands an unset
/// variable to the empty string, which is how the `devcontainer.metadata` label
/// recorded `source=/sib` for an authored `source=${localWorkspaceFolder}/sib`
/// (#437, a compose-path-only regression of #373: the label must carry the
/// configuration AS AUTHORED, templates intact, because it travels with the image).
fn escape_compose_value(value: &str) -> String {
    escape_yaml_value(&value.replace('$', "$$"))
}

/// Escape a value into a double-quoted YAML scalar.
///
/// Every value is emitted double-quoted, so every value is escaped. Those two
/// halves must travel together: a double-quoted YAML scalar PROCESSES escape
/// sequences, so quoting a value without escaping it is the one combination that
/// is wrong, and it is what #609 reported. `value with \back slash` tripped no
/// clause of the old `needs_quoting` predicate — no newline, colon, hash, quote
/// or edge space — so it took the branch that quoted but did not escape, and the
/// YAML parser read its `\b` back as U+0008 BACKSPACE. A lone trailing backslash
/// was worse still: it escaped the closing quote and produced a document Compose
/// could not parse at all.
///
/// Escaping unconditionally is a no-op for any value that needs no escaping, so
/// this narrows strictly to the mis-escaped cases and changes nothing else. In
/// particular a value carrying REAL newlines is unaffected — it always tripped
/// the old predicate and was always emitted as `\n`, which the parser turns back
/// into a real newline (deliberately out of scope here; see #480 batch 7).
///
/// Handled:
/// - `\` and `"` — doubled / escaped, or the parser reinterprets them.
/// - Newline, carriage return, tab — the named escapes.
/// - Every other C0 control and DEL — as `\xNN`. YAML forbids these raw inside a
///   double-quoted scalar, so passing them through produces an invalid document.
///
/// Everything else, non-ASCII included, is passed through verbatim: the override
/// file is written as UTF-8.
fn escape_yaml_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                escaped.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => escaped.push(c),
        }
    }
    escaped.push('"');
    escaped
}

/// The reference CLI's `toProjectName` (`src/spec-node/dockerCompose.ts`), ported exactly.
///
/// Lowercase, then drop every character outside `[-_a-z0-9]`. Nothing is replaced, nothing
/// is trimmed and nothing is truncated: a leading `_` or `-` survives (and Compose then
/// rejects the name, as it does for the reference), and a name that strips to nothing is
/// returned empty so the caller can fall through to its next source.
///
/// The reference keeps a second, older form (`[^a-z0-9]`, no hyphen or underscore) for
/// Compose before 1.21. deacon requires Compose v2, so only the current form is ported.
///
/// `to_lowercase` is Unicode-aware on purpose, matching JavaScript's `toLowerCase`: a
/// character whose lowercase form is ASCII (`K` KELVIN SIGN → `k`, `İ` → `i` + a combining
/// dot) contributes that ASCII letter, exactly as it does in the reference.
pub fn to_project_name(basename: &str) -> String {
    basename
        .to_lowercase()
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_'))
        .collect()
}

/// The value of the first `COMPOSE_PROJECT_NAME=` line in a `.env` document, as the
/// reference reads it: `/^COMPOSE_PROJECT_NAME=(.+)$/m`.
///
/// Only the FIRST matching line counts, even when its value is blank — a blank first match
/// makes the whole source empty, and a later line is never consulted. The key must start the
/// line (no leading whitespace, no `export`). Lines end at any of JavaScript's line
/// terminators. The value is returned raw; [`to_project_name`] strips quotes and whitespace
/// along with everything else it does not allow.
fn dotenv_project_name(contents: &str) -> Option<&str> {
    contents
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .find_map(|line| {
            line.strip_prefix("COMPOSE_PROJECT_NAME=")
                .filter(|value| !value.is_empty())
        })
}

/// Read `<workspace>/.env` for [`dotenv_project_name`].
///
/// A missing file or a directory in its place is "no such source", as in the reference;
/// any other read failure is an error, as in the reference. Bytes that are not UTF-8 are
/// decoded lossily, as Node's `Buffer#toString` does.
async fn read_workspace_dotenv(workspace_folder: &Path) -> Result<Option<String>> {
    let path = workspace_folder.join(".env");
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(DockerError::CLIError(format!(
            "Failed to read {} while resolving the Compose project name: {e}",
            path.display()
        ))
        .into()),
    }
}

/// Whether one compose document AUTHORS a top-level `name` with a truthy value.
///
/// The reference asks this only when Compose resolved the project name to the literal
/// `devcontainer`, which is also Compose's own default for a file in a `.devcontainer`
/// directory: an authored `name: devcontainer` is kept, a defaulted one is not. It parses
/// each file with js-yaml and tests `fragment.name` for truthiness; deacon has no YAML
/// parser, so this reads unindented `name:` lines. Falsy scalars (empty, `~`, `null`,
/// `false`, `0`, `''`, `""`) count as not authored. A `name` that reaches the top level
/// only through a YAML merge key (`<<: *anchor`) is not seen.
fn compose_document_authors_name(text: &str) -> bool {
    text.lines().any(|line| {
        let Some(rest) = ["name:", "\"name\":", "'name':"]
            .iter()
            .find_map(|key| line.strip_prefix(key))
        else {
            return false;
        };
        // A trailing ` # comment` is not part of the scalar.
        let value = match rest.find(" #") {
            Some(i) => &rest[..i],
            None => rest,
        }
        .trim();
        !value.is_empty()
            && !value.starts_with('#')
            && !matches!(
                value,
                "~" | "null" | "Null" | "NULL" | "false" | "False" | "FALSE" | "0" | "''" | "\"\""
            )
    })
}

/// Everything [`project_name_from_sources`] decides on, gathered by
/// [`derive_project_name`].
#[derive(Debug, Clone, Copy)]
pub struct ProjectNameSources<'a> {
    /// `COMPOSE_PROJECT_NAME` from deacon's own process environment.
    pub process_env: Option<&'a str>,
    /// The contents of `<workspace folder>/.env`, when it exists.
    pub workspace_dotenv: Option<&'a str>,
    /// The `name` `docker compose config` resolved for the compose file set.
    pub compose_name: Option<&'a str>,
    /// Whether any compose file authors a top-level `name` (see
    /// [`compose_document_authors_name`]). Consulted only when `compose_name` is
    /// `devcontainer`.
    pub compose_files_author_name: bool,
    /// The workspace folder (the reference's `workspace.configFolderPath`, which is the
    /// workspace folder for a folder workspace — NOT the git root and NOT the directory of
    /// `devcontainer.json`).
    pub workspace_folder: &'a Path,
    /// The first compose file, absolute.
    pub first_compose_file: Option<&'a Path>,
}

/// The reference CLI's `getProjectName` (`src/spec-node/dockerCompose.ts`), ported.
///
/// First non-empty result wins, each passed through [`to_project_name`]:
///
/// 1. `COMPOSE_PROJECT_NAME` from the process environment.
/// 2. The first `COMPOSE_PROJECT_NAME=` line of `<workspace folder>/.env`. The reference
///    reads `<cwd>/.env` with its cwd set to the workspace folder.
/// 3. The `name` Compose resolved — which is where an authored, interpolated `name:`, a
///    `COMPOSE_PROJECT_NAME` in the compose project directory's `.env` (or an `--env-file`),
///    and Compose's own directory default all arrive. When that name is `devcontainer` it
///    is used only if some compose file authors a `name`, because otherwise it is just
///    Compose's default for a `.devcontainer` directory.
/// 4. `<basename(workspace folder)>_devcontainer` when the first compose file sits in
///    `<workspace folder>/.devcontainer`, else the basename of that file's directory.
///
/// Paths compare exactly on Linux and case-insensitively elsewhere, as the reference's
/// `equalPaths` does.
pub fn project_name_from_sources(sources: &ProjectNameSources<'_>) -> String {
    if let Some(name) = sources
        .process_env
        .map(to_project_name)
        .filter(|n| !n.is_empty())
    {
        return name;
    }

    if let Some(name) = sources
        .workspace_dotenv
        .and_then(dotenv_project_name)
        .map(to_project_name)
        .filter(|n| !n.is_empty())
    {
        return name;
    }

    if let Some(compose_name) = sources.compose_name.filter(|n| !n.is_empty()) {
        if compose_name != "devcontainer" || sources.compose_files_author_name {
            return to_project_name(compose_name);
        }
    }

    let working_dir = sources
        .first_compose_file
        .and_then(Path::parent)
        .unwrap_or(sources.workspace_folder);
    let basename = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    if equal_paths(working_dir, &sources.workspace_folder.join(".devcontainer")) {
        return to_project_name(&format!(
            "{}_devcontainer",
            basename(sources.workspace_folder)
        ));
    }
    to_project_name(&basename(working_dir))
}

/// The reference's `equalPaths`: exact on Linux, case-insensitive on every other platform.
fn equal_paths(a: &Path, b: &Path) -> bool {
    let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
    if cfg!(target_os = "linux") {
        a == b
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// Resolve the Compose project name the way the reference CLI does (#997).
///
/// Compose is asked for its configuration FIRST, unconditionally, as the reference does
/// before it names anything (`readDockerComposeConfig`, then `getProjectName`). That is
/// what makes Compose's own answer available to rule 3, and it is also why a document
/// Compose cannot load — or a `COMPOSE_PROJECT_NAME` Compose rejects — fails here, as it
/// fails the reference, rather than later under a name nobody chose.
///
/// `docker compose config` is a client-side call: it needs the `docker` binary and its
/// Compose plugin but no daemon.
async fn derive_project_name(
    manager: &ComposeManager,
    workspace_folder: &Path,
    compose_files: &[PathBuf],
    env_files: &[PathBuf],
    process_env_project_name: Option<&str>,
) -> Result<String> {
    let command = ComposeCommand::new(workspace_folder.to_path_buf(), compose_files.to_vec())
        .with_docker_path(manager.docker_path.clone())
        .with_compose_path(manager.compose_path.clone())
        .with_docker_args(manager.docker_args.clone())
        .with_env_files(env_files.to_vec())
        .with_classic_builder(manager.classic_builder);
    let output = command
        .execute(&["config", "--format", "json"])
        .await
        .map_err(|err| {
            DockerError::CLIError(format!(
                "An error occurred retrieving the Docker Compose configuration: {err}"
            ))
        })?;
    let compose_name = parse_project_name_from_config(&output)?;

    let workspace_dotenv = read_workspace_dotenv(workspace_folder).await?;

    // Only an answer of `devcontainer` needs the authorship check, and the reference reads
    // the files last to first; read errors count as "not authored", as its `catch` does.
    let mut compose_files_author_name = false;
    if compose_name.as_deref() == Some("devcontainer") {
        for file in compose_files.iter().rev() {
            if let Ok(bytes) = tokio::fs::read(file).await {
                if compose_document_authors_name(&String::from_utf8_lossy(&bytes)) {
                    compose_files_author_name = true;
                    break;
                }
            }
        }
    }

    let name = project_name_from_sources(&ProjectNameSources {
        process_env: process_env_project_name,
        workspace_dotenv: workspace_dotenv.as_deref(),
        compose_name: compose_name.as_deref(),
        compose_files_author_name,
        workspace_folder,
        first_compose_file: compose_files.first().map(PathBuf::as_path),
    });
    debug!(project = %name, compose_name = ?compose_name, "Resolved the Compose project name");
    Ok(name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_service_user_is_read_as_written_and_a_number_as_its_digits() {
        let json = r#"{"services":{"app":{"user":"vscode"},"db":{"user":1000},"web":{}}}"#;
        assert_eq!(
            parse_service_user_from_config(json, "app")
                .unwrap()
                .as_deref(),
            Some("vscode")
        );
        assert_eq!(
            parse_service_user_from_config(json, "db")
                .unwrap()
                .as_deref(),
            Some("1000")
        );
        assert_eq!(parse_service_user_from_config(json, "web").unwrap(), None);
        assert_eq!(parse_service_user_from_config(json, "nope").unwrap(), None);
        assert_eq!(parse_service_user_from_config("", "app").unwrap(), None);
    }

    use super::*;
    use std::path::Path;
    use tempfile::TempDir;

    /// #999: a project's `{:?}` names its `additional_env` variables, never their
    /// values (it is the merged `containerEnv`).
    #[test]
    fn compose_project_debug_names_env_but_never_prints_values() {
        const VALUE: &str = "s3cr3t-sentinel";
        let mut additional_env = IndexMap::new();
        additional_env.insert("DEACON_TEST_SECRET".to_string(), VALUE.to_string());
        let project = ComposeProject {
            name: "proj".to_string(),
            base_path: PathBuf::from("/ws"),
            compose_files: Vec::new(),
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: None,
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };
        let rendered = format!("{project:?}");
        assert!(!rendered.contains(VALUE), "a value leaked: {rendered}");
        assert!(rendered.contains("DEACON_TEST_SECRET"), "{rendered}");
        assert!(rendered.contains("proj"), "{rendered}");
    }

    /// `DOCKER_BUILDKIT` as the spawned command will see it, if set on it.
    fn buildkit_env(command: &tokio::process::Command) -> Option<String> {
        command
            .as_std()
            .get_envs()
            .find(|(k, _)| *k == "DOCKER_BUILDKIT")
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    /// `--buildkit never` reaches Compose as `DOCKER_BUILDKIT=0` on every
    /// invocation a classic-builder manager issues, and on none otherwise.
    #[test]
    fn classic_builder_sets_docker_buildkit_off_on_every_invocation() {
        let project = ComposeProject {
            name: "p".to_string(),
            base_path: PathBuf::from("/w"),
            compose_files: vec![PathBuf::from("/w/docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };
        let classic = ComposeManager::new().with_classic_builder(true);
        assert!(classic.classic_builder());
        for args in [&["build", "app"][..], &["up", "-d"][..], &["config"][..]] {
            assert_eq!(
                buildkit_env(&classic.get_command(&project).build_command(args)),
                Some("0".to_string()),
                "{args:?}"
            );
        }
        let default = ComposeManager::new();
        assert!(!default.classic_builder());
        assert_eq!(
            buildkit_env(
                &default
                    .get_command(&project)
                    .build_command(&["build", "app"])
            ),
            None
        );
    }

    #[test]
    fn test_compose_command_build() {
        let temp_dir = TempDir::new().unwrap();
        let base_path = temp_dir.path().to_path_buf();
        let compose_files = vec![
            base_path.join("docker-compose.yml"),
            base_path.join("docker-compose.override.yml"),
        ];

        let cmd = ComposeCommand::new(base_path.clone(), compose_files.clone())
            .with_project_name("test-project".to_string());

        let command = cmd.build_command(&["up", "-d"]);

        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert!(args.contains(&"compose".to_string()));
        assert!(args.contains(&"-f".to_string()));
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"test-project".to_string()));
        assert!(args.contains(&"up".to_string()));
        assert!(args.contains(&"-d".to_string()));
    }

    /// `--docker-arg` values are the Docker CLI's own global options, so they go
    /// before `compose` — `docker <args> compose -f … up` — exactly where the
    /// reference puts them, and not after it, where the plugin would reject them.
    #[test]
    fn docker_args_precede_the_compose_plugin() {
        let temp_dir = TempDir::new().unwrap();
        let base_path = temp_dir.path().to_path_buf();
        let compose_file = base_path.join("docker-compose.yml");

        let cmd = ComposeCommand::new(base_path.clone(), vec![compose_file.clone()])
            .with_docker_args(vec!["-H".to_string(), "unix:///tmp/other.sock".to_string()])
            .with_project_name("proj".to_string());
        let args: Vec<String> = cmd
            .build_command(&["up", "-d"])
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert_eq!(
            args,
            [
                "-H".to_string(),
                "unix:///tmp/other.sock".to_string(),
                "compose".to_string(),
                "-f".to_string(),
                compose_file.to_string_lossy().to_string(),
                "-p".to_string(),
                "proj".to_string(),
                "up".to_string(),
                "-d".to_string(),
            ]
        );
    }

    /// A manager hands its `--docker-arg` values to every command it builds.
    #[test]
    fn compose_manager_threads_docker_args_into_its_commands() {
        let temp_dir = TempDir::new().unwrap();
        let project = ComposeProject {
            name: "proj".to_string(),
            base_path: temp_dir.path().to_path_buf(),
            compose_files: vec![temp_dir.path().join("docker-compose.yml")],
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
        };
        let manager = ComposeManager::with_docker_path("/opt/docker".to_string())
            .with_docker_args(vec!["--context=other".to_string()]);
        let command = manager.get_command(&project).build_command(&["ps"]);
        assert_eq!(command.as_std().get_program(), "/opt/docker");
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();
        assert_eq!(args[..2], ["--context=other", "compose"]);
    }

    #[test]
    fn test_create_project_resolves_compose_files_against_config_dir() {
        // Compose files must resolve relative to the directory containing
        // devcontainer.json (the `.devcontainer` dir for the standard layout),
        // NOT the workspace folder — matching the spec and the reference CLI.
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path().to_path_buf();
        let config_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("docker-compose.yml"), "services: {}\n").unwrap();
        std::fs::write(
            config_dir.join("docker-compose.override.yml"),
            "services: {}\n",
        )
        .unwrap();

        let config = crate::config::DevContainerConfig {
            docker_compose_file: Some(serde_json::json!([
                "docker-compose.yml",
                "docker-compose.override.yml"
            ])),
            service: Some("app".to_string()),
            ..Default::default()
        };

        let project = ComposeManager::create_project_with_name(
            &config,
            &workspace,
            &config_dir,
            &[],
            "p".to_string(),
        )
        .unwrap();

        // Files resolved under `.devcontainer`, not the workspace root.
        assert_eq!(
            project.compose_files,
            vec![
                config_dir.join("docker-compose.yml"),
                config_dir.join("docker-compose.override.yml"),
            ]
        );
        // Project base_path stays the workspace folder (naming / working dir).
        assert_eq!(project.base_path, workspace);
    }

    #[test]
    fn test_create_project_absolute_compose_path_is_not_rebased() {
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path().to_path_buf();
        let config_dir = workspace.join(".devcontainer");
        let abs = workspace.join("custom-compose.yml");
        std::fs::write(&abs, "services: {}\n").unwrap();

        let config = crate::config::DevContainerConfig {
            docker_compose_file: Some(serde_json::json!(abs.to_string_lossy())),
            service: Some("app".to_string()),
            ..Default::default()
        };

        let project = ComposeManager::create_project_with_name(
            &config,
            &workspace,
            &config_dir,
            &[],
            "p".to_string(),
        )
        .unwrap();
        assert_eq!(project.compose_files, vec![abs]);
    }

    #[test]
    fn test_compose_command_with_env_file() {
        let temp_dir = TempDir::new().unwrap();
        let base_path = temp_dir.path().to_path_buf();
        let compose_files = vec![base_path.join("docker-compose.yml")];
        let env_files = vec![base_path.join(".env"), base_path.join(".env.local")];

        let cmd = ComposeCommand::new(base_path.clone(), compose_files.clone())
            .with_project_name("test-project".to_string())
            .with_env_files(env_files.clone());

        let command = cmd.build_command(&["up", "-d"]);

        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert!(args.contains(&"compose".to_string()));
        assert!(args.contains(&"--env-file".to_string()));

        // Verify that both env files are included
        let env_file_count = args.iter().filter(|&arg| arg == "--env-file").count();
        assert_eq!(env_file_count, 2, "Should have two --env-file flags");
    }

    #[test]
    fn test_compose_command_with_profiles() {
        let temp_dir = TempDir::new().unwrap();
        let base_path = temp_dir.path().to_path_buf();
        let compose_files = vec![base_path.join("docker-compose.yml")];
        let profiles = vec!["dev".to_string(), "debug".to_string()];

        let cmd = ComposeCommand::new(base_path.clone(), compose_files.clone())
            .with_project_name("test-project".to_string())
            .with_profiles(profiles);

        let command = cmd.build_command(&["up", "-d"]);

        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|s| s.to_string_lossy().to_string())
            .collect();

        assert!(args.contains(&"compose".to_string()));
        assert!(args.contains(&"--profile".to_string()));
        assert!(args.contains(&"dev".to_string()));
        assert!(args.contains(&"debug".to_string()));

        // Verify that both profiles are included
        let profile_count = args.iter().filter(|&arg| arg == "--profile").count();
        assert_eq!(profile_count, 2, "Should have two --profile flags");
    }

    #[test]
    fn test_compose_project_get_all_services() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec!["db".to_string(), "redis".to_string()],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let services = project.get_all_services();
        assert_eq!(services, vec!["app", "db", "redis"]);
    }

    #[test]
    fn test_config_compose_methods() {
        use serde_json::json;

        // Test single compose file
        let mut config = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            service: Some("app".to_string()),
            ..Default::default()
        };

        assert!(config.uses_compose());
        assert_eq!(config.get_compose_files(), vec!["docker-compose.yml"]);
        assert_eq!(config.get_all_services(), vec!["app"]);

        // Test multiple compose files
        config.docker_compose_file =
            Some(json!(["docker-compose.yml", "docker-compose.override.yml"]));
        config.run_services = Some(vec!["db".to_string(), "redis".to_string()]);

        assert_eq!(
            config.get_compose_files(),
            vec!["docker-compose.yml", "docker-compose.override.yml"]
        );
        assert_eq!(config.get_all_services(), vec!["app", "db", "redis"]);

        // Test stopCompose shutdown action
        config.shutdown_action = Some("stopCompose".to_string());
        assert!(config.has_stop_compose_shutdown());
    }

    #[test]
    fn test_compose_project_all_services_coverage() {
        // Test that get_all_services includes primary service and run_services
        let project = ComposeProject {
            name: "multi-service".to_string(),
            base_path: PathBuf::from("/workspace"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "web".to_string(),
            run_services: vec![
                "database".to_string(),
                "cache".to_string(),
                "queue".to_string(),
            ],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let all_services = project.get_all_services();
        assert_eq!(all_services.len(), 4);
        assert_eq!(all_services[0], "web"); // Primary service first
        assert!(all_services.contains(&"database".to_string()));
        assert!(all_services.contains(&"cache".to_string()));
        assert!(all_services.contains(&"queue".to_string()));
    }

    #[test]
    fn test_compose_project_single_service_only() {
        // Test project with only primary service, no run_services
        let project = ComposeProject {
            name: "single-service".to_string(),
            base_path: PathBuf::from("/workspace"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec![],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let all_services = project.get_all_services();
        assert_eq!(all_services, vec!["app"]);
    }

    /// Sources for [`project_name_from_sources`] in the measured workspace `ws`, with the
    /// first compose file at `<ws>/<first_file>`. Every other source is absent.
    fn sources<'a>(ws: &'a Path, first_file: &'a Path) -> ProjectNameSources<'a> {
        ProjectNameSources {
            process_env: None,
            workspace_dotenv: None,
            compose_name: None,
            compose_files_author_name: false,
            workspace_folder: ws,
            first_compose_file: Some(first_file),
        }
    }

    /// #997, rule 4: a compose file in `<workspace>/.devcontainer` that names nothing gets
    /// `<workspace basename>_devcontainer`, through `toProjectName`. Compose's own answer
    /// for such a file is `devcontainer` (its directory default), which is not authored
    /// and so does not count. MEASURED at oracle 0.93.0: workspace
    /// `A_Compose-Without.Name` → `a_compose-withoutname_devcontainer`.
    #[test]
    fn project_name_defaults_to_the_workspace_basename_with_devcontainer() {
        let ws = Path::new("/w/A_Compose-Without.Name");
        let file = ws.join(".devcontainer/docker-compose.yml");
        let s = ProjectNameSources {
            compose_name: Some("devcontainer"),
            ..sources(ws, &file)
        };
        assert_eq!(
            project_name_from_sources(&s),
            "a_compose-withoutname_devcontainer"
        );
        // Without Compose's answer at all (no `name` in its output), the same rule.
        assert_eq!(
            project_name_from_sources(&sources(ws, &file)),
            "a_compose-withoutname_devcontainer"
        );
        // Nothing is trimmed: a leading `_` survives, as in the reference, whose
        // `_lead-ws_devcontainer` Compose then rejects (MEASURED at oracle 0.93.0).
        let ws = Path::new("/w/_Lead-ws");
        let file = ws.join(".devcontainer/docker-compose.yml");
        assert_eq!(
            project_name_from_sources(&sources(ws, &file)),
            "_lead-ws_devcontainer"
        );
    }

    /// Rule 4's other half: a `devcontainer` answer for a file that is NOT in
    /// `<workspace>/.devcontainer` names that file's directory. MEASURED at oracle 0.93.0:
    /// `../other/.devcontainer/docker-compose.yml` → `devcontainer`.
    #[test]
    fn project_name_outside_the_workspace_devcontainer_dir_is_the_file_directory() {
        let ws = Path::new("/w/F2_otherdc");
        let file = ws.join("other/.devcontainer/docker-compose.yml");
        let s = ProjectNameSources {
            compose_name: Some("devcontainer"),
            ..sources(ws, &file)
        };
        assert_eq!(project_name_from_sources(&s), "devcontainer");
    }

    /// Rule 3: whatever Compose resolved wins when it is not `devcontainer` — an authored
    /// (interpolated) `name:`, a merged file set's `name:`, a `COMPOSE_PROJECT_NAME` from
    /// the compose directory's `.env`, Compose's directory default. MEASURED at oracle
    /// 0.93.0, each in its own workspace: `name: ${CUSTOM_NAME:-custom-default}` →
    /// `custom-default` (and `fromenv` with `CUSTOM_NAME=From.Env`), `name: Upper_Case` →
    /// `upper_case`, a second file's `name: Second.Name` → `secondname`,
    /// `.devcontainer/.env` `COMPOSE_PROJECT_NAME=from-configdir` (0.87.0), a file in
    /// `compose/_Weird.Dir` → `weirddir`, a root-level `.devcontainer.json` beside the
    /// compose file in `M_Root.Layout` → `m_rootlayout`.
    #[test]
    fn project_name_takes_the_name_compose_resolved() {
        let ws = Path::new("/w/ws");
        let file = ws.join(".devcontainer/docker-compose.yml");
        for (compose_name, expected) in [
            ("custom-default", "custom-default"),
            ("From.Env", "fromenv"),
            ("upper_case", "upper_case"),
            ("Upper_Case", "upper_case"),
            ("secondname", "secondname"),
            ("from-configdir", "from-configdir"),
            ("weirddir", "weirddir"),
            ("m_rootlayout", "m_rootlayout"),
        ] {
            let s = ProjectNameSources {
                compose_name: Some(compose_name),
                ..sources(ws, &file)
            };
            assert_eq!(project_name_from_sources(&s), expected, "{compose_name}");
        }
    }

    /// Rule 3's special case: `devcontainer` is kept only when a compose file authors a
    /// `name`. MEASURED at oracle 0.93.0: `name: devcontainer` → `devcontainer`;
    /// `COMPOSE_PROJECT_NAME=devcontainer` in `.devcontainer/.env` (Compose answers
    /// `devcontainer`, no file authors it) → `j_cfgenv_dc_devcontainer`.
    #[test]
    fn project_name_devcontainer_counts_only_when_authored() {
        let ws = Path::new("/w/J_cfgenv_dc");
        let file = ws.join(".devcontainer/docker-compose.yml");
        let defaulted = ProjectNameSources {
            compose_name: Some("devcontainer"),
            ..sources(ws, &file)
        };
        assert_eq!(
            project_name_from_sources(&defaulted),
            "j_cfgenv_dc_devcontainer"
        );
        let authored = ProjectNameSources {
            compose_files_author_name: true,
            ..defaulted
        };
        assert_eq!(project_name_from_sources(&authored), "devcontainer");
    }

    /// Rules 1 and 2 outrank Compose, in that order, and each goes through
    /// `toProjectName`. MEASURED at oracle 0.93.0: a workspace `.env` reading
    /// `FOO=1\nCOMPOSE_PROJECT_NAME="Quoted.Name"  ` → `quotedname`; the process
    /// environment beat the workspace `.env` at 0.87.0 (`env-wins`).
    #[test]
    fn project_name_environment_then_workspace_dotenv_then_compose() {
        let ws = Path::new("/w/C_wsdotenv");
        let file = ws.join(".devcontainer/docker-compose.yml");
        let base = ProjectNameSources {
            compose_name: Some("from-compose"),
            workspace_dotenv: Some("FOO=1\nCOMPOSE_PROJECT_NAME=\"Quoted.Name\"  \n"),
            ..sources(ws, &file)
        };
        assert_eq!(project_name_from_sources(&base), "quotedname");
        let with_env = ProjectNameSources {
            process_env: Some("env-wins"),
            ..base
        };
        assert_eq!(project_name_from_sources(&with_env), "env-wins");
        // A source that strips to nothing falls through to the next one. (Compose itself
        // rejects such a `COMPOSE_PROJECT_NAME` in its environment before the name is
        // ever resolved, so for the process environment this is reachable only in
        // principle.)
        let blank_env = ProjectNameSources {
            process_env: Some("!!!"),
            ..base
        };
        assert_eq!(project_name_from_sources(&blank_env), "quotedname");
        let empty_env = ProjectNameSources {
            process_env: Some(""),
            ..base
        };
        assert_eq!(project_name_from_sources(&empty_env), "quotedname");
    }

    /// Rule 2 reads ONLY the first `COMPOSE_PROJECT_NAME=` line at the start of a line.
    /// MEASURED at oracle 0.93.0, each falling through to `<ws>_devcontainer`:
    /// `export COMPOSE_PROJECT_NAME=nope` / ` COMPOSE_PROJECT_NAME=nope2`; a blank first
    /// match ahead of `COMPOSE_PROJECT_NAME=second`; `COMPOSE_PROJECT_NAME=!!!`.
    #[test]
    fn project_name_workspace_dotenv_edge_cases() {
        let ws = Path::new("/w/ws");
        let file = ws.join(".devcontainer/docker-compose.yml");
        for dotenv in [
            "export COMPOSE_PROJECT_NAME=nope\n COMPOSE_PROJECT_NAME=nope2\n",
            "COMPOSE_PROJECT_NAME=   \nCOMPOSE_PROJECT_NAME=second\n",
            "COMPOSE_PROJECT_NAME=!!!\n",
            "\u{feff}COMPOSE_PROJECT_NAME=bom\n",
        ] {
            let s = ProjectNameSources {
                workspace_dotenv: Some(dotenv),
                compose_name: Some("devcontainer"),
                ..sources(ws, &file)
            };
            assert_eq!(
                project_name_from_sources(&s),
                "ws_devcontainer",
                "{dotenv:?}"
            );
        }
    }

    /// The regex is `/^COMPOSE_PROJECT_NAME=(.+)$/m`: `.` stops at any JavaScript line
    /// terminator, an empty value is no match (so a later line can match), and the first
    /// match is the answer.
    #[test]
    fn dotenv_project_name_follows_the_reference_regex() {
        assert_eq!(dotenv_project_name("COMPOSE_PROJECT_NAME=a\r\n"), Some("a"));
        assert_eq!(
            dotenv_project_name("X=1\u{2028}COMPOSE_PROJECT_NAME=b\u{2029}"),
            Some("b")
        );
        assert_eq!(
            dotenv_project_name("COMPOSE_PROJECT_NAME=\nCOMPOSE_PROJECT_NAME=c"),
            Some("c")
        );
        assert_eq!(
            dotenv_project_name("COMPOSE_PROJECT_NAME= \nCOMPOSE_PROJECT_NAME=d"),
            Some(" ")
        );
        assert_eq!(dotenv_project_name("compose_project_name=e"), None);
        assert_eq!(dotenv_project_name(""), None);
    }

    /// `toProjectName`, edge cases included: lowercase first (Unicode-aware, as
    /// JavaScript's `toLowerCase`), then drop everything outside `[-_a-z0-9]`; no
    /// replacement, trimming or truncation.
    #[test]
    fn to_project_name_matches_the_reference() {
        for (input, expected) in [
            (
                "Compose-Without.Name_devcontainer",
                "compose-withoutname_devcontainer",
            ),
            ("My.Env Name", "myenvname"),
            ("\"Quoted.Name\"  ", "quotedname"),
            ("_Lead-ws_devcontainer", "_lead-ws_devcontainer"),
            ("--x--", "--x--"),
            ("!!!", ""),
            ("", ""),
            ("Ünïcödé", "ncd"),
            ("\u{212A}elvin", "kelvin"),
            ("\u{130}x", "ix"),
            ("tab\there", "tabhere"),
            ("a/b\\c:d", "abcd"),
        ] {
            assert_eq!(to_project_name(input), expected, "{input:?}");
        }
    }

    /// The authorship check reads unindented `name:` keys and treats YAML's falsy
    /// scalars as not authored, as the reference's truthiness test does.
    #[test]
    fn compose_document_authorship() {
        for authored in [
            "name: devcontainer\nservices: {}\n",
            "services: {}\nname: ${X}\n",
            "\"name\": devcontainer\n",
            "name: 'devcontainer' # pinned\n",
        ] {
            assert!(compose_document_authors_name(authored), "{authored:?}");
        }
        for not_authored in [
            "services:\n  app:\n    name: x\n",
            "name:\nservices: {}\n",
            "name: ~\n",
            "name: null\n",
            "name: ''\n",
            "name: # nothing\n",
            "# name: commented\n",
            "x-common: &common\n  name: devcontainer\n<<: *common\n",
        ] {
            assert!(
                !compose_document_authors_name(not_authored),
                "{not_authored:?}"
            );
        }
    }

    /// `equalPaths`: exact on Linux, case-insensitive elsewhere.
    #[test]
    fn equal_paths_follows_the_platform() {
        let a = Path::new("/w/WS/.devcontainer");
        let b = Path::new("/w/ws/.devcontainer");
        assert!(equal_paths(a, a));
        assert_eq!(equal_paths(a, b), !cfg!(target_os = "linux"));
    }

    /// Compose is asked first and its failure is the run's failure, as in the reference
    /// ("An error occurred retrieving the Docker Compose configuration."), never a name
    /// guessed without it. Hermetic: the docker path names no binary.
    #[tokio::test]
    async fn project_name_fails_when_compose_cannot_be_asked() {
        let temp_dir = TempDir::new().unwrap();
        let compose_file = temp_dir.path().join("docker-compose.yml");
        std::fs::write(&compose_file, "services:\n  app:\n    image: alpine:3.18\n").unwrap();

        let manager = ComposeManager::with_docker_path("deacon-no-such-docker-binary".to_string())
            .with_compose_path("deacon-no-such-compose-binary".to_string());
        let err = derive_project_name(
            &manager,
            temp_dir.path(),
            &[compose_file],
            &[],
            Some("from-env"),
        )
        .await
        .expect_err("a project name is never resolved without Compose's configuration");
        assert!(
            err.to_string()
                .contains("An error occurred retrieving the Docker Compose configuration"),
            "{err}"
        );
    }

    /// The pure half of reading Compose's answer: a JSON `name`, or none.
    #[test]
    fn test_parse_project_name_from_config() {
        assert_eq!(
            parse_project_name_from_config(r#"{"name":"custom-name-with-env-var"}"#).unwrap(),
            Some("custom-name-with-env-var".to_string())
        );
        assert_eq!(
            parse_project_name_from_config(r#"{"services":{}}"#).unwrap(),
            None
        );
        assert_eq!(
            parse_project_name_from_config(r#"{"name":""}"#).unwrap(),
            None
        );
        assert!(parse_project_name_from_config("not json").is_err());
    }

    #[test]
    fn test_merge_env_with_cli_precedence() {
        let mut service_env: IndexMap<String, String> = IndexMap::new();
        service_env.insert("DB_HOST".to_string(), "localhost".to_string());
        service_env.insert("DB_PORT".to_string(), "5432".to_string());
        service_env.insert("SERVICE_ONLY".to_string(), "from_service".to_string());

        let mut env_file_env: IndexMap<String, String> = IndexMap::new();
        env_file_env.insert("DB_HOST".to_string(), "db.example.com".to_string());
        env_file_env.insert("ENV_FILE_ONLY".to_string(), "from_env_file".to_string());

        let mut cli_env: IndexMap<String, String> = IndexMap::new();
        cli_env.insert(
            "DB_HOST".to_string(),
            "cli-override.example.com".to_string(),
        );
        cli_env.insert("CLI_ONLY".to_string(), "from_cli".to_string());

        let merged =
            ComposeProject::merge_env_with_cli_precedence(&service_env, &env_file_env, &cli_env);

        // CLI takes precedence over both env-file and service defaults
        assert_eq!(
            merged.get("DB_HOST"),
            Some(&"cli-override.example.com".to_string())
        );

        // Service default preserved when not overridden
        assert_eq!(merged.get("DB_PORT"), Some(&"5432".to_string()));
        assert_eq!(
            merged.get("SERVICE_ONLY"),
            Some(&"from_service".to_string())
        );

        // Env-file value preserved when not overridden by CLI
        assert_eq!(
            merged.get("ENV_FILE_ONLY"),
            Some(&"from_env_file".to_string())
        );

        // CLI-only value present
        assert_eq!(merged.get("CLI_ONLY"), Some(&"from_cli".to_string()));

        // Total should be 5 unique keys
        assert_eq!(merged.len(), 5);
    }

    #[test]
    fn test_merge_env_empty_inputs() {
        let service_env: IndexMap<String, String> = IndexMap::new();
        let env_file_env: IndexMap<String, String> = IndexMap::new();
        let cli_env: IndexMap<String, String> = IndexMap::new();

        let merged =
            ComposeProject::merge_env_with_cli_precedence(&service_env, &env_file_env, &cli_env);

        assert!(merged.is_empty());
    }

    #[test]
    fn test_merge_env_cli_only() {
        let service_env: IndexMap<String, String> = IndexMap::new();
        let env_file_env: IndexMap<String, String> = IndexMap::new();
        let mut cli_env: IndexMap<String, String> = IndexMap::new();
        cli_env.insert("MY_VAR".to_string(), "my_value".to_string());

        let merged =
            ComposeProject::merge_env_with_cli_precedence(&service_env, &env_file_env, &cli_env);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged.get("MY_VAR"), Some(&"my_value".to_string()));
    }

    #[test]
    fn test_generate_injection_override_empty() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        // T117: with nothing else to inject the override is NOT empty — it still carries
        // the keep-alive `entrypoint`, which a compose devcontainer always needs so the
        // container survives for lifecycle hooks and `exec`. What `overrideCommand: false`
        // suppresses is the `command:` line, so the service's declared command still runs.
        let yaml = project
            .generate_injection_override(None)
            .expect("the keep-alive entrypoint is always injected");
        assert!(yaml.contains("entrypoint:"), "{yaml}");
        assert!(
            !yaml.contains("command:"),
            "overrideCommand=false must not replace the service's command:\n{yaml}"
        );
    }

    fn bare_project() -> ComposeProject {
        ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        }
    }

    /// The merged configuration's `privileged`, `init`, `capAdd` and `securityOpt`
    /// reach the primary service, and a Feature's entrypoint runs in the keep-alive
    /// wrapper ahead of `exec "$@"` — the reference's override
    /// (`dockerCompose.ts:556-573`). `docker-in-docker` needs both to start its daemon.
    #[test]
    fn the_override_carries_the_merged_security_settings_and_feature_entrypoints() {
        let options = ComposeServiceOptions {
            privileged: true,
            init: true,
            cap_add: vec!["SYS_PTRACE".to_string()],
            security_opt: vec!["seccomp=unconfined".to_string()],
            entrypoints: vec![
                "/usr/local/share/docker-init.sh".to_string(),
                "/opt/other/$init.sh".to_string(),
            ],
            user: None,
        };
        let yaml = bare_project()
            .generate_injection_override_with_options(None, false, &options, Strictness::default())
            .unwrap();
        for line in [
            "    init: true\n",
            "    privileged: true\n",
            "    cap_add:\n      - \"SYS_PTRACE\"\n",
            "    security_opt:\n      - \"seccomp=unconfined\"\n",
        ] {
            assert!(yaml.contains(line), "missing {line:?} in:\n{yaml}");
        }
        // The entrypoints run after the trap and before `exec`, one per line, inserted as
        // the reference inserts them (`dockerCompose.ts:560`, `join('\\n\n')`): raw, so
        // Compose interpolates the `$` exactly as it does for the reference.
        assert!(
            yaml.contains(
                "15\\n\n/usr/local/share/docker-init.sh\\n\n/opt/other/$init.sh\\n\nexec \\\"$$@\\\""
            ),
            "{yaml}"
        );
        // Under `--strict` the `$` is doubled so the shell receives what the Feature wrote,
        // as the single-container path delivers it.
        let strict = bare_project()
            .generate_injection_override_with_options(None, false, &options, Strictness::Strict)
            .unwrap();
        assert!(
            strict.contains("\\n\n/opt/other/$$init.sh\\n\n"),
            "{strict}"
        );
    }

    /// With nothing asked of the container the override is byte-for-byte what it was:
    /// no `privileged`, `init`, `cap_add` or `security_opt` keys, the bare wrapper.
    #[test]
    fn the_override_without_options_adds_no_container_settings() {
        let yaml = bare_project()
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::default(),
            )
            .unwrap();
        for key in ["privileged", "init:", "user:", "cap_add", "security_opt"] {
            assert!(!yaml.contains(key), "{key} in:\n{yaml}");
        }
        assert!(
            yaml.contains(&crate::keepalive::compose_entrypoint_line(
                &[],
                &[],
                Strictness::Reference
            )),
            "{yaml}"
        );
        assert_eq!(
            Some(yaml),
            bare_project().generate_injection_override(None),
            "the plain entry point renders the same document"
        );
    }

    /// The merged configuration's `containerUser` becomes the primary service's `user:`,
    /// written raw right after `init:` as the reference writes it
    /// (`dockerCompose.ts:525` and `:563`, 0.93.0: `${user ? `\n    user: ${user}` : ''}`).
    #[test]
    fn the_override_names_the_container_user_as_the_service_user() {
        let options = ComposeServiceOptions {
            init: true,
            user: Some("vscode".to_string()),
            ..Default::default()
        };
        let yaml = bare_project()
            .generate_injection_override_with_options(None, false, &options, Strictness::default())
            .unwrap();
        assert!(
            yaml.contains("    init: true\n    user: vscode\n"),
            "user: must follow init: as in the reference:\n{yaml}"
        );
        assert_eq!(yaml.matches("user:").count(), 1, "{yaml}");
    }

    /// No `containerUser` (or a falsy one) writes no `user:` key, so the service keeps
    /// whatever its own compose file (or its image) says.
    #[test]
    fn the_override_without_a_container_user_writes_no_user_key() {
        let yaml = bare_project()
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::default(),
            )
            .unwrap();
        assert!(!yaml.contains("user:"), "{yaml}");
    }

    /// A set-aside numeric `containerUser` arrives here already stringified
    /// (`DevContainerConfig::effective_container_user`). By default it is written raw, as
    /// the reference interpolates it — `user: 1000`, which Compose reads as an integer and
    /// rejects ("services.app.user must be a string") exactly as it rejects the
    /// reference's. `--strict` quotes it, so the value is the string it names.
    #[test]
    fn a_numeric_container_user_is_raw_by_default_and_quoted_under_strict() {
        let options = ComposeServiceOptions {
            user: Some("1000".to_string()),
            ..Default::default()
        };
        let default = bare_project()
            .generate_injection_override_with_options(None, false, &options, Strictness::default())
            .unwrap();
        assert!(default.contains("    user: 1000\n"), "{default}");
        let strict = bare_project()
            .generate_injection_override_with_options(None, false, &options, Strictness::Strict)
            .unwrap();
        assert!(strict.contains("    user: \"1000\"\n"), "{strict}");
    }

    #[test]
    fn test_generate_injection_override_with_env() {
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("FOO".to_string(), "bar".to_string());
        additional_env.insert("BAZ".to_string(), "qux".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "myservice".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();
        assert!(override_yaml.contains("services:"));
        assert!(override_yaml.contains("myservice:"));
        assert!(override_yaml.contains("environment:"));
        assert!(override_yaml.contains("'FOO=bar'"));
        assert!(override_yaml.contains("'BAZ=qux'"));
    }

    #[test]
    fn test_generate_injection_override_requests_a_gpu_only_when_asked() {
        // The reference's GPU reservation (`IU`): a `deploy` block on the PRIMARY service,
        // because `docker compose up` takes no `--gpus` flag.
        let mut deacon_labels: IndexMap<String, String> = IndexMap::new();
        deacon_labels.insert("devcontainer.local_folder".to_string(), "/ws".to_string());
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec!["app".to_string(), "sidecar".to_string()],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels,
        };

        let without = project.generate_injection_override(None).unwrap();
        assert!(!without.contains("deploy:"), "{without}");
        assert_eq!(
            without,
            project
                .generate_injection_override_with_gpu(None, false)
                .unwrap()
        );

        let with = project
            .generate_injection_override_with_gpu(None, true)
            .unwrap();
        let block = "    deploy:\n      resources:\n        reservations:\n          devices:\n            - capabilities: [gpu]\n";
        let at = with.find(block).expect("GPU reservation present");
        assert_eq!(with.matches("deploy:").count(), 1, "{with}");
        assert!(with.find("  app:\n").unwrap() < at, "{with}");
        assert!(at < with.find("  sidecar:\n").unwrap(), "{with}");
    }

    /// #1087: a mount path holding `: ` or ` #`, and the service and volume names, are
    /// written raw by default — the reference's document — and as escaped
    /// double-quoted scalars under `--strict`, where they parse back to what was
    /// authored instead of splitting into a mapping or losing a comment's worth.
    #[test]
    fn strict_mode_quotes_service_names_volume_names_and_mount_paths() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec!["db".to_string()],
            env_files: Vec::new(),
            additional_mounts: vec![
                ComposeMount {
                    mount_type: "bind".to_string(),
                    source: "/home/u/C# work/a: b".to_string(),
                    target: "/data #1".to_string(),
                    read_only: true,
                    consistency: None,
                },
                ComposeMount {
                    mount_type: "tmpfs".to_string(),
                    source: String::new(),
                    target: "/scratch: x".to_string(),
                    read_only: false,
                    consistency: None,
                },
                ComposeMount {
                    mount_type: "volume".to_string(),
                    source: "cache-vol".to_string(),
                    target: "/cache".to_string(),
                    read_only: false,
                    consistency: None,
                },
            ],
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::from([(
                "devcontainer.local_folder".to_string(),
                "/w".to_string(),
            )]),
        };

        let reference = project.generate_injection_override(None).unwrap();
        assert!(reference.contains("\n  app:\n"), "{reference}");
        assert!(reference.contains("\n  db:\n"), "{reference}");
        assert!(
            reference.contains("      - /home/u/C# work/a: b:/data #1:ro\n"),
            "{reference}"
        );
        assert!(
            reference.contains("        target: /scratch: x\n"),
            "{reference}"
        );
        assert!(reference.contains("\n  cache-vol: {}\n"), "{reference}");

        let strict = project
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::Strict,
            )
            .unwrap();
        assert!(strict.contains("\n  \"app\":\n"), "{strict}");
        assert!(strict.contains("\n  \"db\":\n"), "{strict}");
        assert!(
            strict.contains("      - \"/home/u/C# work/a: b:/data #1:ro\"\n"),
            "{strict}"
        );
        assert!(
            strict.contains("        target: \"/scratch: x\"\n"),
            "{strict}"
        );
        assert!(
            strict.contains("      - \"cache-vol:/cache\"\n"),
            "{strict}"
        );
        assert!(strict.contains("\n  \"cache-vol\": {}\n"), "{strict}");
    }

    #[test]
    fn test_generate_injection_override_with_mounts() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "myservice".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: vec![
                ComposeMount {
                    mount_type: "bind".to_string(),
                    source: "/host/path".to_string(),
                    target: "/container/path".to_string(),
                    read_only: false,
                    consistency: None,
                },
                ComposeMount {
                    mount_type: "bind".to_string(),
                    source: "/another/host".to_string(),
                    target: "/another/container".to_string(),
                    read_only: true,
                    consistency: None,
                },
            ],
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();
        assert!(override_yaml.contains("services:"));
        assert!(override_yaml.contains("myservice:"));
        assert!(override_yaml.contains("volumes:"));
        assert!(override_yaml.contains("/host/path:/container/path"));
        assert!(override_yaml.contains("/another/host:/another/container:ro"));
    }

    #[test]
    fn test_generate_injection_override_with_tmpfs_mount() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "myservice".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: vec![ComposeMount {
                mount_type: "tmpfs".to_string(),
                source: String::new(),
                target: "/mnt/config-tmp".to_string(),
                read_only: false,
                consistency: None,
            }],
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();
        assert!(override_yaml.contains("volumes:"));
        assert!(override_yaml.contains("- type: tmpfs"));
        assert!(override_yaml.contains("target: /mnt/config-tmp"));
    }

    #[test]
    fn test_generate_injection_override_declares_new_named_volumes() {
        // #272 follow-up: a `type=volume` additional mount (e.g. a
        // feature-contributed mount) must be declared under a top-level
        // `volumes:` key, or `docker compose up` rejects the project with
        // "refers to undefined volume …: invalid compose project".
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: vec![
                ComposeMount {
                    mount_type: "volume".to_string(),
                    source: "feat-probe-vol".to_string(),
                    target: "/feat-mnt".to_string(),
                    read_only: false,
                    consistency: None,
                },
                ComposeMount {
                    mount_type: "bind".to_string(),
                    source: "/host/ws".to_string(),
                    target: "/workspace".to_string(),
                    read_only: false,
                    consistency: None,
                },
            ],
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();

        // The per-service `volumes:` list still gets the short-form mount…
        assert!(override_yaml.contains("feat-probe-vol:/feat-mnt"));
        // …and a SIBLING top-level `volumes:` key declares the named volume
        // (not nested under `services:`), so compose accepts the reference.
        let top_level_volumes_idx = override_yaml
            .find("\nvolumes:\n")
            .expect("expected a top-level `volumes:` key");
        let declaration = &override_yaml[top_level_volumes_idx..];
        assert!(declaration.contains("  feat-probe-vol: {}"));
        // The bind mount's source must NOT be declared as a named volume.
        assert!(!declaration.contains("/host/ws"));
    }

    /// #617: a `type=volume` mount with NO source is an anonymous volume. The
    /// compose short form cannot express it — `- /target` reads as target-only
    /// and `- /target:ro` re-reads the first field as a source — so the override
    /// must emit the LONG form, and must not declare a nameless top-level volume.
    #[test]
    fn test_generate_injection_override_with_anonymous_volume() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: vec![
                ComposeMount {
                    mount_type: "volume".to_string(),
                    source: String::new(),
                    target: "/home/anon".to_string(),
                    read_only: false,
                    consistency: None,
                },
                ComposeMount {
                    mount_type: "volume".to_string(),
                    source: "named-vol".to_string(),
                    target: "/home/named".to_string(),
                    read_only: false,
                    consistency: None,
                },
            ],
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();

        // Long form for the anonymous volume…
        assert!(
            override_yaml.contains("      - type: volume\n        target: /home/anon\n"),
            "expected long-form anonymous volume, got:\n{override_yaml}"
        );
        // …never the malformed short form with an empty source.
        assert!(
            !override_yaml.contains("- :/home/anon"),
            "empty source must not reach the short form:\n{override_yaml}"
        );
        // The NAMED sibling still uses the short form and is still declared.
        assert!(override_yaml.contains("named-vol:/home/named"));

        let top_level_volumes_idx = override_yaml
            .find("\nvolumes:\n")
            .expect("expected a top-level `volumes:` key for the named volume");
        let declaration = &override_yaml[top_level_volumes_idx..];
        assert!(declaration.contains("  named-vol: {}"));
        // An anonymous volume has no name to declare; a blank key would be
        // an invalid mapping.
        assert!(
            !declaration.contains("  : {}"),
            "anonymous volume must not be declared:\n{declaration}"
        );
    }

    #[test]
    fn test_generate_injection_override_with_both() {
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("MY_VAR".to_string(), "my_value".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: vec![ComposeMount {
                mount_type: "bind".to_string(),
                source: "/src".to_string(),
                target: "/dst".to_string(),
                read_only: false,
                consistency: None,
            }],
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();

        // Should have both environment and volumes sections
        assert!(override_yaml.contains("environment:"));
        assert!(override_yaml.contains("volumes:"));
        assert!(override_yaml.contains("'MY_VAR=my_value'"));
        assert!(override_yaml.contains("/src:/dst"));
    }

    #[test]
    fn test_generate_injection_override_with_special_chars() {
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("MULTILINE".to_string(), "line1\nline2".to_string());
        additional_env.insert("QUOTED".to_string(), "value with \"quotes\"".to_string());
        additional_env.insert("COLON".to_string(), "key:value".to_string());
        additional_env.insert("HASH".to_string(), "before#after".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        // Default (#996): the reference's single-quoted items. The newline is sent as
        // the two characters `\n`; `"`, `:` and `#` need nothing inside single quotes.
        let override_yaml = project.generate_injection_override(None).unwrap();
        assert!(override_yaml.contains(r"- 'MULTILINE=line1\nline2'"));
        assert!(override_yaml.contains("- 'QUOTED=value with \"quotes\"'"));
        assert!(override_yaml.contains("- 'COLON=key:value'"));
        assert!(override_yaml.contains("- 'HASH=before#after'"));

        // `--strict`: double-quoted scalars, the newline a real one once parsed.
        let override_yaml = project
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::Strict,
            )
            .unwrap();
        assert!(override_yaml.contains("MULTILINE: \"line1\\nline2\""));
        assert!(override_yaml.contains("QUOTED: \"value with \\\"quotes\\\"\""));
        assert!(override_yaml.contains("COLON: \"key:value\""));
        assert!(override_yaml.contains("HASH: \"before#after\""));
    }

    #[test]
    fn test_generate_injection_override_preserves_insertion_order() {
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        // Insert in this specific order: ZZZ, AAA, MMM
        additional_env.insert("ZZZ".to_string(), "last".to_string());
        additional_env.insert("AAA".to_string(), "first".to_string());
        additional_env.insert("MMM".to_string(), "middle".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();

        // IndexMap preserves insertion order: ZZZ, AAA, MMM (not sorted alphabetically)
        let zzz_pos = override_yaml.find("'ZZZ=").unwrap();
        let aaa_pos = override_yaml.find("'AAA=").unwrap();
        let mmm_pos = override_yaml.find("'MMM=").unwrap();

        assert!(
            zzz_pos < aaa_pos && aaa_pos < mmm_pos,
            "Keys should be in insertion order: ZZZ < AAA < MMM, but got ZZZ={}, AAA={}, MMM={}",
            zzz_pos,
            aaa_pos,
            mmm_pos
        );
    }

    #[test]
    fn test_generate_injection_override_run_services_includes_primary() {
        // `runServices` commonly lists the primary service alongside others.
        // The override must emit the primary service exactly once (it already
        // has a full block); a second top-level `app:` mapping is invalid YAML
        // ("mapping key app already defined") and docker compose rejects it.
        let mut labels: IndexMap<String, String> = IndexMap::new();
        labels.insert("devcontainer.local_folder".to_string(), "/ws".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec!["app".to_string(), "db".to_string()],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(true),
            service_image_override: Some("deacon-features:abc123".to_string()),
            deacon_labels: labels,
        };

        let yaml = project.generate_injection_override(None).unwrap();

        // Exactly one `app:` mapping, exactly one `db:` mapping.
        assert_eq!(
            yaml.matches("  app:\n").count(),
            1,
            "primary service must appear once:\n{yaml}"
        );
        assert_eq!(
            yaml.matches("  db:\n").count(),
            1,
            "secondary run service must appear once:\n{yaml}"
        );
    }

    #[test]
    fn test_generate_injection_override_command_default_on() {
        // T117: `override_command` unset means the COMPOSE default, which the spec states is
        // **false** — "Defaults to `true` for when using an image Dockerfile and `false` when
        // referencing a Docker Compose file", because "the default command must run for the
        // container to function properly". This test previously asserted the opposite while
        // citing "Spec default", which is how the defect survived.
        //
        // What is still unconditional is the keep-alive ENTRYPOINT: the container must
        // outlive `up` for lifecycle hooks and `exec` whether or not the command is replaced.
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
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
        };

        let override_yaml = project
            .generate_injection_override(None)
            .expect("override command should produce override yaml even with no env/mounts");

        assert!(override_yaml.contains("services:\n  app:\n"));
        // The keep-alive must carry the SIGTERM trap and the background+`wait` shape,
        // not a bare foreground `sleep`: without them PID 1 cannot service SIGTERM and
        // `docker stop` burns the full 10s grace period before SIGKILL (024).
        assert!(
            override_yaml.contains("trap \\\"exit 0\\\" 15\\n"),
            "keep-alive must trap SIGTERM: {override_yaml}"
        );
        assert!(
            override_yaml.contains("while sleep 1 & wait $$!; do :; done\""),
            "keep-alive must background the sleep and wait on it: {override_yaml}"
        );
        // The keep-alive is an `entrypoint:`, and it does NOT replace the command.
        assert!(
            override_yaml.contains("    entrypoint: ["),
            "the keep-alive must be injected as an entrypoint: {override_yaml}"
        );
        assert!(
            !override_yaml.contains("command:"),
            "the compose default (overrideCommand=false) must leave the service's command \
             alone — replacing it is what stopped the service's own process from ever \
             running (T117): {override_yaml}"
        );
    }

    /// T117: the wrapper PREPENDS to a declared entrypoint rather than replacing it, so a
    /// multi-stage entrypoint (tini, a wrapper script) still receives the command as args.
    /// The reference concatenates identically — measured on a fixture declaring both an
    /// entrypoint and a command, where BOTH ran.
    #[test]
    fn keepalive_entrypoint_prepends_to_a_declared_entrypoint() {
        let declared = vec!["/usr/bin/tini".to_string(), "--".to_string()];
        let line =
            ComposeProject::keepalive_entrypoint(Some(&declared), &[], Strictness::Reference);
        assert!(
            line.contains("\"/usr/bin/tini\", \"--\"]"),
            "the declared entrypoint must survive, appended after the wrapper: {line}"
        );
        // `-` occupies $0 so the declared program name lands in $1 and `exec "$@"` keeps it.
        assert!(line.contains("\"-\", \"/usr/bin/tini\""), "{line}");

        // With nothing declared the wrapper stands alone and the keep-alive loop is reached.
        let bare = ComposeProject::keepalive_entrypoint(None, &[], Strictness::Reference);
        assert!(bare.trim_end().ends_with("\"-\"]"), "{bare}");
    }

    /// T117: `overrideCommand: true` on the compose path is expressed by CLEARING the
    /// command, not by replacing it with the keep-alive — measured against pinned oracle
    /// 0.87.0, which leaves the same entrypoint in place and reports `Cmd: []`.
    #[test]
    fn override_command_true_clears_the_command_rather_than_replacing_it() {
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(true),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };
        let yaml = project.generate_injection_override(None).expect("override");
        assert!(
            yaml.contains("    command: []\n"),
            "overrideCommand=true must EMPTY the command so `exec \"$@\"` falls through to \
             the keep-alive loop: {yaml}"
        );
        assert!(yaml.contains("    entrypoint: ["), "{yaml}");
    }

    #[test]
    fn declared_entrypoint_is_read_from_the_rendered_compose_config() {
        // Exec form.
        let json = r#"{"services":{"app":{"entrypoint":["/usr/bin/tini","--"]}}}"#;
        assert_eq!(
            parse_service_entrypoint_from_config(json, "app").unwrap(),
            Some(vec!["/usr/bin/tini".to_string(), "--".to_string()])
        );
        // Shell form: compose hands it to `/bin/sh -c`, so that framing is preserved rather
        // than word-split (splitting would break quoted arguments).
        let shell = r#"{"services":{"app":{"entrypoint":"echo hi && exec \"$@\""}}}"#;
        assert_eq!(
            parse_service_entrypoint_from_config(shell, "app").unwrap(),
            Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo hi && exec \"$@\"".to_string()
            ])
        );
        // Absent / empty / unknown service → None, never a spurious empty argv.
        for (j, svc) in [
            (r#"{"services":{"app":{}}}"#, "app"),
            (r#"{"services":{"app":{"entrypoint":[]}}}"#, "app"),
            (r#"{"services":{"app":{"entrypoint":"  "}}}"#, "app"),
            (r#"{"services":{"other":{"entrypoint":["x"]}}}"#, "app"),
            ("", "app"),
        ] {
            assert_eq!(
                parse_service_entrypoint_from_config(j, svc).unwrap(),
                None,
                "expected None for {j}"
            );
        }
    }

    #[test]
    fn test_generate_injection_override_command_explicit_false() {
        // overrideCommand=false must run the service's natural command. The override is
        // still emitted (the keep-alive entrypoint is unconditional, T117); what must be
        // absent is the `command:` line that would replace the declared command.
        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env: IndexMap::new(),
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let yaml = project
            .generate_injection_override(None)
            .expect("the keep-alive entrypoint is always injected");
        assert!(
            !yaml.contains("command:"),
            "an explicit overrideCommand=false must leave the service's command alone:\n{yaml}"
        );
        assert!(
            yaml.contains("exec \\\"$$@\\\""),
            "the wrapper must exec the declared entrypoint+command:\n{yaml}"
        );
    }

    #[test]
    fn test_generate_injection_override_command_with_env() {
        // override_command=true alongside env: both should appear in the yaml.
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("FOO".to_string(), "bar".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(true),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        let override_yaml = project.generate_injection_override(None).unwrap();

        // The keep-alive must carry the SIGTERM trap and the background+`wait` shape,
        // not a bare foreground `sleep`: without them PID 1 cannot service SIGTERM and
        // `docker stop` burns the full 10s grace period before SIGKILL (024).
        assert!(
            override_yaml.contains("trap \\\"exit 0\\\" 15\\n"),
            "keep-alive must trap SIGTERM: {override_yaml}"
        );
        assert!(
            override_yaml.contains("while sleep 1 & wait $$!; do :; done\""),
            "keep-alive must background the sleep and wait on it: {override_yaml}"
        );
        assert!(override_yaml.contains("environment:"));
        assert!(override_yaml.contains("- 'FOO=bar'"));
        // command must appear before environment (matches struct field order in yaml)
        let cmd_pos = override_yaml.find("command:").unwrap();
        let env_pos = override_yaml.find("environment:").unwrap();
        assert!(cmd_pos < env_pos);
    }

    /// #437: the `devcontainer.metadata` label records the configuration AS
    /// AUTHORED, so its `${localWorkspaceFolder}` templates must survive the
    /// generated override. Compose interpolates `${…}` in every file it reads and
    /// expands an unset variable to the empty string, so an unescaped `$` turned
    /// `source=${localWorkspaceFolder}/sib` into `source=/sib` on the container —
    /// a path that resolves nowhere. The single-container path never had the
    /// problem, which is why the six fixtures verifying #373 missed it.
    #[test]
    fn test_generate_injection_override_escapes_compose_interpolation() {
        let mut deacon_labels: IndexMap<String, String> = IndexMap::new();
        deacon_labels.insert(
            "devcontainer.metadata".to_string(),
            r#"[{"id":"./mountprobe","mounts":[{"source":"${localWorkspaceFolder}/featmnt","target":"/feat-mnt","type":"bind"}]},{"mounts":["source=${localWorkspaceFolder}/sib,target=/workspaces/sib,type=bind"]}]"#
                .to_string(),
        );
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("LITERAL".to_string(), "a${NOT_A_VAR}b".to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "app".to_string(),
            run_services: vec!["app".to_string(), "db".to_string()],
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(true),
            service_image_override: None,
            deacon_labels,
        };

        let yaml = project.generate_injection_override(None).unwrap();

        // Every `$` a value carries is doubled, on the primary service and on the
        // extra `runServices` block that repeats the same labels.
        assert_eq!(
            yaml.matches("source=$${localWorkspaceFolder}/sib").count(),
            2,
            "metadata label must reach Compose escaped on both services: {yaml}"
        );
        assert_eq!(
            yaml.matches(r#"\"source\":\"$${localWorkspaceFolder}/featmnt\""#)
                .count(),
            2,
            "feature-contributed mount source must be escaped too: {yaml}"
        );
        assert!(
            yaml.contains("- 'LITERAL=a$${NOT_A_VAR}b'"),
            "env values are literals too — Compose must not expand them: {yaml}"
        );
        assert!(
            !yaml.contains("source=${localWorkspaceFolder}"),
            "an unescaped template would be interpolated away: {yaml}"
        );
    }

    #[test]
    fn test_escape_compose_value_doubles_dollars() {
        assert_eq!(escape_compose_value("plain"), "\"plain\"");
        assert_eq!(escape_compose_value("$"), "\"$$\"");
        assert_eq!(escape_compose_value("a${B}c"), "\"a$${B}c\"");
        // Already-doubled input is data, not an escape — it doubles again.
        assert_eq!(escape_compose_value("$$"), "\"$$$$\"");
    }

    /// Decode a double-quoted YAML scalar the way a YAML parser does.
    ///
    /// This is the independent inverse of [`escape_yaml_value`], written against
    /// the YAML 1.2 escape table (§7.3.1) rather than against the encoder, so a
    /// round-trip assertion is a real property check and not a restatement of the
    /// encoder's own rules. It exists so the round trip can be proven without
    /// adding a YAML dependency to `deacon-core`.
    ///
    /// It deliberately understands the escapes the ENCODER never emits — `\b`,
    /// `\0`, `\e`, `\u….` — because those are exactly what a mis-escaped value is
    /// silently reinterpreted as. `"value with \back slash"` decodes to a value
    /// carrying U+0008, which is the corruption #609 reported.
    fn decode_double_quoted_yaml_scalar(scalar: &str) -> String {
        let inner = scalar
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or_else(|| panic!("not a double-quoted scalar: {scalar}"));

        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            let esc = chars.next().expect("dangling escape");
            match esc {
                '0' => out.push('\0'),
                'a' => out.push('\u{7}'),
                'b' => out.push('\u{8}'),
                't' => out.push('\t'),
                'n' => out.push('\n'),
                'v' => out.push('\u{b}'),
                'f' => out.push('\u{c}'),
                'r' => out.push('\r'),
                'e' => out.push('\u{1b}'),
                '"' => out.push('"'),
                '/' => out.push('/'),
                '\\' => out.push('\\'),
                ' ' => out.push(' '),
                'x' | 'u' | 'U' => {
                    let width = match esc {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    };
                    let hex: String = (0..width)
                        .map(|_| chars.next().expect("truncated hex escape"))
                        .collect();
                    let code = u32::from_str_radix(&hex, 16).expect("bad hex escape");
                    out.push(char::from_u32(code).expect("bad scalar value"));
                }
                other => panic!("unrecognized YAML escape: \\{other}"),
            }
        }
        out
    }

    /// Values a quoting layer is liable to mangle. Reused by the exact-output and
    /// round-trip tests so neither can drift away from the other.
    const RISKY_YAML_SCALARS: &[&str] = &[
        // #609: the reported corruption. No newline, colon, hash, quote or edge
        // space, so it used to take the branch that quoted WITHOUT escaping, and
        // `\b` was read back as a backspace.
        r"value with \back slash",
        r"\",
        r"\\",
        // The two-character sequence backslash-n, NOT a newline.
        r"\n",
        r"C:\Users\dev",
        r"trailing\\",
        "say \"hi\"",
        // Compose interpolation escape: `$$` is data by the time it gets here.
        "[$${severity}] [$${node}]",
        "$",
        "plain",
        "",
        " leading",
        "trailing ",
        "key:value",
        "has # hash",
        "line1\nline2",
        "tab\there",
        "carriage\rreturn",
        "unicode: café 日本語 🦀",
        "bell\u{7}and\u{1b}escape",
        "nul\u{0}byte",
        "del\u{7f}",
    ];

    #[test]
    fn test_escape_yaml_value_exact_encoding() {
        // Every value is emitted as a double-quoted scalar, and a double-quoted
        // scalar processes escapes — so every value is escaped. Both halves of
        // that sentence must hold together; quoting without escaping (the #609
        // bug) is the one combination that is wrong.
        assert_eq!(escape_yaml_value("hello"), "\"hello\"");
        assert_eq!(escape_yaml_value(""), "\"\"");
        assert_eq!(escape_yaml_value("key:value"), "\"key:value\"");
        assert_eq!(escape_yaml_value(" leading"), "\" leading\"");
        assert_eq!(escape_yaml_value("line1\nline2"), "\"line1\\nline2\"");
        assert_eq!(escape_yaml_value("say \"hi\""), "\"say \\\"hi\\\"\"");

        // #609: a lone backslash is doubled, whatever else the value contains.
        assert_eq!(
            escape_yaml_value(r"value with \back slash"),
            r#""value with \\back slash""#
        );
        assert_eq!(escape_yaml_value(r"path\to\file"), r#""path\\to\\file""#);
        assert_eq!(escape_yaml_value(r"\"), r#""\\""#);

        // A control character has no raw spelling inside a double-quoted scalar.
        assert_eq!(escape_yaml_value("nul\u{0}byte"), r#""nul\x00byte""#);
        assert_eq!(escape_yaml_value("\u{1b}"), r#""\x1b""#);
        assert_eq!(escape_yaml_value("\u{7f}"), r#""\x7f""#);

        // Non-ASCII is passed through as-is: the override file is UTF-8.
        assert_eq!(escape_yaml_value("café 🦀"), "\"café 🦀\"");
    }

    #[test]
    fn test_escape_yaml_value_round_trips() {
        for value in RISKY_YAML_SCALARS {
            let encoded = escape_yaml_value(value);
            let decoded = decode_double_quoted_yaml_scalar(&encoded);
            assert_eq!(
                decoded, *value,
                "value did not survive the YAML round trip: {value:?} -> {encoded} -> {decoded:?}"
            );
        }
    }

    #[test]
    fn test_escape_compose_value_round_trips_through_yaml_then_interpolation() {
        // The full compose pipeline is two layers: the YAML parser reads the
        // scalar, then Compose's interpolation collapses `$$` to `$`. A value is
        // only correct if it survives BOTH.
        for value in RISKY_YAML_SCALARS {
            let encoded = escape_compose_value(value);
            let after_yaml = decode_double_quoted_yaml_scalar(&encoded);
            let after_interpolation = after_yaml.replace("$$", "$");
            assert_eq!(
                after_interpolation, *value,
                "value did not survive YAML + interpolation: {value:?} -> {encoded}"
            );
        }
    }

    #[test]
    fn test_compose_override_delivers_backslash_env_verbatim() {
        // The #609 reproduction at the level that actually ships: the generated
        // override text. Reading the emitted scalar back must yield the authored
        // value, not a backspace.
        let authored = r"value with \back slash";
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        additional_env.insert("VAR_WITH_BACK_SLASH".to_string(), authored.to_string());

        let project = ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "myservice".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        };

        // The double-quoted form is the `--strict` rendering (#996); the default one is
        // single-quoted, where a backslash is never an escape at all — covered by
        // `default_env_rendering_is_the_reference_bytes`.
        let yaml = project
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::Strict,
            )
            .unwrap();
        let line = yaml
            .lines()
            .find(|l| l.trim_start().starts_with("VAR_WITH_BACK_SLASH:"))
            .expect("env line present");
        let scalar = line
            .split_once(':')
            .expect("key: value")
            .1
            .trim()
            .to_string();

        let delivered = decode_double_quoted_yaml_scalar(&scalar).replace("$$", "$");
        assert_eq!(
            delivered, authored,
            "the override must carry the backslash verbatim; got {delivered:?} from {scalar}"
        );
        assert!(
            !delivered.contains('\u{8}'),
            "a backspace means the backslash was reinterpreted (#609): {delivered:?}"
        );
    }

    fn env_project(pairs: &[(&str, &str)]) -> ComposeProject {
        let mut additional_env: IndexMap<String, String> = IndexMap::new();
        for (k, v) in pairs {
            additional_env.insert((*k).to_string(), (*v).to_string());
        }
        ComposeProject {
            name: "test".to_string(),
            base_path: PathBuf::from("/test"),
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            service: "myservice".to_string(),
            run_services: Vec::new(),
            env_files: Vec::new(),
            additional_mounts: Vec::new(),
            profiles: Vec::new(),
            additional_env,
            external_volumes: Vec::new(),
            override_command: Some(false),
            service_image_override: None,
            deacon_labels: IndexMap::new(),
        }
    }

    /// The `environment:` block of an override, line by line.
    fn env_block(yaml: &str) -> Vec<&str> {
        yaml.lines()
            .skip_while(|l| l.trim() != "environment:")
            .skip(1)
            .take_while(|l| l.starts_with("      "))
            .collect()
    }

    /// #996: by default each variable is the reference's single-quoted list item,
    /// byte for byte (`dockerCompose.ts` 0.93.0 :566-567) — a newline becomes the two
    /// characters `\n`, `$` and `'` are doubled, and nothing else (tab, backslash,
    /// carriage return) is touched; Compose's YAML parser does the rest, as for the
    /// reference.
    #[test]
    fn default_env_rendering_is_the_reference_bytes() {
        let project = env_project(&[
            ("NL", "a\nb"),
            ("DOLLAR", "a$$b${X}c"),
            ("QUOTE", "it's \"q\""),
            ("TAB", "a\tb"),
            ("BACKSLASH", r"value with \back slash"),
            ("CR", "a\rb"),
        ]);
        for yaml in [
            project.generate_injection_override(None).unwrap(),
            project
                .generate_injection_override_with_options(
                    None,
                    false,
                    &ComposeServiceOptions::default(),
                    Strictness::Reference,
                )
                .unwrap(),
        ] {
            assert_eq!(
                env_block(&yaml),
                vec![
                    r"      - 'NL=a\nb'",
                    "      - 'DOLLAR=a$$$$b$${X}c'",
                    "      - 'QUOTE=it''s \"q\"'",
                    "      - 'TAB=a\tb'",
                    r"      - 'BACKSLASH=value with \back slash'",
                    "      - 'CR=a\rb'",
                ],
                "{yaml}"
            );
        }
    }

    /// #996, `--strict`: deacon's own rendering, a double-quoted scalar that decodes
    /// back to the authored bytes — real newlines included, as the single-container
    /// path delivers them.
    #[test]
    fn strict_env_rendering_keeps_real_newlines() {
        let authored = "-----BEGIN KEY-----\nabc\n-----END KEY-----\n";
        let project = env_project(&[("PEM", authored)]);
        let yaml = project
            .generate_injection_override_with_options(
                None,
                false,
                &ComposeServiceOptions::default(),
                Strictness::Strict,
            )
            .unwrap();
        let block = env_block(&yaml);
        assert_eq!(block.len(), 1, "{yaml}");
        let scalar = block[0]
            .trim()
            .strip_prefix("PEM: ")
            .expect("strict renders `KEY: \"value\"`");
        assert_eq!(decode_double_quoted_yaml_scalar(scalar), authored);
    }

    /// #996: the names the default-mode warning lists — every variable holding a line
    /// break the reference's rendering changes, and no other.
    #[test]
    fn env_names_with_line_breaks_lists_only_line_break_values() {
        let project = env_project(&[
            ("PLAIN", "x"),
            ("NL", "a\nb"),
            ("TAB", "a\tb"),
            ("CR", "a\rb"),
            ("NEL", "a\u{85}b"),
            ("BACKSLASH_N", r"a\nb"),
        ]);
        assert_eq!(
            project.env_names_with_line_breaks(),
            vec!["NL", "CR", "NEL"]
        );
        let warning = project.line_break_warning().expect("line breaks warn");
        assert!(
            warning.contains("NL, CR, NEL contain a line break"),
            "{warning}"
        );
        assert!(warning.contains("--strict"), "{warning}");
        assert!(
            !warning.contains("a\nb"),
            "names only, never values: {warning}"
        );

        assert_eq!(env_project(&[("PLAIN", "x")]).line_break_warning(), None);
        let one = env_project(&[("PEM", "a\nb")])
            .line_break_warning()
            .unwrap();
        assert!(
            one.starts_with("Environment variable PEM contains a line break"),
            "{one}"
        );
    }

    // Tests for parse_external_volumes_from_config

    #[test]
    fn test_parse_external_volumes_empty_config() {
        // Empty JSON
        let result = parse_external_volumes_from_config("").unwrap();
        assert!(result.is_empty());

        // JSON with no volumes section
        let config = r#"{"services": {"app": {"image": "nginx"}}}"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert!(result.is_empty());

        // JSON with empty volumes section
        let config = r#"{"volumes": {}}"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_parse_external_volumes_simple_form() {
        // external: true (simple boolean form)
        let config = r#"{
            "volumes": {
                "my_data": {
                    "external": true
                }
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert_eq!(result, vec!["my_data"]);
    }

    #[test]
    fn test_parse_external_volumes_object_form_with_name() {
        // external: { name: "actual-name" } (object form with explicit name)
        let config = r#"{
            "volumes": {
                "local_name": {
                    "external": {
                        "name": "actual-external-volume"
                    }
                }
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert_eq!(result, vec!["actual-external-volume"]);
    }

    #[test]
    fn test_parse_external_volumes_object_form_without_name() {
        // external: {} (object form without name, uses key name)
        let config = r#"{
            "volumes": {
                "my_volume": {
                    "external": {}
                }
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert_eq!(result, vec!["my_volume"]);
    }

    #[test]
    fn test_parse_external_volumes_multiple_volumes() {
        // Mix of external and non-external volumes
        let config = r#"{
            "volumes": {
                "external_vol1": {
                    "external": true
                },
                "local_vol": {
                    "driver": "local"
                },
                "external_vol2": {
                    "external": {
                        "name": "shared-data"
                    }
                },
                "another_local": {}
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.contains(&"external_vol1".to_string()));
        assert!(result.contains(&"shared-data".to_string()));
    }

    #[test]
    fn test_parse_external_volumes_external_false() {
        // external: false should not be included
        let config = r#"{
            "volumes": {
                "not_external": {
                    "external": false
                }
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_parse_external_volumes_invalid_json() {
        // Invalid JSON should return an error
        let result = parse_external_volumes_from_config("not valid json");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_external_volumes_realistic_config() {
        // A more realistic compose config output
        let config = r#"{
            "name": "myproject",
            "services": {
                "app": {
                    "image": "myapp:latest",
                    "volumes": [
                        {
                            "type": "volume",
                            "source": "app_data",
                            "target": "/data"
                        },
                        {
                            "type": "volume",
                            "source": "shared_cache",
                            "target": "/cache"
                        }
                    ]
                }
            },
            "volumes": {
                "app_data": {
                    "driver": "local"
                },
                "shared_cache": {
                    "external": true
                }
            }
        }"#;
        let result = parse_external_volumes_from_config(config).unwrap();
        assert_eq!(result, vec!["shared_cache"]);
    }

    #[test]
    fn test_parse_service_profiles_single_service() {
        let config = r#"{
            "services": {
                "app": {
                    "image": "ubuntu",
                    "profiles": ["dev"]
                },
                "db": {
                    "image": "postgres",
                    "profiles": ["dev", "test"]
                },
                "cache": {
                    "image": "redis",
                    "profiles": ["full"]
                }
            }
        }"#;
        let target_services = vec!["app".to_string(), "db".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        assert_eq!(profiles, vec!["dev", "test"]);
    }

    #[test]
    fn test_parse_service_profiles_no_profiles() {
        let config = r#"{
            "services": {
                "app": {
                    "image": "ubuntu"
                },
                "db": {
                    "image": "postgres"
                }
            }
        }"#;
        let target_services = vec!["app".to_string(), "db".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        assert!(profiles.is_empty());
    }

    #[test]
    fn test_parse_service_profiles_deduplicates() {
        let config = r#"{
            "services": {
                "app": {
                    "image": "ubuntu",
                    "profiles": ["dev"]
                },
                "db": {
                    "image": "postgres",
                    "profiles": ["dev"]
                }
            }
        }"#;
        let target_services = vec!["app".to_string(), "db".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        assert_eq!(profiles, vec!["dev"]);
    }

    #[test]
    fn test_parse_service_profiles_empty_input() {
        let profiles = parse_service_profiles_from_config("", &["app".to_string()]).unwrap();
        assert!(profiles.is_empty());
    }

    #[test]
    fn test_parse_service_profiles_service_not_found() {
        let config = r#"{
            "services": {
                "web": {
                    "image": "nginx",
                    "profiles": ["prod"]
                }
            }
        }"#;
        let target_services = vec!["app".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        assert!(profiles.is_empty());
    }

    #[test]
    fn test_parse_service_profiles_no_services_section() {
        let config = r#"{ "volumes": {} }"#;
        let target_services = vec!["app".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        assert!(profiles.is_empty());
    }

    #[test]
    fn test_parse_service_profiles_preserves_order() {
        // Profiles should appear in first-seen order across services
        let config = r#"{
            "services": {
                "app": {
                    "profiles": ["beta", "alpha"]
                },
                "db": {
                    "profiles": ["gamma", "alpha"]
                }
            }
        }"#;
        let target_services = vec!["app".to_string(), "db".to_string()];
        let profiles = parse_service_profiles_from_config(config, &target_services).unwrap();
        // "beta" and "alpha" from app, then "gamma" from db ("alpha" deduplicated)
        assert_eq!(profiles, vec!["beta", "alpha", "gamma"]);
    }

    /// BEAD-14a-T01: parser extracts `image:` shape from compose config.
    #[test]
    fn parse_service_shape_image_only() {
        let cfg = r#"{ "services": { "dev": { "image": "ubuntu:22.04" } } }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Image("ubuntu:22.04".to_string())
        );
    }

    /// BEAD-14a-T02: parser extracts `build:` object with context/dockerfile/target.
    #[test]
    fn parse_service_shape_build_object() {
        let cfg = r#"{
            "services": {
                "dev": {
                    "build": {
                        "context": "./svc",
                        "dockerfile": "Dockerfile",
                        "target": "runtime"
                    }
                }
            }
        }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Build {
                context: Some("./svc".into()),
                dockerfile: Some("Dockerfile".into()),
                target: Some("runtime".into()),
            }
        );
    }

    /// BEAD-14a-T03: parser handles `build:` as a bare string (shorthand context).
    #[test]
    fn parse_service_shape_build_shorthand_string() {
        let cfg = r#"{ "services": { "dev": { "build": "./ctx" } } }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Build {
                context: Some("./ctx".into()),
                dockerfile: None,
                target: None,
            }
        );
    }

    /// BEAD-14a-T04: `image:` wins when both `image:` and `build:` are present
    /// — compose semantics use `image:` as the published tag, which is what we
    /// extend with feature layers.
    #[test]
    fn parse_service_shape_image_wins_over_build() {
        let cfg = r#"{
            "services": {
                "dev": {
                    "image": "node:20-alpine",
                    "build": { "context": "." }
                }
            }
        }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Image("node:20-alpine".to_string())
        );
    }

    /// #619: the fallback `deacon build --image-name` tags off when a compose
    /// service authors no `image:` of its own must be Compose v2's default
    /// `<project>-<service>` (hyphen, not v1's underscore) — a wrong separator
    /// names an image the daemon does not have and `docker tag` fails.
    #[test]
    fn default_service_image_name_uses_compose_v2_separator() {
        assert_eq!(
            default_service_image_name("deacon_ws_abc123_def456", "app"),
            "deacon_ws_abc123_def456-app"
        );
    }

    /// #628: the uncollapsed view must keep BOTH declarations when a service has
    /// both, where `ServiceShape` reports only the image side. This is the whole
    /// reason the second view exists: a service declaring both is BUILT by
    /// Compose, so reading it as image-only would replace a real build with a
    /// synthesized one-`FROM` stand-in and silently drop the author's Dockerfile.
    #[test]
    fn build_plan_keeps_both_declarations_where_shape_collapses_them() {
        let cfg = r#"{ "services": { "dev": {
            "image": "myorg/dev:v1",
            "build": { "context": "..", "dockerfile": "Dockerfile.dev", "target": "runtime" }
        } } }"#;

        // The collapsed view: image wins, the build section is invisible.
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Image("myorg/dev:v1".to_string())
        );

        // The uncollapsed view: both survive.
        let plan = parse_service_build_plan(cfg, "dev").unwrap().unwrap();
        assert_eq!(plan.image.as_deref(), Some("myorg/dev:v1"));
        assert_eq!(
            plan.build,
            Some(ServiceBuildSection {
                context: Some("..".to_string()),
                dockerfile: Some("Dockerfile.dev".to_string()),
                target: Some("runtime".to_string()),
                args: BTreeMap::new(),
            })
        );
        // And Compose tags such a build with the authored name, not its default.
        assert_eq!(plan.built_image_name("proj", "dev"), "myorg/dev:v1");
    }

    /// A `build:`-only service falls back to Compose's `<project>-<service>`.
    #[test]
    fn build_plan_falls_back_to_the_compose_default_name() {
        let cfg = r#"{ "services": { "dev": { "build": "." } } }"#;
        let plan = parse_service_build_plan(cfg, "dev").unwrap().unwrap();
        assert_eq!(plan.image, None);
        // `build:` shorthand is the context.
        assert_eq!(
            plan.build,
            Some(ServiceBuildSection {
                context: Some(".".to_string()),
                dockerfile: None,
                target: None,
                args: BTreeMap::new(),
            })
        );
        assert_eq!(plan.built_image_name("proj", "dev"), "proj-dev");
    }

    /// The defaults the reference hand-codes are supplied by Compose itself, so
    /// this parser must NOT re-implement them — and this test exists to stop
    /// anyone adding them back as "missing".
    ///
    /// The reference parses RAW compose YAML (`getBuildInfoForService`,
    /// `src/spec-node/dockerCompose.ts` at v0.87.0) and therefore has to default
    /// `dockerfile` to `Dockerfile` and `context` to the compose file's directory
    /// itself. deacon parses the output of `docker compose config`, which has
    /// already done both. The JSON below was MEASURED from Compose v2 on the five
    /// shapes upstream's `dockerComposeUtils.test.ts` asserts — it is what Compose
    /// really emits, not a hand-written approximation of it (which is what the
    /// sibling tests above use, and why they can show a `"build": "."` string that
    /// a resolved config never actually contains).
    ///
    /// Measured facts this pins, each of which would otherwise look like a gap:
    /// - `context` always arrives ABSOLUTE, resolved against the project directory
    ///   (the FIRST `-f` file's directory — the same answer the reference computes
    ///   as `dirname(localComposeFiles[0])`, verified on a two-file project).
    /// - `dockerfile` is always present, defaulted to `Dockerfile`.
    /// - `args` values are always strings: Compose stringifies numbers and bools,
    ///   resolves a null-valued arg from the environment, and OMITS it entirely
    ///   when that variable is unset. So the `as_str()` filter in the parser drops
    ///   nothing Compose can actually produce.
    #[test]
    fn compose_supplies_the_build_defaults_the_reference_hand_codes() {
        // `build: ./a-path` (string shorthand) — Compose expands it and fills in
        // the Dockerfile default.
        let shorthand = r#"{ "services": { "dev": { "image": "my-image", "build": {
            "context": "/proj/sub/a-path", "dockerfile": "Dockerfile"
        } } } }"#;
        let plan = parse_service_build_plan(shorthand, "dev").unwrap().unwrap();
        assert_eq!(plan.image.as_deref(), Some("my-image"));
        let build = plan.build.expect("shorthand build must survive");
        assert_eq!(build.context.as_deref(), Some("/proj/sub/a-path"));
        assert_eq!(
            build.dockerfile.as_deref(),
            Some("Dockerfile"),
            "Compose supplies this default; deacon must not need to"
        );

        // `build: { dockerfile: my-dockerfile }` with NO context — Compose fills
        // the context in as the project directory.
        let no_context = r#"{ "services": { "dev": { "build": {
            "context": "/proj/sub", "dockerfile": "my-dockerfile"
        } } } }"#;
        let build = parse_service_build_plan(no_context, "dev")
            .unwrap()
            .unwrap()
            .build
            .expect("build section must survive");
        assert_eq!(build.context.as_deref(), Some("/proj/sub"));
        assert_eq!(build.dockerfile.as_deref(), Some("my-dockerfile"));

        // Mixed-type args are already strings by the time we see them.
        let typed_args = r#"{ "services": { "dev": { "build": {
            "context": "/proj", "dockerfile": "Dockerfile",
            "args": { "STR": "hello", "NUM": "8080", "BOOL": "true" }
        } } } }"#;
        let build = parse_service_build_plan(typed_args, "dev")
            .unwrap()
            .unwrap()
            .build
            .unwrap();
        assert_eq!(build.args.get("NUM").map(String::as_str), Some("8080"));
        assert_eq!(build.args.get("BOOL").map(String::as_str), Some("true"));
        assert_eq!(build.args.len(), 3, "no arg is dropped: {:?}", build.args);

        // An `image:`-only service carries no build section at all.
        let image_only = r#"{ "services": { "dev": { "image": "my-image" } } }"#;
        let plan = parse_service_build_plan(image_only, "dev")
            .unwrap()
            .unwrap();
        assert_eq!(plan.image.as_deref(), Some("my-image"));
        assert!(plan.build.is_none());
    }

    /// A missing service and empty output are both "not in the document", not
    /// errors — matching every other parser over `docker compose config`.
    #[test]
    fn build_plan_absent_service_is_none() {
        let cfg = r#"{ "services": { "db": { "image": "postgres" } } }"#;
        assert!(parse_service_build_plan(cfg, "dev").unwrap().is_none());
        assert!(parse_service_build_plan("", "dev").unwrap().is_none());
        assert!(parse_service_build_plan("  \n ", "dev").unwrap().is_none());
    }

    /// #628: an `image:`-only service builds nothing, so the overlay has to supply
    /// a build AND the name to tag it with — otherwise Compose would tag the
    /// result with the service's authored `image:`, clobbering the pulled base.
    #[test]
    fn build_overlay_synthesizes_a_build_for_an_image_only_service() {
        let dir = PathBuf::from("/tmp/deacon-compose-build-abc");
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: Some(SynthesizedServiceBuild {
                image_name: "deacon-build:abc123def456",
                context_dir: &dir,
                dockerfile: Some("Dockerfile"),
            }),
            feature_layer: None,
        };
        // Rendered whole rather than probed for substrings: indentation is what
        // makes `image:` a sibling of `build:` and `labels:` a child of it, and a
        // `contains` assertion cannot see that.
        assert_eq!(
            overlay.to_yaml().expect("overlay says something"),
            concat!(
                "services:\n",
                "  app:\n",
                "    image: \"deacon-build:abc123def456\"\n",
                "    build:\n",
                "      context: \"/tmp/deacon-compose-build-abc\"\n",
                "      dockerfile: \"Dockerfile\"\n",
            )
        );
    }

    /// A Features-free `build:` service whose image needs a `devcontainer.metadata`
    /// label: the overlay names the reference's label-stage document and, when the
    /// service declares a `target`, the stage that ends it — and NOTHING else.
    /// Naming `context`/`image`/`args` here would override the author's own, which
    /// is exactly what must not happen: `build.args` and the rest keep applying
    /// because Compose still resolves the service.
    #[test]
    fn build_overlay_names_only_the_label_stage_document_for_a_service_that_builds() {
        let dockerfile = PathBuf::from("/tmp/deacon-label/Dockerfile-with-features");
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(FeatureBuildLayer {
                dockerfile: &dockerfile,
                target: Some("dev_containers_target_stage"),
                additional_contexts: &[],
                cache_from: &[],
                cache_to: None,
                platform: None,
            }),
        };
        // Pinned WHOLE for the same reason: what this test is about is the keys
        // that are ABSENT, and no `contains` assertion can check for those.
        assert_eq!(
            overlay.to_yaml().expect("overlay says something"),
            concat!(
                "services:\n",
                "  app:\n",
                "    build:\n",
                "      dockerfile: \"/tmp/deacon-label/Dockerfile-with-features\"\n",
                "      target: \"dev_containers_target_stage\"\n",
            )
        );
    }

    /// #629: with Features, the overlay names the document to build, the stage to
    /// stop at and the contexts the install mounts resolve against — and STILL
    /// nothing else. No `context`, no `args`, no `image`: the service's own keys
    /// have to keep applying, which is the whole reason this build goes through
    /// Compose instead of a direct `docker buildx build`.
    #[test]
    fn build_overlay_names_the_feature_document_and_nothing_the_author_wrote() {
        let dockerfile = PathBuf::from("/tmp/deacon-features-abc/Dockerfile.extended");
        let contexts = vec![(
            "dev_containers_feature_content_source".to_string(),
            "/tmp/deacon-features-abc/src".to_string(),
        )];
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(FeatureBuildLayer {
                dockerfile: &dockerfile,
                target: Some("dev_containers_target_stage"),
                additional_contexts: &contexts,
                cache_from: &[],
                cache_to: None,
                platform: None,
            }),
        };
        // Pinned WHOLE: the keys that are ABSENT are what this test is about, and
        // the indentation is what makes `target` a child of `build:` rather than
        // a sibling of it.
        assert_eq!(
            overlay.to_yaml().expect("overlay says something"),
            concat!(
                "services:\n",
                "  app:\n",
                "    build:\n",
                "      dockerfile: \"/tmp/deacon-features-abc/Dockerfile.extended\"\n",
                "      target: \"dev_containers_target_stage\"\n",
                "      additional_contexts:\n",
                "        - \"dev_containers_feature_content_source=/tmp/deacon-features-abc/src\"\n",
            )
        );
    }

    /// #1082: an `image:` service extended with Features is built THROUGH
    /// Compose, as the reference builds it (`dockerCompose.ts`,
    /// `buildAndExtendDockerCompose`, the `!serviceInfo.build` branches): the
    /// override names the image to tag (`image: vsc-…`, since the service's own
    /// `image:` is the pulled base and must not be clobbered), the merged
    /// `Dockerfile-with-features`, no `target:` (the service names none, and the
    /// document ends at the Feature stage) and an EMPTY `context:`, then the
    /// Feature contexts. The keys are in the reference's order; the reference's
    /// `args:` (`BUILDKIT_INLINE_CACHE=1`) rides deacon's invocation instead, and
    /// `devcontainer.metadata` is a `LABEL` in that Dockerfile, as there.
    #[test]
    fn build_overlay_builds_an_image_service_with_features_over_an_empty_context() {
        let dockerfile = PathBuf::from("/tmp/deacon-features-abc/src/Dockerfile-with-features");
        let empty = PathBuf::from("/home/u/.devcontainer-data/empty-folder");
        let contexts = vec![(
            "dev_containers_feature_content_source".to_string(),
            "/tmp/deacon-features-abc/src".to_string(),
        )];
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: Some(SynthesizedServiceBuild {
                image_name: "vsc-ws-0123abcd",
                context_dir: &empty,
                dockerfile: None,
            }),
            feature_layer: Some(FeatureBuildLayer {
                dockerfile: &dockerfile,
                target: None,
                additional_contexts: &contexts,
                cache_from: &[],
                cache_to: None,
                platform: None,
            }),
        };
        assert_eq!(
            overlay.to_yaml().expect("overlay says something"),
            concat!(
                "services:\n",
                "  app:\n",
                "    image: \"vsc-ws-0123abcd\"\n",
                "    build:\n",
                "      dockerfile: \"/tmp/deacon-features-abc/src/Dockerfile-with-features\"\n",
                "      context: \"/home/u/.devcontainer-data/empty-folder\"\n",
                "      additional_contexts:\n",
                "        - \"dev_containers_feature_content_source=/tmp/deacon-features-abc/src\"\n",
            )
        );
    }

    /// The cache and platform settings ride the document because `docker compose
    /// build` has no flag for them — dropping them would silently disable
    /// `--cache-from` / `--cache-to` / `--platform` on this path alone.
    #[test]
    fn build_overlay_carries_cache_and_platform_settings() {
        let dockerfile = PathBuf::from("/tmp/df");
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: Some(FeatureBuildLayer {
                dockerfile: &dockerfile,
                target: Some("stage"),
                additional_contexts: &[],
                cache_from: &["type=registry,ref=example/cache".to_string()],
                cache_to: Some("type=inline"),
                platform: Some("linux/arm64"),
            }),
        };
        assert_eq!(
            overlay.to_yaml().expect("overlay says something"),
            concat!(
                "services:\n",
                "  app:\n",
                "    build:\n",
                "      dockerfile: \"/tmp/df\"\n",
                "      target: \"stage\"\n",
                "      cache_from:\n",
                "        - \"type=registry,ref=example/cache\"\n",
                "      cache_to:\n",
                "        - \"type=inline\"\n",
                "      platforms:\n",
                "        - \"linux/arm64\"\n",
            )
        );
    }

    /// A service's `build.args` are read (never forwarded — Compose applies them
    /// itself) so that a `FROM $ARG` resolves against what the build will really
    /// use. An arg with no value is a passthrough from the environment and carries
    /// nothing to substitute.
    #[test]
    fn build_plan_reads_the_services_build_args() {
        let cfg = r#"{ "services": { "dev": { "build": {
            "context": ".", "args": { "MARKER": "from-compose", "FROM_ENV": null }
        } } } }"#;
        let plan = parse_service_build_plan(cfg, "dev").unwrap().unwrap();
        let build = plan.build.expect("build section");
        assert_eq!(
            build.args.get("MARKER").map(String::as_str),
            Some("from-compose")
        );
        assert!(
            !build.args.contains_key("FROM_ENV"),
            "a valueless arg carries nothing to substitute; got {:?}",
            build.args
        );
    }

    /// An overlay with nothing to say renders nothing, so the caller runs the
    /// plain build instead of piping an empty document at Compose.
    #[test]
    fn build_overlay_with_nothing_to_say_renders_nothing() {
        let overlay = ComposeBuildOverlay {
            service: "app",
            synthesized_build: None,
            feature_layer: None,
        };
        assert!(overlay.to_yaml().is_none());
    }

    /// The build override carries no `labels:` key, ever. Compose hands the build
    /// to `docker buildx bake` as a JSON document, and bake interpolates every value
    /// in it a second time, so a `$`-doubled `$${devcontainerId}` that survived
    /// Compose's own pass failed bake's (`Unknown variable; There is no variable
    /// named "devcontainerId"`) and the build with it. `devcontainer.metadata` is a
    /// `LABEL` in the Dockerfile the overlay names instead, as in the reference.
    #[test]
    fn build_overlay_never_carries_labels() {
        let dockerfile = PathBuf::from("/tmp/df");
        let empty = PathBuf::from("/tmp/empty");
        for overlay in [
            ComposeBuildOverlay {
                service: "app",
                synthesized_build: Some(SynthesizedServiceBuild {
                    image_name: "vsc-ws-0123abcd",
                    context_dir: &empty,
                    dockerfile: Some("Dockerfile"),
                }),
                feature_layer: None,
            },
            ComposeBuildOverlay {
                service: "app",
                synthesized_build: None,
                feature_layer: Some(FeatureBuildLayer {
                    dockerfile: &dockerfile,
                    target: None,
                    additional_contexts: &[],
                    cache_from: &[],
                    cache_to: None,
                    platform: None,
                }),
            },
        ] {
            let yaml = overlay.to_yaml().expect("overlay says something");
            assert!(
                !yaml.contains("labels") && !yaml.contains("devcontainer.metadata"),
                "the build override must not carry the label; got: {yaml}"
            );
        }
    }

    /// BEAD-14a-T05: missing service → NotFound (not an error).
    #[test]
    fn parse_service_shape_missing_service() {
        let cfg = r#"{ "services": { "db": { "image": "postgres" } } }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::NotFound
        );
    }

    /// BEAD-14a-T06: service exists but neither image nor build → Neither.
    #[test]
    fn parse_service_shape_neither_image_nor_build() {
        let cfg = r#"{ "services": { "dev": { "command": "sleep infinity" } } }"#;
        assert_eq!(
            parse_service_shape_from_config(cfg, "dev").unwrap(),
            ServiceShape::Neither
        );
    }

    /// BEAD-14a-T07: empty / whitespace-only JSON → NotFound rather than parse error,
    /// matching how the other parsers treat empty `docker compose config` output.
    #[test]
    fn parse_service_shape_empty_input() {
        assert_eq!(
            parse_service_shape_from_config("", "dev").unwrap(),
            ServiceShape::NotFound
        );
        assert_eq!(
            parse_service_shape_from_config("   \n  ", "dev").unwrap(),
            ServiceShape::NotFound
        );
    }

    /// BEAD-14a-T08: the injection override emits `image: <override>` when
    /// `service_image_override` is set, so `docker compose up` runs the feature-
    /// extended image instead of the original `image:` in the compose file.
    #[test]
    fn injection_override_includes_image_override_when_set() {
        let project = ComposeProject {
            name: "test".into(),
            base_path: PathBuf::from("/tmp"),
            compose_files: vec![PathBuf::from("compose.yml")],
            service: "dev".into(),
            run_services: vec![],
            env_files: vec![],
            additional_mounts: vec![],
            profiles: vec![],
            additional_env: IndexMap::new(),
            external_volumes: vec![],
            override_command: Some(false),
            service_image_override: Some("deacon-features:abc123".into()),
            deacon_labels: IndexMap::new(),
        };
        let yaml = project
            .generate_injection_override(None)
            .expect("override emitted");
        assert!(
            yaml.contains("image: \"deacon-features:abc123\""),
            "override YAML should set image; got:\n{}",
            yaml
        );
        assert!(yaml.contains("services:"));
        assert!(yaml.contains("  dev:"));
        // overrideCommand was false → no command line.
        assert!(!yaml.contains("command:"));
    }

    /// BEAD-14a-T09: setting `service_image_override` is sufficient to emit an
    /// override even when there are no mounts/env and overrideCommand=false.
    #[test]
    fn injection_override_emitted_for_image_only() {
        let project = ComposeProject {
            name: "test".into(),
            base_path: PathBuf::from("/tmp"),
            compose_files: vec![PathBuf::from("compose.yml")],
            service: "dev".into(),
            run_services: vec![],
            env_files: vec![],
            additional_mounts: vec![],
            profiles: vec![],
            additional_env: IndexMap::new(),
            external_volumes: vec![],
            override_command: Some(false),
            service_image_override: Some("img:tag".into()),
            deacon_labels: IndexMap::new(),
        };
        assert!(project.generate_injection_override(None).is_some());
    }

    /// BEAD-14a-T10: image tags with embedded double-quotes are escaped so they
    /// don't break the YAML.
    #[test]
    fn injection_override_escapes_quotes_in_image_tag() {
        let project = ComposeProject {
            name: "test".into(),
            base_path: PathBuf::from("/tmp"),
            compose_files: vec![PathBuf::from("compose.yml")],
            service: "dev".into(),
            run_services: vec![],
            env_files: vec![],
            additional_mounts: vec![],
            profiles: vec![],
            additional_env: IndexMap::new(),
            external_volumes: vec![],
            override_command: Some(false),
            service_image_override: Some(r#"weird"tag"#.into()),
            deacon_labels: IndexMap::new(),
        };
        let yaml = project.generate_injection_override(None).unwrap();
        assert!(yaml.contains(r#"image: "weird\"tag""#));
    }
}

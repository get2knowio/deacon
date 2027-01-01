use crate::commands::shared::TerminalDimensions;
use crate::commands::shared::stdout_document::{write_stdout_document, write_stdout_text};
use crate::ui::spinner::{PlainSpinner, SpinnerEmitter};
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use deacon_core::container_env_probe::ContainerProbeMode;

/// CLI-facing probe enum (value_enum for clap) to map into core probe mode
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum DefaultUserEnvProbe {
    #[value(name = "none")]
    None,
    // The spec and the upstream devcontainer CLI use camelCase probe-mode
    // names (matching the `userEnvProbe` config values), and so does this
    // flag's own help text. Make camelCase the canonical/displayed value and
    // keep the derived kebab-case spelling as an alias for back-compat.
    #[value(name = "loginInteractiveShell", alias = "login-interactive-shell")]
    LoginInteractiveShell,
    #[value(name = "interactiveShell", alias = "interactive-shell")]
    InteractiveShell,
    #[value(name = "loginShell", alias = "login-shell")]
    LoginShell,
}

impl From<DefaultUserEnvProbe> for ContainerProbeMode {
    fn from(p: DefaultUserEnvProbe) -> Self {
        match p {
            DefaultUserEnvProbe::None => ContainerProbeMode::None,
            DefaultUserEnvProbe::LoginInteractiveShell => ContainerProbeMode::LoginInteractiveShell,
            DefaultUserEnvProbe::InteractiveShell => ContainerProbeMode::InteractiveShell,
            DefaultUserEnvProbe::LoginShell => ContainerProbeMode::LoginShell,
        }
    }
}

#[cfg(test)]
mod default_user_env_probe_mapping_tests {
    //! Pin every `DefaultUserEnvProbe` CLI variant to a distinct
    //! `ContainerProbeMode` core variant. Catches the regression where
    //! `InteractiveShell` silently aliased to `LoginShell` instead of the
    //! spec-defined interactive-only mode.
    use super::{ContainerProbeMode, DefaultUserEnvProbe};

    #[test]
    fn none_maps_to_none() {
        let mode: ContainerProbeMode = DefaultUserEnvProbe::None.into();
        assert_eq!(mode, ContainerProbeMode::None);
    }

    #[test]
    fn login_interactive_shell_maps_through() {
        let mode: ContainerProbeMode = DefaultUserEnvProbe::LoginInteractiveShell.into();
        assert_eq!(mode, ContainerProbeMode::LoginInteractiveShell);
    }

    #[test]
    fn interactive_shell_maps_to_interactive_shell() {
        // Regression: this used to map to `LoginShell` (spec-incorrect).
        // The spec defines `interactiveShell` as `shell -ic 'env'` — distinct
        // from both `loginShell` (`-lc`) and `loginInteractiveShell` (`-lic`).
        let mode: ContainerProbeMode = DefaultUserEnvProbe::InteractiveShell.into();
        assert_eq!(mode, ContainerProbeMode::InteractiveShell);
    }

    #[test]
    fn login_shell_maps_through() {
        let mode: ContainerProbeMode = DefaultUserEnvProbe::LoginShell.into();
        assert_eq!(mode, ContainerProbeMode::LoginShell);
    }

    #[test]
    fn every_cli_variant_maps_to_a_distinct_core_variant() {
        // The test fails if two CLI variants collide on the same
        // `ContainerProbeMode` — catches accidental dedup if a future
        // CLI addition lands without an accompanying core variant.
        use std::collections::HashSet;
        let mapped: HashSet<ContainerProbeMode> = [
            DefaultUserEnvProbe::None,
            DefaultUserEnvProbe::LoginInteractiveShell,
            DefaultUserEnvProbe::InteractiveShell,
            DefaultUserEnvProbe::LoginShell,
        ]
        .into_iter()
        .map(ContainerProbeMode::from)
        .collect();
        assert_eq!(
            mapped.len(),
            4,
            "every CLI probe variant must map to a distinct core variant"
        );
    }
}
use std::io::IsTerminal;
use std::path::PathBuf;

/// Runtime selection options
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq)]
pub enum RuntimeOption {
    /// Docker runtime
    Docker,
    /// Podman runtime (rootless-aware: SELinux `label=disable` + `--userns=keep-id`)
    Podman,
}

impl From<RuntimeOption> for deacon_core::runtime::RuntimeKind {
    fn from(runtime: RuntimeOption) -> Self {
        match runtime {
            RuntimeOption::Docker => deacon_core::runtime::RuntimeKind::Docker,
            RuntimeOption::Podman => deacon_core::runtime::RuntimeKind::Podman,
        }
    }
}

/// Output format options
#[derive(Debug, Clone, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text format
    Text,
    /// JSON structured format
    Json,
}

/// Log format options
#[derive(Debug, Clone, ValueEnum, PartialEq, Eq)]
pub enum LogFormat {
    /// Human-readable text format
    Text,
    /// JSON structured format
    Json,
}

/// Log level options
#[derive(Debug, Clone, ValueEnum, PartialEq, Eq)]
pub enum LogLevel {
    /// Error messages only
    Error,
    /// Warning and error messages
    Warn,
    /// Informational messages and above
    Info,
    /// Debug messages and above
    Debug,
    /// All messages including trace
    Trace,
}

/// Resolve the effective tracing level from the `--log-level` baseline shifted
/// by repeated `-v`/`-q`.
///
/// Verbosity is a single axis (`error < warn < info < debug < trace`). `-v`
/// raises it one step, `-q` lowers it, and the net shift is applied to the
/// `--log-level` baseline (default `warn`) then clamped to the valid range.
/// This resolves only the *default* log directive — an explicit
/// `DEACON_LOG`/`RUST_LOG` still wins (see [`Cli::dispatch`]).
fn resolve_log_level(base: &LogLevel, verbose: u8, quiet: u8) -> &'static str {
    let base_idx: i32 = match base {
        LogLevel::Error => 0,
        LogLevel::Warn => 1,
        LogLevel::Info => 2,
        LogLevel::Debug => 3,
        LogLevel::Trace => 4,
    };
    // `-v` and `-q` are both u8 counts; widen to i32 so the difference can go
    // negative before clamping.
    let idx = (base_idx + i32::from(verbose) - i32::from(quiet)).clamp(0, 4);
    match idx {
        0 => "error",
        1 => "warn",
        2 => "info",
        3 => "debug",
        _ => "trace",
    }
}

/// Progress format options
#[derive(Debug, Clone, ValueEnum, PartialEq, Eq)]
pub enum ProgressFormat {
    /// No progress output
    None,
    /// JSON structured progress events
    Json,
    /// Auto mode: silent unless --progress-file is set (future: TTY spinner)
    Auto,
}

/// BuildKit usage control options
#[derive(Debug, Clone, ValueEnum, PartialEq)]
pub enum BuildKitOption {
    /// Automatically detect and use BuildKit if available (respects DOCKER_BUILDKIT)
    Auto,
    /// Never use BuildKit, force legacy docker build
    Never,
}

impl From<ProgressFormat> for deacon_core::progress::ProgressFormat {
    /// Convert this crate's `ProgressFormat` into the corresponding
    /// `deacon_core::progress::ProgressFormat`.
    ///
    /// # Examples
    ///
    /// ```
    /// use deacon::cli::ProgressFormat;
    /// let core: deacon_core::progress::ProgressFormat = ProgressFormat::Json.into();
    /// assert_eq!(core, deacon_core::progress::ProgressFormat::Json);
    /// ```
    fn from(format: ProgressFormat) -> Self {
        match format {
            ProgressFormat::None => deacon_core::progress::ProgressFormat::None,
            ProgressFormat::Json => deacon_core::progress::ProgressFormat::Json,
            ProgressFormat::Auto => deacon_core::progress::ProgressFormat::Auto,
        }
    }
}

/// Global options available to all subcommands
#[derive(Debug, Clone)]
#[allow(dead_code)] // Used for future command implementations
pub struct CliContext {
    /// Log format (text or json)
    pub log_format: LogFormat,
    /// Log level
    pub log_level: LogLevel,
    /// Progress format
    pub progress_format: ProgressFormat,
    /// Progress file path (for JSON output)
    pub progress_file: Option<PathBuf>,
    /// Workspace folder path
    pub workspace_folder: Option<PathBuf>,
    /// Configuration file path
    pub config: Option<PathBuf>,
    /// Override configuration file path (replace base)
    pub override_config: Option<PathBuf>,
    /// Merge configuration fragment paths (--merge-config), repeatable
    pub merge_config: Vec<PathBuf>,
    /// Secrets file paths
    pub secrets_files: Vec<PathBuf>,
    /// Whether secret redaction is disabled
    pub no_redact: bool,
    /// Enabled plugins
    pub plugins: Vec<String>,
    /// Container runtime selection
    pub runtime: Option<deacon_core::runtime::RuntimeKind>,
}

/// `--docker-arg`, declared on each subcommand that forwards it (#813).
///
/// Not a `global` arg, deliberately. clap does not merge a global `Vec` across
/// levels: `deacon --docker-arg=-H up --docker-arg=x` keeps only the values given
/// after the subcommand, and drops the rest without a word. So the top-level
/// [`Cli::docker_arg`] (before the subcommand) and this one (after it) are
/// separate args, concatenated in argv order by the dispatcher — which is also
/// how the reference's parser treats them. And a subcommand that does not declare
/// it rejects it at parse time, as the reference's strict parser does.
#[derive(Debug, Clone, Default, Args)]
pub struct DockerArgOpts {
    /// Global argument for the Docker CLI, inserted before the subcommand of every
    /// Docker CLI invocation (including the Docker Compose plugin). Repeat
    /// --docker-arg=VALUE for each argument.
    #[arg(long = "docker-arg", value_name = "VALUE")]
    pub docker_arg: Vec<String>,
}

/// DevContainer CLI subcommands
#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// Create and run development container
    #[command(long_about = "Create and run development container\n\n\
        When dev container features are configured, the following behaviors apply during container creation:\n\n  \
        - Security options (privileged, init, capAdd, securityOpt) from features are automatically merged into the container configuration\n  \
        - Feature lifecycle commands (onCreateCommand, postCreateCommand, etc.) execute before the corresponding config-level commands\n  \
        - Feature mounts are merged with config mounts; config mounts take precedence on target path conflicts\n  \
        - Feature entrypoints run in sequence, one per line of the container's keep-alive script, before the container's own command")]
    Up {
        // Container identity and discovery
        /// Container ID label(s) for identification (format: name=value, can be repeated)
        #[arg(long, action = clap::ArgAction::Append)]
        id_label: Vec<String>,

        // Runtime behavior
        /// Remove existing container(s) first
        #[arg(long)]
        remove_existing_container: bool,
        /// Expect existing container (fail if not found)
        #[arg(long)]
        expect_existing_container: bool,
        /// Stop after updateContentCommand (prebuild mode)
        #[arg(long)]
        prebuild: bool,
        /// Do not run onCreateCommand, updateContentCommand, postCreateCommand,
        /// postStartCommand or postAttachCommand and do not install dotfiles.
        /// The deferred hooks run on a later `run-user-commands` (#476).
        #[arg(long)]
        skip_post_create: bool,
        /// Skip postAttach lifecycle phase
        #[arg(long)]
        skip_post_attach: bool,
        /// Stop after the lifecycle phase `waitFor` names (default:
        /// updateContentCommand), skipping every phase after it (#604).
        #[arg(long)]
        skip_non_blocking_commands: bool,
        /// Default user environment probe mode when config omits userEnvProbe.
        /// Allowed values: `none`, `loginInteractiveShell`, `interactiveShell`, `loginShell`.
        /// Default: `loginInteractiveShell`.
        #[arg(long, value_enum, default_value = "loginInteractiveShell")]
        default_user_env_probe: DefaultUserEnvProbe,

        // Mounts and environment
        /// Additional mount (format: type=bind|volume,source=<path>,target=<path>[,external=true|false], can be repeated)
        #[arg(long)]
        mount: Vec<String>,
        /// Remote environment variable (format: NAME=value, can be repeated)
        #[arg(long)]
        remote_env: Vec<String>,
        /// Mount workspace git root instead of workspace folder
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        mount_workspace_git_root: bool,
        /// Mount the Git worktree common dir for Git operations to work in the container.
        /// This requires the worktree to be created with relative paths
        /// (`git worktree add --relative-paths`).
        #[arg(long, default_value_t = false, action = clap::ArgAction::SetTrue)]
        mount_git_worktree_common_dir: bool,
        /// Workspace mount consistency (consistent, cached, delegated)
        #[arg(long)]
        workspace_mount_consistency: Option<String>,

        // Build and cache options
        /// Build without using cache
        #[arg(long)]
        build_no_cache: bool,
        /// External cache source (can be repeated, e.g. type=registry,ref=<image>)
        #[arg(long)]
        cache_from: Vec<String>,
        /// External cache destination (e.g. type=registry,ref=<image>)
        #[arg(long)]
        cache_to: Option<String>,
        /// BuildKit usage control (auto respects DOCKER_BUILDKIT, never disables)
        #[arg(long, value_enum)]
        buildkit: Option<BuildKitOption>,

        // Features and dotfiles
        /// Additional features to install (JSON map of id -> value/options)
        #[arg(long)]
        additional_features: Option<String>,
        /// CLI features take precedence over config features on conflicts
        #[arg(long)]
        prefer_cli_features: bool,
        /// Override feature installation order (comma-separated list of IDs)
        #[arg(long)]
        feature_install_order: Option<String>,
        /// Ignore --additional-features; resolve only the Features declared in devcontainer.json
        #[arg(long)]
        ignore_additional_features: bool,
        /// Accepted for reference-CLI compatibility; has no effect (hidden testing option)
        #[arg(long, hide = true)]
        skip_feature_auto_mapping: bool,
        /// Disable lockfile generation and verification. Mutually exclusive with --frozen-lockfile.
        #[arg(long)]
        no_lockfile: bool,
        /// Require an up-to-date lockfile; fail if resolution would change it.
        /// Mutually exclusive with --no-lockfile.
        #[arg(long)]
        frozen_lockfile: bool,
        /// Deprecated reference-CLI flag, accepted for compatibility: lockfiles are
        /// written by default. Prints a deprecation warning and has no effect
        /// (hidden, as in the reference).
        #[arg(long, hide = true)]
        experimental_lockfile: bool,
        /// Deprecated reference-CLI alias for `--frozen-lockfile`; prints a
        /// deprecation warning (hidden, as in the reference).
        #[arg(long, hide = true)]
        experimental_frozen_lockfile: bool,
        /// Omit the `# syntax=` directive from the generated Feature Dockerfile,
        /// including one the base Dockerfile declares (hidden, as in the reference)
        #[arg(long, hide = true)]
        omit_syntax_directive: bool,
        /// Dotfiles repository URL
        #[arg(long)]
        dotfiles_repository: Option<String>,
        /// Dotfiles installation command
        #[arg(long)]
        dotfiles_install_command: Option<String>,
        /// Dotfiles target path inside container
        #[arg(long)]
        dotfiles_target_path: Option<String>,

        // Metadata and output control
        /// Omit config remoteEnv from image metadata
        #[arg(long)]
        omit_config_remote_env_from_metadata: bool,
        /// Include configuration in JSON output
        #[arg(long)]
        include_configuration: bool,
        /// Include merged configuration in JSON output
        #[arg(long)]
        include_merged_configuration: bool,

        // GPU and advanced options
        /// Availability of GPUs in case the configuration requires any
        ///
        /// GPU resources are requested only when the configuration's
        /// hostRequirements.gpu asks for one (true, "optional" or an object), and
        /// only for a container being created; an existing one keeps what it was
        /// created with. This flag answers whether a GPU is available:
        ///
        /// Values:
        ///   all    - A GPU is available: request it (--gpus all) without probing
        ///   detect - Probe the host for a GPU and request it if found
        ///   none   - No GPU is available: never probe and never request one
        ///
        /// A configuration without hostRequirements.gpu gets no GPU under any value,
        /// matching the reference CLI. When hostRequirements.gpu asks for a GPU
        /// (other than "optional") and none is available, `up` warns once and
        /// continues without one.
        #[arg(
            long = "gpu-availability",
            visible_alias = "gpu-mode",
            default_value = "detect",
            value_enum
        )]
        gpu_mode: deacon_core::gpu::GpuMode,
        /// Default for updating the remote user's UID and GID to the local user's one.
        /// `on`/`off` apply when the configuration sets no `updateRemoteUserUID`; `never`
        /// disables the update whatever the configuration says. Linux hosts only.
        #[arg(
            long,
            default_value = "on",
            value_parser = clap::builder::TypedValueParser::try_map(clap::builder::PossibleValuesParser::new(
                deacon_core::user_mapping::UpdateRemoteUserUidDefault::VALUES
            ), |v| v.parse::<deacon_core::user_mapping::UpdateRemoteUserUidDefault>())
        )]
        update_remote_user_uid_default: deacon_core::user_mapping::UpdateRemoteUserUidDefault,

        // Port handling
        /// Emit machine-readable port events to stdout with PORT_EVENT prefix
        #[arg(long)]
        ports_events: bool,
        /// Forward port(s) from container to host (can be repeated)
        /// Format: PORT or HOST_PORT:CONTAINER_PORT
        #[arg(long = "forward-port")]
        forward_ports: Vec<String>,
        /// Start a detached, user-space port forwarder for the container.
        ///
        /// Dynamically forwards container TCP ports to loopback host ports
        /// (reaching even 127.0.0.1-bound servers that `-p` cannot), returns
        /// control to the shell, and tears down on `down`. Unix-only in v1.
        #[arg(long)]
        auto_forward: bool,

        // Lifecycle
        /// Automatically shut down when process exits
        #[arg(long)]
        shutdown: bool,
        /// Custom container name (overrides generated name)
        #[arg(long)]
        container_name: Option<String>,

        // Host requirements
        /// Suppress the advisory warning when hostRequirements are not met.
        /// hostRequirements are advisory per the containers.dev spec: deacon
        /// always proceeds and only warns; this flag downgrades that warning to
        /// a debug log.
        #[arg(long)]
        ignore_host_requirements: bool,

        /// Enable host-CA injection into the dev container (016).
        ///
        /// Omit the value for auto-discovery of corporate root CAs from the host
        /// trust store; provide an absolute PEM path to inject that bundle
        /// verbatim. Machine-owner controlled — never read from the workspace.
        #[arg(long, num_args = 0..=1, default_missing_value = "auto", value_name = "PATH")]
        inject_host_ca: Option<String>,

        // Compose
        /// Environment file(s) to pass to docker compose (can be repeated)
        #[arg(long)]
        env_file: Vec<PathBuf>,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Build development container image
    Build {
        /// Build without cache
        #[arg(long)]
        no_cache: bool,
        /// Target platform for build (e.g. linux/amd64)
        #[arg(long)]
        platform: Option<String>,
        /// Build argument in key=value format
        #[arg(long)]
        build_arg: Vec<String>,
        /// Force rebuild even if cache is valid
        #[arg(long)]
        force: bool,
        /// Output format. `json` (the default) prints one result document,
        /// `{"outcome":"success","imageName":[…]}`, as the reference CLI always
        /// does; `text` prints a human-readable summary instead.
        #[arg(long, value_enum, default_value = "json")]
        output_format: OutputFormat,
        /// Cache source images (external cache sources like registry://<ref>)
        #[arg(long)]
        cache_from: Vec<String>,
        /// Cache destination (external cache destinations like registry://<ref>)
        #[arg(long)]
        cache_to: Vec<String>,
        /// BuildKit usage control (auto respects DOCKER_BUILDKIT, never disables)
        #[arg(long, value_enum)]
        buildkit: Option<BuildKitOption>,
        /// Secret to expose to the build (format: id=secretname[,src=path])
        #[arg(long)]
        secret: Vec<String>,
        /// Build secret (format: id=<id>[,src=<path>|env=<var>], requires BuildKit)
        #[arg(long)]
        build_secret: Vec<String>,
        /// SSH agent socket or keys to expose to the build
        #[arg(long)]
        ssh: Vec<String>,
        /// Run vulnerability scan on built image
        #[arg(long)]
        scan_image: bool,
        /// Fail build if vulnerability scan returns non-zero exit code
        #[arg(long, requires = "scan_image")]
        fail_on_scan: bool,
        /// Additional features to install (JSON map of id -> value/options)
        #[arg(long)]
        additional_features: Option<String>,
        /// CLI features take precedence over config features on conflicts
        #[arg(long)]
        prefer_cli_features: bool,
        /// Override feature installation order (comma-separated list of IDs)
        #[arg(long)]
        feature_install_order: Option<String>,
        /// Suppress the advisory warning when hostRequirements are not met.
        /// hostRequirements are advisory per the containers.dev spec: deacon
        /// always proceeds and only warns; this flag downgrades that warning to
        /// a debug log.
        #[arg(long)]
        ignore_host_requirements: bool,
        /// Enable host-CA injection into the generated feature-layering
        /// Dockerfile (016). Omit the value for auto-discovery; provide an
        /// absolute PEM path to inject that bundle verbatim. Machine-owner
        /// controlled — never read from the workspace.
        #[arg(long, num_args = 0..=1, default_missing_value = "auto", value_name = "PATH")]
        inject_host_ca: Option<String>,
        /// Environment file(s) to pass to docker compose (can be repeated)
        #[arg(long)]
        env_file: Vec<PathBuf>,
        /// Image name(s) to apply as tags (can be repeated)
        #[arg(long = "image-name")]
        image_names: Vec<String>,
        /// Metadata label to apply to the image in key=value format (can be repeated)
        #[arg(long)]
        label: Vec<String>,
        /// Push image to registry after build (requires BuildKit). Takes an
        /// optional value: `--push true` or `--push false`
        #[arg(
            long,
            num_args = 0..=1,
            default_value_t = false,
            default_missing_value = "true",
            action = clap::ArgAction::Set,
            value_name = "BOOL"
        )]
        push: bool,
        /// Export image to file or directory (BuildKit format: type=...,dest=...)
        #[arg(long)]
        output: Option<String>,
        /// Ignore --additional-features; resolve only the Features declared in devcontainer.json
        #[arg(long)]
        ignore_additional_features: bool,
        /// Accepted for reference-CLI compatibility; has no effect (hidden testing option)
        #[arg(long, hide = true)]
        skip_feature_auto_mapping: bool,
        /// Disable lockfile generation and verification. Mutually exclusive with --frozen-lockfile.
        #[arg(long)]
        no_lockfile: bool,
        /// Require an up-to-date lockfile; fail if resolution would change it.
        /// Mutually exclusive with --no-lockfile.
        #[arg(long)]
        frozen_lockfile: bool,
        /// Deprecated reference-CLI flag, accepted for compatibility: lockfiles are
        /// written by default. Prints a deprecation warning and has no effect
        /// (hidden, as in the reference).
        #[arg(long, hide = true)]
        experimental_lockfile: bool,
        /// Deprecated reference-CLI alias for `--frozen-lockfile`; prints a
        /// deprecation warning (hidden, as in the reference).
        #[arg(long, hide = true)]
        experimental_frozen_lockfile: bool,
        /// Omit the `# syntax=` directive from the generated Feature Dockerfile,
        /// including one the base Dockerfile declares (hidden, as in the reference)
        #[arg(long, hide = true)]
        omit_syntax_directive: bool,
        /// Do not save customizations from referenced Features as image metadata
        /// (hidden, as in the reference)
        #[arg(long, hide = true)]
        skip_persisting_customizations_from_features: bool,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Execute a command inside a running container.
    ///
    /// Usage examples:
    /// - `deacon exec --container-id <id> -- echo hello`
    /// - `deacon exec --id-label devcontainer.local_folder=/abs/path -- sh -lc 'pwd'`
    ///
    /// Note: At least one of `--container-id`, `--id-label` or `--workspace-folder` must be provided
    /// unless the command is invoked in a context where the target container can be inferred.
    Exec {
        /// User to run the command as inside the container (overrides config `remoteUser`).
        #[arg(long)]
        user: Option<String>,
        /// Disable TTY allocation (force non-interactive mode).
        /// Use this when piping output or in CI where a PTY is not desired.
        #[arg(long)]
        no_tty: bool,
        /// Remote environment variables to set inside the container (KEY=VALUE).
        ///
        /// The legacy `--env` flag is kept as a hidden alias for backward compatibility.
        /// Accepts empty values (e.g. `FOO=`) which will be injected as present with an
        /// empty string value.
        #[arg(long = "remote-env", action = clap::ArgAction::Append, alias = "env")]
        remote_env: Vec<String>,
        /// Working directory inside the container for command execution (overrides default).
        #[arg(short = 'w', long)]
        workdir: Option<String>,
        /// Target container ID directly (highest precedence selection).
        #[arg(long)]
        container_id: Option<String>,
        /// Identify container by labels (KEY=VALUE format, repeatable).
        /// Validated as `<name>=<value>`; multiple labels are combined as AND selectors.
        #[arg(long, action = clap::ArgAction::Append)]
        id_label: Vec<String>,
        /// No-op for `exec` (kept for CLI compatibility with `up`/`build`).
        /// `exec` does not bind-mount the workspace, and per #111 config
        /// discovery + container identity are always anchored to
        /// `--workspace-folder` regardless of this flag.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        mount_workspace_git_root: bool,
        /// Mount the Git worktree common dir for Git operations to work in the container.
        /// `exec` attaches to a container whose mounts are already fixed, so this only
        /// moves the derived working directory with the re-based mount, as `up` mounts it.
        #[arg(long, default_value_t = false, action = clap::ArgAction::SetTrue)]
        mount_git_worktree_common_dir: bool,
        /// Accepted for reference-CLI compatibility; has no effect (hidden testing option)
        #[arg(long, hide = true)]
        skip_feature_auto_mapping: bool,
        /// Target specific service in Docker Compose projects (defaults to the primary service).
        #[arg(long)]
        service: Option<String>,
        /// Environment file(s) to pass to docker compose (can be repeated).
        #[arg(long)]
        env_file: Vec<PathBuf>,
        /// Default user environment probe mode when config omits `userEnvProbe`.
        /// Allowed values: `none`, `loginInteractiveShell`, `interactiveShell`, `loginShell`.
        /// Default: `loginInteractiveShell` (collects shell-initialized environment where possible).
        #[arg(long, value_enum, default_value = "loginInteractiveShell")]
        default_user_env_probe: DefaultUserEnvProbe,
        /// Command and arguments to execute inside the container (positional; required).
        ///
        /// `trailing_var_arg` + `allow_hyphen_values` ensure that flags belonging
        /// to the target command (e.g. `deacon exec node --version`) are passed
        /// through verbatim instead of being parsed as deacon's own options.
        /// This matches the reference devcontainer CLI, where everything after
        /// the command name is opaque.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Read and display configuration
    ReadConfiguration {
        /// Include merged configuration
        #[arg(long)]
        include_merged_configuration: bool,
        /// Include features configuration
        #[arg(long)]
        include_features_configuration: bool,
        /// Target container ID directly
        #[arg(long)]
        container_id: Option<String>,
        /// Identify container by labels (KEY=VALUE format, can be specified multiple times).
        /// Used to locate the container if --container-id is not provided. If neither --container-id nor --id-label is set, one is inferred from --workspace-folder.
        #[arg(long, action = clap::ArgAction::Append)]
        id_label: Vec<String>,
        /// Mount workspace git root (default: true)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        mount_workspace_git_root: bool,
        /// Mount the Git worktree common dir for Git operations to work in the container.
        /// This requires the worktree to be created with relative paths
        /// (`git worktree add --relative-paths`).
        #[arg(long, default_value_t = false, action = clap::ArgAction::SetTrue)]
        mount_git_worktree_common_dir: bool,
        /// Additional features to install (JSON map of id -> value/options)
        #[arg(long)]
        additional_features: Option<String>,
        /// Ignore --additional-features; resolve only the Features declared in devcontainer.json
        #[arg(long)]
        ignore_additional_features: bool,
        /// Accepted for reference-CLI compatibility; has no effect (hidden testing option)
        #[arg(long, hide = true)]
        skip_feature_auto_mapping: bool,
        /// Terminal columns (requires --terminal-rows)
        #[arg(long)]
        terminal_columns: Option<u32>,
        /// Terminal rows (requires --terminal-columns)
        #[arg(long)]
        terminal_rows: Option<u32>,
        /// User data folder (accepted but not used by this subcommand)
        #[arg(long)]
        user_data_folder: Option<PathBuf>,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Configuration management commands
    Config {
        /// Config subcommand
        #[command(subcommand)]
        command: ConfigCommands,
    },

    /// Features commands (consumer-side inspection only)
    ///
    /// Holds `resolve-dependencies`, which reads a configuration and prints its Feature
    /// dependency graph and install order. Feature authoring (`features test`, `info`,
    /// `package`, `publish`, `generate-docs`) is out of scope and not shipped.
    Features {
        /// Features subcommand
        #[command(subcommand)]
        command: FeaturesCommands,
    },

    /// Template management commands
    Templates {
        /// Template subcommand
        #[command(subcommand)]
        command: TemplateCommands,
    },

    /// Regenerate (or refresh) the devcontainer lockfile from the currently
    /// resolved Feature set. Use `--dry-run` to print the lockfile JSON to
    /// stdout instead of writing to disk.
    ///
    /// See the containers.dev spec / reference CLI for the authoritative behavior.
    Upgrade {
        /// Print the generated lockfile JSON to stdout instead of writing it
        /// to disk. Spec §2.
        #[arg(long)]
        dry_run: bool,
        /// Docker CLI path. Default `docker`. Spec §2 surface parity only.
        #[arg(long, default_value = "docker")]
        docker_path: String,
        /// Docker Compose CLI path. Default `docker-compose`. Spec §2 surface parity only.
        #[arg(long, default_value = "docker-compose")]
        docker_compose_path: String,
        /// HIDDEN: pin the version of a specific Feature in `devcontainer.json`
        /// before regenerating the lockfile. Used by Dependabot.
        /// Must be used with `--target-version`.
        #[arg(long, short = 'f', hide = true)]
        feature: Option<String>,
        /// HIDDEN: target version for `--feature`. Must match
        /// `^\d+(\.\d+(\.\d+)?)?$`.
        // `-v` is this flag's short HERE, as in the reference
        // (`upgradeCommand.ts`: `'target-version': { alias: 'v' }`; #986), so
        // `deacon upgrade --feature X -v 2` pins X to 2. Everywhere else `-v` is the
        // global verbosity counter. See `verbose` below for how the two coexist.
        #[arg(long, short = 'v', hide = true)]
        target_version: Option<String>,
        /// Increase log verbosity, repeatable: `--verbose`=info, twice=debug, three
        /// times=trace. On `upgrade` only the long form raises verbosity, because `-v`
        /// is `--target-version` here, as in the reference CLI.
        // This arg shares the global `--verbose`'s id, which stops clap propagating the
        // global (and its `-v` short) into `upgrade`, so `-v` is free for
        // `--target-version`. Because the id is the global's, clap still carries the
        // count up to `Cli::verbose`, and the dispatcher needs no special case. A `-v`
        // given BEFORE `upgrade` is still the global counter (#986).
        #[arg(long = "verbose", id = "verbose", action = clap::ArgAction::Count)]
        verbose: u8,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Convert an already-running container into a DevContainer by applying
    /// configuration + image metadata, executing lifecycle hooks, and emitting
    /// a JSON snapshot of the resulting configuration.
    ///
    /// See the containers.dev spec / reference CLI for the authoritative behavior.
    SetUp {
        /// Target container ID (required). The container must already exist.
        #[arg(long)]
        container_id: String,
        /// Optional path to a devcontainer.json to layer on top of the
        /// container's embedded image metadata.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Skip all lifecycle hooks (onCreate, updateContent, postCreate,
        /// postStart, postAttach) and dotfiles installation.
        #[arg(long)]
        skip_post_create: bool,
        /// Stop after the configured `waitFor` hook (default `updateContent`).
        #[arg(long)]
        skip_non_blocking_commands: bool,
        /// Extra remote env to inject when running hooks (repeatable).
        #[arg(long = "remote-env", action = clap::ArgAction::Append)]
        remote_env: Vec<String>,
        /// Dotfiles git repository URL or `owner/repo` shorthand.
        #[arg(long)]
        dotfiles_repository: Option<String>,
        /// Custom dotfiles install command. When omitted, the installer
        /// auto-detects `install.sh` / `bootstrap` / `setup` / `script/*`.
        #[arg(long)]
        dotfiles_install_command: Option<String>,
        /// Target path inside the container for the dotfiles clone. Defaults
        /// to `~/dotfiles` (`/root/dotfiles` when running as root).
        #[arg(long)]
        dotfiles_target_path: Option<String>,
        /// Include the (substituted) configuration in the JSON result.
        #[arg(long)]
        include_configuration: bool,
        /// Include the (substituted) merged configuration in the JSON result.
        #[arg(long)]
        include_merged_configuration: bool,
        /// Inside-container user data root (default `~/.devcontainer`).
        #[arg(long)]
        container_data_folder: Option<PathBuf>,
        /// Inside-container system data root for root-owned marker files
        /// (default `/var/devcontainer`). Spec §6.
        #[arg(long)]
        container_system_data_folder: Option<PathBuf>,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Run user-defined lifecycle commands
    #[allow(clippy::enum_variant_names)]
    RunUserCommands {
        /// Skip postCreate lifecycle phase
        #[arg(long)]
        skip_post_create: bool,
        /// Skip postAttach lifecycle phase
        #[arg(long)]
        skip_post_attach: bool,
        /// Stop after the lifecycle phase `waitFor` names (default:
        /// updateContentCommand), skipping every phase after it (#604).
        #[arg(long)]
        skip_non_blocking_commands: bool,
        /// Stop after updateContentCommand (prebuild mode)
        #[arg(long)]
        prebuild: bool,
        /// Stop before personalization
        #[arg(long)]
        stop_for_personalization: bool,
        /// Target container ID directly
        #[arg(long)]
        container_id: Option<String>,
        /// Identify container by labels (KEY=VALUE format, can be specified multiple times)
        #[arg(long, action = clap::ArgAction::Append)]
        id_label: Vec<String>,
        /// Remote environment variable for the user commands (format: NAME=value,
        /// repeatable). A `remoteEnv` entry in the configuration for the same name
        /// takes precedence, as in the reference CLI.
        #[arg(long = "remote-env", action = clap::ArgAction::Append)]
        remote_env: Vec<String>,
        /// Mount the workspace using its Git root. Decides the container workspace
        /// folder (the hooks' working directory and `${containerWorkspaceFolder}`)
        /// when it is not read off the container's own workspace mount.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        mount_workspace_git_root: bool,
        /// Mount the Git worktree common dir for Git operations to work in the container.
        /// This requires the worktree to be created with relative paths
        /// (`git worktree add --relative-paths`). Moves the derived container workspace
        /// folder with the re-based mount, as `up` mounts it.
        #[arg(long, default_value_t = false, action = clap::ArgAction::SetTrue)]
        mount_git_worktree_common_dir: bool,
        /// Accepted for reference-CLI compatibility; has no effect (hidden testing option)
        #[arg(long, hide = true)]
        skip_feature_auto_mapping: bool,
        /// Dotfiles git repository URL or `owner/repo` shorthand, installed after
        /// postCreateCommand and before postStartCommand.
        #[arg(long)]
        dotfiles_repository: Option<String>,
        /// Dotfiles install command (a file in the repository). When omitted, the
        /// first of `install.sh`, `install`, `bootstrap.sh`, `bootstrap`,
        /// `script/bootstrap`, `setup.sh`, `setup` and `script/setup` found runs.
        #[arg(long)]
        dotfiles_install_command: Option<String>,
        /// Path to clone the dotfiles repository to (default: `~/dotfiles`).
        #[arg(long)]
        dotfiles_target_path: Option<String>,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    // PR-6a SetUp variant moved earlier in this file with PR-6b dotfiles flags.
    /// Stop and optionally remove development container or compose project
    ///
    /// Acts on the workspace's one devcontainer: the container or Compose project
    /// recorded when `up` ran or, when that record is gone (it lives in the temp
    /// directory), the container deacon labelled for this workspace and
    /// configuration file. `--all` sweeps every container labelled for the
    /// workspace folder instead.
    Down {
        /// Remove containers after stopping them
        #[arg(long)]
        remove: bool,
        /// Include all containers labelled for the workspace folder (stale
        /// containers, other configurations), not only its devcontainer
        #[arg(long)]
        all: bool,
        /// Remove associated anonymous volumes
        #[arg(long)]
        volumes: bool,
        /// Force removal of running containers
        #[arg(long)]
        force: bool,
        /// Timeout in seconds for stopping containers (default: 30)
        #[arg(long)]
        timeout: Option<u32>,
        /// Output format. `json` writes one `{"outcome":...}` document to stdout
        /// on both success and failure. Logs stay on stderr.
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },

    /// Inspect and revoke persisted workspace trust
    ///
    /// Reads and writes `{user_data_folder}/trusted_workspaces.json` (default
    /// `~/.deacon/trusted_workspaces.json`). Does not run host hooks.
    Trust {
        #[command(subcommand)]
        command: TrustCommands,
    },

    /// Read and write machine-owner settings (`{user_data_folder}/settings.json`).
    ///
    /// Never writes into the workspace. Valid keys: `hostCa`, `browser`,
    /// `mergeConfig`, `defaultProfile`, `workspaceTrust`, `strict`. Nested
    /// `profiles.*` editing is deferred; `list` still shows profiles.
    Settings {
        #[command(subcommand)]
        command: SettingsCommands,
    },

    /// Inspect and optionally delete deacon-owned cache, forwarder, and lifecycle state.
    ///
    /// With no delete selector this is a dry run. It does not remove containers,
    /// images, volumes, `settings.json`, or `trusted_workspaces.json`.
    ///
    /// The cache is the directory deacon writes it to: `DEACON_CACHE_DIR` if set,
    /// else `~/.deacon/cache`. `--user-data-folder` does not move the cache; it
    /// scopes forwarder state and lifecycle markers only.
    Clean {
        /// Report only, even when a delete selector is set.
        #[arg(long)]
        dry_run: bool,
        /// Delete the OCI/feature disk cache: `DEACON_CACHE_DIR`, else
        /// `~/.deacon/cache`. Not affected by `--user-data-folder`.
        #[arg(long)]
        cache: bool,
        /// Drop dead forwarder registry rows and stale pid markers.
        #[arg(long)]
        forwarder_state: bool,
        /// Delete lifecycle markers for `--workspace-folder`.
        #[arg(long)]
        lifecycle_markers: bool,
        /// Delete cache and forwarder state. Does not include lifecycle markers.
        #[arg(long)]
        all_machine: bool,
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },

    /// Environment diagnostics and support bundle creation
    ///
    /// Collects system information for troubleshooting and support
    Doctor {
        /// Output in JSON format
        #[arg(long)]
        json: bool,
        /// Create support bundle at specified path
        #[arg(long)]
        bundle: Option<PathBuf>,
    },

    /// Report outdated features (current | wanted | latest)
    ///
    /// Examples:
    ///   deacon outdated --workspace-folder .
    ///       # Human-readable table (default)
    ///   deacon outdated --output json
    ///       # Machine-readable JSON written to stdout (logs to stderr)
    ///   deacon outdated --output json --fail-on-outdated
    ///       # Exit with code 2 when any feature is outdated (CI gating)
    ///
    /// Output contracts: by default a text table is written to stdout; when
    /// `--output json` is specified a compact JSON map is written to stdout and
    /// all logs/diagnostic messages are sent to stderr. This ensures deterministic
    /// machine-readable behavior for CI and tooling.
    Outdated {
        /// Workspace folder to inspect (default: current directory)
        #[arg(long, value_name = "PATH")]
        workspace_folder: Option<PathBuf>,
        /// Output format (text or json).
        ///
        /// `--output-format` is accepted as an alias: that is how the reference
        /// CLI spells this flag, and accepting both lets one argv drive both
        /// CLIs in the differential parity suite (#389). `--output` stays the
        /// documented deacon spelling.
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
        /// Fail CI with exit code 2 when any outdated feature is detected
        #[arg(long)]
        fail_on_outdated: bool,
    },

    /// Internal: the detached port-forwarder process for `up --auto-forward`.
    ///
    /// NOT part of the user-facing surface. `up --auto-forward` re-exec's the
    /// deacon binary with this hidden subcommand to spawn a detached forwarder.
    /// End users MUST NOT invoke it directly; its arguments may change between
    /// releases without notice.
    ///
    /// Note: `--user-data-folder`, `--config`, and `--docker-path` are read
    /// from the global flags (the re-exec passes them on the command line).
    #[command(name = "__forward-daemon", hide = true)]
    ForwardDaemon {
        /// Full id of the container to forward.
        #[arg(long)]
        container_id: String,
        /// Canonical workspace path of the owning devcontainer.
        #[arg(long)]
        workspace: PathBuf,
        /// Declared port spec to forward eagerly (repeatable). Format: PORT,
        /// HOST:CONTAINER, or "service:port" for a compose service.
        #[arg(long = "declared-port")]
        declared_port: Vec<String>,
        /// Emit machine-readable PORT_EVENT lines as ports come and go.
        #[arg(long)]
        ports_events: bool,
        /// Parent-resolved browser program for onAutoForward auto-open
        /// (absent ⇒ OS default opener).
        #[arg(long)]
        browser: Option<String>,
        /// Suppress browser auto-open (parent decided headless/CI/no-TTY).
        #[arg(long)]
        no_auto_open: bool,
        #[command(flatten)]
        docker_arg_opts: DockerArgOpts,
    },
}

/// `deacon trust` subcommands. Operate on the persisted allowlist only.
#[derive(Debug, Clone, Subcommand)]
pub enum TrustCommands {
    /// List canonical workspace paths persisted as trusted.
    List {
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },
    /// Remove a workspace from the trust store.
    ///
    /// The path is canonicalized before matching. Exit 0 when an entry was
    /// removed; non-zero when the path is absent or the store is corrupt.
    Revoke {
        /// Workspace path to forget. Spelling may differ; the canonical path is matched.
        path: PathBuf,
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },
    /// Report whether host hooks would be allowed for a workspace. No mutation.
    ///
    /// Uses the same policy as `up`: explicit `--trust-workspace*` flags, then
    /// `--workspace-trust`/`DEACON_WORKSPACE_TRUST`, `DEACON_NO_PROMPT`, the
    /// `workspaceTrust` setting, and otherwise `off` (always allowed). Exit 0
    /// when allowed, non-zero when denied. The JSON form names the `mode`.
    Check {
        /// Workspace path (default: current directory).
        path: Option<PathBuf>,
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },
}

/// `deacon settings` subcommands.
#[derive(Subcommand, Debug)]
pub enum SettingsCommands {
    /// List authored settings, profiles, and unknown preserved keys.
    List {
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },
    /// Print one settings key. Exit 1 when it is unset or unknown.
    Get {
        /// Key: `hostCa`, `browser`, `mergeConfig`, `defaultProfile`,
        /// `workspaceTrust` or `strict`.
        key: String,
        /// Output format (text or json).
        #[arg(
            long,
            visible_alias = "output-format",
            value_enum,
            default_value = "text"
        )]
        output: OutputFormat,
    },
    /// Validate and store one settings key.
    Set {
        /// Key: `hostCa`, `browser`, `mergeConfig`, `defaultProfile`,
        /// `workspaceTrust` or `strict`.
        key: String,
        /// Value. `mergeConfig` accepts an absolute path or a JSON array of them;
        /// `strict` accepts `true` or `false`.
        value: String,
    },
    /// Remove one key, or replace the file with `--all --yes`.
    Reset {
        /// Key to remove. Omit when passing `--all`.
        key: Option<String>,
        /// Replace the settings file with an empty document.
        #[arg(long)]
        all: bool,
        /// Required with `--all`.
        #[arg(long)]
        yes: bool,
    },
}

/// Features subcommands
#[derive(Debug, Clone, Subcommand)]
pub enum FeaturesCommands {
    /// Read and resolve dependency graph from a configuration
    ///
    /// Prints a Mermaid flowchart of the Feature dependency graph, then a JSON document
    /// `{"installOrder": [{"id", "options"}, ...]}` on stdout. Reads the lockfile to pin
    /// OCI Features, as installation does, and never writes one. Exits 1 when the
    /// configuration is missing, declares no Features, or has no viable install order.
    ResolveDependencies {},
}

/// Template management subcommands
#[derive(Debug, Clone, Subcommand)]
pub enum TemplateCommands {
    /// Apply template to current project
    ///
    /// Accepts the reference CLI's invocation as well as deacon's own: `--template-id`/`-t`
    /// for the positional TEMPLATE, `--workspace-folder`/`-w` for `--output`, and
    /// `--template-args`/`-a` beside `--option`. Giving both forms of one input is refused.
    ///
    /// File ownership matches the reference CLI: run as root, the applied files, the
    /// template's directories and the target folder get the uid/gid recorded in the
    /// template archive (for the published `devcontainers` templates, 1001:1001), and a
    /// warning on stderr names that owner — a host account with that uid can then edit
    /// `devcontainer.json`, whose `initializeCommand` runs on the host. `--strict` keeps
    /// every file owned by the invoking user. Run as any other user, nothing is chowned.
    #[command(group(
        clap::ArgGroup::new("template_source")
            .required(true)
            .args(["template", "template_id"])
    ))]
    Apply {
        /// Template path (local directory) or registry reference
        template: Option<String>,
        /// Reference to the template: the reference CLI's spelling of the positional
        /// TEMPLATE (a registry reference, or a local template directory)
        #[arg(short = 't', long, value_name = "REF")]
        template_id: Option<String>,
        /// Template option in key=value format
        #[arg(long)]
        option: Vec<String>,
        /// Template options as a JSON object of string values, e.g. '{"imageVariant": "3.20"}'
        ///
        /// The reference CLI's form of `--option`. Both may be given; naming the same option
        /// in both is refused.
        #[arg(short = 'a', long, value_name = "JSON")]
        template_args: Option<String>,
        /// Features to add to the applied `devcontainer.json`, as a JSON array, e.g.
        /// '[{"id": "ghcr.io/devcontainers/features/git:1", "options": {"version": "latest"}}]'
        #[arg(short = 'f', long, value_name = "JSON")]
        features: Option<String>,
        /// Output directory for applied template (default: current directory)
        ///
        /// Same input as the global `--workspace-folder` (`-w`), which is the reference CLI's
        /// spelling; give one of them.
        #[arg(long)]
        output: Option<String>,
        /// Short form of `--workspace-folder`: the target folder to apply the template to
        /// (the reference CLI's `-w`). `DEACON_WORKSPACE_FOLDER` does not set it.
        #[arg(short = 'w', value_name = "PATH", conflicts_with = "output")]
        workspace_folder_short: Option<PathBuf>,
        /// Directory to download and extract a registry template into, instead of the
        /// shared cache. Has no effect on a local template directory.
        #[arg(long, value_name = "PATH")]
        tmp_dir: Option<PathBuf>,
        /// Force overwrite existing files
        #[arg(long)]
        force: bool,
        /// Dry run mode - preview operations without making changes
        #[arg(long)]
        dry_run: bool,
        /// Paths inside the template to skip, as a JSON array.
        ///
        /// Same shape as the reference CLI: `[".github/*", "file.ts"]`. A
        /// trailing `/*` omits a directory; any other entry is an exact path.
        #[arg(long, value_name = "JSON")]
        omit_paths: Option<String>,
    },
    /// Pull templates from registry
    Pull {
        /// Registry reference (registry/namespace/name:version)
        registry_ref: String,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },
}

/// Configuration management subcommands
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommands {
    /// Apply variable substitution to configuration and preview results
    Substitute {
        /// Preview substitution without applying changes (dry-run mode)
        #[arg(long)]
        dry_run: bool,
        /// Use strict substitution mode (fail on unresolved variables)
        #[arg(long)]
        strict_substitution: bool,
        /// Maximum recursion depth for nested variable substitution
        #[arg(long, default_value = "5")]
        max_depth: usize,
        /// Enable multi-pass nested variable resolution
        #[arg(long = "nested", default_value_t = true, action = clap::ArgAction::Set)]
        nested: bool,
        /// Output format (text or json)
        #[arg(long, value_enum, default_value = "json")]
        output_format: OutputFormat,
    },
}

/// Marker appended to the one-line summary of every command in
/// [`DEACON_ONLY_COMMANDS`], so `deacon --help` shows which commands are deacon's own.
pub const DEACON_ONLY_MARKER: &str = "[deacon]";

/// Commands the pinned reference CLI (`@devcontainers/cli`, version in
/// `parity/oracle.json`) does not have, as space-separated paths from the root.
///
/// This is the single source for the `[deacon]` markers in `--help`, the sentence in
/// `docs/CLI_REFERENCE.md`'s extension-limitations section, and the README / DIFFERENTIATORS
/// catalog that cites it. A subcommand of a shared command is listed only when the
/// subcommand itself is deacon-only (`templates pull`); the children of a deacon-only group
/// (`config substitute`, `trust list`, …) inherit it from their parent and are not listed.
///
/// Verified against the yargs registrations in the reference's
/// `dist/spec-node/devContainersSpecCLI.js`: `up`, `set-up`, `build`, `run-user-commands`,
/// `read-configuration`, `outdated`, `upgrade`, `exec`, `features {…}` and
/// `templates {apply, publish, metadata, generate-docs}`. Nothing else.
pub const DEACON_ONLY_COMMANDS: &[&str] = &[
    "config",
    "templates pull",
    "down",
    "trust",
    "settings",
    "clean",
    "doctor",
];

/// One-sentence legend printed after the top-level help.
pub const DEACON_ONLY_LEGEND: &str =
    "[deacon] marks commands the reference Dev Containers CLI (@devcontainers/cli) does not have.";

mod reference_spellings;
use reference_spellings::ReferenceSpellings;

/// The exit code of a command-line usage error: the reference's (a yargs failure exits 1),
/// not clap's 2 (#983).
pub const USAGE_ERROR_EXIT_CODE: i32 = 1;

/// Builder extension applied from `Cli`'s `#[command(...)]` attribute, so the markers are
/// present on every `Cli::command()` — the one parsing uses, the one `--help` renders, and
/// the one `docs/CLI_REFERENCE.md` is generated from.
trait MarkDeaconOnly {
    fn mark_deacon_only(self) -> Self;
}

impl MarkDeaconOnly for clap::Command {
    fn mark_deacon_only(self) -> Self {
        let mut cmd = self;
        for path in DEACON_ONLY_COMMANDS {
            let segments: Vec<&str> = path.split(' ').collect();
            cmd = mark_command_path(cmd, &segments);
        }
        cmd.after_help(DEACON_ONLY_LEGEND)
    }
}

/// Append [`DEACON_ONLY_MARKER`] to the `about` of the command at `path`. A path that does
/// not resolve is left alone here (never a panic at startup); the unit test
/// `deacon_only_table_matches_marked_commands` fails on it instead.
fn mark_command_path(mut cmd: clap::Command, path: &[&str]) -> clap::Command {
    let Some((first, rest)) = path.split_first() else {
        return cmd;
    };
    // Edit in place rather than `Command::mut_subcommand`, which re-appends the child and so
    // reorders `get_subcommands()` (and with it `docs/CLI_REFERENCE.md`).
    if let Some(sub) = cmd.find_subcommand_mut(first) {
        let taken = std::mem::take(sub);
        *sub = if rest.is_empty() {
            let about = match taken.get_about() {
                Some(about) => format!("{about} {DEACON_ONLY_MARKER}"),
                None => DEACON_ONLY_MARKER.to_string(),
            };
            taken.about(about)
        } else {
            mark_command_path(taken, rest)
        };
    }
    cmd
}

#[derive(Parser, Debug)]
#[command(
    name = env!("CARGO_PKG_NAME"),
    version,
    about = "Development container CLI",
    long_about = "Development container CLI\n\nImplements the Development Containers specification for creating and managing development environments.",
    color = clap::ColorChoice::Auto,
    mark_deacon_only(),
    reference_spellings()
)]
pub struct Cli {
    /// Log format (text or json, defaults to text, can be set via DEACON_LOG_FORMAT env var)
    #[arg(long, global = true, value_enum, env = "DEACON_LOG_FORMAT")]
    pub log_format: Option<LogFormat>,

    /// Log level (baseline verbosity). Shifted by repeated `-v`/`-q`.
    /// Also settable via the `DEACON_LOG_LEVEL` environment variable.
    #[arg(
        long,
        global = true,
        value_enum,
        default_value = "warn",
        env = "DEACON_LOG_LEVEL"
    )]
    pub log_level: LogLevel,

    /// Increase log verbosity, repeatable: `-v`=info, `-vv`=debug, `-vvv`=trace.
    ///
    /// Convenience shortcut that raises `--log-level` one step per `-v`. An
    /// explicit `DEACON_LOG`/`RUST_LOG` still takes precedence over this. On
    /// `upgrade`, `-v` is `--target-version` (as in the reference CLI); use
    /// `--verbose` there, or put `-v` before the subcommand.
    // `upgrade` re-declares `--verbose` under this id so that this global's `-v`
    // is not propagated into it (#986); see `Commands::Upgrade::verbose`.
    #[arg(short = 'v', long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Decrease log verbosity, repeatable: `-q`=error (silences warnings).
    ///
    /// Convenience shortcut that lowers `--log-level` one step per `-q`.
    #[arg(short = 'q', long, global = true, action = clap::ArgAction::Count)]
    pub quiet: u8,

    /// Workspace folder path.
    ///
    /// Defaults to the current directory when omitted (#610, #615). On
    /// `read-configuration` the default applies only when no other selector is
    /// given: `--config` alone anchors the workspace at the config file's directory,
    /// and `--container-id` / `--id-label` alone read the container's own metadata.
    ///
    /// Also settable via the `DEACON_WORKSPACE_FOLDER` environment variable.
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        env = "DEACON_WORKSPACE_FOLDER"
    )]
    pub workspace_folder: Option<PathBuf>,

    /// Configuration file path.
    /// Also settable via the `DEACON_CONFIG` environment variable.
    #[arg(long, global = true, value_name = "PATH", env = "DEACON_CONFIG")]
    pub config: Option<PathBuf>,

    /// Replace the discovered/base configuration with this file.
    ///
    /// The file is resolved through its own `extends` chain and becomes the base
    /// config instead of the discovered `devcontainer.json` (reference parity,
    /// #285). Any `mergeConfig` layers and `--merge-config` fragments still
    /// overlay on top. To ADD a fragment onto the base instead of replacing it,
    /// use `--merge-config`.
    ///
    /// Also settable via the `DEACON_OVERRIDE_CONFIG` environment variable
    /// (the flag takes precedence over the env var).
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        env = "DEACON_OVERRIDE_CONFIG"
    )]
    pub override_config: Option<PathBuf>,

    /// Deep-overlay this configuration fragment onto the base config.
    ///
    /// Repeatable; later `--merge-config` flags win on conflicting keys. This is
    /// the highest-precedence merge layer, above the settings/profile
    /// `mergeConfig` fragments. Unlike `--override-config` (which replaces the
    /// base), a merge fragment is layered on top. A single path is also settable
    /// via `DEACON_MERGE_CONFIG` (any `--merge-config` flag overrides the env var).
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        action = clap::ArgAction::Append,
        env = "DEACON_MERGE_CONFIG"
    )]
    pub merge_config: Vec<PathBuf>,

    /// Select a named profile from `settings.json` for this run.
    ///
    /// Honored by `up`, `read-configuration`, `build`, and `outdated` (the
    /// commands that resolve configuration). The selected profile's `mergeConfig`
    /// fragment(s) deep-overlay onto the resolved configuration and its scalar
    /// overrides (`browser`/`hostCa`) apply for the run. Selection precedence:
    /// `--profile` > `DEACON_PROFILE` > `defaultProfile` > none.
    ///
    /// Also settable via the `DEACON_PROFILE` environment variable (the flag
    /// takes precedence over the env var).
    #[arg(long, global = true, value_name = "NAME", env = "DEACON_PROFILE")]
    pub profile: Option<String>,

    /// Secrets file path (KEY=VALUE format, can be specified multiple times).
    /// Also settable via the `DEACON_SECRETS_FILE` environment variable (which
    /// supplies a single file; use repeated `--secrets-file` flags for several).
    #[arg(long, global = true, value_name = "PATH", env = "DEACON_SECRETS_FILE")]
    pub secrets_file: Vec<PathBuf>,

    /// Disable secret redaction in output (debugging only - WARNING: may expose secrets).
    /// Also settable via the `DEACON_NO_REDACT` environment variable.
    #[arg(long, global = true, env = "DEACON_NO_REDACT")]
    pub no_redact: bool,

    /// Progress format (json|none|auto). Auto is silent unless --progress-file is set.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub progress: ProgressFormat,

    /// Progress file path (for JSON output when using --progress auto or json)
    #[arg(long, global = true, value_name = "PATH")]
    pub progress_file: Option<PathBuf>,

    /// Enable specific plugins

    #[arg(long, global = true, value_name = "NAME")]
    pub plugin: Vec<String>,

    /// Container runtime to use (docker or podman; can be set via DEACON_CONTAINER_RUNTIME env var)
    #[arg(long, global = true, value_enum, env = "DEACON_CONTAINER_RUNTIME")]
    pub runtime: Option<RuntimeOption>,

    /// Path to docker executable. A relative path is resolved against the
    /// current directory, not the workspace folder; a bare name is looked up on PATH.
    /// Also settable via the `DEACON_DOCKER_PATH` environment variable.
    #[arg(
        long,
        global = true,
        default_value = "docker",
        env = "DEACON_DOCKER_PATH"
    )]
    pub docker_path: String,

    /// Path to docker-compose executable, used when `<docker> compose` is unavailable.
    /// A relative path is resolved against the current directory, not the workspace
    /// folder; a bare name is looked up on PATH.
    /// Also settable via the `DEACON_DOCKER_COMPOSE_PATH` environment variable.
    #[arg(
        long,
        global = true,
        default_value = "docker-compose",
        env = "DEACON_DOCKER_COMPOSE_PATH"
    )]
    pub docker_compose_path: String,

    /// `--docker-arg` given BEFORE the subcommand. Hidden: the documented place is
    /// after it, where each subcommand that honors the flag declares it
    /// ([`DockerArgOpts`]). See [`DockerArgOpts`] for why this is not `global`.
    #[arg(long = "docker-arg", value_name = "VALUE", hide = true)]
    pub docker_arg: Vec<String>,

    /// Container-side data folder for user state inside the container
    #[arg(long, global = true)]
    pub container_data_folder: Option<PathBuf>,

    /// Container-side system data folder inside the container
    #[arg(long, global = true)]
    pub container_system_data_folder: Option<PathBuf>,

    /// Host-side user data folder for persistent user state
    #[arg(long, global = true)]
    pub user_data_folder: Option<PathBuf>,

    /// Container-side session data folder for temporary session state
    #[arg(long, global = true)]
    pub container_session_data_folder: Option<PathBuf>,

    /// Force PTY (pseudo-terminal) allocation for lifecycle exec commands when using JSON log format.
    ///
    /// This flag only takes effect when --log-format json is active. It allows interactive
    /// commands in lifecycle hooks (onCreate, postCreate, etc.) to behave correctly while
    /// maintaining structured JSON logs on stderr and machine-readable output on stdout.
    ///
    /// Precedence: CLI flag > DEACON_FORCE_TTY_IF_JSON environment variable > default (no PTY).
    ///
    /// Environment variable: DEACON_FORCE_TTY_IF_JSON
    /// - Truthy values (case-insensitive): true, 1, yes
    /// - Falsey values or unset: false, 0, no, or absent
    ///
    /// When disabled (default), lifecycle commands run without PTY allocation. This is suitable
    /// for non-interactive scripts and automated environments.
    ///
    /// Parsing: the documented case-insensitive truthy/falsey vocabulary
    /// (`true`/`yes`/`on`/`1` vs `false`/`no`/`off`/`0`) is honored for BOTH the env var and
    /// an explicit `--force-tty-if-json=<value>` via clap's `BoolishValueParser` — clap's
    /// default `bool` parser accepts only exact lowercase `true`/`false`, which contradicted
    /// this flag's documented contract (e.g. `DEACON_FORCE_TTY_IF_JSON=False` was rejected).
    /// A bare `--force-tty-if-json` (no value) means `true` (`default_missing_value`);
    /// `require_equals` keeps the bare switch from greedily consuming a following subcommand.
    #[arg(
        long,
        global = true,
        env = "DEACON_FORCE_TTY_IF_JSON",
        value_parser = clap::builder::BoolishValueParser::new(),
        num_args = 0..=1,
        require_equals = true,
        default_value_t = false,
        default_missing_value = "true",
    )]
    pub force_tty_if_json: bool,

    /// Default user env probe mode (none|loginInteractiveShell|interactiveShell|loginShell).
    /// Also settable via the `DEACON_DEFAULT_USER_ENV_PROBE` environment variable.
    #[arg(
        long,
        global = true,
        value_enum,
        default_value = "loginInteractiveShell",
        env = "DEACON_DEFAULT_USER_ENV_PROBE"
    )]
    pub default_user_env_probe: DefaultUserEnvProbe,

    /// Workspace-trust gate for the host-side `initializeCommand`: `off`,
    /// `allowlist` or `deny`.
    ///
    /// **Off by default**: `initializeCommand` runs on this machine, as it
    /// does in the reference CLI. `allowlist` runs it only for workspaces in
    /// `{user_data_folder}/trusted_workspaces.json` (add one with
    /// --trust-workspace-persist); `deny` never runs it. Below this flag and
    /// its env var come `DEACON_NO_PROMPT=1` (`deny`) and the `workspaceTrust`
    /// setting (`deacon settings set workspaceTrust allowlist`).
    /// --trust-workspace and --trust-workspace-persist beat every mode.
    #[arg(
        long,
        global = true,
        env = "DEACON_WORKSPACE_TRUST",
        value_name = "MODE"
    )]
    pub workspace_trust: Option<deacon_core::trust::WorkspaceTrustMode>,

    /// Trust the current workspace for this invocation only.
    ///
    /// Lets the host-side `initializeCommand` (it runs on this machine,
    /// outside any container) run when workspace trust is enabled
    /// (--workspace-trust allowlist or deny). With the gate off, the default,
    /// it has no effect. Dotfiles (`--dotfiles-*`) install inside the
    /// container and are not gated.
    ///
    /// Conflicts with --trust-workspace-persist.
    #[arg(long, global = true, conflicts_with = "trust_workspace_persist")]
    pub trust_workspace: bool,

    /// Trust the current workspace for this invocation AND persist it to
    /// `{user_data_folder}/trusted_workspaces.json`. Future invocations
    /// against the same canonicalized workspace path pass the gate in
    /// `allowlist` mode (`deny` never reads the store). Records in every mode.
    ///
    /// The gate covers the host-side `initializeCommand` only; dotfiles
    /// install inside the container and are not gated.
    ///
    /// Conflicts with --trust-workspace.
    #[arg(long, global = true, conflicts_with = "trust_workspace")]
    pub trust_workspace_persist: bool,

    /// Control manifest listing Features to refuse (`disallowedFeatures`) and
    /// warn about (`featureAdvisories`). Either an `http(s)://` URL or a local
    /// file path. Consulted by `up` and `build`.
    ///
    /// **Unset by default, and then nothing is fetched or read.** The reference
    /// CLI hard-codes `https://containers.dev/static/devcontainer-control-manifest.json`
    /// and consults it on every run; deacon does not, because the capability was
    /// declined by the spec (devcontainers/spec#226) and that list is a single
    /// mutable OCI tag with no public source, review or history. Point this at
    /// that URL to reproduce the reference's behavior, or — more usefully — at
    /// your own organization's list.
    #[arg(
        long,
        global = true,
        env = "DEACON_CONTROL_MANIFEST",
        value_name = "URL|PATH"
    )]
    pub control_manifest: Option<String>,

    /// Reject mistakes the reference CLI tolerates (#916).
    ///
    /// **Off by default**: deacon then matches the reference CLI — where the
    /// reference accepts or drops a mistake in `devcontainer.json` or its
    /// inputs, deacon does the same and prints one warning on stderr. With
    /// `--strict` each such warning is an error and the run exits non-zero.
    /// `--strict` also stops `templates apply`, run as root, from giving the applied
    /// files the uid/gid recorded in the template archive (#969): they stay the
    /// invoking user's.
    /// `--strict` also masks declared secrets in the result document on stdout
    /// (`up`, `build`, `read-configuration`), which by default carries them
    /// unmasked as the reference's does; logs on stderr are masked in both modes
    /// (#1009).
    /// `--strict` also refuses a deprecated GitHub Releases Feature id
    /// (`owner/repo/feature[@tag]`), which by default is downloaded from the
    /// repository's releases as the reference does, with a warning: its tarball
    /// has no digest and cannot be pinned (#1012).
    /// `--strict` also refuses to send Basic registry credentials to a
    /// plain-`http://` token realm named by an HTTPS registry; by default they
    /// are sent there, as the reference sends them (#1087).
    /// Below this flag and its env var comes the `strict` setting
    /// (`deacon settings set strict true`). Machine-owner controlled: nothing
    /// in the workspace can turn it on or off. Accepts `true`/`false`,
    /// `1`/`0`, `yes`/`no`, `on`/`off` from the environment.
    #[arg(
        long,
        global = true,
        env = "DEACON_STRICT",
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    pub strict: bool,

    /// Restrict OCI bearer authentication realms, registry credential forwarding,
    /// and token redirects: a registry's credentials go only to its own origin, a
    /// token service on another host is refused unless its mapping is trusted, and
    /// token requests do not follow redirects. Matches the reference CLI's flag.
    #[arg(long, global = true)]
    pub oci_auth_hardening: bool,

    /// Allow an OCI registry to use a cross-origin HTTPS authentication host.
    /// Format: <registry-host>=<auth-host>. May be repeated. Requires
    /// --oci-auth-hardening (Docker Hub and GitLab mappings are trusted by default).
    #[arg(long, global = true, value_name = "REGISTRY_HOST=AUTH_HOST")]
    pub allow_cross_origin_auth_host: Vec<String>,

    /// Terminal columns for output formatting (requires --terminal-rows)
    #[arg(long, global = true, requires = "terminal_rows")]
    pub terminal_columns: Option<u32>,

    /// Terminal rows for output formatting (requires --terminal-columns)
    #[arg(long, global = true, requires = "terminal_columns")]
    pub terminal_rows: Option<u32>,

    /// Subcommand to execute
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Whether `--workspace-folder` was typed on the command line, as opposed to read from
    /// `DEACON_WORKSPACE_FOLDER`. Set by [`Cli::parse_with_sources`]; `templates apply`
    /// reads only a typed value, because the variable never redirected it (#899).
    #[arg(skip)]
    pub workspace_folder_from_command_line: bool,

    /// `Some(value)` when `--strict` was typed or `DEACON_STRICT` was set (so an
    /// explicit `DEACON_STRICT=false` can override a `"strict": true` setting);
    /// `None` when neither was given. Set by [`Cli::parse_with_sources`]; read
    /// it through [`Cli::strictness`].
    #[arg(skip)]
    pub strict_explicit: Option<bool>,
}

/// Warn that `--skip-feature-auto-mapping` did nothing, whenever it was passed.
///
/// The flag is accepted only for command-line compatibility with the reference CLI.
/// Measured at the pinned 0.87.0 oracle, the reference's flag of the same name is
/// INERT: it is parsed, threaded into the internal options object, and never read.
/// `generateFeaturesConfig` calls `processFeatureIdentifier` with five of its six
/// arguments, omitting exactly the one that would gate the deprecated-id auto-mapping,
/// so `getBackwardCompatibleFeatureId` runs unconditionally — a run with and without
/// the flag produced identical output, deprecation warnings included.
///
/// deacon's flag used to mean "drop `--additional-features`", an invention with no
/// reference counterpart (#498). That behavior now lives on
/// `--ignore-additional-features`, which says what it does. Per the fail-fast
/// principle, an inert flag must still be audible rather than silently swallowed.
fn warn_if_skip_feature_auto_mapping(enabled: bool) {
    if enabled {
        tracing::warn!(
            "--skip-feature-auto-mapping has no effect: deprecated Feature id auto-mapping is \
             applied unconditionally, matching the reference CLI. To resolve only the Features \
             declared in devcontainer.json, use --ignore-additional-features."
        );
    }
}

/// Fold the reference CLI's deprecated lockfile flags into deacon's pair and
/// check every combination the reference rejects (#894).
///
/// The reference accepts `--experimental-lockfile` (a no-op: lockfiles are on by
/// default) and `--experimental-frozen-lockfile` (an alias for
/// `--frozen-lockfile`) on `up` and `build`, warns about each on stderr with the
/// wording below, and refuses either beside `--no-lockfile`. Returns the
/// effective `frozen_lockfile`.
fn resolve_lockfile_flags(
    no_lockfile: bool,
    frozen_lockfile: bool,
    experimental_lockfile: bool,
    experimental_frozen_lockfile: bool,
) -> Result<bool> {
    if no_lockfile && frozen_lockfile {
        anyhow::bail!("--no-lockfile and --frozen-lockfile are mutually exclusive.");
    }
    if no_lockfile && experimental_frozen_lockfile {
        anyhow::bail!("--no-lockfile and --experimental-frozen-lockfile are mutually exclusive.");
    }
    if no_lockfile && experimental_lockfile {
        anyhow::bail!("--no-lockfile and --experimental-lockfile are mutually exclusive.");
    }
    if experimental_lockfile {
        deacon_core::io::write_stderr_line(
            "Warning: --experimental-lockfile is deprecated. Lockfiles are now enabled by default.",
        );
    }
    if experimental_frozen_lockfile {
        deacon_core::io::write_stderr_line(
            "Warning: --experimental-frozen-lockfile is deprecated. Use --frozen-lockfile instead.",
        );
    }
    Ok(frozen_lockfile || experimental_frozen_lockfile)
}

/// Resolve the host-CA activation decision at the CLI tier (016, T013/T045).
///
/// Precedence: `--inject-host-ca` flag > `DEACON_INJECT_HOST_CA` env >
/// `{user_data_folder}/settings.json` > Off.
///
/// **FR-015 trust boundary**: every input here is a machine-owner source —
/// the CLI flag, the process environment, and the user-data settings file.
/// **No workspace-resident value (devcontainer.json, anything under the
/// workspace) is ever passed to this resolver.** Adding such a path would be a
/// security regression (see SECURITY.md), so keep the three arguments below the
/// only sources.
fn resolve_host_ca_activation_cli(
    flag: Option<String>,
    effective_host_ca: Option<&str>,
) -> deacon_core::host_ca::HostCaActivation {
    use deacon_core::host_ca::{DEACON_INJECT_HOST_CA, resolve_host_ca_activation};
    use deacon_core::settings::Settings;

    // `effective_host_ca` is the profile-resolved (profile-else-root) settings
    // value; the flag/env still win above it (FR-013).
    let env = std::env::var(DEACON_INJECT_HOST_CA).ok();
    let settings = Settings {
        host_ca: effective_host_ca.map(String::from),
        ..Default::default()
    };
    resolve_host_ca_activation(flag.as_deref(), env.as_deref(), &settings)
}

/// One JSON failure document on stdout. Logs stay on stderr via the returned error.
fn print_automation_json_error(err: &anyhow::Error) {
    let causes: Vec<String> = err.chain().skip(1).map(|cause| cause.to_string()).collect();
    let message = err.to_string();
    let description = if causes.is_empty() {
        message.clone()
    } else {
        causes.join(": ")
    };
    let body = serde_json::json!({
        "outcome": "error",
        "message": message,
        "description": description,
    });
    if let Ok(json) = serde_json::to_string(&body) {
        // The caller is already returning `err`; a closed stdout must not
        // replace it with a panic (#825).
        if let Err(write_err) = write_stdout_document(&json) {
            tracing::warn!(error = %write_err, "could not write the JSON failure document to stdout");
        }
    }
}

/// Emit one failure document when `json` is set, then return `err`.
fn fail_if_json(json: bool, err: anyhow::Error) -> Result<()> {
    if json {
        print_automation_json_error(&err);
    }
    Err(err)
}

impl Cli {
    /// Resolve [`deacon_core::strict::Strictness`] for this invocation (#916).
    ///
    /// Precedence: `--strict` > `DEACON_STRICT` > the `strict` key in
    /// `{user_data_folder}/settings.json` > [`Strictness::Reference`]. Every
    /// source is machine-owner controlled; the workspace is never read. A
    /// settings file that cannot be parsed is an error, so a typo cannot
    /// silently leave strict mode off.
    ///
    /// [`Strictness::Reference`]: deacon_core::strict::Strictness::Reference
    pub fn strictness(&self) -> Result<deacon_core::strict::Strictness> {
        // A `Cli` built by plain `Cli::parse` has no recorded source; a set
        // flag still counts as explicit there.
        let explicit = self.strict_explicit.or(self.strict.then_some(true));
        Ok(deacon_core::strict::resolve_strictness(
            explicit,
            self.user_data_folder.as_deref(),
        )?)
    }

    /// Parse the process arguments, recording where `--workspace-folder` came from.
    ///
    /// Same parse and the same usage errors as `Cli::parse()`; the derive alone cannot say
    /// whether a value was typed or taken from its environment variable.
    pub fn parse_with_sources() -> Self {
        match Self::try_parse_with_sources(std::env::args_os()) {
            Ok(cli) => cli,
            // A usage error exits 1, as a yargs one does in the reference (#983); `--help`
            // and `--version` keep clap's exit 0.
            Err(err) if err.use_stderr() => {
                // Nowhere is left to report a failed write of the usage error itself.
                let _ = err.print();
                std::process::exit(USAGE_ERROR_EXIT_CODE);
            }
            Err(err) => err.exit(),
        }
    }

    /// [`Cli::parse_with_sources`] over an explicit argument list.
    pub fn try_parse_with_sources<I, T>(args: I) -> std::result::Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        use clap::{CommandFactory, FromArgMatches};
        let mut command = Self::command();
        // The reference's yargs spellings of a boolean (`--push true`, `--push=false`)
        // become the one clap parses (#983); the camelCase names are aliases
        // on the command itself.
        command.build();
        let args = reference_spellings::normalize_args(
            &command,
            args.into_iter().map(Into::into).collect(),
        );
        let matches = command.try_get_matches_from_mut(args)?;
        let mut cli = Self::from_arg_matches(&matches).map_err(|e| e.format(&mut command))?;
        cli.workspace_folder_from_command_line = matches.value_source("workspace_folder")
            == Some(clap::parser::ValueSource::CommandLine);
        cli.strict_explicit = matches!(
            matches.value_source("strict"),
            Some(clap::parser::ValueSource::CommandLine | clap::parser::ValueSource::EnvVariable)
        )
        .then_some(cli.strict);
        // `templates apply` reads a typed `--workspace-folder` as its target folder, the
        // input `--output` and `-w` also name. clap's own `conflicts_with` cannot see a
        // GLOBAL argument from inside the subcommand, so the conflict is raised here — as a
        // usage error, exactly like the `--output`/`-w` one clap raises itself.
        if cli.workspace_folder_from_command_line {
            if let Some(Commands::Templates {
                command:
                    TemplateCommands::Apply {
                        output,
                        workspace_folder_short,
                        ..
                    },
            }) = &cli.command
            {
                let other = if output.is_some() {
                    Some("--output <OUTPUT>")
                } else if workspace_folder_short.is_some() {
                    Some("-w <PATH>")
                } else {
                    None
                };
                if let Some(other) = other {
                    return Err(command.error(
                        clap::error::ErrorKind::ArgumentConflict,
                        format!(
                            "the argument '--workspace-folder <PATH>' cannot be used with \
                             '{other}' on `templates apply`: both name the target folder"
                        ),
                    ));
                }
            }
        }
        // `set-up` takes no `--secrets-file` (#1010). The reference declares it on `up`
        // and `run-user-commands` only (`devContainersSpecCLI.ts`), and its strict
        // parser refuses it on `set-up` with `Unknown arguments: secrets-file`, exit 1;
        // deacon's flag is global, so clap accepts it there and `set-up` used to drop
        // it. Refused only when TYPED: `DEACON_SECRETS_FILE` is deacon's own variable,
        // exported for the commands that do read it, and has no reference counterpart.
        if matches!(cli.command, Some(Commands::SetUp { .. }))
            && matches.value_source("secrets_file") == Some(clap::parser::ValueSource::CommandLine)
        {
            return Err(command.error(
                clap::error::ErrorKind::UnknownArgument,
                "unexpected argument '--secrets-file' found: `set-up` takes no secrets file \
                 (use it with up, run-user-commands, build, exec or read-configuration)",
            ));
        }
        Ok(cli)
    }

    fn normalized_terminal_dimensions(&self) -> Result<Option<TerminalDimensions>> {
        TerminalDimensions::new(self.terminal_columns, self.terminal_rows)
    }

    /// Validate CLI arguments after parsing
    ///
    /// Performs additional validation beyond what clap provides automatically.
    /// Currently validates that terminal dimensions (if provided) are positive integers.
    ///
    /// # Errors
    ///
    /// Returns an error if terminal dimensions are zero or if any other validation fails.
    ///
    /// # Examples
    ///
    /// ```
    /// use clap::Parser;
    /// let cli = deacon::cli::Cli::parse_from(&["deacon"]);
    /// assert!(cli.validate().is_ok());
    /// ```
    /// Absolutize every configuration-FILE path the invocation named, every
    /// `--env-file` (#934), and a `--docker-path` / `--docker-compose-path` that is a
    /// path rather than a bare name (#951), against the current directory, before
    /// any subcommand sees it (#847).
    ///
    /// The two program paths are a deliberate difference from the reference, which
    /// resolves them against the workspace folder: see
    /// [`deacon_core::workspace::absolutize_program`].
    ///
    /// A relative `--config` is written relative to where the user ran deacon, and
    /// the reference CLI resolves it there (`path.resolve(process.cwd(), …)`). Kept
    /// relative, everything DERIVED from it — the config directory, a Dockerfile and
    /// build context beside it, a `dockerComposeFile` — stays relative too, and is then
    /// read by a process that runs from somewhere else: `build` runs `docker buildx
    /// build` from the workspace folder, so `--workspace-folder rel --config
    /// rel/.devcontainer/devcontainer.json` handed it a context of
    /// `rel/.devcontainer/.` that no longer existed from there. Resolving once, here,
    /// gives every consumer the absolute form, so a relative path behaves exactly like
    /// its absolute spelling. Lexical, like the workspace path (#665): symlinks the user
    /// named are preserved.
    ///
    /// # Examples
    ///
    /// ```
    /// use clap::Parser;
    /// let mut cli = deacon::cli::Cli::parse_from(["deacon", "--config", "a/devcontainer.json"]);
    /// cli.absolutize_config_paths();
    /// assert!(cli.config.unwrap().is_absolute());
    /// ```
    pub fn absolutize_config_paths(&mut self) {
        use deacon_core::workspace::{absolutize, absolutize_program};
        let absolutize_opt = |p: &mut Option<PathBuf>| {
            if let Some(path) = p.as_mut() {
                *path = absolutize(path);
            }
        };
        // A relative program path used to run a different binary per call: the
        // calls deacon spawns itself resolved it against the cwd, `buildx build`
        // and every `docker compose` call (spawned with `current_dir(workspace)`)
        // against the workspace folder (#951).
        self.docker_path = absolutize_program(&self.docker_path);
        self.docker_compose_path = absolutize_program(&self.docker_compose_path);
        absolutize_opt(&mut self.config);
        absolutize_opt(&mut self.override_config);
        for path in &mut self.merge_config {
            *path = absolutize(path);
        }
        match self.command.as_mut() {
            Some(Commands::SetUp { config, .. }) => absolutize_opt(config),
            Some(Commands::Upgrade {
                docker_path,
                docker_compose_path,
                ..
            }) => {
                *docker_path = absolutize_program(docker_path);
                *docker_compose_path = absolutize_program(docker_compose_path);
            }
            // `--env-file` is handed to `docker compose`, which runs from the
            // workspace folder: a relative path left as typed named a file there
            // instead of the one beside the user (#934). The flag is deacon's own
            // (the reference has none), and every other relative path on the
            // command line is resolved against the current directory.
            Some(
                Commands::Up { env_file, .. }
                | Commands::Build { env_file, .. }
                | Commands::Exec { env_file, .. },
            ) => {
                for path in env_file {
                    *path = absolutize(path);
                }
            }
            _ => {}
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn validate(&self) -> Result<()> {
        self.normalized_terminal_dimensions()?;
        Ok(())
    }

    /// Extract global options into CliContext.
    ///
    /// Returns a new `CliContext` populated with the values from this `Cli` instance
    /// (log and progress settings, workspace/config paths, secrets, and plugin list when enabled).
    ///
    /// # Examples
    ///
    /// ```
    /// use clap::Parser;
    /// // Parse CLI arguments (use just the program name to rely on defaults)
    /// let cli = deacon::cli::Cli::parse_from(&["deacon"]);
    /// let ctx = cli.context();
    /// // Context should be constructed; workspace_folder is optional by default
    /// assert!(ctx.workspace_folder.is_none());
    /// ```
    /// Returns true when the effective log format is JSON.
    ///
    /// `self.log_format` already reflects flag-over-env-over-unset: clap's `env=`
    /// on `--log-format` resolves `DEACON_LOG_FORMAT` into the field, so no manual
    /// env read is needed here.
    pub fn is_json_log_format(&self) -> bool {
        matches!(self.log_format, Some(LogFormat::Json))
    }

    #[allow(dead_code)] // Reserved for future command implementations; see runtime_utils
    pub fn context(&self) -> CliContext {
        CliContext {
            log_format: self.log_format.clone().unwrap_or(LogFormat::Text), // Default to Text if not specified
            log_level: self.log_level.clone(),
            progress_format: self.progress.clone(),
            progress_file: self.progress_file.clone(),
            workspace_folder: self.workspace_folder.clone(),
            config: self.config.clone(),
            override_config: self.override_config.clone(),
            merge_config: self.merge_config.clone(),
            secrets_files: self.secrets_file.clone(),
            no_redact: self.no_redact,

            plugins: self.plugin.clone(),
            runtime: self.runtime.map(|r| r.into()),
        }
    }

    /// Copy `--secrets-file` values into the process redaction registry.
    ///
    /// `up` also registers after it loads config. `build`, `exec`, and
    /// `run-user-commands` substitute the same files and can log or stream the
    /// values. Registering here, before the command runs, covers those host
    /// logs. A load failure is left for the command itself so `up`'s JSON
    /// error envelope still owns the report. `--no-redact` skips registration:
    /// the lifecycle stream redacts only what was registered, which is how the
    /// debug escape hatch surfaces values. `read-configuration` does not call
    /// this: it echoes substituted values on stdout by contract.
    fn publish_secrets_for_redaction(&self, registry: &deacon_core::redaction::SecretRegistry) {
        if self.no_redact || self.secrets_file.is_empty() {
            return;
        }
        match deacon_core::secrets::SecretsCollection::load_from_files(&self.secrets_file) {
            Ok(secrets) => secrets.register_into(registry),
            Err(e) => {
                tracing::debug!("secrets file not registered for redaction: {e}");
            }
        }
    }

    /// The error for a `--docker-arg` given BEFORE a subcommand that would drop it.
    ///
    /// The reference declares `--docker-arg` on exactly the commands that declare
    /// `--docker-path` — `up`, `set-up`, `build`, `run-user-commands`,
    /// `read-configuration`, `exec` and `upgrade` — and its strict parser refuses
    /// it anywhere else ("Unknown arguments: docker-arg", measured at 0.92.0 on
    /// `outdated` and `templates apply`). deacon declares it on those seven plus
    /// `down` ([`DockerArgOpts`]), so after any other subcommand clap refuses it.
    /// Before the subcommand it lands on the top-level [`Cli::docker_arg`], which
    /// clap accepts whatever follows — so the refusal for that position is here.
    /// `doctor` is refused: it probes the default runtime and takes no
    /// `--docker-path` either. `upgrade` runs no container CLI at all; it accepts
    /// the flag for the reference's surface, as it accepts `--docker-path`.
    fn docker_arg_refusal(&self) -> Option<String> {
        if self.docker_arg.is_empty() {
            return None;
        }
        let subcommand = match &self.command {
            Some(Commands::Config { .. }) => "config",
            Some(Commands::Templates { .. }) => "templates",
            Some(Commands::Features { .. }) => "features",
            Some(Commands::Trust { .. }) => "trust",
            Some(Commands::Settings { .. }) => "settings",
            Some(Commands::Clean { .. }) => "clean",
            Some(Commands::Doctor { .. }) => "doctor",
            Some(Commands::Outdated { .. }) => "outdated",
            Some(
                Commands::Up { .. }
                | Commands::Build { .. }
                | Commands::Exec { .. }
                | Commands::ReadConfiguration { .. }
                | Commands::Upgrade { .. }
                | Commands::SetUp { .. }
                | Commands::RunUserCommands { .. }
                | Commands::Down { .. }
                | Commands::ForwardDaemon { .. },
            )
            | None => return None,
        };
        Some(format!(
            "--docker-arg is not supported by `deacon {subcommand}`: it runs no Docker CLI \
             invocation that could carry the argument. Use it with up, set-up, build, exec, \
             run-user-commands, read-configuration or down."
        ))
    }

    /// Dispatches the CLI subcommand represented by this `Cli` instance.
    ///
    /// Initializes logging and progress tracking according to the CLI options, then
    /// executes the selected subcommand. Returns `Ok(())` on success or an error
    /// propagated from the invoked command. If no subcommand is provided, a brief
    /// help-like message is printed and `Ok(())` is returned. For the `up`
    /// subcommand, a missing configuration file is reported with the reference's
    /// sentence, `Dev container config (<path>) not found.` (#988).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use tokio::runtime::Runtime;
    /// // Construct `Cli` via your preferred method (e.g., `Cli::parse()` or manual).
    /// // let cli = Cli::parse_from(&["deacon", "build", "--no-cache"]);
    /// // For demonstration, assume `cli` is available:
    /// // let cli = ... ;
    /// // Execute the dispatcher in a tokio runtime:
    /// // Runtime::new().unwrap().block_on(cli.dispatch()).unwrap();
    /// ```
    pub async fn dispatch(mut self) -> Result<()> {
        // Config-file paths are resolved against the cwd ONCE, at ingress (#847).
        self.absolutize_config_paths();

        // `--docker-arg` may sit before the subcommand, as it can in the reference.
        // A subcommand that never forwards it must refuse it there rather than
        // accept and drop it — see `docker_arg_refusal`.
        if let Some(refusal) = self.docker_arg_refusal() {
            anyhow::bail!(refusal);
        }

        // `--oci-auth-hardening` / `--allow-cross-origin-auth-host`, validated before
        // any subcommand runs (the reference refuses them at argument parsing) and
        // installed for every registry client this invocation builds (#894).
        deacon_core::oci::OciAuthPolicy::from_flags(
            self.oci_auth_hardening,
            &self.allow_cross_origin_auth_host,
        )?
        .install_for_invocation()?;

        // Normalize terminal dimensions once for downstream consumers
        let terminal_dimensions = self.normalized_terminal_dimensions()?;

        // Initialize logging based on global options
        let log_format = match self.log_format {
            Some(LogFormat::Text) => Some("text"),
            Some(LogFormat::Json) => Some("json"),
            None => None, // Let logging module check environment variable
        };

        // Resolve the effective baseline level from `--log-level` (default
        // `warn`) shifted by repeated `-v`/`-q`. The default is intentionally
        // quiet: routine INFO chatter is hidden unless the user opts in with
        // `-v`.
        let log_level = resolve_log_level(&self.log_level, self.verbose, self.quiet);

        // Determine if spinner-friendly session: progress auto, no progress_file, stderr is TTY, non-JSON format.
        let stderr_is_tty = std::io::stderr().is_terminal();
        let json_format = self.is_json_log_format();
        let spinner_eligible = self.progress == ProgressFormat::Auto
            && self.progress_file.is_none()
            && stderr_is_tty
            && !json_format;

        // Resolve how `docker build` output is presented, from the same signals:
        // Compact (default TTY), Inherit (`-v` on a TTY → buildx native UI), or
        // Plain (non-TTY / CI / JSON / explicit non-auto `--progress`).
        let build_output_mode = crate::ui::build_render::resolve_build_output_mode(
            self.verbose,
            stderr_is_tty,
            json_format,
            self.progress == ProgressFormat::Auto,
        );

        // Compute the default log directive used only when the user has set
        // neither DEACON_LOG nor RUST_LOG. We pass it directly to the logging
        // initializer rather than mutating the process environment: env
        // mutation is `unsafe` under edition 2024 and unsound once the async
        // runtime's worker threads exist.
        let default_log_directive =
            if std::env::var_os("DEACON_LOG").is_none() && std::env::var_os("RUST_LOG").is_none() {
                Some(format!(
                    "deacon={level},deacon_core={level}",
                    level = log_level
                ))
            } else {
                None
            };
        // Resolve the control-manifest SOURCE once, at the CLI tier, and thread
        // the value down — never re-read `DEACON_CONTROL_MANIFEST` further in
        // (clap owns flag > env > default). `None` is the default and means
        // deacon consults no manifest at all: see `deacon_core::control_manifest`
        // for why the reference's own URL is not baked in here.
        let control_manifest_source = self
            .control_manifest
            .as_deref()
            .map(deacon_core::control_manifest::ControlManifestSource::parse);

        // Create redaction configuration from CLI flags so it can be threaded into the
        // logging initializer below. The redaction layer needs to be wired up at init
        // time — otherwise registered secrets can still leak into tracing output.
        let redaction_config = if self.no_redact {
            deacon_core::redaction::RedactionConfig::disabled()
        } else {
            deacon_core::redaction::RedactionConfig::default()
        };

        deacon_core::logging::init_with_redaction_and_directive(
            log_format,
            Some(redaction_config.clone()),
            default_log_directive.as_deref(),
        )?;

        // Emit logs to help with testing and log-level verification
        tracing::debug!("CLI initialized with log level: {}", log_level);
        tracing::trace!("Trace-level logging enabled (probe)");

        // Warn if redaction is disabled
        if self.no_redact {
            tracing::warn!(
                "Secret redaction is DISABLED via --no-redact flag. This may expose sensitive information in logs and output. Use only for debugging purposes!"
            );
        }

        // Get global secret registry
        let secret_registry = deacon_core::redaction::global_registry();

        // Before any subcommand logs substituted config. `read-configuration`
        // and `config` echo those values on stdout by contract, so they opt out.
        if !matches!(
            &self.command,
            Some(Commands::ReadConfiguration { .. } | Commands::Config { .. })
        ) {
            self.publish_secrets_for_redaction(secret_registry);
        }

        // Initialize progress tracking.
        //
        // `clean` never emits progress events, and creating a tracker always
        // materializes `<cache>/audit.jsonl` via `get_cache_dir`.
        // Skip init entirely so `clean --dry-run` cannot create the state it
        // is supposed to only report.
        let progress_format: deacon_core::progress::ProgressFormat = self.progress.clone().into();
        let skip_progress = matches!(self.command, Some(Commands::Clean { .. }));

        // Prefer spinner emitter in eligible sessions; otherwise fall back to core helper
        let progress_tracker = if skip_progress {
            None
        } else if spinner_eligible {
            // Build a tracker with SpinnerEmitter
            use deacon_core::progress::ProgressTracker;
            use deacon_core::progress::get_cache_dir;
            let cache_dir = get_cache_dir()?;
            let emitter: Box<dyn deacon_core::progress::ProgressEmitter> =
                Box::new(SpinnerEmitter::new());
            Some(ProgressTracker::new(
                Some(emitter),
                Some(&cache_dir),
                redaction_config.clone(),
            )?)
        } else {
            deacon_core::progress::create_progress_tracker(
                &progress_format,
                self.progress_file.as_deref(),
                self.workspace_folder.as_deref(),
                &redaction_config,
                secret_registry,
            )?
        };

        // Convert to Arc<Mutex<Option<_>>> for sharing between operations
        let progress_tracker = std::sync::Arc::new(std::sync::Mutex::new(progress_tracker));

        // Strict mode (#916), resolved once from machine-owner sources only.
        // Kept as a `Result` and NOT `?`-ed here: an unreadable settings file
        // must fail only the subcommands that consult the mode (`deacon
        // settings reset` is how one repairs that file). A subcommand that
        // needs the mode takes it with `let strictness = strictness?;`.
        let strictness = self.strictness();
        // The Feature fetcher, which every Feature-resolving subcommand builds,
        // reads the mode from here to refuse GitHub Releases Features (#1012).
        if let Ok(mode) = &strictness {
            mode.install_for_invocation();
        }

        match self.command {
            Some(Commands::Up {
                docker_arg_opts,
                id_label,
                remove_existing_container,
                expect_existing_container,
                prebuild,
                skip_post_create,
                skip_post_attach,
                skip_non_blocking_commands,
                default_user_env_probe,
                mount,
                remote_env,
                mount_workspace_git_root,
                mount_git_worktree_common_dir,
                workspace_mount_consistency,
                build_no_cache,
                cache_from,
                cache_to,
                buildkit,
                additional_features,
                prefer_cli_features,
                feature_install_order,
                ignore_additional_features,
                skip_feature_auto_mapping,
                no_lockfile,
                frozen_lockfile,
                experimental_lockfile,
                experimental_frozen_lockfile,
                omit_syntax_directive,
                dotfiles_repository,
                dotfiles_install_command,
                dotfiles_target_path,
                omit_config_remote_env_from_metadata,
                include_configuration,
                include_merged_configuration,
                gpu_mode,
                update_remote_user_uid_default,
                ports_events,
                forward_ports,
                auto_forward,
                shutdown,
                container_name,
                ignore_host_requirements,
                inject_host_ca,
                env_file,
            }) => {
                use crate::commands::up::{UpArgs, execute_up};

                warn_if_skip_feature_auto_mapping(skip_feature_auto_mapping);

                // Mutual exclusivity check (mirrors devcontainers/cli).
                let frozen_lockfile = match resolve_lockfile_flags(
                    no_lockfile,
                    frozen_lockfile,
                    experimental_lockfile,
                    experimental_frozen_lockfile,
                ) {
                    Ok(frozen) => frozen,
                    Err(err) => return fail_if_json(true, err),
                };

                // Resolve the selected profile (017): ordered override fragments
                // + effective scalars. Fails fast on an unknown/dangling profile.
                // `up` is always JSON, including this preflight.
                let resolved_profile =
                    match crate::commands::shared::profile::resolve_active_profile(
                        self.user_data_folder.as_deref(),
                        self.profile.as_deref(),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return fail_if_json(true, err),
                    };

                // Machine-owner-only activation: flag > env > (profile-else-root)
                // settings (FR-015, FR-013).
                let host_ca_activation = resolve_host_ca_activation_cli(
                    inject_host_ca,
                    resolved_profile.host_ca.as_deref(),
                );

                let up_strictness = match strictness {
                    Ok(strictness) => strictness,
                    Err(err) => return fail_if_json(true, err),
                };

                let args = UpArgs {
                    id_label,
                    remove_existing_container,
                    expect_existing_container,
                    prebuild,
                    skip_post_create,
                    skip_post_attach,
                    skip_non_blocking_commands,
                    default_user_env_probe: default_user_env_probe.into(),
                    mount,
                    remote_env,
                    mount_workspace_git_root,
                    mount_git_worktree_common_dir,
                    workspace_mount_consistency,
                    build_no_cache,
                    cache_from,
                    cache_to,
                    buildkit,
                    build_output_mode,
                    ignore_additional_features,
                    no_lockfile,
                    frozen_lockfile,
                    omit_syntax_directive,
                    dotfiles_repository,
                    dotfiles_install_command,
                    dotfiles_target_path,
                    omit_config_remote_env_from_metadata,
                    include_configuration,
                    include_merged_configuration,
                    gpu_mode,
                    update_remote_user_uid_default,
                    ports_events,
                    shutdown,
                    forward_ports,
                    auto_forward,
                    container_name,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    settings_merge_paths: resolved_profile.merge_paths,
                    cli_merge_paths: self.merge_config,
                    browser_setting: resolved_profile.browser,
                    additional_features,
                    prefer_cli_features,
                    feature_install_order,
                    ignore_host_requirements,
                    progress_tracker: progress_tracker.clone(),
                    runtime: self.runtime.map(|r| r.into()),
                    redaction_config: redaction_config.clone(),
                    secret_registry: secret_registry.clone(),
                    secrets_files: self.secrets_file.clone(),
                    env_file,
                    docker_path: self.docker_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    docker_compose_path: self.docker_compose_path.clone(),
                    container_data_folder: self.container_data_folder.clone(),
                    container_system_data_folder: self.container_system_data_folder.clone(),
                    user_data_folder: self.user_data_folder.clone(),
                    container_session_data_folder: self.container_session_data_folder.clone(),
                    terminal_dimensions,
                    // JSON log format auto-forces PTY allocation so lifecycle exec output
                    // stays usable; the explicit flag remains as a manual override.
                    force_tty_if_json: self.force_tty_if_json || json_format,
                    json_log_format: json_format,
                    trust_workspace: self.trust_workspace,
                    trust_workspace_persist: self.trust_workspace_persist,
                    workspace_trust: self.workspace_trust,
                    host_ca_activation,
                    control_manifest: control_manifest_source.clone(),
                    strictness: up_strictness,
                };

                // The result document on stdout is masked only in strict mode;
                // the reference masks its log stream alone (#1009). Logs on
                // stderr keep `redaction_config`.
                let document_redaction = redaction_config.for_stdout_document(up_strictness);

                // Execute up and emit JSON output per contract (specs/001-up-gap-spec/contracts/up.md)
                match execute_up(args).await {
                    Ok(container_info) => {
                        // Build success result
                        let mut result = crate::commands::UpResult::success(
                            container_info.container_id,
                            container_info.remote_user,
                            container_info.remote_workspace_folder,
                        );

                        // Add compose project name if present
                        if let Some(project_name) = container_info.compose_project_name {
                            result = result.with_compose_project_name(project_name);
                        }

                        // Add effective mounts if present
                        if let Some(mounts) = container_info.effective_mounts {
                            result = result.with_effective_mounts(mounts);
                        }

                        // Add effective env if present
                        if let Some(env) = container_info.effective_env {
                            result = result.with_effective_env(env);
                        }

                        // Add profiles applied if present
                        if let Some(profiles) = container_info.profiles_applied {
                            result = result.with_profiles_applied(profiles);
                        }

                        // Add external volumes preserved if present
                        if let Some(volumes) = container_info.external_volumes_preserved {
                            result = result.with_external_volumes_preserved(volumes);
                        }

                        // Add configuration if requested
                        if let Some(config) = container_info.configuration {
                            result = result.with_configuration(config);
                        }

                        // Add merged configuration if requested
                        if let Some(merged_config) = container_info.merged_configuration {
                            result = result.with_merged_configuration(merged_config);
                        }

                        // Add injected corporate-CA subjects (016, FR-028). The
                        // builder no-ops on an empty list, so the field stays
                        // omitted for the unconfigured path (byte-stable output).
                        result =
                            result.with_injected_ca_subjects(container_info.injected_ca_subjects);

                        // Always present, success or error, as in the reference (#843).
                        result = result.with_oci_auth_diagnostics(
                            deacon_core::oci::OciAuthDiagnostics::invocation_snapshot(),
                        );

                        // Emit JSON to stdout. Redact the value tree before
                        // serialization so a secret containing quotes,
                        // backslashes, or newlines is not hidden by JSON
                        // escaping and then recovered by a parser.
                        let json = result.to_redacted_json(&document_redaction)?;
                        // Everything `up` does — the container, lifecycle, the
                        // `--auto-forward` forwarder — has already happened; a
                        // reader that closed stdout early is reported as an
                        // error, never a panic (#825).
                        write_stdout_document(&json)
                            .context("failed to write the up result document to stdout")?;
                        Ok(())
                    }
                    Err(e) => {
                        // Map error to standardized JSON result. It names the
                        // container when one existed (#843) and carries the
                        // invocation's OCI auth diagnostics like the success one.
                        let result = crate::commands::UpResult::from_error(e)
                            .with_oci_auth_diagnostics(
                                deacon_core::oci::OciAuthDiagnostics::invocation_snapshot(),
                            );

                        // Same value-tree redaction as the success path.
                        let json = result.to_redacted_json(&document_redaction)?;
                        // The `up` failure below is the error that matters; a
                        // closed stdout must not turn it into a panic (#825).
                        if let Err(write_err) = write_stdout_document(&json) {
                            tracing::warn!(error = %write_err, "could not write the up result document to stdout");
                        }

                        // Extract message and description for exit error
                        let error_text = if let crate::commands::UpResult::Error(ref err) = result {
                            if !err.description.is_empty() {
                                format!("{}\n{}", err.message, err.description)
                            } else {
                                err.message.clone()
                            }
                        } else {
                            "Unknown error".to_string()
                        };

                        // Return error to trigger exit code 1. The process error
                        // printer is not the tracing redactor, so scrub here too.
                        let error_text = deacon_core::redaction::redact_if_enabled(
                            &error_text,
                            &redaction_config,
                        );
                        Err(anyhow::anyhow!(error_text))
                    }
                }
            }
            Some(Commands::Build {
                docker_arg_opts,
                no_cache,
                platform,
                build_arg,
                force,
                output_format,
                cache_from,
                cache_to,
                buildkit,
                secret,
                build_secret,
                ssh,
                scan_image,
                fail_on_scan,
                additional_features,
                prefer_cli_features,
                feature_install_order,
                ignore_host_requirements,
                env_file,
                image_names,
                label,
                push,
                output,
                ignore_additional_features,
                skip_feature_auto_mapping,
                no_lockfile,
                frozen_lockfile,
                experimental_lockfile,
                experimental_frozen_lockfile,
                omit_syntax_directive,
                skip_persisting_customizations_from_features,
                inject_host_ca,
            }) => {
                use crate::commands::build::{BuildArgs, execute_build};

                warn_if_skip_feature_auto_mapping(skip_feature_auto_mapping);

                // Mutual exclusivity check (mirrors devcontainers/cli).
                let json_output = matches!(output_format, OutputFormat::Json);
                let frozen_lockfile = match resolve_lockfile_flags(
                    no_lockfile,
                    frozen_lockfile,
                    experimental_lockfile,
                    experimental_frozen_lockfile,
                ) {
                    Ok(frozen) => frozen,
                    Err(err) => return fail_if_json(json_output, err),
                };

                // Resolve the selected profile (017): ordered override fragments
                // + effective scalars. Fails fast on an unknown/dangling profile.
                let resolved_profile =
                    match crate::commands::shared::profile::resolve_active_profile(
                        self.user_data_folder.as_deref(),
                        self.profile.as_deref(),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return fail_if_json(json_output, err),
                    };

                // Machine-owner-only activation: flag > env > (profile-else-root)
                // settings (FR-015, FR-013).
                let host_ca_activation = resolve_host_ca_activation_cli(
                    inject_host_ca,
                    resolved_profile.host_ca.as_deref(),
                );

                let args = BuildArgs {
                    control_manifest: control_manifest_source.clone(),
                    no_cache,
                    platform,
                    build_arg,
                    force,
                    output_format,
                    cache_from,
                    cache_to,
                    buildkit,
                    build_output_mode,
                    secret,
                    build_secret,
                    ssh,
                    scan_image,
                    fail_on_scan,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    settings_merge_paths: resolved_profile.merge_paths,
                    cli_merge_paths: self.merge_config,
                    secrets_files: self.secrets_file.clone(),
                    additional_features,
                    prefer_cli_features,
                    feature_install_order,
                    ignore_host_requirements,
                    progress_tracker: progress_tracker.clone(),
                    redaction_config: redaction_config.clone(),
                    secret_registry: secret_registry.clone(),
                    env_file,
                    docker_path: self.docker_path.clone(),
                    docker_compose_path: self.docker_compose_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    terminal_dimensions,
                    image_names,
                    label,
                    push,
                    output,
                    ignore_additional_features,
                    no_lockfile,
                    frozen_lockfile,
                    omit_syntax_directive,
                    skip_persisting_customizations_from_features,
                    host_ca_activation,
                    user_data_folder: self.user_data_folder.clone(),
                    strictness: match strictness {
                        Ok(strictness) => strictness,
                        Err(err) => return fail_if_json(json_output, err),
                    },
                };

                execute_build(args, self.runtime.map(|r| r.into())).await?;
                Ok(())
            }
            Some(Commands::Exec {
                docker_arg_opts,
                user,
                no_tty,
                remote_env,
                workdir,
                container_id,
                id_label,
                mount_workspace_git_root,
                mount_git_worktree_common_dir,
                skip_feature_auto_mapping,
                service,
                env_file,
                default_user_env_probe,
                command,
            }) => {
                use crate::commands::exec::{ExecArgs, execute_exec};

                warn_if_skip_feature_auto_mapping(skip_feature_auto_mapping);

                // Exec attaches to an interactive shell. If a spinner-based progress tracker
                // was initialized earlier (eligible session), drop it now to avoid the spinner
                // continuing to tick while the terminal is attached to the container.
                {
                    // A poisoned lock still holds the tracker; recover it rather
                    // than panic, since all this does is drop it.
                    let mut guard = progress_tracker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Take and drop any existing tracker/emitter immediately to prevent spinner from ticking.
                    let _ = (*guard).take();
                }

                let args = ExecArgs {
                    strictness: strictness?,
                    user,
                    no_tty,
                    remote_env,
                    workdir,
                    container_id,
                    id_label,
                    mount_workspace_git_root,
                    mount_git_worktree_common_dir,
                    service,
                    env_file,
                    command,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    cli_merge_paths: self.merge_config,
                    secrets_files: self.secrets_file.clone(),
                    docker_path: self.docker_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    docker_compose_path: self.docker_compose_path.clone(),
                    // Thread global options. JSON log format auto-forces PTY allocation
                    // (BEAD-11) so streamed exec output remains coherent for JSON consumers.
                    force_tty_if_json: self.force_tty_if_json || json_format,
                    default_user_env_probe: Some(default_user_env_probe.into()),
                    container_data_folder: self.container_data_folder.clone(),
                    container_system_data_folder: self.container_system_data_folder.clone(),
                    terminal_dimensions,
                };

                execute_exec(args, self.runtime.map(|r| r.into())).await
            }
            Some(Commands::ReadConfiguration {
                docker_arg_opts,
                include_merged_configuration,
                include_features_configuration,
                container_id,
                id_label,
                mount_workspace_git_root,
                mount_git_worktree_common_dir,
                additional_features,
                ignore_additional_features,
                skip_feature_auto_mapping,
                terminal_columns,
                terminal_rows,
                user_data_folder,
            }) => {
                use crate::commands::read_configuration::{
                    ReadConfigurationArgs, execute_read_configuration,
                };

                warn_if_skip_feature_auto_mapping(skip_feature_auto_mapping);

                // Resolve the selected profile (017): ordered override fragments
                // to layer beneath any `--override-config`. The subcommand-local
                // `--user-data-folder` (a compat shim) is honored, else the
                // global one. Fails fast on an unknown/dangling profile.
                // Failures keep empty stdout (stderr diagnostics only): the
                // reference CLI's `read-configuration` error path does not emit
                // a synthetic `{"outcome":"error"}` document, and live
                // differential cases compare structured output. Success remains
                // one JSON configuration document.
                let resolved_profile = crate::commands::shared::profile::resolve_active_profile(
                    user_data_folder
                        .as_deref()
                        .or(self.user_data_folder.as_deref()),
                    self.profile.as_deref(),
                )?;

                let args = ReadConfigurationArgs {
                    strictness: strictness?,
                    include_merged_configuration,
                    include_features_configuration,
                    container_id,
                    id_label,
                    mount_workspace_git_root,
                    mount_git_worktree_common_dir,
                    additional_features,
                    ignore_additional_features,
                    docker_path: self.docker_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    docker_compose_path: self.docker_compose_path.clone(),
                    user_data_folder,
                    terminal_columns,
                    terminal_rows,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    settings_merge_paths: resolved_profile.merge_paths,
                    cli_merge_paths: self.merge_config,
                    secrets_files: self.secrets_file,
                    redaction_config: redaction_config.clone(),
                    secret_registry: secret_registry.clone(),
                };

                execute_read_configuration(args, self.runtime.map(|r| r.into())).await
            }
            Some(Commands::Config { command }) => {
                use crate::commands::config::{ConfigArgs, execute_config};

                let args = ConfigArgs {
                    strictness: strictness?,
                    command,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    cli_merge_paths: self.merge_config,
                    secrets_files: self.secrets_file,
                    redaction_config: redaction_config.clone(),
                };

                execute_config(args).await
            }
            Some(Commands::Features { command }) => {
                use crate::commands::features::{FeaturesArgs, execute_features};

                execute_features(FeaturesArgs {
                    command,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    strictness: strictness?,
                })
                .await
            }
            Some(Commands::Templates { command }) => {
                use crate::commands::templates::{TemplatesArgs, execute_templates};

                let args = TemplatesArgs {
                    command,
                    workspace_folder: self
                        .workspace_folder
                        .filter(|_| self.workspace_folder_from_command_line),
                    config_path: self.config,
                    strictness: strictness?,
                };

                execute_templates(args).await
            }
            Some(Commands::Upgrade {
                // Accepted for the reference's surface; `upgrade` runs no container
                // CLI, so there is nothing to forward it to.
                docker_arg_opts: _,
                dry_run,
                docker_path,
                docker_compose_path,
                feature,
                target_version,
                // Already folded into `self.verbose` by clap (shared id), see the field.
                verbose: _,
            }) => {
                use crate::commands::upgrade::{UpgradeArgs, execute_upgrade};

                // Resolve the selected profile (017): ordered override fragments
                // to layer beneath any `--override-config`. Mirrors `outdated`.
                let resolved_profile = crate::commands::shared::profile::resolve_active_profile(
                    self.user_data_folder.as_deref(),
                    self.profile.as_deref(),
                )?;

                let args = UpgradeArgs {
                    strictness: strictness?,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config: self.override_config,
                    settings_merge_paths: resolved_profile.merge_paths,
                    cli_merge_paths: self.merge_config,
                    docker_path,
                    docker_compose_path,
                    dry_run,
                    feature,
                    target_version,
                };

                execute_upgrade(args).await
            }
            Some(Commands::RunUserCommands {
                docker_arg_opts,
                skip_post_create,
                skip_post_attach,
                skip_non_blocking_commands,
                prebuild,
                stop_for_personalization,
                container_id,
                id_label,
                remote_env,
                mount_workspace_git_root,
                mount_git_worktree_common_dir,
                skip_feature_auto_mapping,
                dotfiles_repository,
                dotfiles_install_command,
                dotfiles_target_path,
            }) => {
                use crate::commands::run_user_commands::{
                    RunUserCommandsArgs, execute_run_user_commands, parse_cli_remote_env,
                };

                warn_if_skip_feature_auto_mapping(skip_feature_auto_mapping);

                // Validated before anything runs and before the result document
                // exists, as the reference's argument check does: exit 1, the
                // reason on stderr, nothing on stdout.
                let remote_env = parse_cli_remote_env(&remote_env)?;

                let args = RunUserCommandsArgs {
                    strictness: strictness?,
                    skip_post_create,
                    skip_post_attach,
                    skip_non_blocking_commands,
                    prebuild,
                    stop_for_personalization,
                    container_id,
                    id_label,
                    remote_env,
                    mount_workspace_git_root,
                    mount_git_worktree_common_dir,
                    dotfiles_repository,
                    dotfiles_install_command,
                    dotfiles_target_path,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    override_config_path: self.override_config,
                    cli_merge_paths: self.merge_config,
                    secrets_files: self.secrets_file,
                    redaction_config: redaction_config.clone(),
                    secret_registry: secret_registry.clone(),
                    progress_tracker: progress_tracker.clone(),
                    docker_path: self.docker_path.clone(),
                    docker_compose_path: self.docker_compose_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    container_data_folder: self.container_data_folder.clone(),
                    user_data_folder: self.user_data_folder.clone(),
                    default_user_env_probe: self.default_user_env_probe.into(),
                };

                execute_run_user_commands(args, self.runtime.map(|r| r.into())).await
            }
            Some(Commands::SetUp {
                docker_arg_opts,
                container_id,
                config,
                skip_post_create,
                skip_non_blocking_commands,
                remote_env,
                dotfiles_repository,
                dotfiles_install_command,
                dotfiles_target_path,
                include_configuration,
                include_merged_configuration,
                container_data_folder,
                container_system_data_folder,
            }) => {
                use crate::commands::set_up::{SetUpArgs, execute_set_up};

                let args = SetUpArgs {
                    strictness: strictness?,
                    container_id,
                    // Per spec §2: --config is local to set-up and overrides
                    // the global --config when both are present.
                    config_path: config.or(self.config.clone()),
                    skip_post_create,
                    skip_non_blocking_commands,
                    remote_env,
                    dotfiles_repository,
                    dotfiles_install_command,
                    dotfiles_target_path,
                    include_configuration,
                    include_merged_configuration,
                    container_data_folder: container_data_folder
                        .or_else(|| self.container_data_folder.clone()),
                    container_system_data_folder,
                    docker_path: self.docker_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    progress_tracker: progress_tracker.clone(),
                    user_data_folder: self.user_data_folder.clone(),
                    default_user_env_probe: self.default_user_env_probe.into(),
                };

                execute_set_up(args, self.runtime.map(|r| r.into())).await
            }
            Some(Commands::Down {
                docker_arg_opts,
                remove,
                all,
                volumes,
                force,
                timeout,
                output,
            }) => {
                use crate::commands::down::{DownArgs, execute_down};

                let args = DownArgs {
                    strictness: strictness?,
                    remove,
                    all,
                    volumes,
                    force,
                    timeout,
                    workspace_folder: self.workspace_folder,
                    config_path: self.config,
                    user_data_folder: self.user_data_folder.clone(),
                    docker_path: self.docker_path.clone(),
                    docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                    docker_compose_path: self.docker_compose_path.clone(),
                };
                let down_runtime = self.runtime.map(|r| r.into());
                let json = matches!(output, OutputFormat::Json);

                // If spinner is eligible, wrap the down execution with a plain spinner
                let result = if spinner_eligible {
                    if stderr_is_tty {
                        let sp = PlainSpinner::start("Stopping environment…");
                        let res = execute_down(args, down_runtime).await;
                        match &res {
                            Ok(()) => sp.finish_with_message("Shutdown completed"),
                            Err(_) => sp.fail_with_message("Shutdown failed"),
                        }
                        res
                    } else {
                        execute_down(args, down_runtime).await
                    }
                } else {
                    execute_down(args, down_runtime).await
                };
                match result {
                    Ok(()) => {
                        if json {
                            write_stdout_document(r#"{"outcome":"success"}"#)
                                .context("failed to write the down result document to stdout")?;
                        }
                        Ok(())
                    }
                    Err(err) => {
                        if json {
                            print_automation_json_error(&err);
                        }
                        Err(err)
                    }
                }
            }
            Some(Commands::Outdated {
                workspace_folder,
                output,
                fail_on_outdated,
            }) => {
                use crate::commands::outdated::{OutdatedArgs, run as run_outdated};

                let json = matches!(output, OutputFormat::Json);
                // Resolve the selected profile (017): ordered override fragments
                // to layer beneath any `--override-config`.
                let resolved_profile =
                    match crate::commands::shared::profile::resolve_active_profile(
                        self.user_data_folder.as_deref(),
                        self.profile.as_deref(),
                    ) {
                        Ok(resolved) => resolved,
                        Err(err) => return fail_if_json(json, err),
                    };

                // Determine workspace folder precedence: explicit flag -> global flag -> current_dir
                let wf = if let Some(wf) = workspace_folder {
                    wf
                } else if let Some(global_wf) = self.workspace_folder.clone() {
                    global_wf
                } else {
                    match std::env::current_dir() {
                        Ok(dir) => dir,
                        Err(err) => return fail_if_json(json, err.into()),
                    }
                };

                let args = OutdatedArgs {
                    workspace_folder: wf.to_string_lossy().to_string(),
                    config: self.config.clone(),
                    override_config: self.override_config.clone(),
                    settings_merge_paths: resolved_profile.merge_paths,
                    cli_merge_paths: self.merge_config.clone(),
                    output: output.clone(),
                    fail_on_outdated,
                    strictness: match strictness {
                        Ok(strictness) => strictness,
                        Err(err) => return fail_if_json(json, err),
                    },
                };

                match run_outdated(args).await {
                    Ok(()) => Ok(()),
                    Err(err) => fail_if_json(json, err),
                }
            }

            Some(Commands::Trust { command }) => {
                crate::commands::trust::run(crate::commands::trust::TrustRunArgs {
                    command,
                    user_data_folder: self.user_data_folder.clone(),
                    trust_workspace: self.trust_workspace,
                    trust_workspace_persist: self.trust_workspace_persist,
                    workspace_trust: self.workspace_trust,
                })
                .await
            }
            Some(Commands::Settings { command }) => {
                crate::commands::settings::run(crate::commands::settings::SettingsRunArgs {
                    command,
                    user_data_folder: self.user_data_folder.clone(),
                })
                .await
            }
            Some(Commands::Clean {
                dry_run,
                cache,
                forwarder_state,
                lifecycle_markers,
                all_machine,
                output,
            }) => {
                crate::commands::clean::run(crate::commands::clean::CleanArgs {
                    user_data_folder: self.user_data_folder.clone(),
                    workspace_folder: self.workspace_folder.clone(),
                    dry_run,
                    cache,
                    forwarder_state,
                    lifecycle_markers,
                    all_machine,
                    output,
                })
                .await
            }
            Some(Commands::Doctor { json, bundle }) => {
                // Create a DoctorContext for doctor command
                let context = deacon_core::doctor::DoctorContext {
                    workspace_folder: self.workspace_folder.clone(),
                    config: self.config.clone(),
                    // The global `--runtime` (already resolved against
                    // DEACON_CONTAINER_RUNTIME by clap) selects which runtime
                    // doctor probes — same threading as up/exec/down (#516).
                    runtime: self.runtime.map(|r| r.into()),
                    user_data_folder: self.user_data_folder.clone(),
                    // Resolved here (flag > env > setting) so doctor reports the
                    // mode this invocation would run in; a bad setting is
                    // reported, not fatal, because doctor is the diagnosis.
                    strictness: strictness.map_err(|e| format!("{e:#}")),
                };

                // Execute doctor command with redaction config
                // Stdout goes in as a fallible writer: a closed pipe is an
                // ordinary error, not a `println!` panic (#867).
                match deacon_core::doctor::run_doctor(
                    json,
                    bundle,
                    context,
                    redaction_config,
                    &mut std::io::stdout(),
                )
                .await
                {
                    Ok(()) => Ok(()),
                    Err(e) => Err(e.into()),
                }
            }
            Some(Commands::ForwardDaemon {
                docker_arg_opts,
                container_id,
                workspace,
                declared_port,
                ports_events,
                browser,
                no_auto_open,
            }) => {
                crate::commands::forward_daemon::run_forward_daemon(
                    crate::commands::forward_daemon::ForwardDaemonArgs {
                        container_id,
                        workspace,
                        user_data_folder: self.user_data_folder.clone(),
                        declared_ports: declared_port,
                        config_path: self.config.clone(),
                        ports_events,
                        docker_path: self.docker_path.clone(),
                        docker_args: [self.docker_arg.clone(), docker_arg_opts.docker_arg].concat(),
                        browser,
                        auto_open: !no_auto_open,
                    },
                )
                .await
            }
            None => {
                // No subcommand provided - show help-like message
                write_stdout_text(
                    "Development container CLI\nRun 'deacon --help' to see available commands.\n",
                )
                .context("Failed to write to stdout")?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn test_global_flags_default_values() {
        // docker_path/docker_compose_path now read env via clap `env=` (#180);
        // pin the vars so the defaults are deterministic under a shared-process runner.
        temp_env::with_vars(
            [
                ("DEACON_DOCKER_PATH", None::<&str>),
                ("DEACON_DOCKER_COMPOSE_PATH", None::<&str>),
            ],
            || {
                let cli = Cli::parse_from(["deacon"]);
                assert_eq!(cli.docker_path, "docker");
                assert_eq!(cli.docker_compose_path, "docker-compose");
                assert!(cli.terminal_columns.is_none());
                assert!(cli.terminal_rows.is_none());
            },
        );
    }

    /// #893: `build` prints its result document by default, as the reference
    /// CLI always does; `text` is the opt-in.
    #[test]
    fn build_output_format_defaults_to_json() {
        let cli = Cli::parse_from(["deacon", "build"]);
        let Some(Commands::Build { output_format, .. }) = cli.command else {
            panic!("expected the build subcommand");
        };
        assert!(matches!(output_format, OutputFormat::Json));
        let cli = Cli::parse_from(["deacon", "build", "--output-format", "text"]);
        let Some(Commands::Build { output_format, .. }) = cli.command else {
            panic!("expected the build subcommand");
        };
        assert!(matches!(output_format, OutputFormat::Text));
    }

    /// #894: the reference's deprecated lockfile flags fold into deacon's pair,
    /// and each is refused beside `--no-lockfile` with the reference's sentence.
    #[test]
    fn experimental_lockfile_flags_fold_into_the_lockfile_pair() {
        // (no, frozen, experimental, experimental_frozen) -> effective frozen
        assert!(!resolve_lockfile_flags(false, false, false, false).unwrap());
        assert!(!resolve_lockfile_flags(false, false, true, false).unwrap());
        assert!(resolve_lockfile_flags(false, false, false, true).unwrap());
        assert!(resolve_lockfile_flags(false, true, true, true).unwrap());
        for (flags, flag) in [
            ((true, true, false, false), "--frozen-lockfile"),
            ((true, false, false, true), "--experimental-frozen-lockfile"),
            ((true, false, true, false), "--experimental-lockfile"),
        ] {
            let err = resolve_lockfile_flags(flags.0, flags.1, flags.2, flags.3).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("--no-lockfile and {flag} are mutually exclusive.")
            );
        }
    }

    /// #894: both hidden flags parse on `up` and `build`.
    #[test]
    fn experimental_lockfile_flags_parse_on_up_and_build() {
        for sub in ["up", "build"] {
            let cli = Cli::try_parse_from([
                "deacon",
                sub,
                "--experimental-lockfile",
                "--experimental-frozen-lockfile",
            ]);
            assert!(cli.is_ok(), "{sub}: {:?}", cli.err());
        }
    }

    #[test]
    fn test_resolve_log_level_default_is_warn() {
        // Default baseline (no -v/-q) is now warn, not info.
        assert_eq!(resolve_log_level(&LogLevel::Warn, 0, 0), "warn");
    }

    #[test]
    fn test_resolve_log_level_verbose_raises() {
        assert_eq!(resolve_log_level(&LogLevel::Warn, 1, 0), "info");
        assert_eq!(resolve_log_level(&LogLevel::Warn, 2, 0), "debug");
        assert_eq!(resolve_log_level(&LogLevel::Warn, 3, 0), "trace");
        // Clamp at the top; extra -v is a no-op past trace.
        assert_eq!(resolve_log_level(&LogLevel::Warn, 9, 0), "trace");
    }

    #[test]
    fn test_resolve_log_level_quiet_lowers() {
        assert_eq!(resolve_log_level(&LogLevel::Warn, 0, 1), "error");
        // Clamp at the bottom.
        assert_eq!(resolve_log_level(&LogLevel::Warn, 0, 5), "error");
    }

    #[test]
    fn test_resolve_log_level_shifts_from_explicit_baseline() {
        // `--log-level` sets the baseline; -v/-q shift from it additively.
        assert_eq!(resolve_log_level(&LogLevel::Info, 1, 0), "debug");
        assert_eq!(resolve_log_level(&LogLevel::Info, 0, 1), "warn");
        // -v and -q cancel out.
        assert_eq!(resolve_log_level(&LogLevel::Info, 1, 1), "info");
    }

    #[test]
    fn test_verbose_quiet_flags_parse_and_count() {
        let cli = Cli::parse_from(["deacon"]);
        assert_eq!(cli.verbose, 0);
        assert_eq!(cli.quiet, 0);

        let cli = Cli::parse_from(["deacon", "-vv"]);
        assert_eq!(cli.verbose, 2);

        // Global flags work after the subcommand too.
        let cli = Cli::parse_from(["deacon", "doctor", "-v", "-q"]);
        assert_eq!(cli.verbose, 1);
        assert_eq!(cli.quiet, 1);
    }

    /// `upgrade -v` is `--target-version`, as in the reference (#986).
    #[test]
    fn upgrade_short_v_is_target_version() {
        let cli = Cli::try_parse_from(["deacon", "upgrade", "--feature", "X", "-v", "2"])
            .expect("`upgrade -f X -v 2` parses");
        let Some(Commands::Upgrade {
            feature,
            target_version,
            ..
        }) = &cli.command
        else {
            panic!("expected upgrade, got {:?}", cli.command);
        };
        assert_eq!(feature.as_deref(), Some("X"));
        assert_eq!(target_version.as_deref(), Some("2"));
        assert_eq!(cli.verbose, 0, "-v on upgrade must not raise verbosity");

        // The combined short form works too, as it does in yargs.
        let cli = Cli::try_parse_from(["deacon", "upgrade", "-f", "X", "-v2"]).expect("-v2");
        let Some(Commands::Upgrade { target_version, .. }) = &cli.command else {
            panic!("expected upgrade");
        };
        assert_eq!(target_version.as_deref(), Some("2"));
    }

    /// `--verbose` (long) still raises verbosity on `upgrade`, and lands in the same
    /// `Cli::verbose` the logger reads, whether given before or after the subcommand.
    #[test]
    fn upgrade_long_verbose_still_raises_verbosity() {
        let cli = Cli::try_parse_from(["deacon", "upgrade", "--feature", "X", "--verbose"])
            .expect("parses");
        assert_eq!(cli.verbose, 1);

        let cli =
            Cli::try_parse_from(["deacon", "upgrade", "--verbose", "--verbose"]).expect("parses");
        assert_eq!(cli.verbose, 2);

        // A `-v` BEFORE the subcommand is still the global counter.
        let cli = Cli::try_parse_from(["deacon", "-vv", "upgrade", "-f", "X", "-v", "3"])
            .expect("parses");
        assert_eq!(cli.verbose, 2);
        let Some(Commands::Upgrade { target_version, .. }) = &cli.command else {
            panic!("expected upgrade");
        };
        assert_eq!(target_version.as_deref(), Some("3"));
    }

    /// `upgrade -v` with no value is a usage error naming the flag.
    #[test]
    fn upgrade_short_v_without_value_is_a_usage_error() {
        let err = Cli::try_parse_from(["deacon", "upgrade", "-v"]).expect_err("needs a value");
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidValue);
        let rendered = err.to_string();
        assert!(
            rendered.contains("--target-version"),
            "error names the flag: {rendered}"
        );
    }

    /// Every other subcommand keeps `-v`/`-vv` as the verbosity counter (#986 changes
    /// `upgrade` only).
    #[test]
    fn short_v_is_verbosity_on_every_other_subcommand() {
        let cmd = <Cli as clap::CommandFactory>::command();
        let mut checked = 0;
        for sub in cmd.get_subcommands() {
            let name = sub.get_name();
            if name == "upgrade" {
                continue;
            }
            for argv in [vec!["deacon", name, "-v"], vec!["deacon", name, "-vv"]] {
                let expected = argv[2].len() as u8 - 1;
                match Cli::try_parse_from(&argv) {
                    Ok(cli) => assert_eq!(cli.verbose, expected, "{argv:?}"),
                    // A command that needs a required arg or a subcommand still must
                    // not reject `-v` itself.
                    Err(e) => assert!(
                        !matches!(
                            e.kind(),
                            clap::error::ErrorKind::UnknownArgument
                                | clap::error::ErrorKind::InvalidValue
                        ),
                        "{argv:?}: {e}"
                    ),
                }
            }
            checked += 1;
        }
        assert!(checked > 10, "only {checked} subcommands checked");

        // A nested subcommand inherits the global too.
        let cli = Cli::try_parse_from(["deacon", "trust", "list", "-vv"]).expect("parses");
        assert_eq!(cli.verbose, 2);
    }

    /// BEAD-11-T03: --log-format json must auto-force PTY allocation so the
    /// downstream ExecArgs.force_tty_if_json is true even without the explicit flag.
    ///
    /// Both fields now read the environment via clap `env=` (#180), so the env is
    /// pinned explicitly to keep the assertion deterministic under any test runner.
    #[test]
    fn test_json_log_format_implies_force_tty() {
        temp_env::with_vars(
            [
                ("DEACON_LOG_FORMAT", None::<&str>),
                ("DEACON_FORCE_TTY_IF_JSON", None::<&str>),
            ],
            || {
                let cli = Cli::parse_from(["deacon", "--log-format", "json"]);
                assert!(cli.is_json_log_format());
                assert!(!cli.force_tty_if_json); // user didn't pass the explicit flag
                // The dispatch site ORs these two together; the test of that wiring
                // is here at the source of truth (cli.is_json_log_format()) since
                // dispatch is async and harder to unit-test in isolation.
                let effective_force_tty = cli.force_tty_if_json || cli.is_json_log_format();
                assert!(effective_force_tty);
            },
        );
    }

    /// Inverse: explicit --log-format text leaves the auto-derive off.
    #[test]
    fn test_text_log_format_does_not_imply_force_tty() {
        temp_env::with_vars(
            [
                ("DEACON_LOG_FORMAT", None::<&str>),
                ("DEACON_FORCE_TTY_IF_JSON", None::<&str>),
            ],
            || {
                let cli = Cli::parse_from(["deacon", "--log-format", "text"]);
                assert!(!cli.is_json_log_format());
                let effective_force_tty = cli.force_tty_if_json || cli.is_json_log_format();
                assert!(!effective_force_tty);
            },
        );
    }

    /// Explicit --force-tty-if-json still works without --log-format json.
    #[test]
    fn test_explicit_force_tty_without_json_log_format() {
        temp_env::with_var_unset("DEACON_LOG_FORMAT", || {
            let cli = Cli::parse_from(["deacon", "--force-tty-if-json"]);
            assert!(cli.force_tty_if_json);
            assert!(!cli.is_json_log_format());
        });
    }

    // --- #180 Category B (part 2): clap-native env= for --log-format / --force-tty-if-json ---

    #[test]
    fn test_log_format_defaults_none() {
        temp_env::with_var_unset("DEACON_LOG_FORMAT", || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.log_format, None);
            assert!(!cli.is_json_log_format());
        });
    }

    #[test]
    fn test_log_format_reads_env_var() {
        temp_env::with_var("DEACON_LOG_FORMAT", Some("json"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.log_format, Some(LogFormat::Json));
            assert!(cli.is_json_log_format());
        });
    }

    #[test]
    fn test_log_format_flag_beats_env_var() {
        temp_env::with_var("DEACON_LOG_FORMAT", Some("json"), || {
            let cli = Cli::parse_from(["deacon", "--log-format", "text"]);
            assert_eq!(cli.log_format, Some(LogFormat::Text));
            assert!(!cli.is_json_log_format());
        });
    }

    #[test]
    fn test_force_tty_reads_env_var() {
        temp_env::with_var("DEACON_FORCE_TTY_IF_JSON", Some("true"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert!(cli.force_tty_if_json);
        });
    }

    #[test]
    fn test_force_tty_env_falsey_stays_off() {
        temp_env::with_var("DEACON_FORCE_TTY_IF_JSON", Some("false"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert!(!cli.force_tty_if_json);
        });
    }

    /// Helper for the BEAD-07 tests: parse an exec invocation and pull out the
    /// remote_env vector so each assertion can be a one-liner.
    fn parse_exec_remote_env(args: &[&str]) -> Vec<String> {
        let cli = Cli::parse_from(args);
        match cli.command {
            Some(Commands::Exec { remote_env, .. }) => remote_env,
            other => panic!("expected Exec, got {:?}", other.is_some()),
        }
    }

    /// #894: `run-user-commands` accepts the reference's `--remote-env`,
    /// `--mount-workspace-git-root` and `--dotfiles-*` flags.
    #[test]
    fn run_user_commands_accepts_the_reference_flags() {
        let cli = Cli::parse_from([
            "deacon",
            "run-user-commands",
            "--remote-env",
            "A=1",
            "--remote-env",
            "B=",
            "--mount-workspace-git-root",
            "false",
            "--dotfiles-repository",
            "owner/dots",
            "--dotfiles-install-command",
            "setup.sh",
            "--dotfiles-target-path",
            "~/d",
        ]);
        match cli.command {
            Some(Commands::RunUserCommands {
                remote_env,
                mount_workspace_git_root,
                dotfiles_repository,
                dotfiles_install_command,
                dotfiles_target_path,
                ..
            }) => {
                assert_eq!(remote_env, vec!["A=1".to_string(), "B=".to_string()]);
                assert!(!mount_workspace_git_root);
                assert_eq!(dotfiles_repository.as_deref(), Some("owner/dots"));
                assert_eq!(dotfiles_install_command.as_deref(), Some("setup.sh"));
                assert_eq!(dotfiles_target_path.as_deref(), Some("~/d"));
            }
            other => panic!("expected RunUserCommands, got {:?}", other.is_some()),
        }

        match Cli::parse_from(["deacon", "run-user-commands"]).command {
            Some(Commands::RunUserCommands {
                mount_workspace_git_root,
                ..
            }) => assert!(
                mount_workspace_git_root,
                "defaults to true, as in the reference"
            ),
            other => panic!("expected RunUserCommands, got {:?}", other.is_some()),
        }
    }

    fn parse_exec_command(args: &[&str]) -> Vec<String> {
        let cli = Cli::parse_from(args);
        match cli.command {
            Some(Commands::Exec { command, .. }) => command,
            other => panic!("expected Exec, got {:?}", other.is_some()),
        }
    }

    /// Trailing flags belonging to the target command must pass through verbatim
    /// (no `--` separator required), matching the reference devcontainer CLI.
    #[test]
    fn test_exec_passes_trailing_flags_to_command() {
        // `deacon exec --workspace-folder X node --version` -> command = [node, --version]
        let command = parse_exec_command(&[
            "deacon",
            "exec",
            "--workspace-folder",
            "/tmp",
            "node",
            "--version",
        ]);
        assert_eq!(command, vec!["node".to_string(), "--version".to_string()]);

        // Multiple trailing flags, including ones that look like deacon options.
        let command = parse_exec_command(&[
            "deacon",
            "exec",
            "--container-id",
            "abc",
            "ls",
            "-la",
            "--color=always",
        ]);
        assert_eq!(
            command,
            vec![
                "ls".to_string(),
                "-la".to_string(),
                "--color=always".to_string()
            ]
        );
    }

    /// The explicit `--` separator form keeps working alongside the implicit one.
    #[test]
    fn test_exec_double_dash_separator_still_works() {
        let command = parse_exec_command(&[
            "deacon",
            "exec",
            "--container-id",
            "abc",
            "--",
            "printenv",
            "--help",
        ]);
        assert_eq!(command, vec!["printenv".to_string(), "--help".to_string()]);
    }

    /// BEAD-07-T01: --remote-env populates the remote_env field.
    #[test]
    fn test_remote_env_primary_flag_populates_field() {
        let env = parse_exec_remote_env(&[
            "deacon",
            "exec",
            "--container-id",
            "abc",
            "--remote-env",
            "FOO=BAR",
            "--",
            "true",
        ]);
        assert_eq!(env, vec!["FOO=BAR".to_string()]);
    }

    /// BEAD-07-T02: --remote-env accepts empty values (KEY=).
    #[test]
    fn test_remote_env_accepts_empty_value() {
        let env = parse_exec_remote_env(&[
            "deacon",
            "exec",
            "--container-id",
            "abc",
            "--remote-env",
            "FOO=",
            "--",
            "true",
        ]);
        assert_eq!(env, vec!["FOO=".to_string()]);
        // Downstream parsing must also accept the empty value.
        let parsed = crate::commands::shared::NormalizedRemoteEnv::parse("FOO=").unwrap();
        assert_eq!(parsed.name, "FOO");
        assert_eq!(parsed.value, "");
    }

    /// BEAD-07-T03: the legacy --env hidden alias maps to the same field.
    #[test]
    fn test_remote_env_legacy_env_alias_still_works() {
        let env = parse_exec_remote_env(&[
            "deacon",
            "exec",
            "--container-id",
            "abc",
            "--env",
            "FOO=BAR",
            "--",
            "true",
        ]);
        assert_eq!(env, vec!["FOO=BAR".to_string()]);
    }

    /// BEAD-07-T04: --id-label rejects empty values (KEY= is invalid).
    /// Selector validation lives in ContainerSelector::parse_labels; surfaced here
    /// so the failure mode is documented at the CLI surface.
    #[test]
    fn test_id_label_rejects_empty_value() {
        use deacon_core::container::ContainerSelector;
        let result = ContainerSelector::new(None, vec!["key=".to_string()], None, None);
        assert!(
            result.is_err(),
            "id-label with empty value should be rejected; got: {:?}",
            result.ok()
        );
    }

    /// BEAD-07-T05: --id-label accepts non-empty key=value.
    #[test]
    fn test_id_label_accepts_non_empty_value() {
        use deacon_core::container::ContainerSelector;
        let result = ContainerSelector::new(None, vec!["key=val".to_string()], None, None);
        assert!(
            result.is_ok(),
            "id-label key=val should be accepted: {:?}",
            result.err()
        );
    }

    /// Every command in `DEACON_ONLY_COMMANDS` exists and carries the `[deacon]` marker,
    /// and no command outside the table carries it — so the table and `--help` cannot drift.
    #[test]
    fn deacon_only_table_matches_marked_commands() {
        use clap::CommandFactory;
        fn walk(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
            for sub in cmd.get_subcommands() {
                let path = if prefix.is_empty() {
                    sub.get_name().to_string()
                } else {
                    format!("{prefix} {}", sub.get_name())
                };
                let about = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
                if about.ends_with(&format!(" {DEACON_ONLY_MARKER}")) || about == DEACON_ONLY_MARKER
                {
                    out.push(path.clone());
                }
                assert!(
                    about.matches(DEACON_ONLY_MARKER).count() <= 1,
                    "`{path}` carries the marker more than once: {about}"
                );
                walk(sub, &path, out);
            }
        }
        let root = Cli::command();
        let mut marked = Vec::new();
        walk(&root, "", &mut marked);
        let mut expected: Vec<String> =
            DEACON_ONLY_COMMANDS.iter().map(|s| s.to_string()).collect();
        for path in &expected {
            let mut cur = &root;
            for seg in path.split(' ') {
                cur = cur.find_subcommand(seg).unwrap_or_else(|| {
                    panic!("DEACON_ONLY_COMMANDS names `{path}`, which does not exist")
                });
            }
        }
        expected.sort();
        marked.sort();
        assert_eq!(
            marked, expected,
            "commands carrying the marker != DEACON_ONLY_COMMANDS"
        );

        let help = root.clone().render_help().to_string();
        assert!(
            help.contains(DEACON_ONLY_LEGEND),
            "top-level help lacks the legend: {help}"
        );
        assert!(
            help.contains("doctor")
                && help.contains(&format!("support bundle creation {DEACON_ONLY_MARKER}"))
        );
        // Shared commands stay unmarked.
        let up_about = root
            .find_subcommand("up")
            .and_then(|c| c.get_about())
            .map(|a| a.to_string())
            .unwrap_or_default();
        assert!(!up_about.contains(DEACON_ONLY_MARKER));
    }

    /// BEAD-07-T06: --remote-env appears in --help, --env does not.
    /// Render the help text and assert the visibility split.
    #[test]
    fn test_remote_env_help_visibility() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let exec_cmd = cmd
            .find_subcommand_mut("exec")
            .expect("exec subcommand should exist");
        let help = exec_cmd.render_long_help().to_string();
        assert!(
            help.contains("--remote-env"),
            "exec --help should advertise --remote-env: {}",
            help
        );
        // --env is a hidden alias; clap derive's `alias = ...` suppresses it from help.
        assert!(
            !help.contains("--env "),
            "exec --help should NOT show --env: {}",
            help
        );
    }

    #[test]
    fn test_global_flags_custom_values() {
        let cli = Cli::parse_from([
            "deacon",
            "--docker-path",
            "/usr/local/bin/docker",
            "--docker-compose-path",
            "/usr/local/bin/docker-compose",
        ]);
        assert_eq!(cli.docker_path, "/usr/local/bin/docker");
        assert_eq!(cli.docker_compose_path, "/usr/local/bin/docker-compose");
    }

    #[test]
    fn test_terminal_dimensions_both_required() {
        // Should fail if only columns provided
        let result = Cli::try_parse_from(["deacon", "--terminal-columns", "80"]);
        assert!(result.is_err());

        // Should fail if only rows provided
        let result = Cli::try_parse_from(["deacon", "--terminal-rows", "24"]);
        assert!(result.is_err());

        // Should succeed if both provided
        let result = Cli::try_parse_from([
            "deacon",
            "--terminal-columns",
            "80",
            "--terminal-rows",
            "24",
        ]);
        assert!(result.is_ok());
        let cli = result.unwrap();
        assert_eq!(cli.terminal_columns, Some(80));
        assert_eq!(cli.terminal_rows, Some(24));
    }

    /// #985: `run-user-commands` takes the reference's `--mount-git-worktree-common-dir`
    /// and hidden `--skip-feature-auto-mapping`, and `exec` the hidden
    /// `--skip-feature-auto-mapping` (`devContainersSpecCLI.ts`, `runUserCommandsOptions`
    /// and `execOptions`). Both default off, and the hidden one stays out of `--help`.
    #[test]
    fn run_user_commands_and_exec_take_the_worktree_and_auto_mapping_flags() {
        match Cli::parse_from([
            "deacon",
            "run-user-commands",
            "--mount-git-worktree-common-dir",
            "--skip-feature-auto-mapping",
        ])
        .command
        {
            Some(Commands::RunUserCommands {
                mount_git_worktree_common_dir,
                skip_feature_auto_mapping,
                ..
            }) => assert!(mount_git_worktree_common_dir && skip_feature_auto_mapping),
            other => panic!("expected RunUserCommands, got {:?}", other.is_some()),
        }
        assert!(matches!(
            Cli::parse_from(["deacon", "run-user-commands"]).command,
            Some(Commands::RunUserCommands {
                mount_git_worktree_common_dir: false,
                skip_feature_auto_mapping: false,
                ..
            })
        ));

        // The flag is deacon's, not the command's: what follows it still reaches the
        // command verbatim, `--version` included.
        match Cli::parse_from([
            "deacon",
            "exec",
            "--skip-feature-auto-mapping",
            "node",
            "--version",
        ])
        .command
        {
            Some(Commands::Exec {
                skip_feature_auto_mapping,
                command,
                ..
            }) => {
                assert!(skip_feature_auto_mapping);
                assert_eq!(command, vec!["node".to_string(), "--version".to_string()]);
            }
            other => panic!("expected Exec, got {:?}", other.is_some()),
        }
        assert!(matches!(
            Cli::parse_from(["deacon", "exec", "node"]).command,
            Some(Commands::Exec {
                skip_feature_auto_mapping: false,
                ..
            })
        ));

        let mut cmd = <Cli as clap::CommandFactory>::command();
        for sub in ["run-user-commands", "exec"] {
            let help = cmd
                .find_subcommand_mut(sub)
                .expect("subcommand exists")
                .render_long_help()
                .to_string();
            assert!(
                !help.contains("skip-feature-auto-mapping"),
                "`{sub} --help` must not advertise the hidden flag"
            );
        }
        let help = cmd
            .find_subcommand_mut("run-user-commands")
            .expect("subcommand exists")
            .render_long_help()
            .to_string();
        assert!(help.contains("--mount-git-worktree-common-dir"));
    }

    /// The reference's hidden `--omit-syntax-directive` exists on `up` and
    /// `build`, defaults off, and stays out of `--help` as it does there (#732).
    #[test]
    fn omit_syntax_directive_is_a_hidden_up_and_build_flag() {
        let up = Cli::parse_from(["deacon", "up", "--omit-syntax-directive"]);
        assert!(matches!(
            up.command,
            Some(Commands::Up {
                omit_syntax_directive: true,
                ..
            })
        ));
        let build = Cli::parse_from(["deacon", "build", "--omit-syntax-directive"]);
        assert!(matches!(
            build.command,
            Some(Commands::Build {
                omit_syntax_directive: true,
                ..
            })
        ));
        let default = Cli::parse_from(["deacon", "build"]);
        assert!(matches!(
            default.command,
            Some(Commands::Build {
                omit_syntax_directive: false,
                ..
            })
        ));

        let mut cmd = <Cli as clap::CommandFactory>::command();
        for sub in ["up", "build"] {
            let help = cmd
                .find_subcommand_mut(sub)
                .expect("subcommand exists")
                .render_long_help()
                .to_string();
            assert!(
                !help.contains("omit-syntax-directive"),
                "`{sub} --help` must not advertise the hidden flag"
            );
        }
    }

    /// The reference's hidden `--skip-persisting-customizations-from-features` is a
    /// `build` flag only (`devContainersSpecCLI.ts:594`; `up` hardcodes it off), it
    /// defaults off, and it stays out of `--help`.
    #[test]
    fn skip_persisting_customizations_from_features_is_a_hidden_build_flag() {
        let build = Cli::parse_from([
            "deacon",
            "build",
            "--skip-persisting-customizations-from-features",
        ]);
        assert!(matches!(
            build.command,
            Some(Commands::Build {
                skip_persisting_customizations_from_features: true,
                ..
            })
        ));
        let default = Cli::parse_from(["deacon", "build"]);
        assert!(matches!(
            default.command,
            Some(Commands::Build {
                skip_persisting_customizations_from_features: false,
                ..
            })
        ));
        assert!(
            Cli::try_parse_from([
                "deacon",
                "up",
                "--skip-persisting-customizations-from-features"
            ])
            .is_err(),
            "the reference has no such `up` flag"
        );

        let mut cmd = <Cli as clap::CommandFactory>::command();
        let help = cmd
            .find_subcommand_mut("build")
            .expect("subcommand exists")
            .render_long_help()
            .to_string();
        assert!(!help.contains("skip-persisting-customizations-from-features"));
    }

    #[test]
    fn test_validate_rejects_zero_dimensions() {
        // Zero columns should fail
        let cli = Cli::parse_from(["deacon", "--terminal-columns", "0", "--terminal-rows", "24"]);
        assert!(cli.validate().is_err());

        // Zero rows should fail
        let cli = Cli::parse_from(["deacon", "--terminal-columns", "80", "--terminal-rows", "0"]);
        assert!(cli.validate().is_err());

        // Both zero should fail
        let cli = Cli::parse_from(["deacon", "--terminal-columns", "0", "--terminal-rows", "0"]);
        assert!(cli.validate().is_err());
    }

    #[test]
    fn test_validate_accepts_positive_dimensions() {
        let cli = Cli::parse_from([
            "deacon",
            "--terminal-columns",
            "80",
            "--terminal-rows",
            "24",
        ]);
        assert!(cli.validate().is_ok());
    }

    #[test]
    fn test_validate_accepts_no_dimensions() {
        let cli = Cli::parse_from(["deacon"]);
        assert!(cli.validate().is_ok());
    }

    /// `--trust-workspace` is a global flag.
    #[test]
    fn test_trust_workspace_global_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--trust-workspace"]);
        assert!(cli.trust_workspace);
        assert!(!cli.trust_workspace_persist);
    }

    /// `--trust-workspace-persist` is a separate global flag.
    #[test]
    fn test_trust_workspace_persist_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--trust-workspace-persist"]);
        assert!(!cli.trust_workspace);
        assert!(cli.trust_workspace_persist);
    }

    /// Both trust flags cannot be combined — clap enforces mutual exclusion.
    #[test]
    fn test_trust_workspace_flags_are_mutually_exclusive() {
        let result =
            Cli::try_parse_from(["deacon", "--trust-workspace", "--trust-workspace-persist"]);
        assert!(
            result.is_err(),
            "expected mutual-exclusion error, got: {:?}",
            result.ok()
        );
    }

    /// Default state: neither trust flag is set.
    #[test]
    fn test_trust_workspace_default_off() {
        let cli = Cli::parse_from(["deacon"]);
        assert!(!cli.trust_workspace);
        assert!(!cli.trust_workspace_persist);
    }

    #[test]
    fn test_global_flags_with_subcommand() {
        let cli = Cli::parse_from([
            "deacon",
            "--docker-path",
            "/custom/docker",
            "--terminal-columns",
            "120",
            "--terminal-rows",
            "30",
            "build",
        ]);
        assert_eq!(cli.docker_path, "/custom/docker");
        assert_eq!(cli.terminal_columns, Some(120));
        assert_eq!(cli.terminal_rows, Some(30));
        assert!(matches!(cli.command, Some(Commands::Build { .. })));
    }

    #[test]
    fn test_override_config_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--override-config", "/tmp/o.json"]);
        assert_eq!(cli.override_config, Some(PathBuf::from("/tmp/o.json")));
    }

    #[test]
    fn test_override_config_defaults_none() {
        temp_env::with_var_unset("DEACON_OVERRIDE_CONFIG", || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.override_config, None);
        });
    }

    #[test]
    fn test_override_config_reads_env_var() {
        temp_env::with_var("DEACON_OVERRIDE_CONFIG", Some("/tmp/from-env.json"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(
                cli.override_config,
                Some(PathBuf::from("/tmp/from-env.json"))
            );
        });
    }

    #[test]
    fn test_override_config_flag_beats_env_var() {
        temp_env::with_var("DEACON_OVERRIDE_CONFIG", Some("/tmp/from-env.json"), || {
            let cli = Cli::parse_from(["deacon", "--override-config", "/tmp/from-flag.json"]);
            assert_eq!(
                cli.override_config,
                Some(PathBuf::from("/tmp/from-flag.json"))
            );
        });
    }

    // --- #180 Category B: clap-native env= migrations ---

    #[test]
    fn test_runtime_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--runtime", "podman"]);
        assert_eq!(cli.runtime, Some(RuntimeOption::Podman));
    }

    #[test]
    fn test_runtime_defaults_none() {
        temp_env::with_var_unset("DEACON_CONTAINER_RUNTIME", || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.runtime, None);
        });
    }

    #[test]
    fn test_runtime_reads_env_var() {
        temp_env::with_var("DEACON_CONTAINER_RUNTIME", Some("podman"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.runtime, Some(RuntimeOption::Podman));
        });
    }

    #[test]
    fn test_runtime_flag_beats_env_var() {
        temp_env::with_var("DEACON_CONTAINER_RUNTIME", Some("podman"), || {
            let cli = Cli::parse_from(["deacon", "--runtime", "docker"]);
            assert_eq!(cli.runtime, Some(RuntimeOption::Docker));
        });
    }

    #[test]
    fn test_no_redact_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--no-redact"]);
        assert!(cli.no_redact);
    }

    #[test]
    fn test_no_redact_defaults_false() {
        temp_env::with_var_unset("DEACON_NO_REDACT", || {
            let cli = Cli::parse_from(["deacon"]);
            assert!(!cli.no_redact);
        });
    }

    #[test]
    fn test_no_redact_reads_env_var() {
        temp_env::with_var("DEACON_NO_REDACT", Some("true"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert!(cli.no_redact);
        });
    }

    #[test]
    fn test_log_level_flag_parses() {
        let cli = Cli::parse_from(["deacon", "--log-level", "debug"]);
        assert_eq!(cli.log_level, LogLevel::Debug);
    }

    #[test]
    fn test_log_level_defaults_warn() {
        temp_env::with_var_unset("DEACON_LOG_LEVEL", || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.log_level, LogLevel::Warn);
        });
    }

    #[test]
    fn test_log_level_reads_env_var() {
        temp_env::with_var("DEACON_LOG_LEVEL", Some("trace"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.log_level, LogLevel::Trace);
        });
    }

    #[test]
    fn test_log_level_flag_beats_env_var() {
        temp_env::with_var("DEACON_LOG_LEVEL", Some("trace"), || {
            let cli = Cli::parse_from(["deacon", "--log-level", "error"]);
            assert_eq!(cli.log_level, LogLevel::Error);
        });
    }

    // --- #180 Category A: net-new env= on existing flags ---

    #[test]
    fn test_workspace_folder_reads_env_var() {
        temp_env::with_var("DEACON_WORKSPACE_FOLDER", Some("/tmp/ws"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.workspace_folder, Some(PathBuf::from("/tmp/ws")));
        });
    }

    #[test]
    fn test_workspace_folder_flag_beats_env_var() {
        temp_env::with_var("DEACON_WORKSPACE_FOLDER", Some("/tmp/from-env"), || {
            let cli = Cli::parse_from(["deacon", "--workspace-folder", "/tmp/from-flag"]);
            assert_eq!(cli.workspace_folder, Some(PathBuf::from("/tmp/from-flag")));
        });
    }

    #[test]
    fn test_config_reads_env_var() {
        temp_env::with_var("DEACON_CONFIG", Some("/tmp/dc.json"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.config, Some(PathBuf::from("/tmp/dc.json")));
        });
    }

    #[test]
    fn test_secrets_file_reads_env_var() {
        temp_env::with_var("DEACON_SECRETS_FILE", Some("/tmp/secrets.env"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.secrets_file, vec![PathBuf::from("/tmp/secrets.env")]);
        });
    }

    #[test]
    fn test_docker_path_reads_env_var() {
        temp_env::with_var("DEACON_DOCKER_PATH", Some("/usr/local/bin/docker"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.docker_path, "/usr/local/bin/docker");
        });
    }

    #[test]
    fn test_docker_path_flag_beats_env_var() {
        temp_env::with_var("DEACON_DOCKER_PATH", Some("/from/env"), || {
            let cli = Cli::parse_from(["deacon", "--docker-path", "/from/flag"]);
            assert_eq!(cli.docker_path, "/from/flag");
        });
    }

    #[test]
    fn test_docker_compose_path_reads_env_var() {
        temp_env::with_var("DEACON_DOCKER_COMPOSE_PATH", Some("/opt/compose"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.docker_compose_path, "/opt/compose");
        });
    }

    /// The effective `--docker-arg` values of a parsed command line: before the
    /// subcommand, then after it — what the dispatcher hands each command.
    fn effective_docker_args(cli: &Cli) -> Vec<String> {
        let after = match &cli.command {
            Some(
                Commands::Up {
                    docker_arg_opts, ..
                }
                | Commands::Build {
                    docker_arg_opts, ..
                }
                | Commands::Exec {
                    docker_arg_opts, ..
                }
                | Commands::ReadConfiguration {
                    docker_arg_opts, ..
                }
                | Commands::Upgrade {
                    docker_arg_opts, ..
                }
                | Commands::SetUp {
                    docker_arg_opts, ..
                }
                | Commands::RunUserCommands {
                    docker_arg_opts, ..
                }
                | Commands::Down {
                    docker_arg_opts, ..
                }
                | Commands::ForwardDaemon {
                    docker_arg_opts, ..
                },
            ) => docker_arg_opts.docker_arg.clone(),
            _ => Vec::new(),
        };
        [cli.docker_arg.clone(), after].concat()
    }

    /// `--docker-arg` is repeatable, keeps its order, takes hyphen-led values in the
    /// `=` form, and is accepted before AND after the subcommand in one invocation
    /// without either half being dropped (#813) — the case a clap `global` Vec gets
    /// wrong, which is why the flag is not one.
    #[test]
    fn docker_arg_is_repeatable_and_ordered_in_either_position() {
        let cli = Cli::parse_from([
            "deacon",
            "--docker-arg=-H",
            "up",
            "--docker-arg",
            "unix:///tmp/other.sock",
            "--docker-arg=--log-level=debug",
        ]);
        assert_eq!(
            effective_docker_args(&cli),
            ["-H", "unix:///tmp/other.sock", "--log-level=debug"]
        );
        let after_only = Cli::parse_from([
            "deacon",
            "exec",
            "--docker-arg=-H",
            "--docker-arg=x",
            "true",
        ]);
        assert_eq!(effective_docker_args(&after_only), ["-H", "x"]);
        assert!(effective_docker_args(&Cli::parse_from(["deacon", "up"])).is_empty());
    }

    /// A hyphen-led value in the SPACE form is not swallowed as the value: it is
    /// refused, as the reference refuses it ("Not enough arguments following:
    /// docker-arg", measured at 0.92.0), rather than silently eating a real flag.
    #[test]
    fn docker_arg_space_form_does_not_swallow_a_short_flag() {
        assert!(Cli::try_parse_from(["deacon", "up", "--docker-arg", "-H", "x"]).is_err());
    }

    /// `--docker-arg` has no environment variable: the reference has none, and
    /// none is invented here.
    #[test]
    fn docker_arg_reads_no_environment_variable() {
        temp_env::with_var("DEACON_DOCKER_ARG", Some("-H"), || {
            assert!(effective_docker_args(&Cli::parse_from(["deacon", "up"])).is_empty());
        });
    }

    /// Every subcommand that runs the container CLI accepts `--docker-arg` in
    /// either position; every other one refuses it in either position instead of
    /// accepting and dropping it — after the subcommand at parse time, as the
    /// reference does, and before it at dispatch.
    #[test]
    fn docker_arg_is_refused_where_it_would_be_dropped() {
        for honored in [
            vec!["up"],
            vec!["build"],
            vec!["exec", "true"],
            vec!["read-configuration"],
            vec!["run-user-commands"],
            vec!["set-up", "--container-id", "abc"],
            vec!["down"],
            vec!["upgrade"],
        ] {
            let mut before = vec!["deacon", "--docker-arg=-H"];
            before.extend(honored.iter().copied());
            assert_eq!(
                Cli::parse_from(before).docker_arg_refusal(),
                None,
                "{honored:?}"
            );

            let mut after = vec!["deacon", honored[0], "--docker-arg=-H"];
            after.extend(honored[1..].iter().copied());
            let cli = Cli::try_parse_from(&after)
                .unwrap_or_else(|e| panic!("{after:?} must accept --docker-arg: {e}"));
            assert_eq!(effective_docker_args(&cli), ["-H"], "{after:?}");
        }
        for name in ["doctor", "outdated", "clean"] {
            let refusal = Cli::parse_from(["deacon", "--docker-arg=-H", name])
                .docker_arg_refusal()
                .unwrap_or_else(|| panic!("`{name}` must refuse --docker-arg"));
            assert!(refusal.contains(&format!("`deacon {name}`")), "{refusal}");
            assert!(
                Cli::try_parse_from(["deacon", name, "--docker-arg=-H"]).is_err(),
                "`{name} --docker-arg` must be a parse error"
            );
        }
        assert_eq!(
            Cli::parse_from(["deacon", "doctor"]).docker_arg_refusal(),
            None
        );
    }

    #[test]
    fn test_default_user_env_probe_reads_env_var() {
        temp_env::with_var(
            "DEACON_DEFAULT_USER_ENV_PROBE",
            Some("interactiveShell"),
            || {
                let cli = Cli::parse_from(["deacon"]);
                assert_eq!(
                    cli.default_user_env_probe,
                    DefaultUserEnvProbe::InteractiveShell
                );
            },
        );
    }

    #[test]
    fn test_default_user_env_probe_flag_beats_env_var() {
        temp_env::with_var(
            "DEACON_DEFAULT_USER_ENV_PROBE",
            Some("interactiveShell"),
            || {
                let cli = Cli::parse_from(["deacon", "--default-user-env-probe", "none"]);
                assert_eq!(cli.default_user_env_probe, DefaultUserEnvProbe::None);
            },
        );
    }

    #[test]
    fn test_merge_config_is_repeatable_and_ordered() {
        let cli = Cli::parse_from([
            "deacon",
            "--merge-config",
            "/tmp/a.json",
            "--merge-config",
            "/tmp/b.json",
        ]);
        assert_eq!(
            cli.merge_config,
            vec![PathBuf::from("/tmp/a.json"), PathBuf::from("/tmp/b.json")]
        );
    }

    #[test]
    fn test_merge_config_defaults_empty() {
        temp_env::with_var_unset("DEACON_MERGE_CONFIG", || {
            let cli = Cli::parse_from(["deacon"]);
            assert!(cli.merge_config.is_empty());
        });
    }

    #[test]
    fn test_merge_config_reads_env_var_single_path() {
        temp_env::with_var("DEACON_MERGE_CONFIG", Some("/tmp/from-env.json"), || {
            let cli = Cli::parse_from(["deacon"]);
            assert_eq!(cli.merge_config, vec![PathBuf::from("/tmp/from-env.json")]);
        });
    }

    #[test]
    fn test_merge_config_flag_beats_env_var() {
        temp_env::with_var("DEACON_MERGE_CONFIG", Some("/tmp/from-env.json"), || {
            let cli = Cli::parse_from(["deacon", "--merge-config", "/tmp/from-flag.json"]);
            assert_eq!(cli.merge_config, vec![PathBuf::from("/tmp/from-flag.json")]);
        });
    }

    // -- templates apply: the reference CLI's flags (#899) ---------------------------

    fn templates_apply(cli: Cli) -> TemplateCommands {
        match cli.command {
            Some(Commands::Templates { command }) => command,
            other => panic!("expected `templates`, got {other:?}"),
        }
    }

    #[test]
    fn templates_apply_accepts_the_reference_invocation() {
        let cli = Cli::try_parse_with_sources([
            "deacon",
            "templates",
            "apply",
            "-w",
            "out",
            "-t",
            "ghcr.io/devcontainers/templates/alpine:3",
            "-a",
            r#"{"imageVariant":"3.20"}"#,
            "-f",
            "[]",
            "--tmp-dir",
            "scratch",
            "--omit-paths",
            "[]",
        ])
        .expect("the reference's short flags parse");
        let TemplateCommands::Apply {
            template,
            template_id,
            template_args,
            features,
            workspace_folder_short,
            tmp_dir,
            output,
            ..
        } = templates_apply(cli)
        else {
            panic!("expected apply");
        };
        assert_eq!(template, None);
        assert_eq!(
            template_id.as_deref(),
            Some("ghcr.io/devcontainers/templates/alpine:3")
        );
        assert_eq!(template_args.as_deref(), Some(r#"{"imageVariant":"3.20"}"#));
        assert_eq!(features.as_deref(), Some("[]"));
        assert_eq!(workspace_folder_short, Some(PathBuf::from("out")));
        assert_eq!(tmp_dir, Some(PathBuf::from("scratch")));
        assert_eq!(output, None);
    }

    #[test]
    fn templates_apply_long_flags_and_a_typed_workspace_folder() {
        for args in [
            vec![
                "deacon",
                "templates",
                "apply",
                "--workspace-folder",
                "out",
                "--template-id",
                "./tmpl",
                "--template-args",
                "{}",
                "--features",
                "[]",
            ],
            // A global flag may also come before the subcommand.
            vec![
                "deacon",
                "--workspace-folder",
                "out",
                "templates",
                "apply",
                "--template-id",
                "./tmpl",
            ],
        ] {
            let cli = Cli::try_parse_with_sources(args.clone()).expect("parses");
            assert!(cli.workspace_folder_from_command_line, "{args:?}");
            assert_eq!(cli.workspace_folder, Some(PathBuf::from("out")));
        }
    }

    #[test]
    fn templates_apply_keeps_the_positional_template() {
        let cli = Cli::try_parse_with_sources([
            "deacon",
            "templates",
            "apply",
            "./tmpl",
            "--output",
            "out",
            "--option",
            "a=b",
        ])
        .expect("deacon's own form still parses");
        let TemplateCommands::Apply {
            template,
            template_id,
            output,
            option,
            ..
        } = templates_apply(cli)
        else {
            panic!("expected apply");
        };
        assert_eq!(template.as_deref(), Some("./tmpl"));
        assert_eq!(template_id, None);
        assert_eq!(output.as_deref(), Some("out"));
        assert_eq!(option, vec!["a=b".to_string()]);
    }

    #[test]
    fn templates_apply_refuses_both_forms_of_one_input() {
        let refused = [
            // No template at all: one of the two forms is required.
            vec!["deacon", "templates", "apply"],
            // The template both ways.
            vec![
                "deacon",
                "templates",
                "apply",
                "./a",
                "--template-id",
                "./b",
            ],
            // The target folder both ways.
            vec![
                "deacon",
                "templates",
                "apply",
                "./a",
                "--output",
                "x",
                "-w",
                "y",
            ],
            vec![
                "deacon",
                "templates",
                "apply",
                "./a",
                "--output",
                "x",
                "--workspace-folder",
                "y",
            ],
            vec![
                "deacon",
                "--workspace-folder",
                "y",
                "templates",
                "apply",
                "./a",
                "-w",
                "x",
            ],
        ];
        for args in refused {
            let err = Cli::try_parse_with_sources(args.clone())
                .err()
                .unwrap_or_else(|| panic!("{args:?} must be refused"));
            assert_eq!(err.exit_code(), 2, "a usage error: {args:?}");
        }
    }

    #[test]
    fn templates_apply_ignores_the_workspace_folder_variable() {
        temp_env::with_var("DEACON_WORKSPACE_FOLDER", Some("/tmp/from-env"), || {
            let cli = Cli::try_parse_with_sources([
                "deacon",
                "templates",
                "apply",
                "./tmpl",
                "--output",
                "out",
            ])
            .expect("the variable does not conflict with --output");
            assert!(!cli.workspace_folder_from_command_line);
            assert_eq!(cli.workspace_folder, Some(PathBuf::from("/tmp/from-env")));
        });
    }

    fn parse_strictness(args: &[&str], env: Option<&str>, setting: Option<&str>) -> Strictness {
        let dir = tempfile::TempDir::new().unwrap();
        if let Some(json) = setting {
            std::fs::write(dir.path().join("settings.json"), json).unwrap();
        }
        let folder = dir.path().to_str().unwrap().to_string();
        temp_env::with_var("DEACON_STRICT", env, || {
            let mut argv = vec!["deacon", "--user-data-folder", folder.as_str()];
            argv.extend_from_slice(args);
            argv.push("doctor");
            Cli::try_parse_with_sources(argv)
                .expect("parses")
                .strictness()
                .expect("resolves")
        })
    }

    use deacon_core::strict::Strictness;

    #[test]
    fn strictness_defaults_to_reference() {
        assert_eq!(parse_strictness(&[], None, None), Strictness::Reference);
    }

    #[test]
    fn strict_flag_turns_strict_mode_on() {
        assert_eq!(
            parse_strictness(&["--strict"], None, None),
            Strictness::Strict
        );
    }

    #[test]
    fn deacon_strict_env_accepts_boolish_values() {
        for on in ["1", "true", "yes", "on"] {
            assert_eq!(
                parse_strictness(&[], Some(on), None),
                Strictness::Strict,
                "{on}"
            );
        }
        for off in ["0", "false", "no", "off"] {
            assert_eq!(
                parse_strictness(&[], Some(off), None),
                Strictness::Reference,
                "{off}"
            );
        }
    }

    #[test]
    fn deacon_strict_env_rejects_a_typo() {
        temp_env::with_var("DEACON_STRICT", Some("ture"), || {
            assert!(Cli::try_parse_with_sources(["deacon", "doctor"]).is_err());
        });
    }

    #[test]
    fn strict_setting_applies_below_flag_and_env() {
        let on = Some(r#"{"strict": true}"#);
        assert_eq!(parse_strictness(&[], None, on), Strictness::Strict);
        // An explicit DEACON_STRICT=false overrides the setting for one run.
        assert_eq!(
            parse_strictness(&[], Some("false"), on),
            Strictness::Reference
        );
        let off = Some(r#"{"strict": false}"#);
        assert_eq!(
            parse_strictness(&["--strict"], None, off),
            Strictness::Strict
        );
        assert_eq!(parse_strictness(&[], Some("1"), off), Strictness::Strict);
    }

    /// #951: a `--docker-path` / `--docker-compose-path` that is a path is resolved
    /// against the directory deacon was run from, once, so every call runs the same
    /// binary; a bare name stays a `PATH` lookup.
    #[test]
    fn program_paths_are_absolutized_against_the_cwd_and_bare_names_are_kept() {
        let cwd = std::env::current_dir().unwrap();
        // Join component by component so the expectation uses the host's
        // separator, as the absolutized path does (`bin\docker` on Windows).
        let in_cwd = |rel: &str| {
            rel.split('/')
                .fold(cwd.clone(), |path, part| path.join(part))
                .to_str()
                .unwrap()
                .to_string()
        };

        let mut cli = Cli::parse_from([
            "deacon",
            "--docker-path",
            "./bin/docker",
            "--docker-compose-path",
            "bin/compose",
            "build",
        ]);
        cli.absolutize_config_paths();
        assert_eq!(cli.docker_path, in_cwd("bin/docker"));
        assert_eq!(cli.docker_compose_path, in_cwd("bin/compose"));

        let mut cli = Cli::parse_from([
            "deacon",
            "--docker-path",
            "podman",
            "--docker-compose-path",
            "docker-compose",
            "build",
        ]);
        cli.absolutize_config_paths();
        assert_eq!(cli.docker_path, "podman");
        assert_eq!(cli.docker_compose_path, "docker-compose");
    }

    /// #934: a relative `--env-file` is resolved against the directory deacon was
    /// run from, on every subcommand that takes it, because `docker compose` runs
    /// from the workspace folder and would otherwise resolve it there.
    #[test]
    fn env_file_is_absolutized_against_the_cwd_on_every_subcommand() {
        let cwd = std::env::current_dir().unwrap();
        for subcommand in ["up", "build", "exec"] {
            let mut argv = vec!["deacon", subcommand, "--env-file", "rel/x.env"];
            if subcommand == "exec" {
                argv.push("true");
            }
            let mut cli = Cli::parse_from(argv);
            cli.absolutize_config_paths();
            let env_file = match cli.command {
                Some(Commands::Up { env_file, .. })
                | Some(Commands::Build { env_file, .. })
                | Some(Commands::Exec { env_file, .. }) => env_file,
                _ => unreachable!("parsed {subcommand}"),
            };
            assert_eq!(
                env_file,
                vec![cwd.join("rel").join("x.env")],
                "{subcommand} --env-file"
            );
        }
    }
}

/// The reference's yargs spellings (#983): camelCase names, booleans with a value, `--no-*`.
#[cfg(test)]
mod reference_spelling_tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_with_sources(args.iter().copied())
            .unwrap_or_else(|e| panic!("{args:?} should parse: {e}"))
    }

    fn up(cli: Cli) -> (bool, bool, bool) {
        match cli.command {
            Some(Commands::Up {
                remove_existing_container,
                mount_workspace_git_root,
                skip_feature_auto_mapping,
                ..
            }) => (
                remove_existing_container,
                mount_workspace_git_root,
                skip_feature_auto_mapping,
            ),
            other => panic!("expected `up`, got {other:?}"),
        }
    }

    fn build_push(cli: Cli) -> bool {
        match cli.command {
            Some(Commands::Build { push, .. }) => push,
            other => panic!("expected `build`, got {other:?}"),
        }
    }

    /// Every kebab-case long option of every subcommand has its camelCase spelling, so a
    /// flag added later cannot miss it.
    #[test]
    fn every_kebab_case_option_has_its_camel_case_alias() {
        fn walk(cmd: &clap::Command, path: &str, checked: &mut usize) {
            for arg in cmd.get_arguments() {
                let Some(long) = arg.get_long() else { continue };
                let Some(camel) = reference_spellings::camel_case(long) else {
                    continue;
                };
                let aliases = arg.get_all_aliases().unwrap_or_default();
                assert!(
                    aliases.contains(&camel.as_str()),
                    "`{path} --{long}` has no `--{camel}` alias"
                );
                *checked += 1;
            }
            for sub in cmd.get_subcommands() {
                walk(sub, &format!("{path} {}", sub.get_name()), checked);
            }
        }
        let mut checked = 0;
        walk(
            &<Cli as clap::CommandFactory>::command(),
            "deacon",
            &mut checked,
        );
        assert!(checked > 50, "only {checked} options checked");
    }

    #[test]
    fn camel_case_options_parse_like_kebab_case_ones() {
        let cli = parse(&[
            "deacon",
            "up",
            "--workspaceFolder",
            "/w",
            "--skipFeatureAutoMapping",
            "--removeExistingContainer",
        ]);
        assert_eq!(cli.workspace_folder, Some(PathBuf::from("/w")));
        assert!(cli.workspace_folder_from_command_line);
        assert_eq!(up(cli), (true, true, true));
    }

    #[test]
    fn a_switch_takes_an_optional_true_or_false() {
        for (args, expected) in [
            (&["deacon", "build", "--push"][..], true),
            (&["deacon", "build", "--push", "true"][..], true),
            (&["deacon", "build", "--push=true"][..], true),
            (&["deacon", "build", "--push", "false"][..], false),
            (&["deacon", "build", "--push=false"][..], false),
            (&["deacon", "build"][..], false),
        ] {
            assert_eq!(build_push(parse(args)), expected, "{args:?}");
        }
    }

    #[test]
    fn a_valued_boolean_takes_its_bare_and_valued_forms() {
        for (args, expected) in [
            (&["deacon", "up"][..], true),
            (&["deacon", "up", "--mount-workspace-git-root"][..], true),
            (
                &["deacon", "up", "--mount-workspace-git-root", "false"][..],
                false,
            ),
            (
                &["deacon", "up", "--mount-workspace-git-root=false"][..],
                false,
            ),
            (
                &["deacon", "up", "--mountWorkspaceGitRoot", "false"][..],
                false,
            ),
            (
                &[
                    "deacon",
                    "up",
                    "--mount-workspace-git-root",
                    "--remove-existing-container",
                ][..],
                true,
            ),
        ] {
            assert_eq!(up(parse(args)).1, expected, "{args:?}");
        }
    }

    /// The reference turns yargs' boolean negation off (`'boolean-negation': false`), so
    /// `--no-<flag>` is an unknown argument there and must be one here too, a usage error
    /// rather than a silent `false`.
    #[test]
    fn a_no_prefixed_boolean_is_an_unknown_argument() {
        for args in [
            &["deacon", "build", "--no-push"][..],
            &["deacon", "up", "--no-mount-workspace-git-root"][..],
            &[
                "deacon",
                "read-configuration",
                "--no-include-features-configuration",
            ][..],
        ] {
            let err = Cli::try_parse_with_sources(args.iter().copied())
                .err()
                .unwrap_or_else(|| panic!("{args:?} should be rejected"));
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{args:?}"
            );
        }
    }

    /// A boolean followed by something that is not `true`/`false` leaves it alone: the
    /// next argument is the next option (or a value clap rejects as written).
    #[test]
    fn a_non_boolean_value_is_not_swallowed() {
        let cli = parse(&[
            "deacon",
            "up",
            "--remove-existing-container",
            "--workspace-folder",
            "/w",
        ]);
        assert_eq!(cli.workspace_folder, Some(PathBuf::from("/w")));
        assert!(Cli::try_parse_with_sources(["deacon", "build", "--push=maybe"]).is_err());
    }

    /// Nothing after the container command of `exec` is rewritten: it belongs to the
    /// command, not to deacon.
    #[test]
    fn the_exec_command_line_is_left_verbatim() {
        let cli = parse(&[
            "deacon",
            "exec",
            "--workspaceFolder",
            "/w",
            "--mount-workspace-git-root",
            "false",
            "env",
            "--no-push",
            "--push",
            "true",
            "--",
            "x",
        ]);
        match cli.command {
            Some(Commands::Exec {
                command,
                mount_workspace_git_root,
                ..
            }) => {
                assert!(!mount_workspace_git_root);
                assert_eq!(command, ["env", "--no-push", "--push", "true", "--", "x"]);
            }
            other => panic!("expected `exec`, got {other:?}"),
        }
    }

    /// An option that takes a value keeps its value even when it reads `true`.
    #[test]
    fn an_option_value_is_never_rewritten() {
        let cli = parse(&["deacon", "up", "--workspace-folder", "true", "--prebuild"]);
        assert_eq!(cli.workspace_folder, Some(PathBuf::from("true")));
    }
}

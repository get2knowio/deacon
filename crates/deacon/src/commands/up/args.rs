//! Arguments and validation for the up command.
//!
//! This module contains:
//! - `UpArgs` - CLI argument structure
//! - `NormalizedUpInput` - Validated and normalized inputs
//! - `NormalizedMount` - Parsed mount specifications
//! - `MountType` - Mount type enum
//! - `BuildkitMode` - BuildKit mode enum
//! - Helper to construct `BuildOptions` from CLI args

use crate::commands::shared::{NormalizedRemoteEnv, TerminalDimensions};
use anyhow::Result;
use deacon_core::build::BuildOptions;
use deacon_core::container::ContainerSelector;
use deacon_core::container_env_probe::ContainerProbeMode;
use deacon_core::errors::DeaconError;
use std::path::PathBuf;

/// Parsed and normalized mount specification.
///
/// Validates and stores mount entries in normalized form after parsing CLI input.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedMount {
    pub mount_type: MountType,
    /// Source path/volume for bind and named-volume mounts. Empty when the mount
    /// has no source: a tmpfs, or a `type=volume` ANONYMOUS volume (#617).
    pub source: String,
    pub target: String,
    /// Whether the volume is externally managed (not created by deacon). Per
    /// the spec data model — distinct from read-only. CLI accepts
    /// `external=true|false`.
    pub external: bool,
    /// Whether the mount is read-only. CLI accepts the Docker-aligned
    /// `readonly` (bare), `readonly=true|false`, or `ro` (bare). Per #119,
    /// distinct from `external`.
    pub read_only: bool,
    /// Mount consistency option (cached, consistent, delegated)
    /// Only applicable to bind mounts on macOS for performance tuning
    pub consistency: Option<String>,
}

/// Mount type for validated mounts
#[derive(Debug, Clone, PartialEq)]
pub enum MountType {
    Bind,
    Volume,
    Tmpfs,
}

impl NormalizedMount {
    /// Parse and validate a mount string from CLI.
    ///
    /// Expected format:
    /// `type=(bind|volume|tmpfs),target=<path>[,source=<path>][,external=(true|false)][,readonly|readonly=(true|false)|ro][,consistency=(cached|consistent|delegated)]`
    ///
    /// `source` is required for `bind`. It is OPTIONAL for `volume` — omitting it
    /// requests an anonymous Docker volume, which is what Docker's own `--mount`
    /// flag means by an absent source (#617) — and is never used by `tmpfs`.
    ///
    /// Per #119, `readonly` (bare or `=true/false`) and `ro` (bare) are
    /// Docker-aligned aliases for the read-only flag — distinct from
    /// `external`, which marks externally-managed volumes per the spec data
    /// model. Optional fields may appear in any order.
    ///
    /// Returns error if format is invalid or required fields are missing.
    pub fn parse(mount_str: &str) -> Result<Self> {
        // Parse key-value pairs from the mount string
        let mut mount_type_str: Option<&str> = None;
        let mut source: Option<&str> = None;
        let mut target: Option<&str> = None;
        let mut external: Option<&str> = None;
        let mut read_only_flag: Option<&str> = None;
        let mut consistency: Option<&str> = None;

        for part in mount_str.split(',') {
            if let Some((key, value)) = part.split_once('=') {
                match key {
                    "type" => mount_type_str = Some(value),
                    "source" => source = Some(value),
                    "target" => target = Some(value),
                    "external" => external = Some(value),
                    "readonly" => read_only_flag = Some(value),
                    "ro" => read_only_flag = Some(value),
                    "consistency" => consistency = Some(value),
                    _ => {
                        return Err(DeaconError::Config(
                            deacon_core::errors::ConfigError::Validation {
                                message: format!(
                                    "Invalid mount format: '{}'. Unknown option: '{}'",
                                    mount_str, key
                                ),
                            },
                        )
                        .into());
                    }
                }
            } else {
                // Per Docker `--mount` syntax and #119, bare keywords
                // `readonly` and `ro` set read-only on the mount.
                match part {
                    "readonly" | "ro" => {
                        read_only_flag = Some("true");
                    }
                    _ => {
                        return Err(DeaconError::Config(
                            deacon_core::errors::ConfigError::Validation {
                                message: format!(
                                    "Invalid mount format: '{}'. Expected key=value format",
                                    mount_str
                                ),
                            },
                        )
                        .into());
                    }
                }
            }
        }

        // Validate required fields
        let mount_type_str = mount_type_str.ok_or_else(|| {
            DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                message: format!(
                    "Invalid mount format: '{}'. Missing required field: type",
                    mount_str
                ),
            })
        })?;

        // Validate and convert mount type
        let mount_type = match mount_type_str {
            "bind" => MountType::Bind,
            "volume" => MountType::Volume,
            "tmpfs" => MountType::Tmpfs,
            _ => {
                return Err(
                    DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                        message: format!(
                            "Invalid mount format: '{}'. type must be 'bind', 'volume', or 'tmpfs'",
                            mount_str
                        ),
                    })
                    .into(),
                );
            }
        };

        // Source rules mirror `deacon_core::mount::Mount::validate`, which follows
        // Docker's `--mount` flag verbatim: `bind` requires a source, `volume` does
        // NOT (omitting it is how Docker asks for an ANONYMOUS volume — #617), and
        // `tmpfs` never has one. An explicitly EMPTY `source=` is a typo rather than
        // a request and stays an error on both `bind` and `volume`.
        if matches!(mount_type, MountType::Bind | MountType::Volume) && source == Some("") {
            return Err(
                DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                    message: format!(
                        "Invalid mount format: '{}'. source must not be empty (omit it entirely for an anonymous volume)",
                        mount_str
                    ),
                })
                .into(),
            );
        }
        let source = match mount_type {
            MountType::Bind => source.ok_or_else(|| {
                DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                    message: format!(
                        "Invalid mount format: '{}'. Missing required field: source",
                        mount_str
                    ),
                })
            })?,
            // Empty means "no source": an anonymous volume, or a tmpfs.
            MountType::Volume | MountType::Tmpfs => source.unwrap_or(""),
        };

        let target = target.ok_or_else(|| {
            DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                message: format!(
                    "Invalid mount format: '{}'. Missing required field: target",
                    mount_str
                ),
            })
        })?;

        // Validate external value if provided
        let external_flag = match external {
            Some("true") => true,
            Some("false") | None => false,
            Some(val) => return Err(DeaconError::Config(
                deacon_core::errors::ConfigError::Validation {
                    message: format!(
                        "Invalid mount format: '{}'. external must be 'true' or 'false', got: '{}'",
                        mount_str, val
                    ),
                },
            )
            .into()),
        };

        let read_only = match read_only_flag {
            Some("true") | Some("") => true,
            Some("false") | None => false,
            Some(val) => {
                return Err(
                    DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                        message: format!(
                        "Invalid mount format: '{}'. readonly must be 'true' or 'false' (or bare), got: '{}'",
                        mount_str, val
                    ),
                    })
                    .into(),
                )
            }
        };

        // Validate consistency value if provided
        let consistency = match consistency {
            Some("cached") => Some("cached".to_string()),
            Some("consistent") => Some("consistent".to_string()),
            Some("delegated") => Some("delegated".to_string()),
            None => None,
            Some(val) => {
                return Err(DeaconError::Config(
                    deacon_core::errors::ConfigError::Validation {
                        message: format!(
                            "Invalid mount format: '{}'. consistency must be 'cached', 'consistent', or 'delegated', got: '{}'",
                            mount_str, val
                        ),
                    },
                )
                .into())
            }
        };

        Ok(Self {
            mount_type,
            source: source.to_string(),
            target: target.to_string(),
            external: external_flag,
            read_only,
            consistency,
        })
    }

    /// Convert back to the devcontainer mount string format.
    pub fn to_spec_string(&self) -> String {
        let mut parts = vec![
            format!(
                "type={}",
                match self.mount_type {
                    MountType::Bind => "bind",
                    MountType::Volume => "volume",
                    MountType::Tmpfs => "tmpfs",
                }
            ),
            format!("target={}", self.target),
        ];

        // An empty `source` means the mount has none: a tmpfs, or a `type=volume`
        // ANONYMOUS volume (#617). Emitting `source=` for either would hand Docker
        // an empty value it rejects, so the key is omitted entirely.
        if matches!(self.mount_type, MountType::Bind | MountType::Volume) && !self.source.is_empty()
        {
            parts.insert(1, format!("source={}", self.source));
        }

        // Per #119, `external` is a deacon-internal marker (externally-
        // managed volume) — not a valid `docker --mount` option. It lives
        // on NormalizedMount.external for downstream logic and is NOT
        // round-tripped into the docker mount string.

        if self.read_only {
            parts.push("readonly".to_string());
        }

        if let Some(ref consistency) = self.consistency {
            parts.push(format!("consistency={}", consistency));
        }

        parts.join(",")
    }
}

/// Parsed and validated input arguments for up command.
///
/// This struct contains normalized and validated versions of CLI inputs,
/// ensuring all validation rules from the contract are enforced before
/// any runtime operations begin (fail-fast principle).
#[derive(Debug, Clone)]
#[allow(dead_code)] // TODO: Will be fully wired in T009
pub struct NormalizedUpInput {
    // Identity and discovery
    pub workspace_folder: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub override_config_path: Option<PathBuf>,
    pub id_labels: Vec<(String, String)>,

    // Runtime behavior
    pub remove_existing_container: bool,
    pub expect_existing_container: bool,
    pub skip_post_create: bool,
    pub skip_post_attach: bool,
    pub skip_non_blocking_commands: bool,
    pub prebuild: bool,
    pub default_user_env_probe: ContainerProbeMode,
    pub cache_folder: Option<PathBuf>,

    // Mounts and environment
    pub mounts: Vec<NormalizedMount>,
    pub remote_env: Vec<NormalizedRemoteEnv>,
    pub mount_workspace_git_root: bool,
    /// Mount a git worktree's common `.git` directory so git works inside the container
    /// (`--mount-git-worktree-common-dir`, #664). Only meaningful together with
    /// `mount_workspace_git_root`, and only for a worktree created with relative paths.
    pub mount_git_worktree_common_dir: bool,

    // Terminal settings
    pub terminal_dimensions: Option<TerminalDimensions>,

    // Build and cache options
    pub build_no_cache: bool,
    pub cache_from: Vec<String>,
    pub cache_to: Option<String>,
    pub buildkit_mode: BuildkitMode,

    // Features and dotfiles
    pub additional_features: Option<String>,
    pub ignore_additional_features: bool,
    pub dotfiles_repository: Option<String>,
    pub dotfiles_install_command: Option<String>,
    pub dotfiles_target_path: Option<String>,

    // Secrets
    pub secrets_files: Vec<PathBuf>,

    // Output control
    pub include_configuration: bool,
    pub include_merged_configuration: bool,
    pub omit_config_remote_env_from_metadata: bool,

    // Data folders
    pub container_data_folder: Option<PathBuf>,
    pub container_system_data_folder: Option<PathBuf>,
    pub user_data_folder: Option<PathBuf>,
    pub container_session_data_folder: Option<PathBuf>,

    // Runtime paths
    pub docker_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    pub docker_compose_path: String,

    // Internal flags
    pub ports_events: bool,
    pub shutdown: bool,
    pub forward_ports: Vec<String>,
    pub container_name: Option<String>,
    pub prefer_cli_features: bool,
    pub feature_install_order: Option<String>,
    pub ignore_host_requirements: bool,
    pub env_file: Vec<PathBuf>,

    // Runtime and observability
    pub runtime: Option<deacon_core::runtime::RuntimeKind>,
    pub redaction_config: deacon_core::redaction::RedactionConfig,
    pub secret_registry: deacon_core::redaction::SecretRegistry,
    pub progress_tracker:
        std::sync::Arc<std::sync::Mutex<Option<deacon_core::progress::ProgressTracker>>>,
}

/// BuildKit mode for image builds
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BuildkitMode {
    Auto,
    Never,
}

impl NormalizedUpInput {
    /// Validate contract requirements before any runtime operations.
    ///
    /// Enforces:
    /// - workspace_folder OR id_label required
    /// - workspace_folder OR override_config required
    /// - expect_existing_container requires existing container (checked at runtime)
    #[allow(dead_code)] // TODO: Will be used in T011 for advanced validation
    pub fn validate(&self) -> Result<()> {
        // Require workspace_folder or id_label
        if self.workspace_folder.is_none() && self.id_labels.is_empty() {
            return Err(
                DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                    message: "Either workspace_folder or id_label must be specified".to_string(),
                })
                .into(),
            );
        }

        // Require workspace_folder or override_config
        if self.workspace_folder.is_none() && self.override_config_path.is_none() {
            return Err(
                DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                    message: "Either workspace_folder or override_config must be specified"
                        .to_string(),
                })
                .into(),
            );
        }

        Ok(())
    }
}

/// Up command arguments
#[derive(Debug, Clone)]
pub struct UpArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    // Container identity and discovery
    pub id_label: Vec<String>,

    // Runtime behavior
    pub remove_existing_container: bool,
    pub expect_existing_container: bool,
    pub prebuild: bool,
    pub skip_post_create: bool,
    pub skip_post_attach: bool,
    pub skip_non_blocking_commands: bool,
    pub default_user_env_probe: ContainerProbeMode,

    // Mounts and environment
    pub mount: Vec<String>,
    pub remote_env: Vec<String>,
    pub mount_workspace_git_root: bool,
    pub mount_git_worktree_common_dir: bool,
    pub workspace_mount_consistency: Option<String>,

    // Build and cache options
    pub build_no_cache: bool,
    pub cache_from: Vec<String>,
    pub cache_to: Option<String>,
    pub buildkit: Option<crate::cli::BuildKitOption>,
    /// Resolved build-output presentation (Compact/Inherit/Plain), computed once
    /// at the CLI tier from verbosity + TTY + log-format.
    pub build_output_mode: deacon_core::build::BuildOutputMode,

    // Features and dotfiles
    pub additional_features: Option<String>,
    pub prefer_cli_features: bool,
    pub feature_install_order: Option<String>,
    /// Drop `additional_features` entirely, resolving only the Features the configuration
    /// declared. A deacon extension (#498) with no counterpart in the reference CLI,
    /// which honors `--additional-features` unconditionally.
    pub ignore_additional_features: bool,
    pub dotfiles_repository: Option<String>,
    pub dotfiles_install_command: Option<String>,
    pub dotfiles_target_path: Option<String>,

    // Lockfile control (graduated in 1.0; default behavior is read + write)
    /// Skip lockfile generation and verification.
    pub no_lockfile: bool,
    /// Require an up-to-date lockfile; fail if resolution would change it.
    pub frozen_lockfile: bool,
    /// `--omit-syntax-directive`: head the generated Feature Dockerfile with no
    /// `# syntax=` line at all, dropping the base Dockerfile's own (#732).
    pub omit_syntax_directive: bool,

    // Metadata and output control
    pub omit_config_remote_env_from_metadata: bool,
    pub include_configuration: bool,
    pub include_merged_configuration: bool,

    // GPU and advanced options
    pub gpu_mode: deacon_core::gpu::GpuMode,
    pub update_remote_user_uid_default: deacon_core::user_mapping::UpdateRemoteUserUidDefault,

    // Port handling
    pub ports_events: bool,
    pub forward_ports: Vec<String>,
    /// Start a detached user-space port forwarder (`--auto-forward`).
    pub auto_forward: bool,

    // Lifecycle
    pub shutdown: bool,
    pub container_name: Option<String>,

    // Paths and config
    pub workspace_folder: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    /// REPLACE base (`--override-config`): replaces the discovered config as the
    /// base the merge ladder overlays onto (reference parity #285).
    pub override_config_path: Option<PathBuf>,
    /// Settings-sourced merge fragments from the selected profile (root
    /// `mergeConfig` then the profile's), resolved by the profile helper.
    /// Deep-overlaid on the base (017). Empty ⇒ today's behavior.
    pub settings_merge_paths: Vec<PathBuf>,
    /// CLI `--merge-config` fragments, the highest-precedence merge layer.
    pub cli_merge_paths: Vec<PathBuf>,
    /// Effective (profile-else-root) `browser` setting for port auto-open (017).
    pub browser_setting: Option<String>,
    pub secrets_files: Vec<PathBuf>,
    pub container_data_folder: Option<PathBuf>,
    pub container_system_data_folder: Option<PathBuf>,
    pub user_data_folder: Option<PathBuf>,
    pub container_session_data_folder: Option<PathBuf>,

    // Host requirements
    pub ignore_host_requirements: bool,

    // Compose
    pub env_file: Vec<PathBuf>,

    // Runtime paths
    pub docker_path: String,
    /// Global Docker CLI arguments (`--docker-arg`), placed before the subcommand
    /// of every runtime invocation; see `deacon_core::runtime_cli`.
    pub docker_args: Vec<String>,
    pub docker_compose_path: String,

    // Terminal
    pub terminal_dimensions: Option<TerminalDimensions>,

    // Runtime and observability
    pub progress_tracker:
        std::sync::Arc<std::sync::Mutex<Option<deacon_core::progress::ProgressTracker>>>,
    pub runtime: Option<deacon_core::runtime::RuntimeKind>,
    pub redaction_config: deacon_core::redaction::RedactionConfig,
    pub secret_registry: deacon_core::redaction::SecretRegistry,
    pub force_tty_if_json: bool,

    /// Whether the effective log format is JSON (resolved by clap from
    /// `--log-format`/`DEACON_LOG_FORMAT` at the CLI tier). Threaded here so the
    /// lifecycle/compose PTY gating no longer re-reads the env var itself, which
    /// missed `--log-format json` passed as a flag (#180).
    pub json_log_format: bool,

    /// `--trust-workspace` flag (one-shot trust, does not persist).
    pub trust_workspace: bool,
    /// `--trust-workspace-persist` flag (one-shot + writes to the trust store).
    pub trust_workspace_persist: bool,
    /// `--workspace-trust` / `DEACON_WORKSPACE_TRUST` (resolved by clap).
    pub workspace_trust: Option<deacon_core::trust::WorkspaceTrustMode>,

    /// Resolved host-CA injection activation (016). Resolved at the CLI tier
    /// from `--inject-host-ca` > `DEACON_INJECT_HOST_CA` > `settings.json`
    /// (never the workspace — FR-015).
    pub host_ca_activation: deacon_core::host_ca::HostCaActivation,

    /// Control-manifest source, resolved at the CLI tier from
    /// `--control-manifest`/`DEACON_CONTROL_MANIFEST`. `None` — the default —
    /// means deacon consults no manifest and performs no fetch or read
    /// (see [`deacon_core::control_manifest`] and issue #676).
    pub control_manifest: Option<deacon_core::control_manifest::ControlManifestSource>,
}

impl UpArgs {
    /// How wide this `up`'s supersede sweep may reach (#584).
    ///
    /// `--override-config` REPLACES the workspace's document, so the container
    /// it replaces is a generation and must be stopped whatever file it names.
    /// Everything else — discovery and `--config` alike — names one document
    /// among the workspace's possible several, and may only supersede its own
    /// earlier generations. Lives here so the single-container and compose
    /// paths cannot drift apart on it.
    pub(crate) fn supersede_scope(&self) -> deacon_core::container::SupersedeScope {
        if self.override_config_path.is_some() {
            deacon_core::container::SupersedeScope::Workspace
        } else {
            deacon_core::container::SupersedeScope::Document
        }
    }
}

impl Default for UpArgs {
    fn default() -> Self {
        Self {
            strictness: deacon_core::strict::Strictness::default(),
            control_manifest: None,
            id_label: Vec::new(),
            remove_existing_container: false,
            expect_existing_container: false,
            prebuild: false,
            skip_post_create: false,
            skip_post_attach: false,
            skip_non_blocking_commands: false,
            default_user_env_probe: ContainerProbeMode::LoginInteractiveShell,
            mount: Vec::new(),
            remote_env: Vec::new(),
            mount_workspace_git_root: true,
            mount_git_worktree_common_dir: false,
            workspace_mount_consistency: None,
            build_no_cache: false,
            cache_from: Vec::new(),
            cache_to: None,
            buildkit: None,
            build_output_mode: deacon_core::build::BuildOutputMode::default(),
            additional_features: None,
            prefer_cli_features: false,
            feature_install_order: None,
            ignore_additional_features: false,
            dotfiles_repository: None,
            dotfiles_install_command: None,
            dotfiles_target_path: None,
            no_lockfile: false,
            frozen_lockfile: false,
            omit_syntax_directive: false,
            omit_config_remote_env_from_metadata: false,
            include_configuration: false,
            include_merged_configuration: false,
            gpu_mode: deacon_core::gpu::GpuMode::Detect,
            update_remote_user_uid_default: Default::default(),
            ports_events: false,
            forward_ports: Vec::new(),
            auto_forward: false,
            shutdown: false,
            container_name: None,
            workspace_folder: None,
            config_path: None,
            override_config_path: None,
            settings_merge_paths: Vec::new(),
            cli_merge_paths: Vec::new(),
            browser_setting: None,
            secrets_files: Vec::new(),
            container_data_folder: None,
            container_system_data_folder: None,
            user_data_folder: None,
            container_session_data_folder: None,
            ignore_host_requirements: false,
            env_file: Vec::new(),
            docker_path: "docker".to_string(),
            docker_args: Vec::new(),
            docker_compose_path: "docker-compose".to_string(),
            terminal_dimensions: None,
            progress_tracker: std::sync::Arc::new(std::sync::Mutex::new(None)),
            runtime: None,
            redaction_config: deacon_core::redaction::RedactionConfig::default(),
            secret_registry: deacon_core::redaction::global_registry().clone(),
            force_tty_if_json: false,
            json_log_format: false,
            trust_workspace: false,
            trust_workspace_persist: false,
            workspace_trust: None,
            host_ca_activation: deacon_core::host_ca::HostCaActivation::Off,
        }
    }
}

/// Parse remote environment variables from CLI strings.
pub(crate) fn parse_remote_env_vars(envs: &[String]) -> Result<Vec<NormalizedRemoteEnv>> {
    let mut remote_env = Vec::new();
    for env_str in envs {
        remote_env.push(NormalizedRemoteEnv::parse(env_str)?);
    }
    Ok(remote_env)
}

/// Construct `BuildOptions` from up command arguments.
///
/// Extracts the build-related options from `UpArgs` and aggregates them into
/// a `BuildOptions` struct that can be threaded through both Dockerfile and
/// feature builds.
///
/// Per spec (data-model.md):
/// - `cache_from`: ordered list of cache sources, preserved when invoking BuildKit/buildx
/// - `cache_to`: optional cache destination
/// - `builder`: optional buildx builder selection (not yet exposed in up CLI, set to None)
/// - Scope: applies to entire `up` run for both Dockerfile and feature builds
pub(crate) fn build_options_from_args(args: &UpArgs) -> BuildOptions {
    BuildOptions {
        no_cache: args.build_no_cache,
        // Set per build: only a Dockerfile configuration's build pulls (#949,
        // `image_build::BuildConfig::dockerfile_build_options`).
        pull: false,
        cache_from: args.cache_from.clone(),
        cache_to: args.cache_to.clone(),
        // builder is not currently exposed in the up CLI; reserved for future addition
        builder: None,
        // `up` has no `--platform`; the field exists so a build that `FROM`s a
        // locally built image can inherit `deacon build`'s (#593).
        platform: None,
        // Resolved at the CLI tier from verbosity + TTY + log-format.
        output_mode: args.build_output_mode,
        omit_syntax_directive: args.omit_syntax_directive,
    }
}

/// Normalize and validate up command arguments before any runtime operations.
///
/// Enforces contract validation rules from specs/001-up-gap-spec/contracts/up.md:
/// - workspace_folder OR id_label required
/// - workspace_folder OR override_config required
/// - mount format validation
/// - remote_env format validation
/// - terminal dimensions pairing
/// - expect_existing_container constraints
///
/// Since #610 the first two rules are satisfied by construction on the CLI path:
/// `execute_up` resolves `workspace_folder` (defaulting to the current directory)
/// before calling this, so it is always `Some`. They are kept as defense in depth
/// for the library entry points, which can construct `UpArgs` directly, and because
/// `ContainerSelector` is where these messages are shared with `exec`,
/// `read-configuration` and `run-user-commands`.
pub(crate) fn normalize_and_validate_args(args: &UpArgs) -> Result<NormalizedUpInput> {
    // Parse selection inputs through ContainerSelector to keep validation and error messages shared
    let selector_workspace = args.workspace_folder.as_ref().cloned();

    let selector = ContainerSelector::new(
        None,
        args.id_label.clone(),
        selector_workspace,
        args.override_config_path.clone(),
    )
    .map_err(|err| {
        DeaconError::Config(deacon_core::errors::ConfigError::Validation {
            message: err.to_string(),
        })
    })?;

    selector.validate().map_err(|err| {
        DeaconError::Config(deacon_core::errors::ConfigError::Validation {
            message: err.to_string(),
        })
    })?;

    // Validate workspace_folder OR override_config requirement (counts selector-derived workspace)
    if selector.workspace_folder.is_none() && args.override_config_path.is_none() {
        return Err(
            DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                message: "Either --workspace-folder or --override-config must be specified"
                    .to_string(),
            })
            .into(),
        );
    }

    // Parse and validate mount specifications
    let mut mounts = Vec::new();
    for mount_str in &args.mount {
        match NormalizedMount::parse(mount_str) {
            Ok(mount) => mounts.push(mount),
            Err(e) => {
                return Err(e);
            }
        }
    }

    // Parse and validate remote environment variables
    let remote_env = parse_remote_env_vars(&args.remote_env)?;

    // Validate workspace_mount_consistency values
    if let Some(ref consistency) = args.workspace_mount_consistency {
        const VALID_CONSISTENCY: &[&str] = &["cached", "consistent", "delegated"];
        if !VALID_CONSISTENCY.contains(&consistency.as_str()) {
            return Err(anyhow::anyhow!(
                "Invalid workspace mount consistency '{}'. Valid values: cached, consistent, delegated",
                consistency
            ));
        }
    }

    // Note: Additional id-label discovery from config happens at execution time
    // when we have loaded the configuration. See discover_id_labels_from_config()
    // in execute_up_with_runtime() for the full discovery logic.

    let terminal_dimensions = args.terminal_dimensions;

    // Map BuildKitOption to BuildkitMode
    let buildkit_mode = match args.buildkit {
        Some(crate::cli::BuildKitOption::Auto) => BuildkitMode::Auto,
        Some(crate::cli::BuildKitOption::Never) => BuildkitMode::Never,
        None => BuildkitMode::Auto, // Default to auto
    };

    // Create normalized input
    Ok(NormalizedUpInput {
        workspace_folder: selector.workspace_folder.clone(),
        config_path: args.config_path.clone(),
        override_config_path: args.override_config_path.clone(),
        id_labels: selector.id_labels.clone(),
        remove_existing_container: args.remove_existing_container,
        expect_existing_container: args.expect_existing_container,
        skip_post_create: args.skip_post_create,
        skip_post_attach: args.skip_post_attach,
        skip_non_blocking_commands: args.skip_non_blocking_commands,
        prebuild: args.prebuild,
        default_user_env_probe: args.default_user_env_probe,
        mounts,
        remote_env,
        mount_workspace_git_root: args.mount_workspace_git_root,
        mount_git_worktree_common_dir: args.mount_git_worktree_common_dir,
        terminal_dimensions,
        build_no_cache: args.build_no_cache,
        cache_from: args.cache_from.clone(),
        cache_to: args.cache_to.clone(),
        buildkit_mode,
        additional_features: args.additional_features.clone(),
        ignore_additional_features: args.ignore_additional_features,
        dotfiles_repository: args.dotfiles_repository.clone(),
        dotfiles_install_command: args.dotfiles_install_command.clone(),
        dotfiles_target_path: args.dotfiles_target_path.clone(),
        secrets_files: args.secrets_files.clone(),
        include_configuration: args.include_configuration,
        include_merged_configuration: args.include_merged_configuration,
        omit_config_remote_env_from_metadata: args.omit_config_remote_env_from_metadata,
        container_data_folder: args.container_data_folder.clone(),
        container_system_data_folder: args.container_system_data_folder.clone(),
        user_data_folder: args.user_data_folder.clone(),
        container_session_data_folder: args.container_session_data_folder.clone(),
        docker_path: args.docker_path.clone(),
        docker_args: args.docker_args.clone(),
        docker_compose_path: args.docker_compose_path.clone(),
        ports_events: args.ports_events,
        shutdown: args.shutdown,
        forward_ports: args.forward_ports.clone(),
        container_name: args.container_name.clone(),
        prefer_cli_features: args.prefer_cli_features,
        feature_install_order: args.feature_install_order.clone(),
        ignore_host_requirements: args.ignore_host_requirements,
        env_file: args.env_file.clone(),
        runtime: args.runtime,
        redaction_config: args.redaction_config.clone(),
        secret_registry: args.secret_registry.clone(),
        progress_tracker: args.progress_tracker.clone(),
        cache_folder: args.container_data_folder.clone(),
    })
}

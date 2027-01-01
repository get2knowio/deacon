//! Container lifecycle command execution
//!
//! This module provides container-specific lifecycle command execution with full
//! variable substitution including containerEnv & containerWorkspaceFolder.

use crate::container_markers::ContainerMarkers;
use crate::docker::{CliDocker, Docker, ExecConfig, ExecResult};
use crate::errors::{ConfigError, DeaconError, Result};
use crate::lifecycle::LifecyclePhase;
use crate::progress::{ProgressEvent, ProgressTracker};
use crate::redaction::{RedactionConfig, redact_if_enabled};
use crate::state::record_phase_executed_with_config_hash;
use crate::variable::{SubstitutionContext, SubstitutionReport, VariableSubstitution};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tracing::{debug, error, info, instrument, trace, warn};

/// Source attribution for a lifecycle command.
///
/// Tracks whether a lifecycle command originated from a feature or from the
/// devcontainer.json configuration. This enables proper error attribution and
/// ordering when aggregating lifecycle commands during the up command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleCommandSource {
    /// Command from a lower-precedence metadata layer — the image's
    /// `devcontainer.metadata` label — carrying the layer's index within that
    /// label for attribution (#467), and the entry's `id` when it has one (a
    /// Feature's entry records the Feature's id as authored; the configuration's
    /// own entry has none).
    ImageMetadata { index: usize, id: Option<String> },
    /// Command from a feature, attributed by the Feature's id AS AUTHORED in
    /// `devcontainer.json` (`./rabbit`, `ghcr.io/owner/repo/feat:1`) — the
    /// reference's `userFeatureId`, not deacon's internal canonical id.
    Feature { id: String },
    /// Command from devcontainer.json config
    Config,
}

impl LifecycleCommandSource {
    /// Where the reference says a hook came from, in its `Running the <hook> from
    /// <origin>...` header: `devcontainer.json` for the configuration (and for a
    /// metadata entry without an `id`), `Feature '<id>'` for a Feature
    /// (`injectHeadless.ts` `runLifecycleCommands`, 0.93.0; the origin map is
    /// `imageMetadata.ts` `lifecycleCommandOriginMapFromMetadata`).
    pub fn header_origin(&self) -> String {
        match self {
            Self::Config | Self::ImageMetadata { id: None, .. } => "devcontainer.json".to_string(),
            Self::ImageMetadata { id: Some(id), .. } | Self::Feature { id } => {
                format!("Feature '{id}'")
            }
        }
    }
}

impl std::fmt::Display for LifecycleCommandSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ImageMetadata { index, .. } => write!(f, "image-metadata[{}]", index),
            Self::Feature { id } => write!(f, "feature:{}", id),
            Self::Config => write!(f, "config"),
        }
    }
}

/// Check if a lifecycle command value is empty or null.
///
/// This helper function determines whether a lifecycle command should be filtered out
/// during command aggregation. Commands are considered empty if they are:
/// - `null` - No command specified
/// - Empty string `""` - Blank command
/// - Empty array `[]` - Array with no elements
/// - Empty object `{}` - Object with no properties
///
/// # Arguments
///
/// * `cmd` - The command value to check (from devcontainer.json or feature metadata)
///
/// # Returns
///
/// `true` if the command is empty and should be skipped, `false` otherwise
///
/// # Examples
///
/// ```
/// use serde_json::json;
/// use deacon_core::container_lifecycle::is_empty_command;
///
/// // Null command is empty
/// assert!(is_empty_command(&json!(null)));
///
/// // Empty string is empty
/// assert!(is_empty_command(&json!("")));
///
/// // Empty array is empty
/// assert!(is_empty_command(&json!([])));
///
/// // Empty object is empty
/// assert!(is_empty_command(&json!({})));
///
/// // Non-empty string is not empty
/// assert!(!is_empty_command(&json!("npm install")));
///
/// // Non-empty array is not empty
/// assert!(!is_empty_command(&json!(["npm", "install"])));
///
/// // Non-empty object is not empty
/// assert!(!is_empty_command(&json!({"build": "npm run build"})));
/// ```
pub fn is_empty_command(cmd: &serde_json::Value) -> bool {
    match cmd {
        // Null is empty
        serde_json::Value::Null => true,
        // Empty string is empty
        serde_json::Value::String(s) => s.is_empty(),
        // Empty array is empty
        serde_json::Value::Array(arr) => arr.is_empty(),
        // Empty object is empty
        serde_json::Value::Object(obj) => obj.is_empty(),
        // All other values (non-empty strings, arrays, objects, numbers, booleans) are not empty
        _ => false,
    }
}

/// A parsed lifecycle command value that preserves format semantics.
///
/// The DevContainer spec defines three formats for lifecycle commands:
/// - String: executed through a shell (`/bin/sh -c` in container, platform shell on host)
/// - Array: exec-style, passed directly to OS without shell interpretation
/// - Object: named parallel commands, each value is itself a Shell or Exec command
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleCommandValue {
    /// Shell-interpreted command string (e.g., "npm install && npm build")
    Shell(String),
    /// Exec-style command as program + arguments (e.g., ["npm", "install"])
    Exec(Vec<String>),
    /// Named parallel commands (e.g., {"install": "npm install", "build": ["npm", "run", "build"]})
    Parallel(IndexMap<String, LifecycleCommandValue>),
}

impl LifecycleCommandValue {
    /// Parse a JSON value into a typed lifecycle command.
    ///
    /// # Returns
    ///
    /// - `Ok(None)` for `null` values
    /// - `Ok(Some(Shell(s)))` for string values (even empty strings - caller filters)
    /// - `Ok(Some(Exec(args)))` for arrays where all elements are strings
    /// - `Ok(Some(Parallel(map)))` for objects (preserves insertion order)
    /// - `Err` for invalid types (number, boolean) or arrays with non-string elements
    ///
    /// NOTE: Object key ordering relies on `serde_json`'s `preserve_order` feature
    /// being enabled in Cargo.toml. Without it, parallel command execution order
    /// would be non-deterministic.
    /// # Errors
    /// Returns an error for invalid value types (number, boolean) or arrays with non-string elements.
    pub fn from_json_value(value: &serde_json::Value) -> Result<Option<Self>> {
        match value {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::String(s) => Ok(Some(LifecycleCommandValue::Shell(s.clone()))),
            serde_json::Value::Array(arr) => {
                let mut strings = Vec::with_capacity(arr.len());
                for (i, elem) in arr.iter().enumerate() {
                    match elem {
                        serde_json::Value::String(s) => strings.push(s.clone()),
                        other => {
                            return Err(DeaconError::Config(ConfigError::Validation {
                                message: format!(
                                    "lifecycle command array element at index {} must be a string, got {}",
                                    i,
                                    json_type_name(other)
                                ),
                            }));
                        }
                    }
                }
                Ok(Some(LifecycleCommandValue::Exec(strings)))
            }
            serde_json::Value::Object(map) => {
                let mut parsed_map = IndexMap::with_capacity(map.len());
                for (key, val) in map {
                    match val {
                        // A `null`, a number, a boolean or a nested object is skipped. The
                        // configuration loader and the Feature reader reported it once (and
                        // refused it under `--strict`: `config_schema`, #1025), so only a
                        // debug line here.
                        serde_json::Value::Null => {
                            debug!(
                                key = %key,
                                "Skipping null value in lifecycle command object"
                            );
                        }
                        serde_json::Value::String(s) => {
                            if s.is_empty() {
                                continue;
                            }
                            parsed_map.insert(key.clone(), LifecycleCommandValue::Shell(s.clone()));
                        }
                        serde_json::Value::Array(arr) => {
                            let mut strings = Vec::with_capacity(arr.len());
                            for (idx, elem) in arr.iter().enumerate() {
                                match elem {
                                    serde_json::Value::String(s) => strings.push(s.clone()),
                                    _ => {
                                        return Err(DeaconError::Config(ConfigError::Validation {
                                            message: format!(
                                                "Lifecycle command object entry '{}' contains array with non-string element at index {}",
                                                key, idx
                                            ),
                                        }));
                                    }
                                }
                            }
                            if !strings.is_empty() {
                                parsed_map
                                    .insert(key.clone(), LifecycleCommandValue::Exec(strings));
                            }
                        }
                        other => {
                            debug!(
                                key = %key,
                                value_type = %json_type_name(other),
                                "Skipping lifecycle command object entry with invalid value type"
                            );
                        }
                    }
                }
                Ok(Some(LifecycleCommandValue::Parallel(parsed_map)))
            }
            other => Err(DeaconError::Config(ConfigError::Validation {
                message: format!(
                    "lifecycle command must be a string, array, or object, got {}",
                    json_type_name(other)
                ),
            })),
        }
    }

    /// Check if this command value is empty.
    ///
    /// - `Shell(s)` is empty if the string is empty
    /// - `Exec(args)` is empty if the argument list is empty
    /// - `Parallel(map)` is empty if the map has no entries
    pub fn is_empty(&self) -> bool {
        match self {
            LifecycleCommandValue::Shell(s) => s.is_empty(),
            LifecycleCommandValue::Exec(args) => args.is_empty(),
            LifecycleCommandValue::Parallel(map) => map.is_empty(),
        }
    }

    /// Apply variable substitution to this command value, returning a new value.
    ///
    /// - `Shell(s)`: substitutes the whole string
    /// - `Exec(args)`: substitutes each element independently
    /// - `Parallel(map)`: substitutes each value recursively
    pub fn substitute_variables(&self, context: &SubstitutionContext) -> Self {
        match self {
            LifecycleCommandValue::Shell(s) => {
                let mut report = SubstitutionReport::new();
                let substituted = VariableSubstitution::substitute_string(s, context, &mut report);
                LifecycleCommandValue::Shell(substituted)
            }
            LifecycleCommandValue::Exec(args) => {
                // Reuse a single report across all args to avoid per-element allocation
                let mut report = SubstitutionReport::new();
                let substituted_args = args
                    .iter()
                    .map(|arg| VariableSubstitution::substitute_string(arg, context, &mut report))
                    .collect();
                LifecycleCommandValue::Exec(substituted_args)
            }
            LifecycleCommandValue::Parallel(map) => {
                let substituted_map = map
                    .iter()
                    .map(|(key, val)| (key.clone(), val.substitute_variables(context)))
                    .collect();
                LifecycleCommandValue::Parallel(substituted_map)
            }
        }
    }
}

impl LifecycleCommandValue {
    /// The command as JSON, in the shape it was authored: a string, an array of
    /// strings, or an object of named commands.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            LifecycleCommandValue::Shell(s) => serde_json::Value::String(s.clone()),
            LifecycleCommandValue::Exec(args) => serde_json::Value::Array(
                args.iter()
                    .map(|a| serde_json::Value::String(a.clone()))
                    .collect(),
            ),
            LifecycleCommandValue::Parallel(map) => serde_json::Value::Object(
                map.iter().map(|(k, v)| (k.clone(), v.to_json())).collect(),
            ),
        }
    }
}

/// Allow comparing `LifecycleCommandValue` with `serde_json::Value` in tests.
///
/// This implementation converts the JSON value to a `LifecycleCommandValue` and
/// compares structurally. Useful for test assertions where the expected value is
/// expressed as `json!(...)`.
impl PartialEq<serde_json::Value> for LifecycleCommandValue {
    fn eq(&self, other: &serde_json::Value) -> bool {
        match (self, other) {
            (LifecycleCommandValue::Shell(s), serde_json::Value::String(os)) => s == os,
            (LifecycleCommandValue::Exec(args), serde_json::Value::Array(arr)) => {
                args.len() == arr.len()
                    && args.iter().zip(arr.iter()).all(|(a, b)| match b {
                        serde_json::Value::String(bs) => a == bs,
                        _ => false,
                    })
            }
            (LifecycleCommandValue::Parallel(map), serde_json::Value::Object(obj)) => {
                map.len() == obj.len()
                    && map
                        .iter()
                        .all(|(k, v)| obj.get(k).is_some_and(|ov| v == ov))
            }
            _ => false,
        }
    }
}

/// Return a human-readable name for a JSON value type.
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Result of executing one named command within a parallel set.
#[derive(Debug, Clone)]
pub struct ParallelCommandResult {
    /// The named key from the object (e.g., "install", "build")
    pub key: String,
    /// Exit code from the command
    pub exit_code: i32,
    /// Duration of execution
    pub duration: std::time::Duration,
    /// Whether the command succeeded
    pub success: bool,
    /// Captured stdout from the command
    pub stdout: String,
    /// Captured stderr from the command
    pub stderr: String,
}

/// Aggregate lifecycle commands for a specific phase from features and config.
///
/// This function collects lifecycle commands from all resolved features (in installation order)
/// and the devcontainer configuration, filtering out empty/null commands and preserving
/// source attribution for error reporting.
///
/// # Ordering
///
/// Per the feature lifecycle contract and the image-metadata Merge Logic table
/// ("Collected list of all `<phase>Command`s … the devcontainer.json is
/// considered last"):
/// 1. Lower-precedence metadata layers first, in layer order — the hooks the
///    image's `devcontainer.metadata` label contributed (#467)
/// 2. Feature commands next, in installation order
/// 3. Config command executes last
///
/// This ensures the image's baked-in setup and then the features' prerequisites
/// (environment, tools) run before config commands do. Nothing is overwritten:
/// when two sources declare the SAME phase, both run.
///
/// # Arguments
///
/// * `phase` - Which lifecycle phase to aggregate (onCreate, postCreate, etc.)
/// * `features` - Resolved features in installation order
/// * `config` - DevContainerConfig with user commands
///
/// # Returns
///
/// `Result<LifecycleCommandList>` with feature commands first, then config.
/// Empty/null commands are filtered out. Returns an error if any command
/// value has an invalid type (e.g., number or boolean).
///
/// # Examples
///
/// ```
/// use deacon_core::container_lifecycle::aggregate_lifecycle_commands;
/// use deacon_core::lifecycle::LifecyclePhase;
/// use deacon_core::features::ResolvedFeature;
/// use deacon_core::config::DevContainerConfig;
///
/// // Given features with lifecycle commands and a config
/// let features = vec![/* ... */];
/// let config = DevContainerConfig::default();
///
/// // Aggregate onCreate commands
/// let command_list = aggregate_lifecycle_commands(
///     LifecyclePhase::OnCreate,
///     &features,
///     &config,
/// ).unwrap();
///
/// // Commands are ordered: feature1, feature2, ..., config
/// ```
pub fn aggregate_lifecycle_commands(
    phase: LifecyclePhase,
    features: &[crate::features::ResolvedFeature],
    config: &crate::config::DevContainerConfig,
) -> Result<LifecycleCommandList> {
    let mut commands = Vec::new();

    // Lower-precedence metadata layers first, in layer order (#467). These are
    // the hooks the image's `devcontainer.metadata` label contributed; the merge
    // that folded that label in recorded them here rather than letting the
    // config's same-phase hook overwrite them, because the spec collects
    // lifecycle commands across layers instead of last-winning them.
    for (index, layer) in config.metadata_lifecycle_layers.iter().enumerate() {
        let cmd_opt = match phase {
            LifecyclePhase::Initialize => None, // Host-side; an image cannot contribute one
            LifecyclePhase::OnCreate => layer.on_create_command.as_ref(),
            LifecyclePhase::UpdateContent => layer.update_content_command.as_ref(),
            LifecyclePhase::PostCreate => layer.post_create_command.as_ref(),
            LifecyclePhase::Dotfiles => None, // Dotfiles phase has no corresponding command field
            LifecyclePhase::PostStart => layer.post_start_command.as_ref(),
            LifecyclePhase::PostAttach => layer.post_attach_command.as_ref(),
        };

        if let Some(cmd) = cmd_opt {
            if let Some(parsed) = LifecycleCommandValue::from_json_value(cmd)? {
                if !parsed.is_empty() {
                    commands.push(AggregatedLifecycleCommand {
                        command: parsed,
                        source: LifecycleCommandSource::ImageMetadata {
                            index,
                            id: layer.origin.clone(),
                        },
                    });
                }
            }
        }
    }

    // Feature commands next, in installation order
    for feature in features {
        let cmd_opt = match phase {
            LifecyclePhase::Initialize => None, // Features don't have initialize commands
            LifecyclePhase::OnCreate => feature.metadata.on_create_command.as_ref(),
            LifecyclePhase::UpdateContent => feature.metadata.update_content_command.as_ref(),
            LifecyclePhase::PostCreate => feature.metadata.post_create_command.as_ref(),
            LifecyclePhase::Dotfiles => None, // Dotfiles phase has no corresponding command field
            LifecyclePhase::PostStart => feature.metadata.post_start_command.as_ref(),
            LifecyclePhase::PostAttach => feature.metadata.post_attach_command.as_ref(),
        };

        if let Some(cmd) = cmd_opt {
            if let Some(parsed) = LifecycleCommandValue::from_json_value(cmd)? {
                if !parsed.is_empty() {
                    commands.push(AggregatedLifecycleCommand {
                        command: parsed,
                        source: LifecycleCommandSource::Feature {
                            id: if feature.source.is_empty() {
                                feature.id.clone()
                            } else {
                                feature.source.clone()
                            },
                        },
                    });
                }
            }
        }
    }

    // Config command last
    let config_cmd_opt = match phase {
        LifecyclePhase::Initialize => config.initialize_command.as_ref(),
        LifecyclePhase::OnCreate => config.on_create_command.as_ref(),
        LifecyclePhase::UpdateContent => config.update_content_command.as_ref(),
        LifecyclePhase::PostCreate => config.post_create_command.as_ref(),
        LifecyclePhase::Dotfiles => None, // Dotfiles phase has no corresponding command field
        LifecyclePhase::PostStart => config.post_start_command.as_ref(),
        LifecyclePhase::PostAttach => config.post_attach_command.as_ref(),
    };

    if let Some(cmd) = config_cmd_opt {
        if let Some(parsed) = LifecycleCommandValue::from_json_value(cmd)? {
            if !parsed.is_empty() {
                commands.push(AggregatedLifecycleCommand {
                    command: parsed,
                    source: LifecycleCommandSource::Config,
                });
            }
        }
    }

    Ok(LifecycleCommandList { commands })
}

/// A lifecycle command ready for execution with source tracking.
///
/// Combines a lifecycle command (which can be a string, array, or object per the
/// devcontainer spec) with its source attribution for error reporting and debugging.
#[derive(Debug, Clone)]
pub struct AggregatedLifecycleCommand {
    /// The typed command to execute (Shell, Exec, or Parallel)
    pub command: LifecycleCommandValue,
    /// Where this command came from
    pub source: LifecycleCommandSource,
}

/// Ordered list of lifecycle commands for a specific phase.
///
/// Feature commands come first (in installation order), then config command.
/// Empty/null commands are filtered out during aggregation.
#[derive(Debug, Clone, Default)]
pub struct LifecycleCommandList {
    /// Commands in execution order
    pub commands: Vec<AggregatedLifecycleCommand>,
}

impl LifecycleCommandList {
    /// Create a new empty command list
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if the command list is empty
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// Get the number of commands in the list
    pub fn len(&self) -> usize {
        self.commands.len()
    }
}

/// Configuration for dotfiles installation during lifecycle execution.
///
/// Dotfiles are installed at the `postCreate -> dotfiles -> postStart` boundary
/// per spec FR-001 (SC-001 in specs/008-up-lifecycle-hooks/).
#[derive(Debug, Clone, Default)]
pub struct DotfilesConfig {
    /// Git repository URL for dotfiles (None means no dotfiles configured)
    pub repository: Option<String>,
    /// Target path where dotfiles should be cloned (defaults based on user)
    pub target_path: Option<String>,
    /// Custom install command (overrides auto-detection of install.sh/setup.sh)
    pub install_command: Option<String>,
}

impl DotfilesConfig {
    /// Check if dotfiles are configured
    pub fn is_configured(&self) -> bool {
        self.repository.is_some()
    }
}

/// Configuration for container lifecycle execution
#[derive(Debug, Clone)]
pub struct ContainerLifecycleConfig {
    /// Container ID to execute commands in
    pub container_id: String,
    /// User to run commands as (defaults to root)
    pub user: Option<String>,
    /// Container workspace folder path — the working directory every lifecycle
    /// command is exec'd in. Always a path, because `docker exec -w` needs one.
    pub container_workspace_folder: String,
    /// The value `${containerWorkspaceFolder}` / `${containerWorkspaceFolderBasename}`
    /// resolve to when lifecycle COMMAND STRINGS are substituted. Authoritative:
    /// `Some` sets it on the substitution context, `None` clears it so the two
    /// tokens stay LITERAL and reach the container shell as unset names.
    ///
    /// Deliberately separate from `container_workspace_folder` (#513): the exec
    /// cwd must always be a path, but the substitution value must be able to be
    /// ABSENT. `set-up` adopts a running container and takes no
    /// `--workspace-folder`, so it has an answer only when its `--config`
    /// authors `workspaceFolder`; defaulting the cwd to `/` there had been
    /// leaking an invented `/` into the command text. Callers that do have a
    /// real workspace (`up`, `run-user-commands`) pass `Some` of the same value
    /// they pass for the cwd.
    pub substitution_workspace_folder: Option<String>,
    /// Container environment variables
    pub container_env: HashMap<String, String>,
    /// Skip post-create lifecycle phase
    pub skip_post_create: bool,
    /// Skip non-blocking commands (postStart & postAttach phases)
    pub skip_non_blocking_commands: bool,
    /// Timeout for non-blocking commands (default: 5 minutes)
    pub non_blocking_timeout: Duration,
    /// User environment probe mode for lifecycle commands
    pub user_env_probe: crate::container_env_probe::ContainerProbeMode,
    /// Optional cache folder for env probe results
    pub cache_folder: Option<std::path::PathBuf>,
    /// A probe the caller already ran in this invocation. When it ran as `user`
    /// (and, for the environment, in `user_env_probe` mode), its shell and
    /// environment are used instead of probing the container again.
    pub prior_probe: Option<crate::container_env_probe::PriorProbe>,
    /// An inspect of the container the caller already holds, taken AFTER its last
    /// start, so the in-container completion markers are keyed without another
    /// inspect. `None` inspects. A pre-start inspect must never be passed: its
    /// `State.StartedAt` would make a restarted container's `postStartCommand` look
    /// as if it had already run (see [`ContainerMarkers::resolve_with_inspect`]).
    pub prior_inspect: Option<crate::docker::ContainerInfo>,
    /// Host user-data folder (global `--user-data-folder`); `None` → `~/.deacon`.
    /// Roots lifecycle phase markers so they live outside the project (#280).
    pub user_data_folder: Option<std::path::PathBuf>,
    /// Whether to force PTY allocation for lifecycle exec commands.
    /// When true, allocates a PTY even in non-interactive environments.
    /// Primarily used with JSON log mode to support interactive lifecycle commands.
    /// Controlled by CLI flag `--force-tty-if-json` or env var `DEACON_FORCE_TTY_IF_JSON`.
    pub force_pty: bool,
    /// Dotfiles configuration for installation after postCreate phase.
    /// Per spec SC-001: dotfiles execute exactly once at `postCreate -> dotfiles -> postStart` boundary.
    pub dotfiles: Option<DotfilesConfig>,
    /// Whether running in prebuild mode (skips dotfiles)
    pub is_prebuild: bool,
    /// Resolved configuration hash stamped on lifecycle markers (#93).
    ///
    /// When `Some`, every marker the lifecycle runner writes records this
    /// hash; subsequent reads via `read_all_markers_for_config` will drop
    /// markers whose hash doesn't match the current config, forcing a
    /// rerun. `None` writes legacy markers (no hash) — compatible with
    /// older deacon installs.
    pub config_hash: Option<String>,
    /// Capture lifecycle command output instead of streaming it live (Part 3
    /// build-output-and-verbosity). When `true` (compact mode), each command's
    /// stdout+stderr is buffered rather than forwarded to deacon's stderr, so
    /// the per-phase progress spinner owns the terminal; on a non-zero exit the
    /// captured log is replayed (redacted, tail-capped) so failures stay
    /// diagnosable. When `false` (verbose/`-v`, non-TTY, or JSON), output
    /// streams verbatim as before. Default `false` preserves legacy behavior.
    pub capture_output: bool,
}

/// Maximum number of trailing lines of a failed command's captured output to
/// replay, so a runaway log (e.g. a verbose installer) doesn't re-flood the
/// terminal on failure.
const MAX_REPLAY_LINES: usize = 100;

/// Build the text to replay for a lifecycle command's captured output on failure
/// (compact mode only), or `None` when nothing should be printed.
///
/// In compact mode (`ContainerLifecycleConfig::capture_output = true`) the
/// command's stdout+stderr were buffered by the exec layer (`silent = true`)
/// rather than streamed live, so on success nothing reaches the terminal and the
/// per-phase spinner stays clean. When the command *fails* we still owe the user
/// the output that explains why — so return it here (redacted, tail-capped to the
/// last `MAX_REPLAY_LINES` lines).
///
/// Returns `None` when output was streamed live (`capture` is `false`), the
/// command succeeded (`result.success`), or there is no output to show.
fn build_lifecycle_failure_replay(capture: bool, result: &ExecResult) -> Option<String> {
    if !capture || result.success {
        return None;
    }

    let mut combined = result.stdout.clone();
    if !result.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&result.stderr);
    }

    let redacted = redact_if_enabled(&combined, &RedactionConfig::default());
    let trimmed = redacted.trim_end();
    if trimmed.is_empty() {
        return None;
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    let mut out = String::new();
    if lines.len() > MAX_REPLAY_LINES {
        let omitted = lines.len() - MAX_REPLAY_LINES;
        out.push_str(&format!(
            "  … {} earlier line(s) omitted (showing last {} of captured output)\n",
            omitted, MAX_REPLAY_LINES
        ));
        for line in &lines[lines.len() - MAX_REPLAY_LINES..] {
            out.push_str(line);
            out.push('\n');
        }
    } else {
        for line in &lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    Some(out)
}

/// Replay a failed lifecycle command's captured output to stderr (compact mode).
/// No-op unless [`build_lifecycle_failure_replay`] yields text.
fn replay_captured_lifecycle_output(capture: bool, result: &ExecResult) {
    if let Some(text) = build_lifecycle_failure_replay(capture, result) {
        crate::io::write_stderr_text(&text);
    }
}

/// Execute lifecycle commands in a container with full variable substitution
///
/// This function executes lifecycle commands in the specified order:
/// 1. onCreate
/// 2. postCreate (if not skipped)
/// 3. postStart (if not skipped by skip_non_blocking_commands)
/// 4. postAttach (if not skipped by skip_non_blocking_commands)
#[instrument(skip(config, commands, substitution_context))]
pub async fn execute_container_lifecycle(
    config: &ContainerLifecycleConfig,
    commands: &ContainerLifecycleCommands,
    substitution_context: &SubstitutionContext,
) -> Result<ContainerLifecycleResult> {
    execute_container_lifecycle_with_docker(
        config,
        commands,
        substitution_context,
        &CliDocker::new(),
    )
    .await
}

/// Execute lifecycle commands in a container with custom Docker implementation
///
/// This function executes lifecycle commands in the specified order:
/// 1. onCreate
/// 2. postCreate (if not skipped)
/// 3. postStart (if not skipped by skip_non_blocking_commands)
/// 4. postAttach (if not skipped by skip_non_blocking_commands)
#[instrument(skip(config, commands, substitution_context, docker))]
pub async fn execute_container_lifecycle_with_docker<D>(
    config: &ContainerLifecycleConfig,
    commands: &ContainerLifecycleCommands,
    substitution_context: &SubstitutionContext,
    docker: &D,
) -> Result<ContainerLifecycleResult>
where
    D: Docker,
{
    execute_container_lifecycle_with_progress_callback_and_docker(
        config,
        commands,
        substitution_context,
        docker,
        None::<fn(ProgressEvent) -> anyhow::Result<()>>,
    )
    .await
}

/// Type alias for progress event callback
pub type ProgressEventCallback = dyn Fn(ProgressEvent) -> anyhow::Result<()> + Send + Sync;

/// Execute lifecycle commands in a container with optional progress event callback
///
/// This function executes lifecycle commands in the specified order:
/// 1. onCreate
/// 2. postCreate (if not skipped)
/// 3. postStart (if not skipped by skip_non_blocking_commands)
/// 4. postAttach (if not skipped by skip_non_blocking_commands)
///
/// Emits per-command progress events via the callback if provided.
#[instrument(skip(config, commands, substitution_context, progress_callback))]
pub async fn execute_container_lifecycle_with_progress_callback<F>(
    config: &ContainerLifecycleConfig,
    commands: &ContainerLifecycleCommands,
    substitution_context: &SubstitutionContext,
    progress_callback: Option<F>,
) -> Result<ContainerLifecycleResult>
where
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    execute_container_lifecycle_with_progress_callback_and_docker(
        config,
        commands,
        substitution_context,
        &CliDocker::new(),
        progress_callback,
    )
    .await
}

/// Execute lifecycle commands in a container with optional progress event callback and custom Docker implementation
///
/// This function executes lifecycle commands in the specified order:
/// 1. initialize (host-side, if provided)
/// 2. onCreate
/// 3. updateContent (if provided)
/// 4. postCreate (if not skipped)
/// 5. postStart (if not skipped by skip_non_blocking_commands)
/// 6. postAttach (if not skipped by skip_non_blocking_commands)
///
/// Emits per-command progress events via the callback if provided.
#[instrument(skip(config, commands, substitution_context, docker, progress_callback))]
pub async fn execute_container_lifecycle_with_progress_callback_and_docker<D, F>(
    config: &ContainerLifecycleConfig,
    commands: &ContainerLifecycleCommands,
    substitution_context: &SubstitutionContext,
    docker: &D,
    progress_callback: Option<F>,
) -> Result<ContainerLifecycleResult>
where
    D: Docker,
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    debug!(
        "Starting container lifecycle execution in container: {}",
        config.container_id
    );
    // The reference writes this before running any hook, and its own suite checks that a
    // secret inside it comes out masked (`lifecycleHooks.test.ts`, #1071). It goes through
    // tracing, so the same redaction as every other log line applies.
    trace!("{}", commands.execution_map_line());

    let mut result = ContainerLifecycleResult::new();

    // Probe container environment if enabled
    let prior_env = config
        .prior_probe
        .as_ref()
        .and_then(|prior| prior.env_for(config.user.as_deref(), config.user_env_probe));
    let probed_env = if let Some(env) = prior_env {
        debug!(
            "Reusing the environment this invocation already probed: {} variables",
            env.len()
        );
        Some(env.clone())
    } else if config.user_env_probe != crate::container_env_probe::ContainerProbeMode::None {
        info!(
            "Probing container environment with mode: {:?}",
            config.user_env_probe
        );
        let prober = crate::container_env_probe::ContainerEnvironmentProber::new();
        match prober
            .probe_container_environment(
                docker,
                &config.container_id,
                config.user_env_probe,
                config.user.as_deref(),
                config.cache_folder.as_deref(),
            )
            .await
        {
            Ok(probe_result) => {
                info!(
                    "Container environment probe completed: {} variables captured using {}",
                    probe_result.var_count, probe_result.shell_used
                );
                Some(probe_result.env_vars)
            }
            Err(e) => {
                warn!(
                    "Container environment probe failed, continuing without probed env: {}",
                    e
                );
                None
            }
        }
    } else {
        debug!("Container environment probing disabled");
        None
    };

    // Merge probed environment with container_env (probed env is lowest priority).
    // This is the environment *injected into* lifecycle command processes — the
    // userEnvProbe login/interactive additions (e.g. extra PATH entries) belong
    // here so commands run with the same environment a shell would see.
    let merged_env = if let Some(probed) = probed_env.as_ref() {
        let prober = crate::container_env_probe::ContainerEnvironmentProber::new();
        prober.merge_environments(probed, Some(&config.container_env), None)
    } else {
        config.container_env.clone()
    };

    // The reference CLI does NOT resolve `${containerEnv:VAR}` inside lifecycle
    // COMMAND STRINGS — it leaves the token literal, so the container shell that
    // runs the command produces an empty expansion (verified against the pinned
    // oracle: a `postCreateCommand` referencing `${containerEnv:PATH}` yields the
    // same empty result as `sh -c` on the raw token). `${containerEnv:*}` is
    // resolved only in `remoteEnv` — a separate, post-start pass deacon handles
    // elsewhere — never in lifecycle command strings.
    //
    // So the lifecycle substitution context deliberately leaves `container_env`
    // UNSET: the substitution engine then leaves `${containerEnv:*}` tokens
    // literal (variable.rs three-pass model), matching the reference. Resolving
    // them here would both diverge from the reference AND inject a containerEnv
    // value into the command string host-side — a command-injection / word-split
    // hazard the reference structurally avoids (a value like `x; rm -rf /` would
    // execute). The command PROCESS still receives the full container env via
    // `updated_config.container_env` below; only textual substitution is dropped.
    //
    // `${containerWorkspaceFolder}` comes from `substitution_workspace_folder`,
    // NOT from the exec cwd: the two are different uses of the same path and
    // only the cwd is guaranteed to exist (#513). Assigning the field rather
    // than folding it in makes the config AUTHORITATIVE — `None` clears any
    // value the caller's context carried, leaving both tokens literal.
    let mut container_context = substitution_context.clone();
    container_context.container_workspace_folder = config.substitution_workspace_folder.clone();

    // Create an updated config with the merged environment (probe additions
    // included) so lifecycle command *processes* inherit the probed shell env.
    let updated_config = ContainerLifecycleConfig {
        container_env: merged_env,
        ..config.clone()
    };

    // Execute initialize phase (host-side) if provided
    if let Some(ref initialize_commands) = commands.initialize {
        info!("Executing initialize phase on host");
        result.phases.push(
            execute_host_lifecycle_phase(
                LifecyclePhase::Initialize,
                &initialize_commands.commands,
                substitution_context,
                progress_callback.as_ref(),
            )
            .await?,
        );
    }

    // Derive workspace folder from substitution context for marker persistence
    let workspace_folder = std::path::PathBuf::from(&container_context.local_workspace_folder);

    // #895: the reference CLI's IN-CONTAINER completion markers. Every create-time
    // hook, dotfiles and `postStartCommand` is gated on a record kept inside the
    // container, so a second `up` / `set-up` / `run-user-commands` against the same
    // container re-runs only what the container has not done — and deacon and the
    // reference agree about a container whichever of them created it. Resolved only
    // when there is something to gate, so a run with no such hooks costs no inspect.
    let dotfiles_queued = config
        .dotfiles
        .as_ref()
        .is_some_and(DotfilesConfig::is_configured);
    let anything_gated = commands.on_create.is_some()
        || commands.update_content.is_some()
        || (!updated_config.skip_post_create
            && (commands.post_create.is_some() || dotfiles_queued))
        || (!updated_config.skip_non_blocking_commands && commands.post_start.is_some());
    let markers = if anything_gated {
        let empty = HashMap::new();
        ContainerMarkers::resolve_with_inspect(
            docker,
            &config.container_id,
            config.user.as_deref(),
            probed_env.as_ref().unwrap_or(&empty),
            config.prior_inspect.as_ref(),
        )
        .await?
    } else {
        None
    };

    // Execute onCreate phase
    if let Some(on_create_commands) = gate_on_marker(
        commands.on_create.as_ref(),
        markers.as_ref(),
        docker,
        LifecyclePhase::OnCreate,
        false,
    )
    .await?
    {
        let phase_result = execute_lifecycle_phase_impl(
            LifecyclePhase::OnCreate,
            &on_create_commands.commands,
            &updated_config,
            docker,
            &container_context,
            progress_callback.as_ref(),
        )
        .await?;

        // Per FR-002: Record marker for blocking phase on successful execution
        if phase_result.success {
            if let Err(e) = record_phase_executed_with_config_hash(
                &workspace_folder,
                LifecyclePhase::OnCreate,
                updated_config.is_prebuild,
                updated_config.config_hash.as_deref(),
                updated_config.user_data_folder.as_deref(),
            )
            .await
            {
                warn!("Failed to record marker for phase onCreate: {}", e);
            } else {
                debug!(
                    "Recorded marker for blocking phase onCreate at {} (prebuild={})",
                    workspace_folder.display(),
                    updated_config.is_prebuild
                );
            }
        }

        result.phases.push(phase_result);
    }

    // Execute updateContent phase if provided
    // `--prebuild` re-runs updateContentCommand regardless of its marker — the
    // reference's one `force` (it passes `!!prebuild` for this hook alone).
    if let Some(update_content_commands) = gate_on_marker(
        commands.update_content.as_ref(),
        markers.as_ref(),
        docker,
        LifecyclePhase::UpdateContent,
        updated_config.is_prebuild,
    )
    .await?
    {
        let phase_result = execute_lifecycle_phase_impl(
            LifecyclePhase::UpdateContent,
            &update_content_commands.commands,
            &updated_config,
            docker,
            &container_context,
            progress_callback.as_ref(),
        )
        .await?;

        // Per FR-002: Record marker for blocking phase on successful execution
        if phase_result.success {
            if let Err(e) = record_phase_executed_with_config_hash(
                &workspace_folder,
                LifecyclePhase::UpdateContent,
                updated_config.is_prebuild,
                updated_config.config_hash.as_deref(),
                updated_config.user_data_folder.as_deref(),
            )
            .await
            {
                warn!("Failed to record marker for phase updateContent: {}", e);
            } else {
                debug!(
                    "Recorded marker for blocking phase updateContent at {} (prebuild={})",
                    workspace_folder.display(),
                    updated_config.is_prebuild
                );
            }
        }

        result.phases.push(phase_result);
    }

    // Execute postCreate phase (if not skipped)
    if !updated_config.skip_post_create {
        if let Some(post_create_commands) = gate_on_marker(
            commands.post_create.as_ref(),
            markers.as_ref(),
            docker,
            LifecyclePhase::PostCreate,
            false,
        )
        .await?
        {
            let phase_result = execute_lifecycle_phase_impl(
                LifecyclePhase::PostCreate,
                &post_create_commands.commands,
                &updated_config,
                docker,
                &container_context,
                progress_callback.as_ref(),
            )
            .await?;

            // Per FR-002: Record marker for blocking phase on successful execution
            if phase_result.success {
                if let Err(e) = record_phase_executed_with_config_hash(
                    &workspace_folder,
                    LifecyclePhase::PostCreate,
                    updated_config.is_prebuild,
                    updated_config.config_hash.as_deref(),
                    updated_config.user_data_folder.as_deref(),
                )
                .await
                {
                    warn!("Failed to record marker for phase postCreate: {}", e);
                } else {
                    debug!(
                        "Recorded marker for blocking phase postCreate at {} (prebuild={})",
                        workspace_folder.display(),
                        updated_config.is_prebuild
                    );
                }
            }

            result.phases.push(phase_result);
        }
    } else {
        info!("Skipping postCreate phase");
    }

    // Execute dotfiles phase (postCreate -> dotfiles -> postStart boundary per SC-001)
    // Dotfiles are skipped in prebuild mode and when skip_post_create is set
    if !updated_config.is_prebuild && !updated_config.skip_post_create {
        if let Some(ref dotfiles_config) = config.dotfiles {
            if dotfiles_config.is_configured() {
                info!("Executing dotfiles phase (after postCreate, before postStart)");
                // A dotfiles failure does NOT fail `up` (#648). The reference
                // wraps its whole dotfiles invocation in a `try`/`catch` that
                // emits a `failed` progress event and does not re-throw, and the
                // contract is defensible on its own terms: dotfiles are a
                // personal convenience layered on a container that is already
                // correctly provisioned, so a typo in a personal repository URL
                // should not cost the user the container — or, worse, cost them
                // the `containerId` they need to reach the container that does
                // exist. The failure is not swallowed silently: the git or
                // script output is already on stderr, and the phase is recorded
                // as failed, which suppresses its completion marker below.
                // The reference's `.dotfilesMarker` makes the install once per
                // container: the script itself exits 0 when the marker exists.
                let dotfiles_marker = markers.as_ref().map(ContainerMarkers::dotfiles_marker_path);
                let phase_result = match execute_dotfiles_in_container(
                    dotfiles_config,
                    &updated_config,
                    docker,
                    dotfiles_marker.as_deref(),
                    progress_callback.as_ref(),
                )
                .await
                {
                    Ok(phase_result) => phase_result,
                    Err(e) => {
                        warn!("Dotfiles installation failed, continuing: {}", e);
                        PhaseResult {
                            phase: LifecyclePhase::Dotfiles,
                            commands: Vec::new(),
                            total_duration: Duration::default(),
                            success: false,
                        }
                    }
                };

                // Per FR-002: Record marker for blocking phase on successful execution
                if phase_result.success {
                    if let Err(e) = record_phase_executed_with_config_hash(
                        &workspace_folder,
                        LifecyclePhase::Dotfiles,
                        updated_config.is_prebuild,
                        updated_config.config_hash.as_deref(),
                        updated_config.user_data_folder.as_deref(),
                    )
                    .await
                    {
                        warn!("Failed to record marker for phase dotfiles: {}", e);
                    } else {
                        debug!(
                            "Recorded marker for blocking phase dotfiles at {} (prebuild={})",
                            workspace_folder.display(),
                            updated_config.is_prebuild
                        );
                    }
                }

                result.phases.push(phase_result);
            } else {
                debug!("Dotfiles not configured, skipping dotfiles phase");
            }
        } else {
            debug!("No dotfiles configuration provided, skipping dotfiles phase");
        }
    } else if updated_config.is_prebuild {
        info!("Skipping dotfiles phase (prebuild mode)");
    } else {
        info!("Skipping dotfiles phase (skip_post_create flag)");
    }

    // Execute postStart phase (if not skipped by non-blocking commands flag)
    if !updated_config.skip_non_blocking_commands {
        // Keyed on `State.StartedAt`, so it runs again after a restart and not on
        // a second invocation against a container that has not restarted.
        if let Some(post_start_commands) = gate_on_marker(
            commands.post_start.as_ref(),
            markers.as_ref(),
            docker,
            LifecyclePhase::PostStart,
            false,
        )
        .await?
        {
            result.non_blocking_phases.push(NonBlockingPhaseSpec {
                phase: LifecyclePhase::PostStart,
                commands: post_start_commands.commands.clone(),
                config: updated_config.clone(),
                context: container_context.clone(),
                timeout: updated_config.non_blocking_timeout,
                workspace_folder: workspace_folder.clone(),
                prebuild: updated_config.is_prebuild,
            });
            info!("Added postStart phase for non-blocking execution");
        }
    } else {
        info!("Skipping postStart phase (non-blocking commands disabled)");
    }

    // Execute postAttach phase (if not skipped by non-blocking commands flag)
    if !updated_config.skip_non_blocking_commands {
        if let Some(ref post_attach_commands) = commands.post_attach {
            result.non_blocking_phases.push(NonBlockingPhaseSpec {
                phase: LifecyclePhase::PostAttach,
                commands: post_attach_commands.commands.clone(),
                config: updated_config.clone(),
                context: container_context.clone(),
                timeout: updated_config.non_blocking_timeout,
                workspace_folder: workspace_folder.clone(),
                prebuild: updated_config.is_prebuild,
            });
            info!("Added postAttach phase for non-blocking execution");
        }
    } else {
        info!("Skipping postAttach phase (non-blocking commands disabled)");
    }

    debug!("Completed container lifecycle execution");
    Ok(result)
}

/// `commands`, unless the container's completion marker says the hook already ran
/// (#895). With no markers resolved (a runtime that reports no `Created`), the hook
/// is never gated. See [`crate::container_markers`].
async fn gate_on_marker<'a, D: Docker>(
    commands: Option<&'a LifecycleCommandList>,
    markers: Option<&ContainerMarkers>,
    docker: &D,
    phase: LifecyclePhase,
    force: bool,
) -> Result<Option<&'a LifecycleCommandList>> {
    let Some(commands) = commands else {
        return Ok(None);
    };
    match markers {
        None => Ok(Some(commands)),
        Some(markers) => Ok(markers
            .check_and_set(docker, phase, force)
            .await?
            .runs()
            .then_some(commands)),
    }
}

/// Where a host hook's output goes while the command runs.
#[derive(Clone, Copy)]
enum HostHookOutput {
    /// Each line to deacon's stderr as it arrives: the string and array forms
    /// (the reference's `print: 'continuous'`).
    Continuous,
    /// Held, in arrival order across both streams, and written in one piece
    /// when the command ends: each named entry of the object form (the
    /// reference's `print: 'end'`, so parallel entries never interleave).
    End,
}

/// Run one host hook command the way the reference's `runInitializeCommand`
/// does (`spec-node/utils.ts` 0.93.0): its stdout and stderr both reach deacon's
/// **stderr**, redacted line by line, either live or as one block (see
/// [`HostHookOutput`]). stdout is never written to: it carries the `up` result
/// document alone.
///
/// Both streams are also captured, unredacted, into the returned
/// [`std::process::Output`], exactly what `Command::output()` would have given
/// the caller. `kill_on_drop` takes the command down with a cancelled `up`
/// instead of leaving it running (#1088).
///
/// In [`HostHookOutput::End`] mode, `header` is written ahead of the held
/// output, in the same write.
async fn run_host_hook_command(
    mut command: tokio::process::Command,
    mode: HostHookOutput,
    header: Option<String>,
) -> std::io::Result<std::process::Output> {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let header = header.unwrap_or_default();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            // The reference names the entry before it runs it, so a command
            // that cannot start is still named.
            if matches!(mode, HostHookOutput::End) && !header.is_empty() {
                crate::io::write_stderr_text(&header);
            }
            return Err(e);
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let held = std::sync::Mutex::new(header);
    let (stdout, stderr, status) = tokio::join!(
        forward_host_stream(stdout, mode, &held),
        forward_host_stream(stderr, mode, &held),
        child.wait()
    );
    if matches!(mode, HostHookOutput::End) {
        let block = held.into_inner().unwrap_or_else(|p| p.into_inner());
        if !block.is_empty() {
            crate::io::write_stderr_text(&block);
        }
    }
    Ok(std::process::Output {
        status: status?,
        stdout,
        stderr,
    })
}

/// Copy `reader` a redacted line at a time, as the lines arrive, either to
/// deacon's stderr or onto `held` (see [`HostHookOutput`]), returning the
/// unredacted bytes read. A read error ends the copy; a failed write to
/// deacon's stderr drops only that line, so the pipe keeps draining and the
/// child never blocks on a full pipe.
async fn forward_host_stream<R>(
    reader: Option<R>,
    mode: HostHookOutput,
    held: &std::sync::Mutex<String>,
) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut captured = Vec::new();
    let Some(reader) = reader else {
        return captured;
    };
    let cfg = RedactionConfig::default();
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                captured.extend_from_slice(&line);
                let mut text = redact_if_enabled(&String::from_utf8_lossy(&line), &cfg);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                match mode {
                    HostHookOutput::Continuous => crate::io::write_stderr_text(&text),
                    HostHookOutput::End => held
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_str(&text),
                }
            }
        }
    }
    captured
}

/// The reference's header for one named entry of a host hook's object form,
/// `Running '<name>' from initializeCommand...` (`runInitializeCommand`,
/// `spec-node/utils.ts` 0.93.0), bold on a terminal like [`write_hook_header`],
/// newline-terminated so it can lead the entry's held output.
fn host_parallel_entry_header(phase: LifecyclePhase, key: &str) -> String {
    use std::io::IsTerminal;
    let header = format!("Running '{key}' from {}...", hook_property_name(phase));
    if std::io::stderr().is_terminal() {
        format!("\x1b[1m{header}\x1b[0m\n")
    } else {
        format!("{header}\n")
    }
}

/// The reference's header for the string and array forms of a host hook,
/// `Running the initializeCommand from devcontainer.json...`, written to
/// stderr ahead of the command's streamed output (`runInitializeCommand`,
/// `spec-node/utils.ts` 0.93.0). The reference names `devcontainer.json`
/// outright: a host hook comes from the configuration alone.
fn write_host_hook_header(phase: LifecyclePhase) {
    write_hook_header(&format!(
        "Running the {} from devcontainer.json...",
        hook_property_name(phase)
    ));
}

/// Execute a lifecycle phase on the host system (not in container)
#[instrument(skip(commands, context, progress_callback))]
async fn execute_host_lifecycle_phase<F>(
    phase: LifecyclePhase,
    commands: &[AggregatedLifecycleCommand],
    context: &SubstitutionContext,
    progress_callback: Option<&F>,
) -> Result<PhaseResult>
where
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    info!("Executing host lifecycle phase: {}", phase.as_str());
    let phase_start = Instant::now();

    let command_strings = build_phase_command_strings(commands);
    emit_phase_begin_event(progress_callback, phase, command_strings);

    let mut phase_result = PhaseResult::new(phase);

    // Execute each command individually, handling all format variants inline
    for agg_cmd in commands {
        match &agg_cmd.command {
            LifecycleCommandValue::Shell(command_template) => {
                let substituted_command = substitute_shell_and_log(command_template, context);

                let display_cmd = substituted_command.clone();
                let working_dir = context.local_workspace_folder.clone();
                let env_vars = context.local_env.clone();

                let start_time = Instant::now();

                if !agg_cmd.command.is_empty() {
                    write_host_hook_header(phase);
                }
                // Streamed live to deacon's stderr; `kill_on_drop` (set by the
                // helper) takes the command down with a cancelled `up` (#1088).
                let mut host_command = tokio::process::Command::new("sh");
                host_command
                    .args(["-c", &substituted_command])
                    .current_dir(&working_dir)
                    .envs(&env_vars);
                let output =
                    run_host_hook_command(host_command, HostHookOutput::Continuous, None).await;

                let duration = start_time.elapsed();

                match output {
                    Ok(output) => {
                        let exit_code = output.status.code().unwrap_or(-1);
                        let command_result = CommandResult {
                            command: display_cmd.clone(),
                            exit_code,
                            duration,
                            success: output.status.success(),
                            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                        };
                        if !command_result.success {
                            phase_result.success = false;
                            let error_msg = format!(
                                "Host lifecycle command failed in phase {} with exit code {}: {}",
                                phase.as_str(),
                                exit_code,
                                display_cmd
                            );
                            error!("{}", error_msg);
                            phase_result.commands.push(command_result);
                            phase_result.total_duration = phase_start.elapsed();
                            emit_phase_end_event(progress_callback, &phase_result);
                            return Err(DeaconError::Lifecycle(error_msg));
                        }
                        phase_result.commands.push(command_result);
                    }
                    Err(e) => {
                        let error_msg = format!(
                            "Failed to execute host shell command in phase {}: {}",
                            phase.as_str(),
                            e
                        );
                        error!("{}", error_msg);
                        phase_result.success = false;
                        phase_result.commands.push(CommandResult {
                            command: display_cmd,
                            exit_code: -1,
                            duration,
                            success: false,
                            stdout: String::new(),
                            stderr: e.to_string(),
                        });
                        phase_result.total_duration = phase_start.elapsed();
                        emit_phase_end_event(progress_callback, &phase_result);
                        return Err(DeaconError::Lifecycle(error_msg));
                    }
                }
            }
            LifecycleCommandValue::Exec(_) => {
                // Apply variable substitution element-wise
                let substituted = agg_cmd.command.substitute_variables(context);
                let substituted_args = match &substituted {
                    LifecycleCommandValue::Exec(a) => a.clone(),
                    _ => {
                        return Err(DeaconError::Lifecycle(format!(
                            "Internal error: variable substitution changed command variant for phase '{}'",
                            phase.as_str()
                        )));
                    }
                };

                if substituted_args.is_empty() {
                    debug!("Skipping empty exec-style host command");
                    continue;
                }

                let display_cmd = substituted_args.join(" ");
                debug!("Host exec-style command: {:?}", substituted_args);

                let start_time = Instant::now();
                let program = substituted_args[0].clone();
                let cmd_args: Vec<String> = substituted_args[1..].to_vec();
                let working_dir = context.local_workspace_folder.clone();
                let env_vars = context.local_env.clone();

                write_host_hook_header(phase);
                let mut host_command = tokio::process::Command::new(&program);
                host_command
                    .args(&cmd_args)
                    .current_dir(&working_dir)
                    .envs(&env_vars);
                let output =
                    run_host_hook_command(host_command, HostHookOutput::Continuous, None).await;

                let duration = start_time.elapsed();

                match output {
                    Ok(output) => {
                        let exit_code = output.status.code().unwrap_or(-1);
                        let command_result = CommandResult {
                            command: display_cmd.clone(),
                            exit_code,
                            duration,
                            success: output.status.success(),
                            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                        };
                        if !command_result.success {
                            phase_result.success = false;
                            let error_msg = format!(
                                "Host exec-style command failed in phase {} with exit code {}: {}",
                                phase.as_str(),
                                exit_code,
                                display_cmd
                            );
                            error!("{}", error_msg);
                            phase_result.commands.push(command_result);
                            phase_result.total_duration = phase_start.elapsed();
                            emit_phase_end_event(progress_callback, &phase_result);
                            return Err(DeaconError::Lifecycle(error_msg));
                        }
                        phase_result.commands.push(command_result);
                    }
                    Err(e) => {
                        let error_msg = format!(
                            "Failed to execute host exec-style command in phase {}: {}",
                            phase.as_str(),
                            e
                        );
                        error!("{}", error_msg);
                        phase_result.success = false;
                        phase_result.commands.push(CommandResult {
                            command: display_cmd,
                            exit_code: -1,
                            duration,
                            success: false,
                            stdout: String::new(),
                            stderr: e.to_string(),
                        });
                        phase_result.total_duration = phase_start.elapsed();
                        emit_phase_end_event(progress_callback, &phase_result);
                        return Err(DeaconError::Lifecycle(error_msg));
                    }
                }
            }
            LifecycleCommandValue::Parallel(_) => {
                // Apply variable substitution to all entries
                let substituted = agg_cmd.command.substitute_variables(context);
                let substituted_entries = match &substituted {
                    LifecycleCommandValue::Parallel(m) => m.clone(),
                    _ => {
                        return Err(DeaconError::Lifecycle(format!(
                            "Internal error: variable substitution changed command variant for phase '{}'",
                            phase.as_str()
                        )));
                    }
                };

                if substituted_entries.is_empty() {
                    debug!("Skipping empty parallel host command set");
                    continue;
                }

                debug!(
                    "Executing {} parallel host commands for phase {}",
                    substituted_entries.len(),
                    phase.as_str()
                );

                // Build display map for result collection and emit per-entry begin events
                let mut display_map: HashMap<String, String> =
                    HashMap::with_capacity(substituted_entries.len());
                for (key, value) in &substituted_entries {
                    let display = match value {
                        LifecycleCommandValue::Shell(s) => s.clone(),
                        LifecycleCommandValue::Exec(a) => a.join(" "),
                        _ => String::new(),
                    };

                    // Emit begin event for this entry
                    if let Some(callback) = progress_callback {
                        let command_id = format!("{}-{}", phase.as_str(), key);
                        let redaction_config = RedactionConfig::default();
                        let redacted = redact_if_enabled(&display, &redaction_config);
                        let event = ProgressEvent::LifecycleCommandBegin {
                            id: ProgressTracker::next_event_id(),
                            timestamp: ProgressTracker::current_timestamp(),
                            phase: phase.as_str().to_string(),
                            command_id,
                            command: redacted,
                        };
                        if let Err(e) = callback(event) {
                            debug!("Failed to emit command begin event: {}", e);
                        }
                    }

                    display_map.insert(key.clone(), display);
                }

                // Spawn all entries concurrently on a JoinSet; dropping it kills them
                let mut join_set = tokio::task::JoinSet::new();
                for (key, value) in substituted_entries.into_iter() {
                    let working_dir = context.local_workspace_folder.clone();
                    let env_vars = context.local_env.clone();
                    // The entry's header leads its output, held until it ends
                    // (the reference's `print: 'end'`); an entry with nothing to
                    // run gets neither, as in the reference.
                    let header = host_parallel_entry_header(phase, &key);
                    join_set.spawn(async move {
                        let start = Instant::now();
                        let output = match &value {
                            LifecycleCommandValue::Shell(cmd) => {
                                let mut host_command = tokio::process::Command::new("sh");
                                host_command
                                    .args(["-c", cmd])
                                    .current_dir(&working_dir)
                                    .envs(&env_vars);
                                run_host_hook_command(host_command, HostHookOutput::End, Some(header))
                                    .await
                            }
                            LifecycleCommandValue::Exec(args) if !args.is_empty() => {
                                let mut host_command = tokio::process::Command::new(&args[0]);
                                host_command
                                    .args(&args[1..])
                                    .current_dir(&working_dir)
                                    .envs(&env_vars);
                                run_host_hook_command(host_command, HostHookOutput::End, Some(header))
                                    .await
                            }
                            LifecycleCommandValue::Exec(_) => {
                                debug!("Skipping empty parallel exec-style host command '{}'", key);
                                return ParallelCommandResult {
                                    key,
                                    exit_code: 0,
                                    duration: start.elapsed(),
                                    success: true,
                                    stdout: String::new(),
                                    stderr: String::new(),
                                };
                            }
                            LifecycleCommandValue::Parallel(_) => {
                                warn!("Nested parallel commands are not supported; skipping entry '{}'", key);
                                return ParallelCommandResult {
                                    key,
                                    exit_code: 0,
                                    duration: start.elapsed(),
                                    success: true,
                                    stdout: String::new(),
                                    stderr: String::new(),
                                };
                            }
                        };
                        match output {
                            Ok(output) => ParallelCommandResult {
                                key,
                                exit_code: output.status.code().unwrap_or(-1),
                                duration: start.elapsed(),
                                success: output.status.success(),
                                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                            },
                            Err(e) => ParallelCommandResult {
                                key,
                                exit_code: -1,
                                duration: start.elapsed(),
                                success: false,
                                stdout: String::new(),
                                stderr: e.to_string(),
                            },
                        }
                    });
                }

                // Collect all results (wait for ALL - no early cancellation)
                let mut parallel_results = Vec::new();
                while let Some(join_result) = join_set.join_next().await {
                    match join_result {
                        Ok(result) => {
                            // Emit per-entry end event
                            let command_id = format!("{}-{}", phase.as_str(), result.key);
                            if let Some(callback) = progress_callback {
                                let event = ProgressEvent::LifecycleCommandEnd {
                                    id: ProgressTracker::next_event_id(),
                                    timestamp: ProgressTracker::current_timestamp(),
                                    phase: phase.as_str().to_string(),
                                    command_id,
                                    duration_ms: result.duration.as_millis() as u64,
                                    success: result.success,
                                    exit_code: Some(result.exit_code),
                                };
                                if let Err(e) = callback(event) {
                                    debug!("Failed to emit command end event: {}", e);
                                }
                            }

                            let display_cmd = display_map
                                .get(&result.key)
                                .filter(|s| !s.is_empty())
                                .cloned()
                                .unwrap_or_else(|| result.key.clone());
                            let cmd_result = CommandResult {
                                command: format!("[{}] {}", result.key, display_cmd),
                                exit_code: result.exit_code,
                                duration: result.duration,
                                success: result.success,
                                stdout: result.stdout.clone(),
                                stderr: result.stderr.clone(),
                            };
                            if !cmd_result.success {
                                phase_result.success = false;
                            }
                            phase_result.commands.push(cmd_result);
                            parallel_results.push(result);
                        }
                        Err(e) => {
                            error!("Parallel host task panicked: {}", e);
                            phase_result.success = false;
                            phase_result.commands.push(CommandResult {
                                command: "parallel task panicked".to_string(),
                                exit_code: -1,
                                duration: Duration::default(),
                                success: false,
                                stdout: String::new(),
                                stderr: e.to_string(),
                            });
                        }
                    }
                }

                // Report all failures and return error if any failed
                if let Some(error_msg) =
                    aggregate_parallel_failures(&parallel_results, phase, "Parallel host commands")
                {
                    error!("{}", error_msg);
                    phase_result.total_duration = phase_start.elapsed();
                    emit_phase_end_event(progress_callback, &phase_result);
                    return Err(DeaconError::Lifecycle(error_msg));
                }
            }
        }
    }

    phase_result.total_duration = phase_start.elapsed();
    emit_phase_end_event(progress_callback, &phase_result);

    info!(
        "Completed host lifecycle phase: {} in {:?}",
        phase.as_str(),
        phase_result.total_duration
    );
    Ok(phase_result)
}

/// The `devcontainer.json` property a container-side phase's hooks come from
/// (`onCreateCommand`, …), which is how the reference names the hook in its
/// output.
fn hook_property_name(phase: LifecyclePhase) -> String {
    format!("{}Command", phase.as_str())
}

/// Write one of the reference's lifecycle headers (`Running the postCreateCommand
/// from devcontainer.json...`, `Running parallel1 of postCreateCommand from
/// Feature './rabbit'...`) to stderr, where the hooks' own output goes
/// (`injectHeadless.ts` 0.93.0, `runLifecycleCommand`, :524 and :544). The
/// reference makes it bold; deacon does so only on a terminal, so a captured log
/// carries no escape codes.
fn write_hook_header(text: &str) {
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        crate::io::write_stderr_line(&format!("\x1b[1m{text}\x1b[0m"));
    } else {
        crate::io::write_stderr_line(text);
    }
}

/// Execute a single lifecycle phase with source-attributed commands.
///
/// T027: This function supports fail-fast error handling with source attribution.
/// When a command fails, execution stops immediately and the error message includes
/// which feature or config provided the failing command.
///
/// # Arguments
///
/// * `phase` - The lifecycle phase to execute
/// * `commands` - Commands with source attribution (from features and config)
/// * `config` - Container lifecycle configuration
/// * `docker` - Docker client
/// * `context` - Variable substitution context
/// * `progress_callback` - Optional callback for progress events
pub async fn execute_lifecycle_phase_with_sources<D, F>(
    phase: LifecyclePhase,
    commands: &[AggregatedLifecycleCommand],
    config: &ContainerLifecycleConfig,
    docker: &D,
    context: &SubstitutionContext,
    progress_callback: Option<&F>,
) -> Result<PhaseResult>
where
    D: Docker,
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    execute_lifecycle_phase_impl(phase, commands, config, docker, context, progress_callback).await
}

/// Execute a single lifecycle phase in the container (implementation detail)
/// This is the actual implementation extracted to support both blocking and non-blocking execution
///
/// T027: Now accepts AggregatedLifecycleCommand to support source attribution in error messages
#[instrument(skip(commands, config, docker, context, progress_callback))]
async fn execute_lifecycle_phase_impl<D, F>(
    phase: LifecyclePhase,
    commands: &[AggregatedLifecycleCommand],
    config: &ContainerLifecycleConfig,
    docker: &D,
    context: &SubstitutionContext,
    progress_callback: Option<&F>,
) -> Result<PhaseResult>
where
    D: Docker,
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    debug!("Executing lifecycle phase: {}", phase.as_str());
    let phase_start = Instant::now();

    let command_strings = build_phase_command_strings(commands);
    emit_phase_begin_event(progress_callback, phase, command_strings);

    let mut phase_result = PhaseResult::new(phase);

    for (i, agg_cmd) in commands.iter().enumerate() {
        if !agg_cmd.command.is_empty() {
            write_hook_header(&format!(
                "Running the {} from {}...",
                hook_property_name(phase),
                agg_cmd.source.header_origin()
            ));
        }
        // Dispatch based on command format
        match &agg_cmd.command {
            LifecycleCommandValue::Shell(command_template) => {
                debug!(
                    "Executing command {} of {} for phase {} (source: {}): {}",
                    i + 1,
                    commands.len(),
                    phase.as_str(),
                    agg_cmd.source,
                    command_template
                );

                // Generate unique command ID
                let command_id = format!("{}-{}", phase.as_str(), i + 1);

                let start_time = Instant::now();

                let substituted_command = substitute_shell_and_log(command_template, context);

                // Apply redaction to command string for event emission
                let redaction_config = RedactionConfig::default();
                let redacted_command = redact_if_enabled(&substituted_command, &redaction_config);

                // Emit command begin event
                if let Some(callback) = progress_callback {
                    let event = ProgressEvent::LifecycleCommandBegin {
                        id: ProgressTracker::next_event_id(),
                        timestamp: ProgressTracker::current_timestamp(),
                        phase: phase.as_str().to_string(),
                        command_id: command_id.clone(),
                        command: redacted_command.clone(),
                    };
                    if let Err(e) = callback(event) {
                        debug!("Failed to emit command begin event: {}", e);
                    }
                }

                // Create exec configuration
                let exec_config = ExecConfig {
                    user: config.user.clone(),
                    working_dir: Some(config.container_workspace_folder.clone()),
                    env: config.container_env.clone(),
                    tty: config.force_pty,
                    interactive: false,
                    detach: false,
                    // Compact mode buffers output (see `capture_output`); verbose/
                    // non-TTY/JSON streams it live as before.
                    silent: config.capture_output,
                    stdout_to_stderr: true,
                    terminal_size: None,
                };

                // The reference's own invocation: `/bin/sh -c <command>`, never a
                // login or interactive shell (#966). The probed environment arrives
                // as `-e` flags; startup files are sourced only by the probe.
                let command_args =
                    crate::container_env_probe::lifecycle_hook_argv(&substituted_command);

                let exec_result = docker
                    .exec(&config.container_id, &command_args, exec_config)
                    .await;

                let duration = start_time.elapsed();

                match exec_result {
                    Ok(exec_result) => {
                        // Compact mode: replay the buffered output if the command
                        // failed (no-op on success or when streamed live).
                        replay_captured_lifecycle_output(config.capture_output, &exec_result);
                        debug!(
                            "Container command completed with exit code: {} in {:?}",
                            exec_result.exit_code, duration
                        );

                        // Emit command end event (success)
                        if let Some(callback) = progress_callback {
                            let event = ProgressEvent::LifecycleCommandEnd {
                                id: ProgressTracker::next_event_id(),
                                timestamp: ProgressTracker::current_timestamp(),
                                phase: phase.as_str().to_string(),
                                command_id: command_id.clone(),
                                duration_ms: duration.as_millis() as u64,
                                success: exec_result.success,
                                exit_code: Some(exec_result.exit_code),
                            };
                            if let Err(e) = callback(event) {
                                debug!("Failed to emit command end event: {}", e);
                            }
                        }

                        let command_result = CommandResult {
                            command: substituted_command.clone(),
                            exit_code: exec_result.exit_code,
                            duration,
                            success: exec_result.success,
                            stdout: String::new(),
                            stderr: String::new(),
                        };

                        phase_result.commands.push(command_result);

                        // T027: Fail-fast behavior - stop immediately on command failure with source attribution
                        if exec_result.exit_code != 0 {
                            phase_result.success = false;
                            let error_msg = format!(
                                "Lifecycle command failed (source: {}) in phase {} with exit code {}: {}",
                                agg_cmd.source,
                                phase.as_str(),
                                exec_result.exit_code,
                                substituted_command
                            );
                            error!("{}", error_msg);

                            phase_result.total_duration = phase_start.elapsed();
                            emit_phase_end_event(progress_callback, &phase_result);

                            return Err(DeaconError::Lifecycle(error_msg));
                        }
                    }
                    Err(e) => {
                        // Emit command end event (failure)
                        if let Some(callback) = progress_callback {
                            let event = ProgressEvent::LifecycleCommandEnd {
                                id: ProgressTracker::next_event_id(),
                                timestamp: ProgressTracker::current_timestamp(),
                                phase: phase.as_str().to_string(),
                                command_id: command_id.clone(),
                                duration_ms: duration.as_millis() as u64,
                                success: false,
                                exit_code: None,
                            };
                            if let Err(emit_err) = callback(event) {
                                debug!("Failed to emit command end event: {}", emit_err);
                            }
                        }

                        phase_result.success = false;
                        phase_result.total_duration = phase_start.elapsed();
                        emit_phase_end_event(progress_callback, &phase_result);

                        error!(
                            "Failed to execute container command (source: {}) in phase {}: {}",
                            agg_cmd.source,
                            phase.as_str(),
                            e
                        );
                        return Err(DeaconError::Lifecycle(format!(
                            "Failed to execute container command (source: {}) in phase {}: {}",
                            agg_cmd.source,
                            phase.as_str(),
                            e
                        )));
                    }
                }
            }
            LifecycleCommandValue::Exec(args) => {
                debug!(
                    "Executing exec-style command {} of {} for phase {} (source: {}): {:?}",
                    i + 1,
                    commands.len(),
                    phase.as_str(),
                    agg_cmd.source,
                    args
                );

                let command_id = format!("{}-{}", phase.as_str(), i + 1);
                let start_time = Instant::now();

                // Apply variable substitution element-wise
                let substituted = agg_cmd.command.substitute_variables(context);
                let substituted_args = match &substituted {
                    LifecycleCommandValue::Exec(a) => a.clone(),
                    _ => {
                        return Err(DeaconError::Lifecycle(format!(
                            "Internal error: variable substitution changed command variant for phase '{}'",
                            phase.as_str()
                        )));
                    }
                };

                if substituted_args.is_empty() {
                    debug!("Skipping empty exec-style command");
                    continue;
                }

                let display_cmd = substituted_args.join(" ");

                // Apply redaction
                let redaction_config = RedactionConfig::default();
                let redacted_command = redact_if_enabled(&display_cmd, &redaction_config);

                // Emit command begin event
                if let Some(callback) = progress_callback {
                    let event = ProgressEvent::LifecycleCommandBegin {
                        id: ProgressTracker::next_event_id(),
                        timestamp: ProgressTracker::current_timestamp(),
                        phase: phase.as_str().to_string(),
                        command_id: command_id.clone(),
                        command: redacted_command.clone(),
                    };
                    if let Err(e) = callback(event) {
                        debug!("Failed to emit command begin event: {}", e);
                    }
                }

                // Create exec configuration
                let exec_config = ExecConfig {
                    user: config.user.clone(),
                    working_dir: Some(config.container_workspace_folder.clone()),
                    env: config.container_env.clone(),
                    tty: config.force_pty,
                    interactive: false,
                    detach: false,
                    // Compact mode buffers output (see `capture_output`); verbose/
                    // non-TTY/JSON streams it live as before.
                    silent: config.capture_output,
                    stdout_to_stderr: true,
                    terminal_size: None,
                };

                // Pass args directly to docker exec - NO shell wrapping
                let exec_result = docker
                    .exec(&config.container_id, &substituted_args, exec_config)
                    .await;

                let duration = start_time.elapsed();

                match exec_result {
                    Ok(exec_result) => {
                        // Compact mode: replay the buffered output if the command
                        // failed (no-op on success or when streamed live).
                        replay_captured_lifecycle_output(config.capture_output, &exec_result);
                        debug!(
                            "Exec-style command completed with exit code: {} in {:?}",
                            exec_result.exit_code, duration
                        );

                        // Emit command end event
                        if let Some(callback) = progress_callback {
                            let event = ProgressEvent::LifecycleCommandEnd {
                                id: ProgressTracker::next_event_id(),
                                timestamp: ProgressTracker::current_timestamp(),
                                phase: phase.as_str().to_string(),
                                command_id: command_id.clone(),
                                duration_ms: duration.as_millis() as u64,
                                success: exec_result.success,
                                exit_code: Some(exec_result.exit_code),
                            };
                            if let Err(e) = callback(event) {
                                debug!("Failed to emit command end event: {}", e);
                            }
                        }

                        let command_result = CommandResult {
                            command: display_cmd,
                            exit_code: exec_result.exit_code,
                            duration,
                            success: exec_result.success,
                            stdout: String::new(),
                            stderr: String::new(),
                        };

                        phase_result.commands.push(command_result);

                        // Fail-fast: stop on non-zero exit code
                        if exec_result.exit_code != 0 {
                            phase_result.success = false;
                            let error_msg = format!(
                                "Exec-style lifecycle command failed (source: {}) in phase {} with exit code {}: {:?}",
                                agg_cmd.source,
                                phase.as_str(),
                                exec_result.exit_code,
                                substituted_args
                            );
                            error!("{}", error_msg);

                            phase_result.total_duration = phase_start.elapsed();
                            emit_phase_end_event(progress_callback, &phase_result);
                            return Err(DeaconError::Lifecycle(error_msg));
                        }
                    }
                    Err(e) => {
                        // Emit command end event (failure)
                        if let Some(callback) = progress_callback {
                            let event = ProgressEvent::LifecycleCommandEnd {
                                id: ProgressTracker::next_event_id(),
                                timestamp: ProgressTracker::current_timestamp(),
                                phase: phase.as_str().to_string(),
                                command_id: command_id.clone(),
                                duration_ms: duration.as_millis() as u64,
                                success: false,
                                exit_code: None,
                            };
                            if let Err(emit_err) = callback(event) {
                                debug!("Failed to emit command end event: {}", emit_err);
                            }
                        }

                        phase_result.success = false;
                        phase_result.total_duration = phase_start.elapsed();
                        emit_phase_end_event(progress_callback, &phase_result);

                        error!(
                            "Failed to execute exec-style command (source: {}) in phase {}: {}",
                            agg_cmd.source,
                            phase.as_str(),
                            e
                        );
                        return Err(DeaconError::Lifecycle(format!(
                            "Failed to execute exec-style command (source: {}) in phase {}: {}",
                            agg_cmd.source,
                            phase.as_str(),
                            e
                        )));
                    }
                }
            }
            LifecycleCommandValue::Parallel(entries) => {
                debug!(
                    "Executing parallel command set for phase {} (source: {}) with {} entries",
                    phase.as_str(),
                    agg_cmd.source,
                    entries.len()
                );

                if entries.is_empty() {
                    debug!("Skipping empty parallel command set");
                    continue;
                }

                // Apply variable substitution to all entries
                let substituted = agg_cmd.command.substitute_variables(context);
                let substituted_entries = match &substituted {
                    LifecycleCommandValue::Parallel(m) => m.clone(),
                    _ => {
                        return Err(DeaconError::Lifecycle(format!(
                            "Internal error: variable substitution changed command variant for phase '{}'",
                            phase.as_str()
                        )));
                    }
                };

                // Emit per-entry begin events
                for key in substituted_entries.keys() {
                    let command_id = format!("{}-{}", phase.as_str(), key);
                    if let Some(callback) = progress_callback {
                        let display = match substituted_entries.get(key) {
                            Some(LifecycleCommandValue::Shell(s)) => s.clone(),
                            Some(LifecycleCommandValue::Exec(a)) => a.join(" "),
                            _ => String::new(),
                        };
                        let redaction_config = RedactionConfig::default();
                        let redacted = redact_if_enabled(&display, &redaction_config);
                        let event = ProgressEvent::LifecycleCommandBegin {
                            id: ProgressTracker::next_event_id(),
                            timestamp: ProgressTracker::current_timestamp(),
                            phase: phase.as_str().to_string(),
                            command_id,
                            command: redacted,
                        };
                        if let Err(e) = callback(event) {
                            debug!("Failed to emit command begin event: {}", e);
                        }
                    }
                }

                // Build futures for all entries - they all borrow docker concurrently
                let futures: Vec<_> = substituted_entries
                    .iter()
                    .map(|(key, value)| {
                        let key = key.clone();
                        let command_args = match value {
                            LifecycleCommandValue::Shell(cmd) => {
                                crate::container_env_probe::lifecycle_hook_argv(cmd)
                            }
                            LifecycleCommandValue::Exec(args) => args.clone(),
                            LifecycleCommandValue::Parallel(_) => {
                                warn!(key = %key, "Nested parallel commands are not supported; skipping entry");
                                vec![]
                            }
                        };
                        let exec_config = ExecConfig {
                            user: config.user.clone(),
                            working_dir: Some(config.container_workspace_folder.clone()),
                            env: config.container_env.clone(),
                            tty: config.force_pty,
                            interactive: false,
                            detach: false,
                            silent: false,
                            stdout_to_stderr: true,
                            terminal_size: None,
                        };
                        let container_id = &config.container_id;
                        async move {
                            let start_time = Instant::now();
                            if command_args.is_empty() {
                                debug!(
                                    "Skipping empty parallel exec-style container command '{}'",
                                    key
                                );
                                return ParallelCommandResult {
                                    key,
                                    exit_code: 0,
                                    duration: start_time.elapsed(),
                                    success: true,
                                    stdout: String::new(),
                                    stderr: String::new(),
                                };
                            }
                            // Prefix each output line with `[key]` so concurrent
                            // parallel-command output is attributable in real time.
                            let line_prefix = format!("[{}] ", key);
                            match docker
                                .exec_with_line_prefix(
                                    container_id,
                                    &command_args,
                                    exec_config,
                                    &line_prefix,
                                )
                                .await
                            {
                                Ok(result) => ParallelCommandResult {
                                    key,
                                    exit_code: result.exit_code,
                                    duration: start_time.elapsed(),
                                    success: result.success,
                                    stdout: result.stdout,
                                    stderr: result.stderr,
                                },
                                Err(e) => {
                                    error!(
                                        "[{}] Parallel command failed in phase {}: {}",
                                        key,
                                        phase.as_str(),
                                        e
                                    );
                                    ParallelCommandResult {
                                        key,
                                        exit_code: -1,
                                        duration: start_time.elapsed(),
                                        success: false,
                                        stdout: String::new(),
                                        stderr: e.to_string(),
                                    }
                                }
                            }
                        }
                    })
                    .collect();

                // Execute all concurrently and wait for ALL (no cancellation per Decision 8)
                let results = futures::future::join_all(futures).await;

                // Emit per-entry end events and collect results
                for result in &results {
                    // The reference names each entry once it has finished, ahead
                    // of the entry's buffered output (`injectHeadless.ts:524`);
                    // deacon has already streamed that output `[key]`-prefixed.
                    write_hook_header(&format!(
                        "Running {} of {} from {}...",
                        result.key,
                        hook_property_name(phase),
                        agg_cmd.source.header_origin()
                    ));
                    let command_id = format!("{}-{}", phase.as_str(), result.key);
                    if let Some(callback) = progress_callback {
                        let event = ProgressEvent::LifecycleCommandEnd {
                            id: ProgressTracker::next_event_id(),
                            timestamp: ProgressTracker::current_timestamp(),
                            phase: phase.as_str().to_string(),
                            command_id,
                            duration_ms: result.duration.as_millis() as u64,
                            success: result.success,
                            exit_code: Some(result.exit_code),
                        };
                        if let Err(e) = callback(event) {
                            debug!("Failed to emit command end event: {}", e);
                        }
                    }

                    let display_cmd = match substituted_entries.get(&result.key) {
                        Some(LifecycleCommandValue::Shell(s)) => s.clone(),
                        Some(LifecycleCommandValue::Exec(a)) => a.join(" "),
                        _ => result.key.clone(),
                    };
                    phase_result.commands.push(CommandResult {
                        command: format!("[{}] {}", result.key, display_cmd),
                        exit_code: result.exit_code,
                        duration: result.duration,
                        success: result.success,
                        stdout: result.stdout.clone(),
                        stderr: result.stderr.clone(),
                    });
                }

                // Check for failures - aggregate all failed keys
                if let Some(error_msg) = aggregate_parallel_failures(
                    &results,
                    phase,
                    &format!("Parallel lifecycle commands (source: {})", agg_cmd.source),
                ) {
                    phase_result.success = false;
                    error!("{}", error_msg);
                    phase_result.total_duration = phase_start.elapsed();
                    emit_phase_end_event(progress_callback, &phase_result);
                    return Err(DeaconError::Lifecycle(error_msg));
                }
            }
        }
    }

    phase_result.total_duration = phase_start.elapsed();
    emit_phase_end_event(progress_callback, &phase_result);

    debug!(
        "Completed lifecycle phase: {} in {:?}",
        phase.as_str(),
        phase_result.total_duration
    );
    Ok(phase_result)
}

/// The install-script names the reference CLI looks for, in its order.
///
/// Transcribed from `installCommands` in the pinned reference source
/// (`src/spec-common/dotfiles.ts`, oracle 0.87.0) and echoed by its own
/// `--dotfiles-install-command` help text. The ORDER is part of the behavior:
/// the first name that exists in the clone wins, so a repository carrying both
/// `install` and `setup.sh` runs `install`.
const DOTFILES_INSTALL_COMMANDS: [&str; 8] = [
    "install.sh",
    "install",
    "bootstrap.sh",
    "bootstrap",
    "script/bootstrap",
    "setup.sh",
    "setup",
    "script/setup",
];

/// The reference CLI's default clone target (`--dotfiles-target-path` default).
const DOTFILES_DEFAULT_TARGET_PATH: &str = "~/dotfiles";

/// Expand a leading `~` / `~/…` in a container-side path to `home_dir`.
///
/// The dotfiles script quotes the target path so the container's shell will not
/// expand `~` for us. A bare `~` maps to the home directory; `~/x` maps to
/// `home_dir/x`. Anything else (including `~otheruser`, which we can't resolve
/// without a passwd lookup) is returned unchanged.
fn expand_container_tilde(path: &str, home_dir: &str) -> String {
    if path == "~" {
        home_dir.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{}", home_dir, rest)
    } else {
        path.to_string()
    }
}

/// Resolve a `--dotfiles-repository` value into something `git clone` accepts.
///
/// The reference rewrites a bare `owner/repo` into a GitHub HTTPS URL and leaves
/// everything else alone (`src/spec-common/dotfiles.ts`):
///
/// ```text
/// if (repository.indexOf(':') === -1 && !/^\.{0,2}\//.test(repository)) {
///     repository = `https://github.com/${repository}.git`;
/// }
/// ```
///
/// A value containing `:` is already a URL or an scp-style remote
/// (`git@github.com:owner/repo`); one starting with `/`, `./` or `../` is a
/// path. Everything else is the shorthand — which deacon's own `--help` has
/// advertised since before it was implemented (#647).
fn normalize_dotfiles_repository(repository: &str) -> String {
    let is_path = repository.starts_with('/')
        || repository.starts_with("./")
        || repository.starts_with("../");
    if repository.contains(':') || is_path {
        repository.to_string()
    } else {
        format!("https://github.com/{}.git", repository)
    }
}

/// Build the single shell script that installs dotfiles inside the container.
///
/// This mirrors `installDotfiles` in the pinned reference source, and being one
/// script rather than a sequence of `docker exec`s is the point rather than an
/// optimization: the previous shape ran the install-script detection as its own
/// exec and read the result's `stdout`, which is always empty for a
/// `silent: false` exec because that branch forwards the child's stdout to
/// deacon's stderr instead of capturing it. The detector therefore never
/// detected anything, and no dotfiles repository's install script had ever run
/// under deacon unless `--dotfiles-install-command` was passed (#647). A shell
/// that decides for itself cannot lose the answer on the way back.
///
/// `repository`, `target_path` and `install_command` are all user-supplied and
/// are interpolated exactly once each, shell-quoted. In particular the install
/// command is a FILE NAME, not a shell fragment: the reference tests `-f`, makes
/// it executable and execs it, so `--dotfiles-install-command 'echo hi'` exits
/// 126 with `Could not locate 'echo hi'...` rather than running `echo`
/// (measured at oracle 0.87.0).
fn build_dotfiles_script(
    repository: &str,
    target_path: &str,
    install_command: Option<&str>,
    marker: Option<&str>,
) -> String {
    let target = shell_words::quote(target_path).into_owned();
    let repo = shell_words::quote(repository).into_owned();

    // The reference's first line (#895): once the container's `.dotfilesMarker`
    // exists, the install is skipped and the script exits 0. The marker is created
    // BEFORE the clone, so a failed install is not retried either.
    let guard = marker
        .map(crate::container_markers::dotfiles_marker_guard)
        .unwrap_or_default();

    // `[ -e <target> ] ||` is the reference's guard, and it is why an existing
    // dotfiles directory is left alone instead of being removed and re-cloned
    // (#649).
    let mut script = format!(
        "{guard}command -v git >/dev/null 2>&1 || {{ echo 'git not found' >&2; exit 1; }}\n\
         [ -e {target} ] || git clone --depth 1 {repo} {target} || exit $?\n\
         cd {target} || exit $?\n"
    );

    match install_command {
        Some(command) => {
            // Resolve as `./<cmd>` first, then as an absolute/relative path,
            // chmod'ing a non-executable target — the reference's own three
            // arms, including its 126 for "neither exists".
            script.push_str(&format!("installCommand={}\n", shell_words::quote(command)));
            script.push_str(
                "if [ -f \"./$installCommand\" ]; then\n\
                 \tif [ ! -x \"./$installCommand\" ]; then\n\
                 \t\techo \"Setting './$installCommand' as executable\"\n\
                 \t\tchmod +x \"./$installCommand\"\n\
                 \tfi\n\
                 \techo \"Executing command './$installCommand'...\"\n\
                 \t\"./$installCommand\"\n\
                 elif [ -f \"$installCommand\" ]; then\n\
                 \tif [ ! -x \"$installCommand\" ]; then\n\
                 \t\techo \"Setting '$installCommand' as executable\"\n\
                 \t\tchmod +x \"$installCommand\"\n\
                 \tfi\n\
                 \techo \"Executing command '$installCommand'...\"\n\
                 \t\"$installCommand\"\n\
                 else\n\
                 \techo \"Could not locate '$installCommand'...\"\n\
                 \texit 126\n\
                 fi\n",
            );
        }
        None => {
            // No install command: take the first known name that exists, and
            // failing that link the repository's dotfiles into the home
            // directory — which is the whole of what a dotfiles repo with no
            // installer is for, and which deacon did not do at all (#647).
            script.push_str(&format!(
                "installCommand=\n\
                 for f in {names}\n\
                 do\n\
                 \tif [ -e \"$f\" ]; then\n\
                 \t\tinstallCommand=$f\n\
                 \t\tbreak\n\
                 \tfi\n\
                 done\n",
                names = DOTFILES_INSTALL_COMMANDS.join(" "),
            ));
            // The reference's exclusion pattern is `/(.|..|.git)$` with
            // unescaped dots, so it also drops any two-character entry such as
            // `.z`. deacon escapes them; the difference is only observable for
            // a dotfile whose name is one or two characters long, and importing
            // a latent bug for that is the worse trade.
            script.push_str(&format!(
                "if [ -z \"$installCommand\" ]; then\n\
                 \tdotfiles=$(ls -d {target}/.* 2>/dev/null | grep -v -E '/(\\.|\\.\\.|\\.git)$')\n\
                 \tif [ -n \"$dotfiles\" ]; then\n\
                 \t\techo \"Linking dotfiles: $dotfiles\"\n\
                 \t\tln -sf $dotfiles ~ 2>/dev/null\n\
                 \telse\n\
                 \t\techo 'No dotfiles found.'\n\
                 \tfi\n\
                 else\n\
                 \tif [ ! -x \"$installCommand\" ]; then\n\
                 \t\techo \"Setting '$installCommand' as executable\"\n\
                 \t\tchmod +x \"$installCommand\"\n\
                 \tfi\n\
                 \techo \"Executing command '$installCommand'...\"\n\
                 \t./\"$installCommand\"\n\
                 fi\n"
            ));
        }
    }

    script
}

/// Execute dotfiles installation in the container.
///
/// Per spec SC-001, dotfiles execute at the `postCreate -> dotfiles -> postStart`
/// boundary. One `sh -c` runs the whole of it — see [`build_dotfiles_script`]
/// for why that shape, and not a sequence of execs, is load-bearing.
///
/// # Arguments
///
/// * `dotfiles_config` - Configuration for dotfiles (repository, target path, install command)
/// * `lifecycle_config` - Container lifecycle configuration
/// * `docker` - Docker client for executing commands
/// * `progress_callback` - Optional callback for progress events
#[instrument(skip(dotfiles_config, lifecycle_config, docker, progress_callback))]
async fn execute_dotfiles_in_container<D, F>(
    dotfiles_config: &DotfilesConfig,
    lifecycle_config: &ContainerLifecycleConfig,
    docker: &D,
    marker: Option<&str>,
    progress_callback: Option<&F>,
) -> Result<PhaseResult>
where
    D: Docker,
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    let phase = LifecyclePhase::Dotfiles;
    let phase_start = Instant::now();

    info!(
        "Executing dotfiles phase in container: {}",
        lifecycle_config.container_id
    );

    let mut phase_result = PhaseResult {
        phase,
        commands: Vec::new(),
        total_duration: Duration::default(),
        success: true,
    };

    // Get repository URL
    let repository = match &dotfiles_config.repository {
        Some(repo) => normalize_dotfiles_repository(repo),
        None => {
            debug!("No dotfiles repository configured");
            phase_result.total_duration = phase_start.elapsed();
            return Ok(phase_result);
        }
    };

    // Emit phase begin event
    if let Some(callback) = progress_callback {
        let event = ProgressEvent::LifecyclePhaseBegin {
            id: ProgressTracker::next_event_id(),
            timestamp: ProgressTracker::current_timestamp(),
            phase: phase.as_str().to_string(),
            commands: vec![format!("dotfiles: {}", repository)],
        };
        if let Err(e) = callback(event) {
            debug!("Failed to emit phase begin event: {}", e);
        }
    }

    // Determine user and target path
    let user = lifecycle_config
        .user
        .clone()
        .unwrap_or_else(|| "root".to_string());
    // The container-side home directory for the resolved user, used to expand a
    // leading `~` in the default target and in a user-supplied one.
    let home_dir = if user == "root" {
        "/root".to_string()
    } else {
        format!("/home/{}", user)
    };
    let target_path = expand_container_tilde(
        dotfiles_config
            .target_path
            .as_deref()
            .unwrap_or(DOTFILES_DEFAULT_TARGET_PATH),
        &home_dir,
    );

    debug!(
        "Installing dotfiles from {} to container path: {} as user: {}",
        repository, target_path, user
    );

    let exec_config = ExecConfig {
        user: Some(user.clone()),
        working_dir: None,
        env: lifecycle_config.container_env.clone(),
        tty: lifecycle_config.force_pty,
        interactive: false,
        detach: false,
        silent: false,
        stdout_to_stderr: true,
        terminal_size: None,
    };

    let script = build_dotfiles_script(
        &repository,
        &target_path,
        dotfiles_config.install_command.as_deref(),
        marker,
    );
    let command = vec!["sh".to_string(), "-c".to_string(), script];

    let start = Instant::now();
    let result = docker
        .exec(&lifecycle_config.container_id, &command, exec_config)
        .await
        .map_err(|e| DeaconError::Lifecycle(format!("Failed to install dotfiles: {}", e)))?;

    phase_result.commands.push(CommandResult {
        command: format!("dotfiles: git clone {} {}", repository, target_path),
        exit_code: result.exit_code,
        duration: start.elapsed(),
        success: result.success,
        stdout: result.stdout.clone(),
        stderr: result.stderr.clone(),
    });

    if !result.success {
        // A failed phase, not a failed `up` (#648) — the caller keeps going and
        // does not record a completion marker for a phase that did not complete.
        // The script's own diagnosis (`fatal: repository … does not exist`,
        // `Could not locate '<cmd>'...`) is already on stderr; adding a second
        // sentence here would be the only place deacon spoke about it, so the
        // `warn!` is where it belongs rather than an error return.
        warn!(
            "Dotfiles installation failed (exit code {}); leaving the container up. \
             Check that git is installed in the container and that the repository is reachable.",
            result.exit_code
        );
        phase_result.success = false;
        phase_result.total_duration = phase_start.elapsed();
        emit_phase_end_event(progress_callback, &phase_result);
        return Ok(phase_result);
    }

    info!("Dotfiles installation completed successfully");

    phase_result.total_duration = phase_start.elapsed();
    emit_phase_end_event(progress_callback, &phase_result);

    debug!(
        "Completed dotfiles phase in {:?}",
        phase_result.total_duration
    );
    Ok(phase_result)
}

/// Convert aggregated commands to display strings for progress events.
fn build_phase_command_strings(commands: &[AggregatedLifecycleCommand]) -> Vec<String> {
    commands
        .iter()
        .map(|agg| match &agg.command {
            LifecycleCommandValue::Shell(s) => s.clone(),
            LifecycleCommandValue::Exec(args) => args.join(" "),
            LifecycleCommandValue::Parallel(map) => {
                let keys: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
                format!("parallel: {}", keys.join(", "))
            }
        })
        .collect()
}

/// Emit a phase-begin progress event.
fn emit_phase_begin_event<F>(
    progress_callback: Option<&F>,
    phase: LifecyclePhase,
    command_strings: Vec<String>,
) where
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    if let Some(callback) = progress_callback {
        let event = ProgressEvent::LifecyclePhaseBegin {
            id: ProgressTracker::next_event_id(),
            timestamp: ProgressTracker::current_timestamp(),
            phase: phase.as_str().to_string(),
            commands: command_strings,
        };
        if let Err(e) = callback(event) {
            debug!("Failed to emit phase begin event: {}", e);
        }
    }
}

/// Helper to emit phase end event
fn emit_phase_end_event<F>(progress_callback: Option<&F>, phase_result: &PhaseResult)
where
    F: Fn(ProgressEvent) -> anyhow::Result<()>,
{
    if let Some(callback) = progress_callback {
        let event = ProgressEvent::LifecyclePhaseEnd {
            id: ProgressTracker::next_event_id(),
            timestamp: ProgressTracker::current_timestamp(),
            phase: phase_result.phase.as_str().to_string(),
            duration_ms: phase_result.total_duration.as_millis() as u64,
            success: phase_result.success,
        };
        if let Err(e) = callback(event) {
            debug!("Failed to emit phase end event: {}", e);
        }
    }
}

/// Apply variable substitution to a shell command template and log the result.
fn substitute_shell_and_log(template: &str, context: &SubstitutionContext) -> String {
    let mut report = SubstitutionReport::new();
    let substituted = VariableSubstitution::substitute_string(template, context, &mut report);
    debug!(
        "Command after variable substitution: {} -> {}",
        template, substituted
    );
    if report.has_substitutions() {
        // Names only: the values are host or container variables (#999).
        debug!(
            "Variable substitutions applied: {:?}",
            crate::redaction::env_var_names(report.replacements.keys())
        );
        if !report.unknown_variables.is_empty() {
            debug!(
                "Unknown variables left unchanged: {:?}",
                report.unknown_variables
            );
        }
    }
    substituted
}

/// Check parallel results for failures and return a formatted error message if any failed.
fn aggregate_parallel_failures(
    results: &[ParallelCommandResult],
    phase: LifecyclePhase,
    label: &str,
) -> Option<String> {
    let failed: Vec<&ParallelCommandResult> = results.iter().filter(|r| !r.success).collect();
    if failed.is_empty() {
        return None;
    }
    let failed_info: Vec<String> = failed
        .iter()
        .map(|r| format!("{} (exit {})", r.key, r.exit_code))
        .collect();
    Some(format!(
        "{} failed in phase {}: {}",
        label,
        phase.as_str(),
        failed_info.join(", ")
    ))
}

/// Commands for each lifecycle phase
#[derive(Debug, Clone, Default)]
pub struct ContainerLifecycleCommands {
    /// Commands to run during initialize phase (host-side)
    pub initialize: Option<LifecycleCommandList>,
    /// Commands to run during onCreate phase
    pub on_create: Option<LifecycleCommandList>,
    /// Commands to run during updateContent phase
    pub update_content: Option<LifecycleCommandList>,
    /// Commands to run during postCreate phase
    pub post_create: Option<LifecycleCommandList>,
    /// Commands to run during postStart phase
    pub post_start: Option<LifecycleCommandList>,
    /// Commands to run during postAttach phase
    pub post_attach: Option<LifecycleCommandList>,
}

impl ContainerLifecycleCommands {
    /// The reference's `LifecycleCommandExecutionMap`: each hook, in the reference's key
    /// order, mapped to the commands that will run for it, each as `{ origin, command }`
    /// (`imageMetadata.ts` `lifecycleCommandOriginMapFromMetadata`, 0.93.0). `origin` is
    /// a Feature's id as authored, or `devcontainer.json`.
    pub fn execution_map(&self) -> serde_json::Value {
        let hooks = [
            ("onCreateCommand", &self.on_create),
            ("updateContentCommand", &self.update_content),
            ("postCreateCommand", &self.post_create),
            ("postStartCommand", &self.post_start),
            ("postAttachCommand", &self.post_attach),
            ("initializeCommand", &self.initialize),
        ];
        let mut map = serde_json::Map::new();
        for (name, list) in hooks {
            let entries = list
                .iter()
                .flat_map(|list| list.commands.iter())
                .map(|entry| {
                    let origin = match &entry.source {
                        LifecycleCommandSource::Feature { id }
                        | LifecycleCommandSource::ImageMetadata { id: Some(id), .. } => id.clone(),
                        LifecycleCommandSource::Config
                        | LifecycleCommandSource::ImageMetadata { id: None, .. } => {
                            "devcontainer.json".to_string()
                        }
                    };
                    serde_json::json!({ "origin": origin, "command": entry.command.to_json() })
                })
                .collect();
            map.insert(name.to_string(), serde_json::Value::Array(entries));
        }
        serde_json::Value::Object(map)
    }

    /// The reference's trace line naming every hook command before any runs
    /// (`injectHeadless.ts` `runLifecycleHooks`, 0.93.0, :375): `LifecycleCommandExecutionMap: `
    /// and the map as JSON indented by four spaces, as `JSON.stringify(map, undefined, 4)`.
    pub fn execution_map_line(&self) -> String {
        let mut out = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, formatter);
        let json = match serde::Serialize::serialize(&self.execution_map(), &mut ser) {
            Ok(()) => String::from_utf8_lossy(&out).into_owned(),
            Err(e) => format!("<unserializable: {e}>"),
        };
        format!("LifecycleCommandExecutionMap: {json}")
    }

    /// Create new empty lifecycle commands
    pub fn new() -> Self {
        Self::default()
    }

    /// Set initialize commands (host-side)
    pub fn with_initialize(mut self, commands: LifecycleCommandList) -> Self {
        self.initialize = Some(commands);
        self
    }

    /// Set onCreate commands
    pub fn with_on_create(mut self, commands: LifecycleCommandList) -> Self {
        self.on_create = Some(commands);
        self
    }

    /// Set updateContent commands
    pub fn with_update_content(mut self, commands: LifecycleCommandList) -> Self {
        self.update_content = Some(commands);
        self
    }

    /// Set postCreate commands
    pub fn with_post_create(mut self, commands: LifecycleCommandList) -> Self {
        self.post_create = Some(commands);
        self
    }

    /// Set postStart commands
    pub fn with_post_start(mut self, commands: LifecycleCommandList) -> Self {
        self.post_start = Some(commands);
        self
    }

    /// Set postAttach commands
    pub fn with_post_attach(mut self, commands: LifecycleCommandList) -> Self {
        self.post_attach = Some(commands);
        self
    }

    /// Set commands for the given phase dynamically.
    ///
    /// Dispatches to the correct field based on the phase variant.
    /// `Initialize` and `Dotfiles` are not settable via this path and will log a warning.
    pub fn set_phase(mut self, phase: LifecyclePhase, commands: LifecycleCommandList) -> Self {
        match phase {
            LifecyclePhase::OnCreate => self.on_create = Some(commands),
            LifecyclePhase::UpdateContent => self.update_content = Some(commands),
            LifecyclePhase::PostCreate => self.post_create = Some(commands),
            LifecyclePhase::PostStart => self.post_start = Some(commands),
            LifecyclePhase::PostAttach => self.post_attach = Some(commands),
            LifecyclePhase::Initialize | LifecyclePhase::Dotfiles => {
                tracing::warn!(
                    "set_phase called with {:?} which is not settable via this path",
                    phase
                );
            }
        }
        self
    }
}

/// Result of executing a single command
#[derive(Debug, Clone)]
pub struct CommandResult {
    /// The command that was executed (after variable substitution)
    pub command: String,
    /// Exit code of the command
    pub exit_code: i32,
    /// Duration of command execution
    pub duration: std::time::Duration,
    /// Whether the command succeeded
    pub success: bool,
    /// Captured stdout (empty for now)
    pub stdout: String,
    /// Captured stderr (empty for now)
    pub stderr: String,
}

/// Result of executing a lifecycle phase
#[derive(Debug, Clone)]
pub struct PhaseResult {
    /// The lifecycle phase that was executed
    pub phase: LifecyclePhase,
    /// Results of individual commands in this phase
    pub commands: Vec<CommandResult>,
    /// Total duration of the phase
    pub total_duration: std::time::Duration,
    /// Whether all commands in the phase succeeded
    pub success: bool,
}

impl PhaseResult {
    /// Create a new successful empty phase result
    fn new(phase: LifecyclePhase) -> Self {
        Self {
            phase,
            commands: Vec::new(),
            total_duration: Duration::default(),
            success: true,
        }
    }
}

/// Result of executing container lifecycle
#[derive(Debug)]
pub struct ContainerLifecycleResult {
    /// Results of individual phases
    pub phases: Vec<PhaseResult>,
    /// Non-blocking phases that should be executed in background
    pub non_blocking_phases: Vec<NonBlockingPhaseSpec>,
    /// Errors from background phase failures for structured aggregation
    pub background_errors: Vec<String>,
}

/// Specification for a non-blocking phase to be executed later
#[derive(Debug, Clone)]
pub struct NonBlockingPhaseSpec {
    /// Phase to execute
    pub phase: LifecyclePhase,
    /// Commands to execute (aggregated with source attribution)
    pub commands: Vec<AggregatedLifecycleCommand>,
    /// Configuration for execution
    pub config: ContainerLifecycleConfig,
    /// Substitution context
    pub context: SubstitutionContext,
    /// Timeout for execution
    pub timeout: Duration,
    /// Workspace folder path for marker persistence (derived from context)
    /// Used to write completion markers after runtime hook execution per FR-002.
    pub workspace_folder: std::path::PathBuf,
    /// Whether running in prebuild mode (affects marker directory per FR-008)
    pub prebuild: bool,
}

impl Default for ContainerLifecycleResult {
    fn default() -> Self {
        Self::new()
    }
}

impl ContainerLifecycleResult {
    /// Create new empty result
    pub fn new() -> Self {
        Self {
            phases: Vec::new(),
            non_blocking_phases: Vec::new(),
            background_errors: Vec::new(),
        }
    }

    /// Check if all phases succeeded
    pub fn success(&self) -> bool {
        self.phases.iter().all(|phase| phase.success)
    }

    /// Get total duration across all phases
    pub fn total_duration(&self) -> std::time::Duration {
        self.phases.iter().map(|phase| phase.total_duration).sum()
    }

    /// Execute non-blocking phases in the background if supported
    /// For now, just logs that they would be executed non-blockingly
    pub fn log_non_blocking_phases(&self) {
        for phase_spec in &self.non_blocking_phases {
            info!(
                "Non-blocking phase {} would execute {} commands in background with timeout {:?} (container: {})",
                phase_spec.phase.as_str(),
                phase_spec.commands.len(),
                phase_spec.timeout,
                phase_spec.config.container_id
            );
        }
    }

    /// Execute non-blocking phases synchronously (for testing or fallback)
    ///
    /// This method executes non-blocking phases (postStart, postAttach) synchronously
    /// without progress event streaming. For progress event streaming, use
    /// `execute_non_blocking_phases_sync_with_callback`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use deacon_core::container_lifecycle::*;
    /// # use deacon_core::docker::CliDocker;
    /// # async fn example() -> anyhow::Result<()> {
    /// let docker = CliDocker::new();
    /// let result = /* ... get ContainerLifecycleResult ... */
    /// # ContainerLifecycleResult::new();
    ///
    /// // Execute non-blocking phases synchronously
    /// let final_result = result.execute_non_blocking_phases_sync(&docker).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn execute_non_blocking_phases_sync<D>(self, docker: &D) -> Result<Self>
    where
        D: Docker,
    {
        self.execute_non_blocking_phases_sync_with_callback::<D, fn(ProgressEvent) -> anyhow::Result<()>>(
            docker,
            None,
        )
        .await
    }

    /// Execute non-blocking phases synchronously with optional progress callback
    ///
    /// This method executes non-blocking phases (postStart, postAttach) synchronously
    /// while emitting progress events via the provided callback. This enables log streaming
    /// and real-time progress tracking during non-blocking phase execution.
    ///
    /// # Event Ordering Guarantees
    ///
    /// Progress events are emitted in the following order for each non-blocking phase:
    /// 1. `LifecyclePhaseBegin` - emitted when phase execution starts
    /// 2. For each command in the phase:
    ///    - `LifecycleCommandBegin` - emitted before command execution
    ///    - `LifecycleCommandEnd` - emitted after command completes (success or failure)
    /// 3. `LifecyclePhaseEnd` - emitted when all phase commands complete
    ///
    /// Phases are executed in the order they appear in `non_blocking_phases`:
    /// typically postStart followed by postAttach. Each phase completes fully
    /// (including all its commands) before the next phase begins.
    ///
    /// # Timeout and Error Handling
    ///
    /// - Each phase respects its configured timeout (from `NonBlockingPhaseSpec.timeout`)
    /// - Timeouts are enforced per-phase, not per-command
    /// - Phase failures or timeouts do not stop execution of subsequent phases
    /// - Failed phases are marked unsuccessful but added to the result
    /// - Timeout/execution errors are aggregated in `background_errors`
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use deacon_core::container_lifecycle::*;
    /// # use deacon_core::docker::CliDocker;
    /// # use deacon_core::progress::ProgressEvent;
    /// # async fn example() -> anyhow::Result<()> {
    /// let docker = CliDocker::new();
    /// let result = /* ... get ContainerLifecycleResult ... */
    /// # ContainerLifecycleResult::new();
    ///
    /// // Define progress callback for event streaming
    /// let progress_callback = |event: ProgressEvent| {
    ///     println!("Progress: {:?}", event);
    ///     Ok(())
    /// };
    ///
    /// // Execute non-blocking phases with progress streaming
    /// let final_result = result
    ///     .execute_non_blocking_phases_sync_with_callback(&docker, Some(progress_callback))
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn execute_non_blocking_phases_sync_with_callback<D, F>(
        mut self,
        docker: &D,
        progress_callback: Option<F>,
    ) -> Result<Self>
    where
        D: Docker,
        F: Fn(ProgressEvent) -> anyhow::Result<()>,
    {
        let non_blocking_phases = std::mem::take(&mut self.non_blocking_phases);

        for spec in non_blocking_phases {
            info!(
                "Executing non-blocking phase {} synchronously",
                spec.phase.as_str()
            );

            // Enforce per-phase timeout
            match timeout(
                spec.timeout,
                execute_lifecycle_phase_impl(
                    spec.phase,
                    &spec.commands,
                    &spec.config,
                    docker,
                    &spec.context,
                    progress_callback.as_ref(),
                ),
            )
            .await
            {
                Ok(Ok(phase_result)) => {
                    info!(
                        "Non-blocking phase {} completed successfully",
                        spec.phase.as_str()
                    );

                    // Per FR-002/SC-002: Record marker for runtime hooks on successful execution.
                    // Runtime hooks (postStart, postAttach) always rerun on resume but still
                    // need their markers updated with new timestamps per data-model.md.
                    if phase_result.success {
                        if let Err(e) = record_phase_executed_with_config_hash(
                            &spec.workspace_folder,
                            spec.phase,
                            spec.prebuild,
                            spec.config.config_hash.as_deref(),
                            spec.config.user_data_folder.as_deref(),
                        )
                        .await
                        {
                            warn!(
                                "Failed to record marker for phase {}: {}",
                                spec.phase.as_str(),
                                e
                            );
                        } else {
                            debug!(
                                "Recorded marker for runtime hook {} at {} (prebuild={})",
                                spec.phase.as_str(),
                                spec.workspace_folder.display(),
                                spec.prebuild
                            );
                        }
                    }

                    self.phases.push(phase_result);
                }
                Ok(Err(e)) => {
                    // Non-blocking phase failed - record as a failed phase result instead of
                    // adding to background_errors. This allows callers to see phase outcomes.
                    let error_msg =
                        format!("Non-blocking phase {} failed: {}", spec.phase.as_str(), e);
                    error!("{}", error_msg);

                    // Create a failed phase result to record the failure
                    let failed_result = PhaseResult {
                        phase: spec.phase,
                        commands: Vec::new(),
                        total_duration: std::time::Duration::default(),
                        success: false,
                    };
                    self.phases.push(failed_result);
                    // Continue with other phases - non-blocking phases should not fail the main flow
                }
                Err(elapsed) => {
                    let error_msg = format!(
                        "Non-blocking phase {} timed out after {:?}: {}",
                        spec.phase.as_str(),
                        spec.timeout,
                        elapsed
                    );
                    error!("{}", error_msg);
                    self.background_errors.push(error_msg);
                    // Continue to next phase
                }
            }
        }

        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec_result(success: bool, stdout: &str, stderr: &str) -> ExecResult {
        ExecResult {
            exit_code: if success { 0 } else { 1 },
            success,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn replay_is_none_when_not_capturing() {
        // Streamed live (capture = false): output already went to the terminal,
        // so there is nothing to replay even on failure.
        let r = exec_result(false, "boom stdout", "boom stderr");
        assert!(build_lifecycle_failure_replay(false, &r).is_none());
    }

    #[test]
    fn replay_is_none_on_success() {
        // Compact + success: the whole point is to stay quiet.
        let r = exec_result(true, "lots of noise\n", "job control blah\n");
        assert!(build_lifecycle_failure_replay(true, &r).is_none());
    }

    #[test]
    fn replay_is_none_when_output_empty() {
        let r = exec_result(false, "", "   \n  \n");
        assert!(build_lifecycle_failure_replay(true, &r).is_none());
    }

    #[test]
    fn replay_combines_stdout_and_stderr_on_failure() {
        let r = exec_result(false, "line-out", "line-err");
        let text = build_lifecycle_failure_replay(true, &r).expect("replay text");
        assert!(text.contains("line-out"), "stdout present: {text:?}");
        assert!(text.contains("line-err"), "stderr present: {text:?}");
    }

    #[test]
    fn replay_tail_caps_long_output() {
        // 250 lines of stdout; only the last MAX_REPLAY_LINES are shown, with a
        // truncation notice for the remainder.
        let stdout: String = (0..250).map(|i| format!("row{i}\n")).collect();
        let r = exec_result(false, &stdout, "");
        let text = build_lifecycle_failure_replay(true, &r).expect("replay text");
        assert!(text.contains("earlier line(s) omitted"), "notice: {text:?}");
        // Last line must be present, an early one must be dropped.
        assert!(text.contains("row249"), "tail kept");
        assert!(!text.contains("row0\n"), "head dropped");
        // Count of content rows shown never exceeds the cap.
        let shown = text.matches("row").count();
        assert_eq!(shown, MAX_REPLAY_LINES, "exactly the cap of rows shown");
    }

    /// Helper to convert string commands to AggregatedLifecycleCommand for tests
    fn make_config_commands(cmds: &[&str]) -> Vec<AggregatedLifecycleCommand> {
        cmds.iter()
            .map(|cmd| AggregatedLifecycleCommand {
                command: LifecycleCommandValue::Shell(cmd.to_string()),
                source: LifecycleCommandSource::Config,
            })
            .collect()
    }

    /// Helper to create a LifecycleCommandList from string commands for tests
    fn make_shell_command_list(cmds: &[&str]) -> LifecycleCommandList {
        LifecycleCommandList {
            commands: make_config_commands(cmds),
        }
    }

    #[test]
    fn test_container_lifecycle_config_creation() {
        let config = ContainerLifecycleConfig {
            prior_probe: None,
            prior_inspect: None,
            capture_output: false,
            container_id: "test-container".to_string(),
            user: Some("root".to_string()),
            container_workspace_folder: "/workspaces/test".to_string(),
            substitution_workspace_folder: Some("/workspaces/test".to_string()),
            container_env: HashMap::new(),
            skip_post_create: false,
            skip_non_blocking_commands: false,
            non_blocking_timeout: Duration::from_secs(300), // 5 minutes default
            user_env_probe: crate::container_env_probe::ContainerProbeMode::LoginShell,
            cache_folder: None,
            user_data_folder: None,
            force_pty: false,
            dotfiles: None,
            is_prebuild: false,
            config_hash: None,
        };

        assert_eq!(config.container_id, "test-container");
        assert_eq!(config.user, Some("root".to_string()));
        assert_eq!(config.container_workspace_folder, "/workspaces/test");
        assert!(!config.skip_post_create);
        assert!(!config.skip_non_blocking_commands);
        assert_eq!(config.non_blocking_timeout, Duration::from_secs(300));
        assert!(config.dotfiles.is_none());
        assert!(!config.is_prebuild);
    }

    #[test]
    fn test_expand_container_tilde() {
        // Bare `~` → home dir.
        assert_eq!(expand_container_tilde("~", "/home/vscode"), "/home/vscode");
        // `~/…` → home dir joined with the remainder.
        assert_eq!(
            expand_container_tilde("~/.config/dotfiles-custom", "/home/vscode"),
            "/home/vscode/.config/dotfiles-custom"
        );
        assert_eq!(expand_container_tilde("~/x", "/root"), "/root/x");
        // Absolute paths are untouched.
        assert_eq!(
            expand_container_tilde("/opt/dotfiles", "/home/vscode"),
            "/opt/dotfiles"
        );
        // A `~` not at the start, or `~otheruser`, is left literal (we can't
        // resolve another user's home without a passwd lookup).
        assert_eq!(
            expand_container_tilde("~otheruser/x", "/home/vscode"),
            "~otheruser/x"
        );
        assert_eq!(expand_container_tilde("/a/~/b", "/home/vscode"), "/a/~/b");
    }

    /// `owner/repo` is a GitHub shorthand; a URL or a path is not (#647).
    ///
    /// deacon's `--help` advertised the shorthand long before anything
    /// implemented it, so a repository named `codspace/test-dotfiles` was
    /// handed to `git clone` verbatim and failed with
    /// `fatal: repository 'codspace/test-dotfiles' does not exist`.
    #[test]
    fn normalize_dotfiles_repository_expands_only_the_shorthand() {
        assert_eq!(
            normalize_dotfiles_repository("codspace/test-dotfiles"),
            "https://github.com/codspace/test-dotfiles.git"
        );
        // Anything carrying a `:` is already a remote — https, ssh:// and the
        // scp-style form alike.
        for already_a_remote in [
            "https://github.com/o/r",
            "https://github.com/o/r.git",
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
        ] {
            assert_eq!(
                normalize_dotfiles_repository(already_a_remote),
                already_a_remote,
                "a remote must be left alone: {already_a_remote}"
            );
        }
        // Paths are left alone: the leading-slash forms the reference's own
        // `/^\.{0,2}\//` matches.
        for path in ["/dotsrc.git", "./dotfiles", "../dotfiles"] {
            assert_eq!(
                normalize_dotfiles_repository(path),
                path,
                "a path must be left alone: {path}"
            );
        }
    }

    /// The default-install script is the half that had never run (#647).
    ///
    /// The detection used to be its own `docker exec` whose stdout was read
    /// back — and for a `silent: false` exec that stdout is never captured, so
    /// the answer was discarded every time. Asserting on the SCRIPT is the
    /// point: the decision now happens in the container's shell, where there is
    /// no return trip to lose it on.
    #[test]
    fn dotfiles_script_without_an_install_command_searches_then_links() {
        let script = build_dotfiles_script("/dotsrc.git", "/home/vscode/dotfiles", None, None);

        // The reference's eight names, in the reference's order.
        assert!(
            script.contains(
                "for f in install.sh install bootstrap.sh bootstrap script/bootstrap setup.sh setup script/setup"
            ),
            "the search list and its order are the behavior: {script}"
        );
        // The clone is skipped when the target exists — never removed (#649).
        assert!(
            script.contains("[ -e /home/vscode/dotfiles ] || git clone --depth 1 /dotsrc.git"),
            "an existing target must gate the clone: {script}"
        );
        assert!(
            !script.contains("rm -rf"),
            "the dotfiles phase must never remove a user-supplied path: {script}"
        );
        // With no install script, the dotfiles are linked into the home dir.
        assert!(
            script.contains("ln -sf $dotfiles ~"),
            "a repository with no installer must still be linked: {script}"
        );
    }

    /// A custom install command is a FILE NAME, not a shell fragment (#647).
    ///
    /// Measured at oracle 0.87.0: `--dotfiles-install-command 'echo hi'` prints
    /// `Could not locate echo hi...` rather than running `echo`. deacon used to
    /// splice the string into `sh -c "cd <target> && <cmd>"`, which ran it as
    /// shell — and therefore turned the reference's two documented arms (a bare
    /// filename, and a non-executable script) into `sh: 1: install.sh: not
    /// found`, exit 127.
    #[test]
    fn dotfiles_script_resolves_a_custom_install_command_as_a_path() {
        let script = build_dotfiles_script(
            "/dotsrc.git",
            "/home/vscode/dotfiles",
            Some("install.sh"),
            None,
        );

        assert!(
            script.contains("installCommand=install.sh"),
            "the command is bound once, quoted: {script}"
        );
        // `./<cmd>` first, then the absolute/relative form.
        assert!(
            script.contains("if [ -f \"./$installCommand\" ]")
                && script.contains("elif [ -f \"$installCommand\" ]"),
            "both resolution arms must be present: {script}"
        );
        // Non-executable is a thing to fix, not a thing to fail on.
        assert!(
            script.contains("chmod +x \"./$installCommand\""),
            "a non-executable script must be made executable: {script}"
        );
        // Neither arm found is the reference's 126.
        assert!(
            script.contains("exit 126"),
            "a command that resolves to nothing exits 126: {script}"
        );
        // The command is never evaluated as shell.
        assert!(
            !script.contains("&& install.sh"),
            "the command must not be spliced into a shell fragment: {script}"
        );
    }

    /// A dotfiles failure is a failed PHASE, never a failed `up` (#648).
    ///
    /// The reference wraps its whole dotfiles invocation in a `try`/`catch` that
    /// emits a `failed` progress event and does not re-throw, so a repository
    /// that cannot be cloned leaves the container up and the result document
    /// intact. deacon used to return `Err` here, which propagated to the top of
    /// `up` and cost the caller the `containerId` of a container that had been
    /// created successfully.
    ///
    /// The assertion is deliberately on BOTH halves: `Ok` (so `up` survives) and
    /// `success == false` (so the phase is recorded as failed, which is what
    /// suppresses the completion marker and makes the next run retry). Returning
    /// `Ok` with `success: true` would satisfy a weaker test and silently turn a
    /// failed install into a permanent one.
    #[tokio::test]
    async fn dotfiles_failure_is_a_failed_phase_not_an_error() {
        use crate::docker::mock::{MockDocker, MockExecResponse};

        let docker = MockDocker::new();
        docker.update_config(|c| {
            c.default_exec_response = MockExecResponse {
                exit_code: 128,
                success: false,
                stderr: Some("fatal: repository '/nope-not-a-repo' does not exist\n".to_string()),
                ..Default::default()
            };
        });

        let lifecycle_config = ContainerLifecycleConfig {
            prior_probe: None,
            prior_inspect: None,
            capture_output: false,
            container_id: "test-container".to_string(),
            user: Some("vscode".to_string()),
            container_workspace_folder: "/workspace".to_string(),
            substitution_workspace_folder: Some("/workspace".to_string()),
            container_env: HashMap::new(),
            skip_post_create: false,
            skip_non_blocking_commands: false,
            non_blocking_timeout: Duration::from_secs(300),
            user_env_probe: crate::container_env_probe::ContainerProbeMode::LoginShell,
            cache_folder: None,
            user_data_folder: None,
            force_pty: false,
            dotfiles: None,
            is_prebuild: false,
            config_hash: None,
        };
        let dotfiles = DotfilesConfig {
            repository: Some("/nope-not-a-repo".to_string()),
            target_path: None,
            install_command: None,
        };

        let phase = execute_dotfiles_in_container(
            &dotfiles,
            &lifecycle_config,
            &docker,
            None,
            None::<&fn(ProgressEvent) -> anyhow::Result<()>>,
        )
        .await
        .expect("a dotfiles failure must not be an error");

        assert!(
            !phase.success,
            "the phase must be recorded as failed so no completion marker is written"
        );
        assert_eq!(phase.phase, LifecyclePhase::Dotfiles);
    }

    /// #895: the executor consults the in-container completion markers before each
    /// marked hook. A marker that is already current (the check-and-set exits 1
    /// silently) skips its hook; a stale one runs it; postAttach is never checked.
    #[tokio::test]
    async fn executor_skips_hooks_whose_container_marker_is_current() {
        use crate::container_markers::check_and_set_script;
        use crate::docker::mock::{MockContainer, MockDocker, MockExecResponse};

        const CREATED: &str = "2026-12-23T23:10:39.226471926Z";
        const STARTED: &str = "2026-12-23T23:10:40.5Z";
        let docker = MockDocker::new();
        docker.add_container(
            MockContainer::new("c".into(), "c".into(), "alpine:3.19".into())
                .with_lifecycle_timestamps(CREATED, STARTED),
        );
        // onCreate and postStart already completed in this container.
        let completed = MockExecResponse {
            exit_code: 1,
            success: false,
            ..Default::default()
        };
        docker.update_config(|c| {
            for (file, value) in [
                ("/root/.devcontainer/.onCreateCommandMarker", CREATED),
                ("/root/.devcontainer/.postStartCommandMarker", STARTED),
            ] {
                c.exec_responses.insert(
                    format!("sh -c {}", check_and_set_script(file, value)),
                    completed.clone(),
                );
            }
        });

        // Host-side phase markers land here, not in the developer's real `~/.deacon`.
        let user_data = tempfile::TempDir::new().unwrap();
        let config = ContainerLifecycleConfig {
            prior_probe: None,
            prior_inspect: None,
            capture_output: false,
            container_id: "c".to_string(),
            user: None,
            container_workspace_folder: "/workspace".to_string(),
            substitution_workspace_folder: Some("/workspace".to_string()),
            container_env: HashMap::new(),
            skip_post_create: false,
            skip_non_blocking_commands: false,
            non_blocking_timeout: Duration::from_secs(30),
            user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
            cache_folder: None,
            user_data_folder: Some(user_data.path().to_path_buf()),
            force_pty: false,
            dotfiles: None,
            is_prebuild: false,
            config_hash: None,
        };
        let commands = ContainerLifecycleCommands::new()
            .with_on_create(make_shell_command_list(&["echo hook-onCreate"]))
            .with_post_create(make_shell_command_list(&["echo hook-postCreate"]))
            .with_post_start(make_shell_command_list(&["echo hook-postStart"]))
            .with_post_attach(make_shell_command_list(&["echo hook-postAttach"]));
        let temp_dir = tempfile::TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();

        let result = execute_container_lifecycle_with_docker(&config, &commands, &context, &docker)
            .await
            .expect("lifecycle runs");

        let ran: Vec<LifecyclePhase> = result
            .phases
            .iter()
            .map(|p| p.phase)
            .chain(result.non_blocking_phases.iter().map(|p| p.phase))
            .collect();
        assert_eq!(
            ran,
            vec![LifecyclePhase::PostCreate, LifecyclePhase::PostAttach],
            "completed hooks are skipped; postAttach has no marker"
        );
        let checks: Vec<String> = docker
            .get_exec_history()
            .iter()
            .filter(|call| {
                call.command
                    .get(2)
                    .is_some_and(|c| c.contains("CommandMarker"))
            })
            .map(|call| call.command[2].clone())
            .collect();
        assert_eq!(
            checks.len(),
            3,
            "onCreate, postCreate and postStart are checked: {checks:#?}"
        );
        assert!(checks[1].contains(".postCreateCommandMarker") && checks[1].contains(CREATED));
        assert!(checks[2].contains(".postStartCommandMarker") && checks[2].contains(STARTED));
    }

    /// Runs one onCreate hook as `user` with probe settings that would `docker
    /// exec` into the container, handing it `prior`. Returns the
    /// mock's exec history.
    async fn run_with_prior_probe(
        user: Option<&str>,
        prior: Option<crate::container_env_probe::PriorProbe>,
    ) -> Vec<crate::docker::mock::MockExecCall> {
        use crate::docker::mock::{MockContainer, MockDocker};

        let docker = MockDocker::new();
        docker.add_container(MockContainer::new(
            "c".into(),
            "c".into(),
            "alpine:3.19".into(),
        ));
        let user_data = tempfile::TempDir::new().unwrap();
        let config = ContainerLifecycleConfig {
            prior_probe: prior,
            prior_inspect: None,
            capture_output: false,
            container_id: "c".to_string(),
            user: user.map(String::from),
            container_workspace_folder: "/workspace".to_string(),
            substitution_workspace_folder: Some("/workspace".to_string()),
            container_env: HashMap::new(),
            skip_post_create: true,
            skip_non_blocking_commands: true,
            non_blocking_timeout: Duration::from_secs(30),
            user_env_probe: crate::container_env_probe::ContainerProbeMode::LoginInteractiveShell,
            cache_folder: None,
            user_data_folder: Some(user_data.path().to_path_buf()),
            force_pty: false,
            dotfiles: None,
            is_prebuild: false,
            config_hash: None,
        };
        let commands = ContainerLifecycleCommands::new()
            .with_on_create(make_shell_command_list(&["echo hook-onCreate"]));
        let temp_dir = tempfile::TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        execute_container_lifecycle_with_docker(&config, &commands, &context, &docker)
            .await
            .expect("lifecycle runs");
        docker.get_exec_history()
    }

    fn is_shell_detection(call: &crate::docker::mock::MockExecCall) -> bool {
        call.command
            .get(2)
            .is_some_and(|c| c.as_str() == crate::container_env_probe::shell_detection_script(true))
    }

    fn is_env_probe(call: &crate::docker::mock::MockExecCall) -> bool {
        call.command
            .get(2)
            .is_some_and(|c| c.ends_with("'env 2>/dev/null'"))
    }

    fn dev_probe() -> crate::container_env_probe::PriorProbe {
        crate::container_env_probe::PriorProbe {
            user: Some("dev".to_string()),
            mode: crate::container_env_probe::ContainerProbeMode::LoginInteractiveShell,
            env_vars: HashMap::from([("PROBED_BY_UP".to_string(), "1".to_string())]),
        }
    }

    /// `up` probes once and hands the result to the lifecycle runner, which must
    /// not probe the environment again, and must still give the hook the probed
    /// environment.
    #[tokio::test]
    async fn a_matching_prior_probe_is_reused_not_repeated() {
        let history = run_with_prior_probe(Some("dev"), Some(dev_probe())).await;

        assert!(
            !history
                .iter()
                .any(|c| is_shell_detection(c) || is_env_probe(c)),
            "no detection or second probe: {history:#?}"
        );
        let hook = history
            .iter()
            .find(|c| c.command.iter().any(|a| a.contains("hook-onCreate")))
            .expect("the hook ran");
        assert_eq!(
            hook.config.env.get("PROBED_BY_UP").map(String::as_str),
            Some("1"),
            "hook gets the reused probed environment"
        );
    }

    /// #966: a hook runs as `/bin/sh -c <command>`, the reference's invocation,
    /// whatever the probe mode — never the probed user's login or interactive
    /// shell. (The PROBE still finds the user's shell to source its startup files;
    /// the hook does not use it.)
    #[tokio::test]
    async fn a_string_hook_runs_in_bin_sh_without_login_or_interactive_flags() {
        for prior in [None, Some(dev_probe())] {
            let history = run_with_prior_probe(Some("dev"), prior.clone()).await;
            let hook = history
                .iter()
                .find(|c| c.command.iter().any(|a| a.contains("hook-onCreate")))
                .expect("the hook ran");
            assert_eq!(
                hook.command,
                vec!["/bin/sh", "-c", "echo hook-onCreate"],
                "prior: {prior:?}"
            );
        }
    }

    /// A probe run as someone else (or with no prior probe at all) proves nothing
    /// about this user's environment: the runner probes afresh.
    #[tokio::test]
    async fn a_prior_probe_for_another_user_is_not_reused() {
        for prior in [None, Some(dev_probe())] {
            let history = run_with_prior_probe(Some("other"), prior.clone()).await;
            assert!(
                history.iter().any(is_env_probe),
                "probes the environment for `other` (prior: {prior:?})"
            );
        }
    }

    /// #895: with a container marker, the reference's `.dotfilesMarker` guard is the
    /// FIRST line, so it runs before the clone and an installed container exits 0.
    #[test]
    fn dotfiles_script_starts_with_the_marker_guard_when_markers_are_armed() {
        let marker = "/home/vscode/.devcontainer/.dotfilesMarker";
        let script =
            build_dotfiles_script("/dotsrc.git", "/home/vscode/dotfiles", None, Some(marker));
        assert!(
            script.starts_with(&crate::container_markers::dotfiles_marker_guard(marker)),
            "the marker guard must precede everything else: {script}"
        );
        assert!(
            !build_dotfiles_script("/dotsrc.git", "/home/vscode/dotfiles", None, None)
                .contains(".dotfilesMarker"),
            "no marker, no guard"
        );
    }

    /// A path with a space (or a quote) must stay one token.
    #[test]
    fn dotfiles_script_quotes_its_interpolations() {
        let script = build_dotfiles_script(
            "/src/my repo.git",
            "/home/vscode/my dotfiles",
            Some("my install.sh"),
            None,
        );
        assert!(
            script.contains("git clone --depth 1 '/src/my repo.git' '/home/vscode/my dotfiles'"),
            "repository and target must be quoted: {script}"
        );
        assert!(
            script.contains("installCommand='my install.sh'"),
            "the install command must be quoted: {script}"
        );
    }

    #[test]
    fn test_dotfiles_config() {
        // Test default
        let default_config = DotfilesConfig::default();
        assert!(!default_config.is_configured());
        assert!(default_config.repository.is_none());
        assert!(default_config.target_path.is_none());
        assert!(default_config.install_command.is_none());

        // Test configured
        let config = DotfilesConfig {
            repository: Some("https://github.com/user/dotfiles".to_string()),
            target_path: Some("/home/user/.dotfiles".to_string()),
            install_command: Some("./install.sh".to_string()),
        };
        assert!(config.is_configured());
        assert_eq!(
            config.repository,
            Some("https://github.com/user/dotfiles".to_string())
        );
        assert_eq!(config.target_path, Some("/home/user/.dotfiles".to_string()));
        assert_eq!(config.install_command, Some("./install.sh".to_string()));
    }

    #[test]
    fn test_container_lifecycle_commands_builder() {
        let commands = ContainerLifecycleCommands::new()
            .with_initialize(make_shell_command_list(&["echo 'initialize'"]))
            .with_on_create(make_shell_command_list(&["echo 'onCreate'"]))
            .with_update_content(make_shell_command_list(&["echo 'updateContent'"]))
            .with_post_create(make_shell_command_list(&["echo 'postCreate'"]))
            .with_post_start(make_shell_command_list(&["echo 'postStart'"]))
            .with_post_attach(make_shell_command_list(&["echo 'postAttach'"]));

        assert!(commands.initialize.is_some());
        assert!(commands.on_create.is_some());
        assert!(commands.update_content.is_some());
        assert!(commands.post_create.is_some());
        assert!(commands.post_start.is_some());
        assert!(commands.post_attach.is_some());
    }

    #[test]
    fn test_lifecycle_commands_all_phases() {
        // Test that all 6 lifecycle phases can be configured
        let commands = ContainerLifecycleCommands::new()
            .with_initialize(make_shell_command_list(&["echo 'Phase 1: initialize'"]))
            .with_on_create(make_shell_command_list(&["echo 'Phase 2: onCreate'"]))
            .with_update_content(make_shell_command_list(&["echo 'Phase 3: updateContent'"]))
            .with_post_create(make_shell_command_list(&["echo 'Phase 4: postCreate'"]))
            .with_post_start(make_shell_command_list(&["echo 'Phase 5: postStart'"]))
            .with_post_attach(make_shell_command_list(&["echo 'Phase 6: postAttach'"]));

        // Verify all phases are present
        assert_eq!(commands.initialize.as_ref().unwrap().len(), 1);
        assert_eq!(commands.on_create.as_ref().unwrap().len(), 1);
        assert_eq!(commands.update_content.as_ref().unwrap().len(), 1);
        assert_eq!(commands.post_create.as_ref().unwrap().len(), 1);
        assert_eq!(commands.post_start.as_ref().unwrap().len(), 1);
        assert_eq!(commands.post_attach.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn test_container_lifecycle_result() {
        let result = ContainerLifecycleResult::new();
        assert!(result.success());
        assert_eq!(result.total_duration(), std::time::Duration::default());
        assert!(result.phases.is_empty());
    }

    #[tokio::test]
    async fn test_execute_non_blocking_phases_sync_without_callback() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::variable::SubstitutionContext;

        // Create mock docker
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 0,
                success: true,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a result with non-blocking phases
        let mut result = ContainerLifecycleResult::new();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        let workspace_folder = temp_dir.path().to_path_buf();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'test'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder,
            prebuild: false,
        });

        // Execute without callback (None branch)
        let final_result = result
            .execute_non_blocking_phases_sync(&docker)
            .await
            .unwrap();

        // Verify execution completed successfully
        assert_eq!(final_result.phases.len(), 1);
        assert_eq!(final_result.non_blocking_phases.len(), 0);
        assert!(final_result.background_errors.is_empty());
    }

    #[tokio::test]
    async fn test_execute_non_blocking_phases_sync_with_callback() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::variable::SubstitutionContext;
        use std::sync::{Arc, Mutex};

        // Create mock docker
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 0,
                success: true,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a result with non-blocking phases
        let mut result = ContainerLifecycleResult::new();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        let workspace_folder = temp_dir.path().to_path_buf();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'test'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder,
            prebuild: false,
        });

        // Track callback invocations
        let callback_invoked = Arc::new(Mutex::new(false));
        let callback_invoked_clone = callback_invoked.clone();

        let progress_callback = move |_event: ProgressEvent| {
            *callback_invoked_clone.lock().unwrap() = true;
            Ok(())
        };

        // Execute with callback (Some branch)
        let final_result = result
            .execute_non_blocking_phases_sync_with_callback(&docker, Some(progress_callback))
            .await
            .unwrap();

        // Verify execution completed successfully
        assert_eq!(final_result.phases.len(), 1);
        assert_eq!(final_result.non_blocking_phases.len(), 0);
        assert!(final_result.background_errors.is_empty());

        // Verify callback was invoked
        assert!(
            *callback_invoked.lock().unwrap(),
            "Progress callback should have been invoked"
        );
    }

    #[tokio::test]
    async fn test_non_blocking_phases_timeout_unchanged() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::variable::SubstitutionContext;

        // Create mock docker with delay that will cause timeout
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 0,
                success: true,
                delay: Some(Duration::from_secs(5)),
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a result with non-blocking phases
        let mut result = ContainerLifecycleResult::new();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        let workspace_folder = temp_dir.path().to_path_buf();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'test'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_millis(100), // Very short timeout
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_millis(100), // Very short timeout
            workspace_folder,
            prebuild: false,
        });

        // Execute with callback - should timeout
        let final_result = result
            .execute_non_blocking_phases_sync_with_callback(
                &docker,
                None::<fn(ProgressEvent) -> anyhow::Result<()>>,
            )
            .await
            .unwrap();

        // Verify timeout was handled correctly
        assert_eq!(final_result.background_errors.len(), 1);
        assert!(final_result.background_errors[0].contains("timed out"));
    }

    #[tokio::test]
    async fn test_non_blocking_phases_error_propagation_unchanged() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::variable::SubstitutionContext;

        // Create mock docker that returns error
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 1,
                success: false,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a result with non-blocking phases
        let mut result = ContainerLifecycleResult::new();
        let temp_dir = tempfile::TempDir::new().unwrap();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        let workspace_folder = temp_dir.path().to_path_buf();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'test'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder,
            prebuild: false,
        });

        // Execute with callback - command should fail but not propagate error
        let final_result = result
            .execute_non_blocking_phases_sync_with_callback(
                &docker,
                None::<fn(ProgressEvent) -> anyhow::Result<()>>,
            )
            .await
            .unwrap();

        // Verify error handling: phase completes but marked as failed
        assert_eq!(final_result.phases.len(), 1);
        assert!(
            !final_result.phases[0].success,
            "Failed phase should be marked as unsuccessful"
        );
        assert_eq!(
            final_result.background_errors.len(),
            0,
            "Non-blocking command failures should not add to background_errors"
        );
    }

    /// Test that runtime hook markers are written after successful non-blocking phase execution.
    /// Per FR-002/SC-002: "The system MUST record completion markers per lifecycle phase"
    #[tokio::test]
    async fn test_runtime_hook_markers_written_on_success() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::state::marker_exists;
        use crate::variable::SubstitutionContext;

        // Create mock docker that succeeds
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 0,
                success: true,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a temp workspace for markers
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace_folder = temp_dir.path().to_path_buf();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        // Verify no markers exist before execution
        assert!(
            !marker_exists(&workspace_folder, LifecyclePhase::PostStart, false, None).await,
            "postStart marker should not exist before execution"
        );
        assert!(
            !marker_exists(&workspace_folder, LifecyclePhase::PostAttach, false, None).await,
            "postAttach marker should not exist before execution"
        );

        // Create a result with both postStart and postAttach phases
        let mut result = ContainerLifecycleResult::new();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'postStart'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context.clone(),
            timeout: Duration::from_secs(30),
            workspace_folder: workspace_folder.clone(),
            prebuild: false,
        });
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostAttach,
            commands: make_config_commands(&["echo 'postAttach'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder: workspace_folder.clone(),
            prebuild: false,
        });

        // Execute non-blocking phases
        let final_result = result
            .execute_non_blocking_phases_sync(&docker)
            .await
            .unwrap();

        // Verify both phases executed successfully
        assert_eq!(final_result.phases.len(), 2, "Both phases should execute");
        assert!(final_result.phases[0].success, "postStart should succeed");
        assert!(final_result.phases[1].success, "postAttach should succeed");

        // Verify markers were written for both phases
        assert!(
            marker_exists(&workspace_folder, LifecyclePhase::PostStart, false, None).await,
            "postStart marker should exist after successful execution"
        );
        assert!(
            marker_exists(&workspace_folder, LifecyclePhase::PostAttach, false, None).await,
            "postAttach marker should exist after successful execution"
        );
    }

    /// Test that runtime hook markers are NOT written when phase fails.
    /// Per FR-002: markers should only be written on successful execution.
    #[tokio::test]
    async fn test_runtime_hook_markers_not_written_on_failure() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::state::marker_exists;
        use crate::variable::SubstitutionContext;

        // Create mock docker that fails (exit code 1)
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 1,
                success: false,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a temp workspace for markers
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace_folder = temp_dir.path().to_path_buf();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        // Create a result with a postStart phase that will fail
        let mut result = ContainerLifecycleResult::new();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["exit 1"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder: workspace_folder.clone(),
            prebuild: false,
        });

        // Execute non-blocking phases
        let final_result = result
            .execute_non_blocking_phases_sync(&docker)
            .await
            .unwrap();

        // Verify phase executed but failed
        assert_eq!(final_result.phases.len(), 1, "Phase should execute");
        assert!(!final_result.phases[0].success, "postStart should fail");

        // Verify marker was NOT written because phase failed
        assert!(
            !marker_exists(&workspace_folder, LifecyclePhase::PostStart, false, None).await,
            "postStart marker should NOT exist after failed execution"
        );
    }

    /// Test that runtime hooks execute in correct order (postStart before postAttach).
    /// Per spec FR-003: "rerun only postStart followed by postAttach"
    #[tokio::test]
    async fn test_runtime_hook_execution_order() {
        use crate::docker::mock::{MockDocker, MockDockerConfig, MockExecResponse};
        use crate::lifecycle::LifecyclePhase;
        use crate::variable::SubstitutionContext;
        use std::sync::{Arc, Mutex};

        // Create mock docker that succeeds
        let config = MockDockerConfig {
            default_exec_response: MockExecResponse {
                exit_code: 0,
                success: true,
                delay: None,
                stdout: None,
                stderr: None,
            },
            ..Default::default()
        };
        let docker = MockDocker::with_config(config);

        // Create a temp workspace
        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace_folder = temp_dir.path().to_path_buf();
        let substitution_context = SubstitutionContext::new(temp_dir.path()).unwrap();

        // Track execution order via callback
        let execution_order = Arc::new(Mutex::new(Vec::new()));
        let execution_order_clone = execution_order.clone();

        let progress_callback = move |event: ProgressEvent| {
            if let crate::progress::ProgressEvent::LifecyclePhaseBegin { phase, .. } = event {
                execution_order_clone.lock().unwrap().push(phase);
            }
            Ok(())
        };

        // Create a result with postStart and postAttach in that order
        let mut result = ContainerLifecycleResult::new();
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostStart,
            commands: make_config_commands(&["echo 'postStart'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context.clone(),
            timeout: Duration::from_secs(30),
            workspace_folder: workspace_folder.clone(),
            prebuild: false,
        });
        result.non_blocking_phases.push(NonBlockingPhaseSpec {
            phase: LifecyclePhase::PostAttach,
            commands: make_config_commands(&["echo 'postAttach'"]),
            config: ContainerLifecycleConfig {
                prior_probe: None,
                prior_inspect: None,
                capture_output: false,
                container_id: "test".to_string(),
                user: None,
                container_workspace_folder: "/workspace".to_string(),
                substitution_workspace_folder: Some("/workspace".to_string()),
                container_env: HashMap::new(),
                skip_post_create: false,
                skip_non_blocking_commands: false,
                non_blocking_timeout: Duration::from_secs(30),
                user_env_probe: crate::container_env_probe::ContainerProbeMode::None,
                cache_folder: None,
                user_data_folder: None,
                force_pty: false,
                dotfiles: None,
                is_prebuild: false,
                config_hash: None,
            },
            context: substitution_context,
            timeout: Duration::from_secs(30),
            workspace_folder,
            prebuild: false,
        });

        // Execute non-blocking phases with callback
        let _final_result = result
            .execute_non_blocking_phases_sync_with_callback(&docker, Some(progress_callback))
            .await
            .unwrap();

        // Verify execution order: postStart must come before postAttach
        let order = execution_order.lock().unwrap();
        assert_eq!(order.len(), 2, "Both phases should have been executed");
        assert_eq!(order[0], "postStart", "postStart should execute first");
        assert_eq!(order[1], "postAttach", "postAttach should execute second");
    }

    #[test]
    fn test_lifecycle_command_source_feature() {
        let source = LifecycleCommandSource::Feature {
            id: "ghcr.io/devcontainers/features/node".to_string(),
        };

        // Test Debug trait
        assert_eq!(
            format!("{:?}", source),
            "Feature { id: \"ghcr.io/devcontainers/features/node\" }"
        );

        // Test Display trait
        assert_eq!(
            source.to_string(),
            "feature:ghcr.io/devcontainers/features/node"
        );

        // Test Clone and PartialEq
        let cloned = source.clone();
        assert_eq!(source, cloned);
    }

    #[test]
    fn test_lifecycle_command_source_config() {
        let source = LifecycleCommandSource::Config;

        // Test Debug trait
        assert_eq!(format!("{:?}", source), "Config");

        // Test Display trait
        assert_eq!(source.to_string(), "config");

        // Test Clone and PartialEq
        let cloned = source.clone();
        assert_eq!(source, cloned);
    }

    #[test]
    fn test_lifecycle_command_source_equality() {
        let feature1 = LifecycleCommandSource::Feature {
            id: "node".to_string(),
        };
        let feature2 = LifecycleCommandSource::Feature {
            id: "node".to_string(),
        };
        let feature3 = LifecycleCommandSource::Feature {
            id: "python".to_string(),
        };
        let config1 = LifecycleCommandSource::Config;
        let config2 = LifecycleCommandSource::Config;

        // Same feature IDs should be equal
        assert_eq!(feature1, feature2);

        // Different feature IDs should not be equal
        assert_ne!(feature1, feature3);

        // Config sources should be equal
        assert_eq!(config1, config2);

        // Feature and Config should not be equal
        assert_ne!(feature1, config1);
    }

    #[test]
    fn test_aggregated_lifecycle_command_creation() {
        let source = LifecycleCommandSource::Feature {
            id: "node".to_string(),
        };
        let command = LifecycleCommandValue::Shell("npm install".to_string());

        let aggregated = AggregatedLifecycleCommand {
            command: command.clone(),
            source: source.clone(),
        };

        // Verify fields
        assert_eq!(aggregated.command, command);
        assert_eq!(aggregated.source, source);
    }

    #[test]
    fn test_aggregated_lifecycle_command_with_different_command_types() {
        // Test with string command
        let string_cmd = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Shell("echo hello".to_string()),
            source: LifecycleCommandSource::Config,
        };
        assert_eq!(
            string_cmd.command,
            LifecycleCommandValue::Shell("echo hello".to_string())
        );

        // Test with array command
        let array_cmd = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Exec(vec![
                "npm".to_string(),
                "install".to_string(),
                "--verbose".to_string(),
            ]),
            source: LifecycleCommandSource::Feature {
                id: "node".to_string(),
            },
        };
        assert_eq!(
            array_cmd.command,
            LifecycleCommandValue::Exec(vec![
                "npm".to_string(),
                "install".to_string(),
                "--verbose".to_string(),
            ])
        );

        // Test with object command (parallel commands)
        let object_cmd = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Parallel(IndexMap::from([
                (
                    "npm".to_string(),
                    LifecycleCommandValue::Shell("npm install".to_string()),
                ),
                (
                    "build".to_string(),
                    LifecycleCommandValue::Shell("npm run build".to_string()),
                ),
            ])),
            source: LifecycleCommandSource::Feature {
                id: "node".to_string(),
            },
        };
        assert_eq!(
            object_cmd.command,
            LifecycleCommandValue::Parallel(IndexMap::from([
                (
                    "npm".to_string(),
                    LifecycleCommandValue::Shell("npm install".to_string()),
                ),
                (
                    "build".to_string(),
                    LifecycleCommandValue::Shell("npm run build".to_string()),
                ),
            ]))
        );
    }

    #[test]
    fn test_aggregated_lifecycle_command_clone() {
        let original = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Exec(vec!["test".to_string(), "command".to_string()]),
            source: LifecycleCommandSource::Feature {
                id: "python".to_string(),
            },
        };

        let cloned = original.clone();

        // Verify clone has same values
        assert_eq!(cloned.command, original.command);
        assert_eq!(cloned.source, original.source);
    }

    #[test]
    fn test_aggregated_lifecycle_command_debug() {
        let cmd = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Shell("test".to_string()),
            source: LifecycleCommandSource::Config,
        };

        let debug_str = format!("{:?}", cmd);
        assert!(debug_str.contains("AggregatedLifecycleCommand"));
        assert!(debug_str.contains("command"));
        assert!(debug_str.contains("source"));
    }

    #[test]
    fn test_is_empty_command_null() {
        use serde_json::json;
        // Null value is empty
        assert!(super::is_empty_command(&json!(null)));
    }

    #[test]
    fn test_is_empty_command_empty_string() {
        use serde_json::json;
        // Empty string is empty
        assert!(super::is_empty_command(&json!("")));
    }

    #[test]
    fn test_is_empty_command_empty_array() {
        use serde_json::json;
        // Empty array is empty
        assert!(super::is_empty_command(&json!([])));
    }

    #[test]
    fn test_is_empty_command_empty_object() {
        use serde_json::json;
        // Empty object is empty
        assert!(super::is_empty_command(&json!({})));
    }

    #[test]
    fn test_is_empty_command_non_empty_string() {
        use serde_json::json;
        // Non-empty strings are not empty
        assert!(!super::is_empty_command(&json!("npm install")));
        assert!(!super::is_empty_command(&json!("echo hello")));
        assert!(!super::is_empty_command(&json!(" "))); // Single space is not empty
    }

    #[test]
    fn test_is_empty_command_non_empty_array() {
        use serde_json::json;
        // Non-empty arrays are not empty
        assert!(!super::is_empty_command(&json!(["npm", "install"])));
        assert!(!super::is_empty_command(&json!(["single_element"])));
        assert!(!super::is_empty_command(&json!([
            "cmd", "arg1", "arg2", "arg3"
        ])));
    }

    #[test]
    fn test_is_empty_command_non_empty_object() {
        use serde_json::json;
        // Non-empty objects are not empty
        assert!(!super::is_empty_command(&json!({"build": "npm run build"})));
        assert!(!super::is_empty_command(&json!({
            "npm": "npm install",
            "build": "npm run build"
        })));
    }

    #[test]
    fn test_is_empty_command_other_json_types() {
        use serde_json::json;
        // Numbers, booleans are not considered empty (though unusual for commands)
        assert!(!super::is_empty_command(&json!(0)));
        assert!(!super::is_empty_command(&json!(42)));
        assert!(!super::is_empty_command(&json!(true)));
        assert!(!super::is_empty_command(&json!(false)));
    }

    #[test]
    fn test_is_empty_command_whitespace_only_strings() {
        use serde_json::json;
        // Whitespace-only strings are NOT considered empty per the contract
        // The contract only specifies empty string "", not trimmed whitespace
        assert!(!super::is_empty_command(&json!(" ")));
        assert!(!super::is_empty_command(&json!("  ")));
        assert!(!super::is_empty_command(&json!("\n")));
        assert!(!super::is_empty_command(&json!("\t")));
    }

    #[test]
    fn test_is_empty_command_nested_empty_structures() {
        use serde_json::json;
        // Nested structures with content are not empty
        assert!(!super::is_empty_command(&json!([[]])));
        assert!(!super::is_empty_command(&json!([{}])));
        assert!(!super::is_empty_command(&json!({"nested": {}})));
        assert!(!super::is_empty_command(&json!({"nested": []})));
    }

    // ============================================================================
    // Tests for LifecycleCommandValue::from_json_value()

    #[test]
    fn test_lifecycle_command_value_from_string() {
        let val = serde_json::json!("npm install");
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(
            result,
            Some(LifecycleCommandValue::Shell("npm install".to_string()))
        );
    }

    #[test]
    fn test_lifecycle_command_value_from_empty_string() {
        let val = serde_json::json!("");
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(result, Some(LifecycleCommandValue::Shell(String::new())));
    }

    #[test]
    fn test_lifecycle_command_value_from_array() {
        let val = serde_json::json!(["npm", "install"]);
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(
            result,
            Some(LifecycleCommandValue::Exec(vec![
                "npm".to_string(),
                "install".to_string()
            ]))
        );
    }

    #[test]
    fn test_lifecycle_command_value_from_empty_array() {
        let val = serde_json::json!([]);
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(result, Some(LifecycleCommandValue::Exec(vec![])));
    }

    #[test]
    fn test_lifecycle_command_value_from_array_non_string_error() {
        let val = serde_json::json!(["npm", 42]);
        let result = LifecycleCommandValue::from_json_value(&val);
        assert!(result.is_err());
    }

    #[test]
    fn test_lifecycle_command_value_from_object() {
        let val = serde_json::json!({"install": "npm install", "build": ["npm", "run", "build"]});
        let result = LifecycleCommandValue::from_json_value(&val)
            .unwrap()
            .unwrap();
        match result {
            LifecycleCommandValue::Parallel(map) => {
                assert_eq!(map.len(), 2);
                assert_eq!(
                    map.get("install"),
                    Some(&LifecycleCommandValue::Shell("npm install".to_string()))
                );
                assert_eq!(
                    map.get("build"),
                    Some(&LifecycleCommandValue::Exec(vec![
                        "npm".to_string(),
                        "run".to_string(),
                        "build".to_string()
                    ]))
                );
            }
            _ => panic!("Expected Parallel variant"),
        }
    }

    #[test]
    fn test_lifecycle_command_value_from_empty_object() {
        let val = serde_json::json!({});
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(
            result,
            Some(LifecycleCommandValue::Parallel(IndexMap::new()))
        );
    }

    #[test]
    fn test_lifecycle_command_value_from_null() {
        let val = serde_json::json!(null);
        let result = LifecycleCommandValue::from_json_value(&val).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn test_lifecycle_command_value_from_number_error() {
        let val = serde_json::json!(42);
        assert!(LifecycleCommandValue::from_json_value(&val).is_err());
    }

    #[test]
    fn test_lifecycle_command_value_from_boolean_error() {
        let val = serde_json::json!(true);
        assert!(LifecycleCommandValue::from_json_value(&val).is_err());
    }

    #[test]
    fn test_lifecycle_command_value_is_empty() {
        assert!(LifecycleCommandValue::Shell(String::new()).is_empty());
        assert!(!LifecycleCommandValue::Shell("cmd".to_string()).is_empty());
        assert!(LifecycleCommandValue::Exec(vec![]).is_empty());
        assert!(!LifecycleCommandValue::Exec(vec!["cmd".to_string()]).is_empty());
        assert!(LifecycleCommandValue::Parallel(IndexMap::new()).is_empty());
    }

    #[test]
    fn test_lifecycle_command_value_object_skips_invalid_values() {
        // Object with a number value should skip that entry with a log, not error
        let val = serde_json::json!({"install": "npm install", "bad": 42});
        let result = LifecycleCommandValue::from_json_value(&val)
            .unwrap()
            .unwrap();
        match result {
            LifecycleCommandValue::Parallel(map) => {
                assert_eq!(map.len(), 1);
                assert!(map.contains_key("install"));
            }
            _ => panic!("Expected Parallel variant"),
        }
    }

    // Tests for aggregate_lifecycle_commands()
    // ============================================================================

    #[test]
    fn test_aggregate_lifecycle_commands_basic_ordering() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Create two features in installation order
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("npm install")),
                ..Default::default()
            },
        };

        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "python".to_string(),
            source: "ghcr.io/devcontainers/features/python".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "python".to_string(),
                on_create_command: Some(json!("pip install -r requirements.txt")),
                ..Default::default()
            },
        };

        // Create config with onCreate command
        let config = DevContainerConfig {
            on_create_command: Some(json!("echo ready")),
            ..Default::default()
        };

        let features = vec![feature1, feature2];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Verify ordering: feature1, feature2, config
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].command, json!("npm install"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "ghcr.io/devcontainers/features/node".to_string()
            }
        );
        assert_eq!(
            commands[1].command,
            json!("pip install -r requirements.txt")
        );
        assert_eq!(
            commands[1].source,
            LifecycleCommandSource::Feature {
                id: "ghcr.io/devcontainers/features/python".to_string()
            }
        );
        assert_eq!(commands[2].command, json!("echo ready"));
        assert_eq!(commands[2].source, LifecycleCommandSource::Config);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_empty_filtering() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with null onCreate command
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: None,
                ..Default::default()
            },
        };

        // Feature with valid onCreate command
        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "python".to_string(),
            source: "ghcr.io/devcontainers/features/python".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "python".to_string(),
                on_create_command: Some(json!("pip install")),
                ..Default::default()
            },
        };

        // Config with empty string onCreate command
        let config = DevContainerConfig {
            on_create_command: Some(json!("")),
            ..Default::default()
        };

        let features = vec![feature1, feature2];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Only python feature command should be included
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, json!("pip install"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "ghcr.io/devcontainers/features/python".to_string()
            }
        );
    }

    #[test]
    fn test_aggregate_lifecycle_commands_all_empty() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with null onCreate command
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: None,
                ..Default::default()
            },
        };

        // Feature with empty array onCreate command
        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "python".to_string(),
            source: "ghcr.io/devcontainers/features/python".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "python".to_string(),
                on_create_command: Some(json!([])),
                ..Default::default()
            },
        };

        // Config with empty object onCreate command
        let config = DevContainerConfig {
            on_create_command: Some(json!({})),
            ..Default::default()
        };

        let features = vec![feature1, feature2];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // No commands should be included
        assert_eq!(commands.len(), 0);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_no_features() {
        use crate::config::DevContainerConfig;
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;

        // Config with onCreate command
        let config = DevContainerConfig {
            on_create_command: Some(json!("echo hello")),
            ..Default::default()
        };

        let features = vec![];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Only config command should be included
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, json!("echo hello"));
        assert_eq!(commands[0].source, LifecycleCommandSource::Config);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_single_feature() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Single feature with onCreate command
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("npm install")),
                ..Default::default()
            },
        };

        // Config with no onCreate command
        let config = DevContainerConfig::default();

        let features = vec![feature];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Only feature command should be included
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, json!("npm install"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "ghcr.io/devcontainers/features/node".to_string()
            }
        );
    }

    #[test]
    fn test_aggregate_lifecycle_commands_complex_formats() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with object command (parallel commands)
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!({
                    "npm": "npm install",
                    "build": "npm run build"
                })),
                ..Default::default()
            },
        };

        // Config with array command
        let config = DevContainerConfig {
            on_create_command: Some(json!(["./setup.sh", "--verbose"])),
            ..Default::default()
        };

        let features = vec![feature];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Both commands should be included with their complex formats
        assert_eq!(commands.len(), 2);
        assert_eq!(
            commands[0].command,
            json!({
                "npm": "npm install",
                "build": "npm run build"
            })
        );
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "ghcr.io/devcontainers/features/node".to_string()
            }
        );
        assert_eq!(commands[1].command, json!(["./setup.sh", "--verbose"]));
        assert_eq!(commands[1].source, LifecycleCommandSource::Config);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_all_phases() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with commands for all phases
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("onCreate-feature")),
                update_content_command: Some(json!("updateContent-feature")),
                post_create_command: Some(json!("postCreate-feature")),
                post_start_command: Some(json!("postStart-feature")),
                post_attach_command: Some(json!("postAttach-feature")),
                ..Default::default()
            },
        };

        // Config with commands for all phases
        let config = DevContainerConfig {
            on_create_command: Some(json!("onCreate-config")),
            update_content_command: Some(json!("updateContent-config")),
            post_create_command: Some(json!("postCreate-config")),
            post_start_command: Some(json!("postStart-config")),
            post_attach_command: Some(json!("postAttach-config")),
            ..Default::default()
        };

        let features = vec![feature];

        // Test OnCreate phase
        let on_create_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(on_create_commands.len(), 2);
        assert_eq!(on_create_commands[0].command, json!("onCreate-feature"));
        assert_eq!(on_create_commands[1].command, json!("onCreate-config"));

        // Test UpdateContent phase
        let update_content_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::UpdateContent, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(update_content_commands.len(), 2);
        assert_eq!(
            update_content_commands[0].command,
            json!("updateContent-feature")
        );
        assert_eq!(
            update_content_commands[1].command,
            json!("updateContent-config")
        );

        // Test PostCreate phase
        let post_create_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::PostCreate, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(post_create_commands.len(), 2);
        assert_eq!(post_create_commands[0].command, json!("postCreate-feature"));
        assert_eq!(post_create_commands[1].command, json!("postCreate-config"));

        // Test PostStart phase
        let post_start_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::PostStart, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(post_start_commands.len(), 2);
        assert_eq!(post_start_commands[0].command, json!("postStart-feature"));
        assert_eq!(post_start_commands[1].command, json!("postStart-config"));

        // Test PostAttach phase
        let post_attach_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::PostAttach, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(post_attach_commands.len(), 2);
        assert_eq!(post_attach_commands[0].command, json!("postAttach-feature"));
        assert_eq!(post_attach_commands[1].command, json!("postAttach-config"));
    }

    /// #467: image-metadata layers join the SAME aggregation as Feature and
    /// configuration hooks, ordered ahead of both — the spec's "Collected list
    /// of all `<phase>Command`s … the devcontainer.json is considered last".
    #[test]
    fn test_aggregate_lifecycle_commands_image_metadata_layers_run_first() {
        use crate::config::{DevContainerConfig, LifecycleHookLayer};
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("onCreate-feature")),
                ..Default::default()
            },
        };

        let config = DevContainerConfig {
            on_create_command: Some(json!("onCreate-config")),
            metadata_lifecycle_layers: vec![
                LifecycleHookLayer {
                    on_create_command: Some(json!("onCreate-image-0")),
                    ..Default::default()
                },
                LifecycleHookLayer {
                    on_create_command: Some(json!("onCreate-image-1")),
                    post_start_command: Some(json!("postStart-image-1")),
                    ..Default::default()
                },
            ],
            ..DevContainerConfig::default()
        };

        let features = vec![feature];

        let on_create =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(
            on_create.len(),
            4,
            "every layer's hook must run alongside the feature's and the config's"
        );
        assert_eq!(on_create[0].command, json!("onCreate-image-0"));
        assert_eq!(on_create[1].command, json!("onCreate-image-1"));
        assert_eq!(on_create[2].command, json!("onCreate-feature"));
        assert_eq!(on_create[3].command, json!("onCreate-config"));

        // Source attribution carries the layer index.
        assert_eq!(
            on_create[0].source,
            super::LifecycleCommandSource::ImageMetadata { index: 0, id: None }
        );
        assert_eq!(
            on_create[1].source,
            super::LifecycleCommandSource::ImageMetadata { index: 1, id: None }
        );

        // A phase only a layer declares still runs, exactly once.
        let post_start =
            super::aggregate_lifecycle_commands(LifecyclePhase::PostStart, &features, &config)
                .unwrap()
                .commands;
        assert_eq!(post_start.len(), 1);
        assert_eq!(post_start[0].command, json!("postStart-image-1"));

        // A phase nobody declares stays empty.
        assert!(
            super::aggregate_lifecycle_commands(LifecyclePhase::PostAttach, &features, &config)
                .unwrap()
                .commands
                .is_empty()
        );
    }

    /// The origin a hook's header names is the reference's: `devcontainer.json`
    /// for the configuration and for a metadata entry without an `id`, and
    /// `Feature '<id as authored>'` for a Feature — whether it was installed by
    /// this `up` or recorded in the container's metadata label
    /// (`imageMetadata.ts` `lifecycleCommandOriginMapFromMetadata`).
    #[test]
    fn hook_headers_name_the_origin_the_reference_names() {
        use crate::config::{DevContainerConfig, LifecycleHookLayer};
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use serde_json::json;

        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/.devcontainer/rabbit".to_string(),
            source: "./rabbit".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "rabbit".to_string(),
                post_create_command: Some(json!("feature-hook")),
                ..Default::default()
            },
        };
        let label_entry: DevContainerConfig = serde_json::from_value(json!({
            "id": "./otter",
            "postCreateCommand": "otter-hook"
        }))
        .unwrap();
        let config_entry: DevContainerConfig =
            serde_json::from_value(json!({ "postCreateCommand": "label-config-hook" })).unwrap();
        let config = DevContainerConfig {
            post_create_command: Some(json!("config-hook")),
            metadata_lifecycle_layers: vec![
                LifecycleHookLayer::from_config(&label_entry).unwrap(),
                LifecycleHookLayer::from_config(&config_entry).unwrap(),
            ],
            ..DevContainerConfig::default()
        };

        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::PostCreate, &[feature], &config)
                .unwrap()
                .commands;
        let origins: Vec<String> = commands.iter().map(|c| c.source.header_origin()).collect();
        assert_eq!(
            origins,
            [
                "Feature './otter'",
                "devcontainer.json",
                "Feature './rabbit'",
                "devcontainer.json",
            ]
        );
        assert_eq!(
            super::hook_property_name(LifecyclePhase::PostCreate),
            "postCreateCommand"
        );
        assert_eq!(
            super::hook_property_name(LifecyclePhase::OnCreate),
            "onCreateCommand"
        );
    }

    #[test]
    fn test_aggregate_lifecycle_commands_initialize_phase() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature (features don't have initialize commands)
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("npm install")),
                ..Default::default()
            },
        };

        // Config with initialize command
        let config = DevContainerConfig {
            initialize_command: Some(json!("initialize-config")),
            ..Default::default()
        };

        let features = vec![feature];

        // Test Initialize phase
        let initialize_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::Initialize, &features, &config)
                .unwrap()
                .commands;

        // Only config command should be included (features don't support initialize)
        assert_eq!(initialize_commands.len(), 1);
        assert_eq!(initialize_commands[0].command, json!("initialize-config"));
        assert_eq!(
            initialize_commands[0].source,
            LifecycleCommandSource::Config
        );
    }

    #[test]
    fn test_aggregate_lifecycle_commands_dotfiles_phase() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with onCreate command
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!("npm install")),
                ..Default::default()
            },
        };

        // Config with onCreate command
        let config = DevContainerConfig {
            on_create_command: Some(json!("echo ready")),
            ..Default::default()
        };

        let features = vec![feature];

        // Test Dotfiles phase (no corresponding command field)
        let dotfiles_commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::Dotfiles, &features, &config)
                .unwrap()
                .commands;

        // No commands should be returned for Dotfiles phase
        assert_eq!(dotfiles_commands.len(), 0);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_preserves_installation_order() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Create multiple features to test ordering
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "first".to_string(),
            source: "first-source".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "first".to_string(),
                on_create_command: Some(json!("first-command")),
                ..Default::default()
            },
        };

        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "second".to_string(),
            source: "second-source".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "second".to_string(),
                on_create_command: Some(json!("second-command")),
                ..Default::default()
            },
        };

        let feature3 = ResolvedFeature {
            options_form: Default::default(),
            id: "third".to_string(),
            source: "third-source".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "third".to_string(),
                on_create_command: Some(json!("third-command")),
                ..Default::default()
            },
        };

        let config = DevContainerConfig {
            on_create_command: Some(json!("config-command")),
            ..Default::default()
        };

        let features = vec![feature1, feature2, feature3];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Verify strict ordering: first, second, third, config
        assert_eq!(commands.len(), 4);
        assert_eq!(commands[0].command, json!("first-command"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "first-source".to_string()
            }
        );
        assert_eq!(commands[1].command, json!("second-command"));
        assert_eq!(
            commands[1].source,
            LifecycleCommandSource::Feature {
                id: "second-source".to_string()
            }
        );
        assert_eq!(commands[2].command, json!("third-command"));
        assert_eq!(
            commands[2].source,
            LifecycleCommandSource::Feature {
                id: "third-source".to_string()
            }
        );
        assert_eq!(commands[3].command, json!("config-command"));
        assert_eq!(commands[3].source, LifecycleCommandSource::Config);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_mixed_empty_commands() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature 1 with valid command
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature1".to_string(),
            source: "source1".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature1".to_string(),
                on_create_command: Some(json!("command1")),
                ..Default::default()
            },
        };

        // Feature 2 with null command
        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature2".to_string(),
            source: "source2".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature2".to_string(),
                on_create_command: None,
                ..Default::default()
            },
        };

        // Feature 3 with empty string
        let feature3 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature3".to_string(),
            source: "source3".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature3".to_string(),
                on_create_command: Some(json!("")),
                ..Default::default()
            },
        };

        // Feature 4 with valid command
        let feature4 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature4".to_string(),
            source: "source4".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature4".to_string(),
                on_create_command: Some(json!("command4")),
                ..Default::default()
            },
        };

        // Feature 5 with empty array
        let feature5 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature5".to_string(),
            source: "source5".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature5".to_string(),
                on_create_command: Some(json!([])),
                ..Default::default()
            },
        };

        let config = DevContainerConfig {
            on_create_command: Some(json!("config-command")),
            ..Default::default()
        };

        let features = vec![feature1, feature2, feature3, feature4, feature5];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Only feature1, feature4, and config should be included
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].command, json!("command1"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "source1".to_string()
            }
        );
        assert_eq!(commands[1].command, json!("command4"));
        assert_eq!(
            commands[1].source,
            LifecycleCommandSource::Feature {
                id: "source4".to_string()
            }
        );
        assert_eq!(commands[2].command, json!("config-command"));
        assert_eq!(commands[2].source, LifecycleCommandSource::Config);
    }

    #[test]
    fn test_aggregate_lifecycle_commands_no_config_command() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Features with onCreate commands
        let feature1 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature1".to_string(),
            source: "source1".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature1".to_string(),
                on_create_command: Some(json!("command1")),
                ..Default::default()
            },
        };

        let feature2 = ResolvedFeature {
            options_form: Default::default(),
            id: "feature2".to_string(),
            source: "source2".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "feature2".to_string(),
                on_create_command: Some(json!("command2")),
                ..Default::default()
            },
        };

        // Config with no onCreate command
        let config = DevContainerConfig::default();

        let features = vec![feature1, feature2];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Only feature commands should be included
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].command, json!("command1"));
        assert_eq!(
            commands[0].source,
            LifecycleCommandSource::Feature {
                id: "source1".to_string()
            }
        );
        assert_eq!(commands[1].command, json!("command2"));
        assert_eq!(
            commands[1].source,
            LifecycleCommandSource::Feature {
                id: "source2".to_string()
            }
        );
    }

    #[test]
    fn test_aggregate_lifecycle_commands_whitespace_not_empty() {
        use crate::config::DevContainerConfig;
        use crate::features::{FeatureMetadata, ResolvedFeature};
        use crate::lifecycle::LifecyclePhase;
        use serde_json::json;
        use std::collections::HashMap;

        // Feature with whitespace command (should NOT be filtered)
        let feature = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                on_create_command: Some(json!(" ")),
                ..Default::default()
            },
        };

        let config = DevContainerConfig::default();

        let features = vec![feature];

        // Aggregate onCreate commands
        let commands =
            super::aggregate_lifecycle_commands(LifecyclePhase::OnCreate, &features, &config)
                .unwrap()
                .commands;

        // Whitespace is not considered empty per the contract
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, json!(" "));
    }

    // ===================================================================
    // T018: Unit tests for exec-style execution
    // ===================================================================

    #[test]
    fn test_exec_style_variable_substitution() {
        // Verify that substitute_variables preserves the Exec variant
        // and applies substitution element-wise
        let cmd = LifecycleCommandValue::Exec(vec![
            "echo".to_string(),
            "${localWorkspaceFolder}".to_string(),
        ]);
        assert!(matches!(cmd, LifecycleCommandValue::Exec(_)));
        assert!(!cmd.is_empty());

        // Apply substitution with a context
        let temp_dir = tempfile::TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let substituted = cmd.substitute_variables(&context);

        // Verify the variant is preserved
        match &substituted {
            LifecycleCommandValue::Exec(args) => {
                assert_eq!(args.len(), 2);
                assert_eq!(args[0], "echo");
                // The second element should have been substituted
                // (localWorkspaceFolder maps to the temp dir path)
                assert_ne!(args[1], "${localWorkspaceFolder}");
            }
            _ => panic!("Expected Exec variant after substitution"),
        }
    }

    #[test]
    fn test_lifecycle_leaves_container_env_token_literal() {
        // Alignment with the reference CLI (#332): `${containerEnv:VAR}` in a
        // lifecycle COMMAND string is NOT resolved — it stays literal so the
        // container shell expands it (to empty), exactly as the oracle does.
        // Other container-context variables (`${containerWorkspaceFolder}`) DO
        // resolve. `run_lifecycle` guarantees this by building the substitution
        // context WITHOUT `container_env` (the default here), so this test pins
        // the invariant the fix relies on.
        let temp_dir = tempfile::TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path())
            .unwrap()
            .with_container_workspace_folder("/workspaces/proj".to_string());
        // No `.with_container_env(...)` — mirrors the lifecycle path.
        assert!(context.container_env.is_none());

        let cmd = LifecycleCommandValue::Shell(
            "echo ${containerEnv:PATH} at ${containerWorkspaceFolder}".to_string(),
        );
        match cmd.substitute_variables(&context) {
            LifecycleCommandValue::Shell(s) => {
                assert!(
                    s.contains("${containerEnv:PATH}"),
                    "containerEnv token must stay literal for the shell to expand: {s}"
                );
                assert!(
                    s.contains("/workspaces/proj"),
                    "containerWorkspaceFolder must still resolve: {s}"
                );
            }
            _ => panic!("expected Shell variant"),
        }
    }

    #[test]
    fn test_exec_empty_args_is_noop() {
        let cmd = LifecycleCommandValue::Exec(vec![]);
        assert!(cmd.is_empty());
    }

    #[test]
    fn test_exec_single_element() {
        let cmd = LifecycleCommandValue::Exec(vec!["ls".to_string()]);
        assert!(!cmd.is_empty());
    }

    #[test]
    fn test_exec_args_with_spaces_preserved() {
        // Verify that args with spaces and metacharacters are preserved literally
        let cmd = LifecycleCommandValue::Exec(vec![
            "echo".to_string(),
            "hello world".to_string(),
            "foo && bar".to_string(),
            "$(whoami)".to_string(),
        ]);
        match &cmd {
            LifecycleCommandValue::Exec(args) => {
                assert_eq!(args.len(), 4);
                assert_eq!(args[0], "echo");
                assert_eq!(args[1], "hello world");
                assert_eq!(args[2], "foo && bar");
                assert_eq!(args[3], "$(whoami)");
            }
            _ => panic!("Expected Exec variant"),
        }
    }

    #[test]
    fn test_exec_no_shell_wrapping_in_args() {
        // Verify the Exec variant does not contain shell wrapper elements
        let cmd = LifecycleCommandValue::Exec(vec![
            "npm".to_string(),
            "install".to_string(),
            "--save-dev".to_string(),
        ]);
        match &cmd {
            LifecycleCommandValue::Exec(args) => {
                // Should NOT have "sh" or "-c" anywhere
                assert!(!args.contains(&"sh".to_string()));
                assert!(!args.contains(&"-c".to_string()));
                // First element is the executable
                assert_eq!(args[0], "npm");
            }
            _ => panic!("Expected Exec variant"),
        }
    }

    // ===================================================================
    // T023: Unit tests for parallel execution
    // ===================================================================

    #[test]
    fn test_parallel_command_result() {
        let result = ParallelCommandResult {
            key: "install".to_string(),
            exit_code: 0,
            duration: Duration::from_millis(100),
            success: true,
            stdout: String::new(),
            stderr: String::new(),
        };
        assert!(result.success);
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.key, "install");
        assert_eq!(result.duration, Duration::from_millis(100));
    }

    #[test]
    fn test_parallel_command_result_failure() {
        let result = ParallelCommandResult {
            key: "build".to_string(),
            exit_code: 1,
            duration: Duration::from_millis(500),
            success: false,
            stdout: String::new(),
            stderr: "build failed".to_string(),
        };
        assert!(!result.success);
        assert_eq!(result.exit_code, 1);
        assert_eq!(result.key, "build");
        assert_eq!(result.stderr, "build failed");
    }

    #[test]
    fn test_parallel_empty_object_is_noop() {
        let cmd = LifecycleCommandValue::Parallel(IndexMap::new());
        assert!(cmd.is_empty());
    }

    #[test]
    fn test_parallel_mixed_format_values() {
        let mut map = IndexMap::new();
        map.insert(
            "shell".to_string(),
            LifecycleCommandValue::Shell("echo hello".to_string()),
        );
        map.insert(
            "exec".to_string(),
            LifecycleCommandValue::Exec(vec!["echo".to_string(), "world".to_string()]),
        );
        let cmd = LifecycleCommandValue::Parallel(map);
        assert!(!cmd.is_empty());
        match &cmd {
            LifecycleCommandValue::Parallel(m) => {
                assert_eq!(m.len(), 2);
                assert!(matches!(
                    m.get("shell"),
                    Some(LifecycleCommandValue::Shell(_))
                ));
                assert!(matches!(
                    m.get("exec"),
                    Some(LifecycleCommandValue::Exec(_))
                ));
            }
            _ => panic!("Expected Parallel"),
        }
    }

    #[test]
    fn test_parallel_variable_substitution() {
        // Verify that substitute_variables applies to all entries recursively
        let mut map = IndexMap::new();
        map.insert(
            "shell".to_string(),
            LifecycleCommandValue::Shell("echo ${localWorkspaceFolder}".to_string()),
        );
        map.insert(
            "exec".to_string(),
            LifecycleCommandValue::Exec(vec![
                "echo".to_string(),
                "${localWorkspaceFolder}".to_string(),
            ]),
        );
        let cmd = LifecycleCommandValue::Parallel(map);

        let temp_dir = tempfile::TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let substituted = cmd.substitute_variables(&context);

        match &substituted {
            LifecycleCommandValue::Parallel(m) => {
                assert_eq!(m.len(), 2);
                // Shell entry should have substitution applied
                if let Some(LifecycleCommandValue::Shell(s)) = m.get("shell") {
                    assert!(!s.contains("${localWorkspaceFolder}"));
                } else {
                    panic!("Expected Shell variant for 'shell' key");
                }
                // Exec entry should have substitution applied element-wise
                if let Some(LifecycleCommandValue::Exec(args)) = m.get("exec") {
                    assert_eq!(args.len(), 2);
                    assert_eq!(args[0], "echo");
                    assert!(!args[1].contains("${localWorkspaceFolder}"));
                } else {
                    panic!("Expected Exec variant for 'exec' key");
                }
            }
            _ => panic!("Expected Parallel variant after substitution"),
        }
    }

    #[test]
    fn test_parallel_preserves_key_order() {
        // Verify that IndexMap preserves insertion order
        let mut map = IndexMap::new();
        map.insert(
            "install".to_string(),
            LifecycleCommandValue::Shell("npm install".to_string()),
        );
        map.insert(
            "build".to_string(),
            LifecycleCommandValue::Shell("npm run build".to_string()),
        );
        map.insert(
            "test".to_string(),
            LifecycleCommandValue::Shell("npm test".to_string()),
        );
        let cmd = LifecycleCommandValue::Parallel(map);

        match &cmd {
            LifecycleCommandValue::Parallel(m) => {
                let keys: Vec<&String> = m.keys().collect();
                assert_eq!(keys, vec!["install", "build", "test"]);
            }
            _ => panic!("Expected Parallel"),
        }
    }

    #[test]
    fn test_parallel_from_json_mixed_formats() {
        use serde_json::json;
        // Parse a JSON object with mixed Shell and Exec values
        let json_val = json!({
            "install": "npm install",
            "build": ["npm", "run", "build"]
        });
        let parsed = LifecycleCommandValue::from_json_value(&json_val)
            .unwrap()
            .unwrap();
        match &parsed {
            LifecycleCommandValue::Parallel(m) => {
                assert_eq!(m.len(), 2);
                assert!(matches!(
                    m.get("install"),
                    Some(LifecycleCommandValue::Shell(_))
                ));
                assert!(matches!(
                    m.get("build"),
                    Some(LifecycleCommandValue::Exec(_))
                ));
            }
            _ => panic!("Expected Parallel variant from JSON object"),
        }
    }

    /// The trace line the reference writes before any hook runs (#1071): its key order,
    /// `{ origin, command }` entries with the Feature id as authored, four-space JSON.
    #[test]
    fn execution_map_line_is_the_reference_shape() {
        let feature = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Shell("touch a".into()),
            source: LifecycleCommandSource::Feature {
                id: "./rabbit".into(),
            },
        };
        let config = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Exec(vec!["echo".into(), "b".into()]),
            source: LifecycleCommandSource::Config,
        };
        let mut parallel = IndexMap::new();
        parallel.insert("x".to_string(), LifecycleCommandValue::Shell("y".into()));
        let metadata = AggregatedLifecycleCommand {
            command: LifecycleCommandValue::Parallel(parallel),
            source: LifecycleCommandSource::ImageMetadata { index: 0, id: None },
        };
        let commands = ContainerLifecycleCommands::new()
            .with_on_create(LifecycleCommandList {
                commands: vec![feature, config],
            })
            .with_post_start(LifecycleCommandList {
                commands: vec![metadata],
            });

        let line = commands.execution_map_line();
        let expected = r#"LifecycleCommandExecutionMap: {
    "onCreateCommand": [
        {
            "origin": "./rabbit",
            "command": "touch a"
        },
        {
            "origin": "devcontainer.json",
            "command": [
                "echo",
                "b"
            ]
        }
    ],
    "updateContentCommand": [],
    "postCreateCommand": [],
    "postStartCommand": [
        {
            "origin": "devcontainer.json",
            "command": {
                "x": "y"
            }
        }
    ],
    "postAttachCommand": [],
    "initializeCommand": []
}"#;
        assert_eq!(line, expected);
    }
}

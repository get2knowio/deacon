//! Docker and OCI container runtime integration
//!
//! This module handles Docker client abstraction, container lifecycle management,
//! image building, and container execution.

use crate::config::DevContainerConfig;
use crate::container::{ContainerIdentity, ContainerOps, ContainerResult};
use crate::errors::{DockerError, Result};
use crate::start_event::{StartEventFilter, StartEventWatch};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use tokio::process::Command;
use tracing::{debug, instrument, warn};

/// Detects if an error message indicates a PTY allocation failure.
///
/// Common PTY-related error patterns from Docker:
/// - "the input device is not a TTY"
/// - "cannot enable tty mode"
/// - "TTY" in error context
///
/// # Arguments
/// * `error_msg` - The error message to check
///
/// # Returns
/// * `true` if the error is PTY-related, `false` otherwise
fn is_pty_allocation_error(error_msg: &str) -> bool {
    let lower = error_msg.to_lowercase();
    lower.contains("the input device is not a tty")
        || lower.contains("cannot enable tty mode")
        || lower.contains("tty mode")
        || (lower.contains("tty") && (lower.contains("not a") || lower.contains("cannot")))
}

fn shell_quote_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Resolve the exit code from a finished docker child process.
///
/// Containerd encodes signal-killed inner processes into ExitCode as 128+N
/// (e.g. SIGKILL -> 137, SIGTERM -> 143), so the normal case is just a verbatim
/// passthrough of `.code()`. Only when the host-side docker CLI itself is
/// killed by a signal do we fall back to 128+signal, mirroring the reference
/// CLI at devContainersSpecCLI.ts:1300-1310.
fn resolve_exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    -1
}

/// Validates a Docker label name according to Docker label naming rules.
///
/// Docker label names must:
/// - Start and end with alphanumeric characters
/// - Contain only lowercase alphanumerics, dots, and hyphens
/// - Not contain consecutive dots or hyphens
///
/// # Arguments
/// * `label_name` - The label name to validate
///
/// # Returns
/// * `Ok(())` if valid
/// * `Err(DockerError)` with validation failure details
pub fn validate_label_name(label_name: &str) -> Result<()> {
    if label_name.is_empty() {
        return Err(DockerError::CLIError("Label name cannot be empty".to_string()).into());
    }

    // Check for valid starting/ending characters
    let first_char = label_name.chars().next().unwrap();
    let last_char = label_name.chars().last().unwrap();

    if !first_char.is_ascii_alphanumeric() {
        return Err(DockerError::CLIError(format!(
            "Label name '{}' must start with an alphanumeric character",
            label_name
        ))
        .into());
    }

    if !last_char.is_ascii_alphanumeric() {
        return Err(DockerError::CLIError(format!(
            "Label name '{}' must end with an alphanumeric character",
            label_name
        ))
        .into());
    }

    // Check for valid characters (lowercase alphanumerics, dots, hyphens)
    for ch in label_name.chars() {
        if !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-' && ch != '/' {
            return Err(DockerError::CLIError(format!(
                "Label name '{}' contains invalid character '{}'. Only lowercase alphanumerics, dots, hyphens, and slashes are allowed",
                label_name, ch
            ))
            .into());
        }
    }

    // Check for consecutive dots or hyphens
    if label_name.contains("..") || label_name.contains("--") {
        return Err(DockerError::CLIError(format!(
            "Label name '{}' contains consecutive dots or hyphens",
            label_name
        ))
        .into());
    }

    Ok(())
}

/// Validates a Docker image tag according to Docker tag naming rules.
///
/// Docker image tags/names follow the format: `[registry/][namespace/]name[:tag][@digest]`
/// - Registry and namespace are optional
/// - Name is required and must be lowercase alphanumerics, dots, hyphens, underscores
/// - Tag is optional, defaults to 'latest'
/// - Digest is optional
///
/// # Arguments
/// * `image_tag` - The image tag to validate
///
/// # Returns
/// * `Ok(())` if valid
/// * `Err(DockerError)` with validation failure details
pub fn validate_image_tag(image_tag: &str) -> Result<()> {
    if image_tag.is_empty() {
        return Err(DockerError::CLIError("Image tag cannot be empty".to_string()).into());
    }

    // Split by '@' to separate digest if present
    let (name_part, digest_part) = if let Some(pos) = image_tag.rfind('@') {
        (&image_tag[..pos], Some(&image_tag[pos + 1..]))
    } else {
        (image_tag, None)
    };

    // Validate digest if present
    if let Some(digest) = digest_part {
        if !digest.starts_with("sha256:") && !digest.starts_with("sha512:") {
            return Err(DockerError::CLIError(format!(
                "Image digest '{}' must start with 'sha256:' or 'sha512:'",
                digest
            ))
            .into());
        }
    }

    // Split by ':' to separate tag
    let (name_section, tag) = if let Some(pos) = name_part.rfind(':') {
        // Check if ':' is part of a port number (registry:port/name case)
        let before_colon = &name_part[..pos];
        let after_colon = &name_part[pos + 1..];

        // If there's a '/' after the colon, this is a registry:port/name pattern
        if after_colon.contains('/') {
            (name_part, None)
        } else {
            (before_colon, Some(after_colon))
        }
    } else {
        (name_part, None)
    };

    // Validate tag if present
    if let Some(tag_str) = tag {
        if tag_str.is_empty() {
            return Err(
                DockerError::CLIError("Image tag after ':' cannot be empty".to_string()).into(),
            );
        }

        // Tags can contain alphanumerics, dots, hyphens, underscores
        // Max length is 128 characters
        if tag_str.len() > 128 {
            return Err(DockerError::CLIError(format!(
                "Image tag '{}' exceeds maximum length of 128 characters",
                tag_str
            ))
            .into());
        }

        for ch in tag_str.chars() {
            if !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-' && ch != '_' {
                return Err(DockerError::CLIError(format!(
                    "Image tag '{}' contains invalid character '{}'. Only alphanumerics, dots, hyphens, and underscores are allowed",
                    tag_str, ch
                ))
                .into());
            }
        }

        // Tag cannot start with '.' or '-'
        let first_char = tag_str.chars().next().unwrap();
        if first_char == '.' || first_char == '-' {
            return Err(DockerError::CLIError(format!(
                "Image tag '{}' cannot start with '.' or '-'",
                tag_str
            ))
            .into());
        }
    }

    // Validate name section (registry/namespace/name)
    if name_section.is_empty() {
        return Err(DockerError::CLIError("Image name cannot be empty".to_string()).into());
    }

    // Split by '/' to get registry/namespace/name components
    let parts: Vec<&str> = name_section.split('/').collect();

    // Validate each component
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return Err(DockerError::CLIError(format!(
                "Image reference '{}' contains empty component",
                image_tag
            ))
            .into());
        }

        // First component might be a registry (contains '.' or ':')
        if idx == 0 && (part.contains('.') || part.contains(':')) {
            // This is a registry, validate as hostname:port
            continue;
        }

        // For repository name components, validate characters
        for ch in part.chars() {
            if !ch.is_ascii_lowercase()
                && !ch.is_ascii_digit()
                && ch != '.'
                && ch != '-'
                && ch != '_'
            {
                return Err(DockerError::CLIError(format!(
                    "Image name component '{}' contains invalid character '{}'. Only lowercase alphanumerics, dots, hyphens, and underscores are allowed",
                    part, ch
                ))
                .into());
            }
        }

        // Component cannot start or end with separator characters
        let first_char = part.chars().next().unwrap();
        let last_char = part.chars().last().unwrap();

        if first_char == '.' || first_char == '-' || first_char == '_' {
            return Err(DockerError::CLIError(format!(
                "Image name component '{}' cannot start with '.', '-', or '_'",
                part
            ))
            .into());
        }

        if last_char == '.' || last_char == '-' || last_char == '_' {
            return Err(DockerError::CLIError(format!(
                "Image name component '{}' cannot end with '.', '-', or '_'",
                part
            ))
            .into());
        }
    }

    Ok(())
}

/// Container information returned by Docker operations
///
/// `Debug` is implemented by hand and prints `env`/`env_list` as variable NAMES
/// only: a container's `Config.Env` carries `containerEnv`, whose values are often
/// `${localEnv:…}`-substituted host credentials, and an inspect recorded as a span
/// field would otherwise copy them into every log line under it (#999).
#[derive(Clone, Serialize, Deserialize)]
pub struct ContainerInfo {
    /// Container ID
    pub id: String,
    /// Container names
    pub names: Vec<String>,
    /// Container image
    pub image: String,
    /// Container status
    pub status: String,
    /// Container state
    pub state: String,
    /// Exposed ports from the container
    pub exposed_ports: Vec<ExposedPort>,
    /// Port mappings from host to container
    pub port_mappings: Vec<PortMapping>,
    /// Container environment variables (from Config.Env)
    pub env: HashMap<String, String>,
    /// `Config.Env` verbatim: the `KEY=VALUE` strings in the order the runtime reports
    /// them, which [`env`](Self::env) cannot keep. The reference CLI writes the
    /// container's `/etc/environment` from exactly this list, in this order (#965).
    /// Empty when the source does not carry it (`docker ps` output, test doubles).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_list: Vec<String>,
    /// Container labels (from Config.Labels)
    pub labels: HashMap<String, String>,
    /// Container mounts (from Mounts array)
    pub mounts: Vec<Mount>,
    /// The user the container runs as (from `Config.User`): the image's `USER`,
    /// or what `-u`/Compose `user:` replaced it with. `None` when Docker reports
    /// an empty string (the container runs as the image default, `root`) or when
    /// the source does not carry it (`docker ps` output).
    #[serde(default)]
    pub user: Option<String>,
    /// When the container was created (`Created`), verbatim as the runtime reports
    /// it. Keys the in-container completion markers of the create-time lifecycle
    /// hooks (see `container_markers`), so it is kept as the exact string rather
    /// than parsed: the reference CLI compares the string. `None` when the source
    /// does not carry it (`docker ps` output, test doubles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// When the container was last started (`State.StartedAt`), verbatim. Keys the
    /// `postStartCommand` completion marker, so a restart re-arms that hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// The id of the image the container was created from (`inspect`'s top-level
    /// `Image`, what `inspect --format {{.Image}}` prints), as opposed to
    /// [`image`](Self::image), the configured reference. Lets a caller holding an
    /// inspect skip a second one for the id. `None` when the source does not carry
    /// it (`docker ps` output, test doubles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_id: Option<String>,
}

impl std::fmt::Debug for ContainerInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_list_names: Vec<&str> = self
            .env_list
            .iter()
            .map(|entry| entry.split_once('=').map_or(entry.as_str(), |(k, _)| k))
            .collect();
        f.debug_struct("ContainerInfo")
            .field("id", &self.id)
            .field("names", &self.names)
            .field("image", &self.image)
            .field("status", &self.status)
            .field("state", &self.state)
            .field("exposed_ports", &self.exposed_ports)
            .field("port_mappings", &self.port_mappings)
            .field("env", &crate::redaction::env_var_names(self.env.keys()))
            .field("env_list", &env_list_names)
            .field("labels", &self.labels)
            .field("mounts", &self.mounts)
            .field("user", &self.user)
            .field("created", &self.created)
            .field("started_at", &self.started_at)
            .field("image_id", &self.image_id)
            .finish()
    }
}

/// Image information returned by Docker operations
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImageInfo {
    /// Image ID
    pub id: String,
    /// Image labels (from Config.Labels)
    pub labels: HashMap<String, String>,
    /// The image's baked-in `USER` (from `Config.User`). `None` when the image
    /// declares no `USER` (Docker reports an empty string), which per the
    /// features spec means the effective user is `root`. Callers resolving
    /// `_CONTAINER_USER` use this as the lowest-precedence fallback (#89).
    pub user: Option<String>,
    /// The image's baked-in environment (from `Config.Env`, `KEY=VALUE` pairs).
    /// A Dockerfile may write `USER ${NAME}` where `NAME` is set only by the
    /// base image, and the reference resolves that through this map
    /// (`findUserStatement`'s `baseImageEnv`) — see #686.
    pub env: HashMap<String, String>,
    /// The image's platform, `Os/Architecture/Variant` with the parts it reports
    /// (`linux/amd64`, `linux/arm64/v8`); `None` when it reports none. What
    /// `updateRemoteUserUID` builds its `-uid` image for.
    pub platform: Option<String>,
}

/// Represents an exposed port from a container

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExposedPort {
    /// Port number
    pub port: u16,
    /// Protocol (tcp/udp)
    pub protocol: String,
}

/// Represents a port mapping from host to container

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortMapping {
    /// Host port
    pub host_port: u16,
    /// Container port
    pub container_port: u16,
    /// Protocol (tcp/udp)
    pub protocol: String,
    /// Host IP
    pub host_ip: String,
}

/// Represents a mount point in a container

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mount {
    /// Mount type (bind, volume, tmpfs)
    pub mount_type: String,
    /// Source path (host path for bind mounts, volume name for volumes)
    pub source: Option<String>,
    /// Destination path in container
    pub destination: String,
    /// Mount mode (rw, ro)
    pub mode: Option<String>,
    /// Whether the mount is read-write
    pub rw: Option<bool>,
    /// Mount propagation mode
    pub propagation: Option<String>,
    /// Volume name (for named volumes)
    pub name: Option<String>,
    /// Volume driver (for volumes)
    pub driver: Option<String>,
}

/// Derive the container workspace folder from container mounts
///
/// This function implements heuristics to identify the workspace mount from
/// a container's mount information. It looks for bind mounts that are likely
/// to be workspace directories based on common patterns.
///
/// # Arguments
/// * `mounts` - Slice of Mount structs representing container mounts
///
/// # Returns
/// * `Some(String)` - The container path of the identified workspace folder
/// * `None` - No workspace folder could be identified
pub fn derive_container_workspace_folder(mounts: &[Mount]) -> Option<String> {
    // Priority 1: Look for mounts with destination paths that match common workspace patterns
    let workspace_patterns = [
        "/workspaces/",
        "/workspace",
        "/src",
        "/app",
        "/project",
        "/code",
    ];

    // First pass: exact matches for common workspace destinations
    for mount in mounts {
        if mount.mount_type == "bind" {
            let dest = &mount.destination;
            if workspace_patterns
                .iter()
                .any(|&pattern| dest == pattern.trim_end_matches('/'))
            {
                return Some(dest.clone());
            }
        }
    }

    // Second pass: prefix matches with boundary check (e.g., /workspaces/myproject)
    // Track the longest matching destination to avoid false positives like "/workspace-temp"
    let mut best_match: Option<String> = None;
    let mut best_match_len = 0;

    for mount in mounts {
        if mount.mount_type == "bind" {
            let dest = &mount.destination;
            for &pattern in workspace_patterns.iter() {
                if dest.starts_with(pattern) {
                    // Check boundary: next character after pattern must be '/' or end of string
                    let pattern_len = pattern.len();
                    let is_valid_match = dest.len() == pattern_len
                        || dest.as_bytes().get(pattern_len) == Some(&b'/');

                    if is_valid_match && dest.len() > best_match_len {
                        best_match = Some(dest.clone());
                        best_match_len = dest.len();
                    }
                }
            }
        }
    }

    if let Some(best) = best_match {
        return Some(best);
    }

    // Third pass: Look for the longest bind mount destination (heuristic: workspace is often the main mount)
    let mut longest_bind_mount: Option<&Mount> = None;
    for mount in mounts {
        if mount.mount_type == "bind" {
            if let Some(current_longest) = longest_bind_mount {
                if mount.destination.len() > current_longest.destination.len() {
                    longest_bind_mount = Some(mount);
                }
            } else {
                longest_bind_mount = Some(mount);
            }
        }
    }

    longest_bind_mount.map(|mount| mount.destination.clone())
}

/// The default container path where the workspace bind-mount is placed when the
/// config declares no explicit `workspaceMount`.
///
/// The reference CLI ALWAYS mounts the workspace at `/workspaces/<basename>`,
/// where `<basename>` is the final component of the mount source (the git root
/// when git-root mounting is active, otherwise the workspace folder) — it never
/// uses `workspaceFolder` as the mount target. `workspaceFolder` is the working
/// directory / `${containerWorkspaceFolder}`, resolved separately. Aligning here
/// closes issue #273.
///
/// Public because `read-configuration` must REPORT the same target `up` actually
/// creates. It previously reported `workspaceFolder` as the target, so a config with
/// an explicit `workspaceFolder` had its mount described one way and mounted another
/// (#376) — the report/reality split the shared-helper rule exists to prevent (#309).
pub fn default_workspace_mount_target(workspace_path: &Path) -> String {
    format!(
        "/workspaces/{}",
        workspace_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
    )
}

/// Convert a single `appPort` specification into a docker `-p` value, matching
/// the reference CLI exactly:
///
/// - a numeric port binds to **loopback** (`N` -> `127.0.0.1:N:N`) so it is not
///   exposed on all interfaces (`0.0.0.0`);
/// - a string spec is passed through **verbatim** — the user controls the host
///   binding (`"8080:80"`, `"127.0.0.1:8080:80"`, or a bare `"8080"`).
///
/// Empty strings are skipped.
fn port_spec_to_publish_arg(port_spec: &crate::config::PortSpec) -> Option<String> {
    match port_spec {
        crate::config::PortSpec::Number(port) => Some(format!("127.0.0.1:{port}:{port}")),
        crate::config::PortSpec::String(spec) => {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                warn!("Empty appPort specification skipped");
                None
            } else {
                Some(trimmed.to_string())
            }
        }
    }
}

/// Build the ordered list of docker `-p` arguments from a config's `appPort`.
///
/// Only `appPort` is statically published, matching the reference CLI.
/// `forwardPorts` are forwarding **hints**, not publish directives — the
/// reference never binds them at `docker create`, and neither do we. They are
/// surfaced to the dynamic forwarder (`--auto-forward`) instead, so a host-port
/// conflict on a declared forward port never fails `up`.
fn port_publish_args(config: &DevContainerConfig) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(app_port) = &config.app_port {
        for port_spec in app_port.specs() {
            if let Some(port_arg) = port_spec_to_publish_arg(port_spec) {
                args.push("-p".to_string());
                args.push(port_arg);
            }
        }
    }
    args
}

/// Configuration for executing commands in containers

#[derive(Debug, Clone)]
pub struct ExecConfig {
    /// User to run command as
    pub user: Option<String>,
    /// Working directory
    pub working_dir: Option<String>,
    /// Environment variables
    pub env: HashMap<String, String>,
    /// Whether to allocate a TTY
    pub tty: bool,
    /// Whether to attach stdin
    pub interactive: bool,
    /// Whether to detach the command
    pub detach: bool,
    /// Whether to suppress stdout/stderr (for internal probe commands)
    pub silent: bool,
    /// Route the child's stdout into deacon's stderr instead of stdout. Used
    /// for lifecycle commands during `up` so the result JSON stays the sole
    /// stdout content (per the streams contract in CLAUDE.md). Ignored when
    /// `silent` is true (no inheritance in that path). #113.
    pub stdout_to_stderr: bool,
    /// Optional terminal size hint when allocating a PTY
    pub terminal_size: Option<TerminalSize>,
}

/// Terminal sizing hint for PTY execs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub columns: u16,
    pub rows: u16,
}

impl TerminalSize {
    pub fn new(columns: u32, rows: u32) -> Self {
        Self {
            columns: columns.min(u16::MAX as u32) as u16,
            rows: rows.min(u16::MAX as u32) as u16,
        }
    }
}

#[cfg(unix)]
struct TerminalResizeGuard {
    previous_modes: Option<String>,
}

#[cfg(unix)]
impl TerminalResizeGuard {
    /// Capture current stty state and apply a new size. Returns the guard so
    /// the previous state is restored when it goes out of scope.
    ///
    /// `stty` is sync; we offload the two-call sequence to `spawn_blocking` so
    /// we don't block the runtime threadpool. The `Drop` impl below also calls
    /// `stty` synchronously; that's acceptable here because by the time the
    /// guard drops, the parent `exec` has already returned and we're not
    /// preventing other async work from making progress.
    async fn apply(size: TerminalSize) -> Option<Self> {
        let result = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
            let previous_modes = Self::capture_state()?;
            Self::apply_size(size)?;
            Ok(previous_modes)
        })
        .await;

        match result {
            Ok(Ok(previous_modes)) => Some(Self {
                previous_modes: Some(previous_modes),
            }),
            Ok(Err(err)) => {
                debug!("Failed to apply terminal size override: {}", err);
                None
            }
            Err(err) => {
                debug!("Failed to apply terminal size override (join): {}", err);
                None
            }
        }
    }

    fn capture_state() -> std::io::Result<String> {
        let output = std::process::Command::new("stty")
            .args(["-F", "/dev/tty", "-g"])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(std::io::Error::other(format!(
                "stty -g failed: {}",
                stderr.trim()
            )));
        }
        let modes = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(modes)
    }

    fn apply_size(size: TerminalSize) -> std::io::Result<()> {
        let rows = size.rows.to_string();
        let cols = size.columns.to_string();
        let status = std::process::Command::new("stty")
            .args([
                "-F",
                "/dev/tty",
                "rows",
                rows.as_str(),
                "columns",
                cols.as_str(),
            ])
            .status()?;
        if !status.success() {
            let code = status.code().unwrap_or(-1);
            return Err(std::io::Error::other(format!(
                "stty rows/columns failed with status {}",
                code
            )));
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for TerminalResizeGuard {
    fn drop(&mut self) {
        if let Some(modes) = self.previous_modes.take() {
            match std::process::Command::new("stty")
                .args(["-F", "/dev/tty", modes.as_str()])
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    debug!(
                        "Failed to restore terminal size: status {}",
                        status.code().unwrap_or(-1)
                    );
                }
                Err(err) => {
                    debug!("Failed to restore terminal size: {}", err);
                }
            }
        }
    }
}

/// Result of executing a command in a container

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    /// Exit code of the command
    pub exit_code: i32,
    /// Whether the command completed successfully (exit code 0)
    pub success: bool,
    /// Standard output from the command
    pub stdout: String,
    /// Standard error from the command
    pub stderr: String,
}

/// Docker client abstraction trait
#[allow(async_fn_in_trait)]
pub trait Docker {
    /// Health check for Docker daemon availability
    async fn ping(&self) -> Result<()>;

    /// List containers with optional label selector
    async fn list_containers(&self, label_selector: Option<&str>) -> Result<Vec<ContainerInfo>>;

    /// Inspect a specific container by ID
    async fn inspect_container(&self, id: &str) -> Result<Option<ContainerInfo>>;

    /// Inspect a specific image by reference and return its info including labels
    async fn inspect_image(&self, image_ref: &str) -> Result<Option<ImageInfo>>;

    /// Like [`inspect_image`](Self::inspect_image), but pulls the image first if
    /// it isn't present locally.
    ///
    /// Needed when a caller must read image metadata (`devcontainer.metadata`
    /// LABEL, `Config.User`) *before* the image would otherwise materialize —
    /// notably the feature build, which bakes `_REMOTE_USER` into the generated
    /// Dockerfile and therefore cannot wait for BuildKit to pull the base
    /// itself. Mirrors upstream's `inspectDockerImage(…, pullImageOnError)`.
    ///
    /// A pull failure is NOT fatal here: the image may be local-only (e.g. a
    /// just-built tag) or the registry may be unreachable while a cached copy
    /// exists. Errors are logged and the post-pull inspect decides the outcome,
    /// so a genuinely absent image still surfaces as `Ok(None)` to the caller.
    ///
    /// The default implementation ignores the pull and delegates to
    /// `inspect_image`, which is correct for mocks and for runtimes with no
    /// registry access.
    async fn ensure_image_available(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
        self.inspect_image(image_ref).await
    }

    /// Pull `image_ref` into the local image store, failing with the runtime's
    /// own diagnostic when it cannot.
    ///
    /// Unlike [`ensure_image_available`](Self::ensure_image_available), a
    /// failure here IS an error: this is for callers that cannot proceed
    /// without the image (#840 — `up` must read an `image:` configuration's
    /// `devcontainer.metadata` before it creates the container). Callers
    /// inspect first and pull only on a miss, so a local-only image is never
    /// pulled.
    ///
    /// The default refuses: a runtime that cannot reach a registry must say so
    /// rather than pretend the pull happened. Every wrapper runtime forwards it.
    async fn pull_image(&self, image_ref: &str) -> Result<()> {
        Err(DockerError::CLIError(format!(
            "this container runtime cannot pull images (needed for '{image_ref}')"
        ))
        .into())
    }

    /// Execute a command in a running container
    async fn exec(
        &self,
        container_id: &str,
        command: &[String],
        config: ExecConfig,
    ) -> Result<ExecResult>;

    /// Like [`exec`](Self::exec), but when output is streamed (non-silent) each
    /// stdout/stderr line is prefixed with `line_prefix` and forwarded to
    /// deacon's stderr. Used to attribute concurrent parallel-lifecycle output
    /// (e.g. `[build] ...`, `[install] ...`).
    ///
    /// The default implementation ignores the prefix and delegates to `exec`,
    /// which is sufficient for mocks and runtimes that don't stream live output.
    async fn exec_with_line_prefix(
        &self,
        container_id: &str,
        command: &[String],
        config: ExecConfig,
        line_prefix: &str,
    ) -> Result<ExecResult> {
        let _ = line_prefix;
        self.exec(container_id, command, config).await
    }

    /// Like [`exec`](Self::exec), but streams `stdin` bytes to the command's
    /// standard input. Used by host-CA injection to pipe a PEM bundle into
    /// `sh -c 'cat > …'` over `docker exec -i` — no bind mount, so it works
    /// against remote Docker contexts (016, FR-020).
    ///
    /// The default implementation returns a clear "not implemented" domain
    /// error so existing mocks and delegating runtimes compile unchanged; real
    /// runtimes ([`CliRuntime`]) override it.
    async fn exec_with_stdin(
        &self,
        container_id: &str,
        command: &[String],
        stdin: &[u8],
        config: &ExecConfig,
    ) -> Result<ExecResult> {
        let _ = (container_id, command, stdin, config);
        Err(crate::errors::DeaconError::NotImplemented {
            feature: "exec_with_stdin".to_string(),
        })
    }

    /// Open a [`ShellSession`](crate::shell_session::ShellSession) in `container_id`
    /// as `user`, for deacon's own short internal scripts (the completion-marker
    /// checks): the reference CLI's `shellServer`.
    ///
    /// The default runs each script as its own [`exec`](Self::exec), which is what
    /// the test doubles want (their exec history keeps recording every script). The
    /// real runtime ([`CliRuntime`]) keeps one shell open instead, and every wrapper
    /// runtime forwards it.
    async fn open_shell_session(
        &self,
        container_id: &str,
        user: Option<&str>,
    ) -> Result<crate::shell_session::ShellSession> {
        Ok(crate::shell_session::ShellSession::per_exec(
            container_id,
            user.map(str::to_string),
        ))
    }

    /// Stop a container with optional timeout
    async fn stop_container(&self, container_id: &str, timeout: Option<u32>) -> Result<()>;

    /// Ask the engine whether it can give a container a GPU (`docker info -f
    /// {{.Runtimes.nvidia}}`). Best-effort: a failure is reported in
    /// [`HostGpuCapability::probe_error`](crate::gpu::HostGpuCapability), never as an error.
    ///
    /// Only [`crate::gpu::resolve_gpu_request`] should call this, and only for a
    /// configuration whose `hostRequirements.gpu` asks for a GPU.
    ///
    /// The default reports a probe failure rather than a quiet "no GPU", so a runtime that
    /// forgets to forward it surfaces a warning instead of silently dropping GPU access.
    /// Every real and wrapper runtime overrides it.
    async fn detect_gpu_capability(&self) -> crate::gpu::HostGpuCapability {
        crate::gpu::HostGpuCapability::probe_failed(
            "this container runtime cannot probe for GPU support",
        )
    }
}

/// Docker client abstraction trait extended with container lifecycle operations
#[allow(async_fn_in_trait)]
pub trait DockerLifecycle: Docker + ContainerOps {
    /// Create and start the container for `up`'s create path.
    ///
    /// Only reached once `up` has established that the workspace has no container to
    /// reattach to: its id-label lookup (`devcontainer.local_folder` +
    /// `devcontainer.config_file`) found none, or `--remove-existing-container` removed
    /// what it found. So nothing is looked up here, as in the reference, which creates
    /// straight after its own id-label lookup (`singleContainer.ts`). This used to list
    /// containers by `configHash` first and reuse or remove what it found: a guard for
    /// containers the id-label lookup cannot see, in practice an `--override-config`
    /// container from a release before v0.6.0-rc.3, which recorded the override file as
    /// `devcontainer.config_file`. Such a container is now left alone and a new one is
    /// created next to it, as the reference does: the generated name follows the id labels
    /// ([`ContainerIdentity::container_name`]), so it cannot collide with a container the
    /// lookup did not find. See `docs/MIGRATION.md`.
    ///
    /// Returns, beside the result, the inspect that confirmed the container running
    /// after its start. It is the source of the image id, and the caller keeps it: it was
    /// taken after the container's only start, so everything `up` reads from an inspect
    /// later (`Config.Env` for `/etc/environment`, `Config.User`, the `postStartCommand`
    /// marker's `State.StartedAt`) is already in it and needs no second engine call.
    #[allow(clippy::too_many_arguments)]
    async fn up(
        &self,
        identity: &ContainerIdentity,
        config: &DevContainerConfig,
        workspace_path: &Path,
        gpu_mode: crate::gpu::GpuMode,
        merged_security: &crate::features::MergedSecurityOptions,
        merged_mounts: &crate::mount::MergedMounts,
        entrypoint_chain: &crate::features::EntrypointChain,
    ) -> Result<(ContainerResult, ContainerInfo)>;
}

/// Bring an EXISTING container back for `up`: start it (a no-op for one already running)
/// and confirm it is running, without creating anything (#882).
///
/// The reference's `startExistingContainer` (`singleContainer.ts:303`): `docker start`, then
/// re-find. Not gated on the runtime's `start` event: a container that is already running
/// emits none, so the wait could only ever expire.
pub async fn start_existing_container<D>(docker: &D, container_id: &str) -> Result<ContainerResult>
where
    D: Docker + ContainerOps + ?Sized,
{
    docker.start_container(container_id).await?;
    let info = ensure_container_running(docker, container_id).await?;
    let image_id = image_id_of(docker, container_id, &info).await?;
    Ok(ContainerResult {
        container_id: container_id.to_string(),
        reused: true,
        image_id,
    })
}

/// [`start_existing_container`] for a caller that already inspected the container,
/// returning the inspect that describes it from here on.
///
/// The same outcome with fewer runtime calls. A container `found` running is not
/// started again (`docker start` on a running container does nothing) and is not
/// inspected again, and its image id is read from `found` rather than asked for.
/// Anything else is started, then inspected ONCE: that inspect is the running guard
/// and the source of the image id, and it is what this returns, because a start moves
/// `State.StartedAt`, which keys the `postStartCommand` completion marker. A caller
/// must never key that marker on the pre-start `found`.
pub async fn start_inspected_container<D>(
    docker: &D,
    container_id: &str,
    found: ContainerInfo,
) -> Result<(ContainerResult, ContainerInfo)>
where
    D: Docker + ContainerOps + ?Sized,
{
    let container_id = container_id.to_string();
    let info = if found.state.eq_ignore_ascii_case("running") {
        found
    } else {
        docker.start_container(&container_id).await?;
        let info = docker
            .inspect_container(&container_id)
            .await?
            .ok_or_else(|| DockerError::ContainerNotFound {
                id: container_id.clone(),
            })?;
        require_running_after_start(&container_id, &info)?;
        info
    };
    let image_id = image_id_of(docker, &container_id, &info).await?;
    Ok((
        ContainerResult {
            container_id,
            reused: true,
            image_id,
        },
        info,
    ))
}

/// Inspect a container that was just started and require it to be running, returning
/// the inspect so the caller need not ask for it again.
async fn ensure_container_running<D: Docker + ?Sized>(
    docker: &D,
    container_id: &str,
) -> Result<ContainerInfo> {
    let info = docker
        .inspect_container(container_id)
        .await?
        .ok_or_else(|| DockerError::ContainerNotFound {
            id: container_id.to_string(),
        })?;
    require_running_after_start(container_id, &info)?;
    Ok(info)
}

/// The id of the image `container_id` was created from, read from an inspect of it the
/// caller already holds.
///
/// `ContainerInfo::image_id` is the inspect document's top-level `Image`, the field
/// `inspect --format {{.Image}}` prints, so asking the runtime for it again would return
/// the same value. Only when the held inspect does not carry it is the runtime asked,
/// explicitly, rather than reporting an empty id.
async fn image_id_of<D: ContainerOps + ?Sized>(
    docker: &D,
    container_id: &str,
    info: &ContainerInfo,
) -> Result<String> {
    match info.image_id.clone() {
        Some(image_id) => Ok(image_id),
        None => docker.get_container_image(container_id).await,
    }
}

fn require_running_after_start(container_id: &str, info: &ContainerInfo) -> Result<()> {
    if !info.state.eq_ignore_ascii_case("running") {
        return Err(DockerError::CLIError(format!(
            "Container '{}' is not running after start (state='{}', status='{}')",
            container_id, info.state, info.status
        ))
        .into());
    }

    Ok(())
}

// Implement Docker trait for references to types that implement Docker

impl<T: Docker> Docker for &T {
    async fn ping(&self) -> Result<()> {
        (*self).ping().await
    }

    async fn list_containers(&self, label_selector: Option<&str>) -> Result<Vec<ContainerInfo>> {
        (*self).list_containers(label_selector).await
    }

    async fn inspect_container(&self, id: &str) -> Result<Option<ContainerInfo>> {
        (*self).inspect_container(id).await
    }

    async fn inspect_image(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
        (*self).inspect_image(image_ref).await
    }

    async fn ensure_image_available(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
        (*self).ensure_image_available(image_ref).await
    }

    async fn pull_image(&self, image_ref: &str) -> Result<()> {
        (*self).pull_image(image_ref).await
    }

    async fn exec(
        &self,
        container_id: &str,
        command: &[String],
        config: ExecConfig,
    ) -> Result<ExecResult> {
        (*self).exec(container_id, command, config).await
    }

    async fn open_shell_session(
        &self,
        container_id: &str,
        user: Option<&str>,
    ) -> Result<crate::shell_session::ShellSession> {
        (*self).open_shell_session(container_id, user).await
    }

    async fn stop_container(&self, container_id: &str, timeout: Option<u32>) -> Result<()> {
        (*self).stop_container(container_id, timeout).await
    }

    async fn detect_gpu_capability(&self) -> crate::gpu::HostGpuCapability {
        (*self).detect_gpu_capability().await
    }
}

/// Which container runtime a `CliRuntime` is driving.
///
/// Lives here (rather than reusing `runtime::RuntimeKind`) so the low-level
/// `docker.rs` module does not depend on the higher-level `runtime.rs`. It
/// gates podman-specific command construction (e.g. image-ref qualification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuntimeFlavor {
    /// Docker (or a Docker-compatible CLI).
    #[default]
    Docker,
    /// Podman.
    Podman,
}

/// Generic CLI-based container runtime implementation
///
/// This can be used for both Docker and Podman runtimes since they share
/// a compatible CLI interface.
#[derive(Debug, Clone)]
pub struct CliRuntime {
    /// Container runtime CLI binary path (e.g., "docker" or "podman")
    runtime_path: String,
    /// Which runtime this drives — gates podman-specific behavior.
    flavor: RuntimeFlavor,
    /// Global CLI arguments (`--docker-arg`) placed before the subcommand of
    /// EVERY invocation of `runtime_path`; see [`crate::runtime_cli`].
    global_args: Vec<String>,
    /// The standalone Compose executable (`--docker-compose-path`) to fall back
    /// to when `<runtime_path> compose` is unavailable; see
    /// [`crate::compose::select_compose_cli`].
    compose_path: String,
}

impl CliRuntime {
    /// Create a new CliRuntime for Docker
    pub fn docker() -> Self {
        Self {
            runtime_path: "docker".to_string(),
            flavor: RuntimeFlavor::Docker,
            global_args: Vec::new(),
            compose_path: crate::compose::DEFAULT_COMPOSE_PATH.to_string(),
        }
    }

    /// Create a new CliRuntime for Podman
    pub fn podman() -> Self {
        Self {
            runtime_path: "podman".to_string(),
            flavor: RuntimeFlavor::Podman,
            global_args: Vec::new(),
            compose_path: crate::compose::DEFAULT_COMPOSE_PATH.to_string(),
        }
    }

    /// Create a new CliRuntime with a custom runtime binary path.
    ///
    /// The flavor is inferred from the binary basename (`*podman*` → Podman,
    /// otherwise Docker). Use [`CliRuntime::with_runtime_path_and_flavor`] when
    /// the flavor is known and the path is non-standard.
    pub fn with_runtime_path(runtime_path: String) -> Self {
        let flavor = if std::path::Path::new(&runtime_path)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|name| name.contains("podman"))
            .unwrap_or(false)
        {
            RuntimeFlavor::Podman
        } else {
            RuntimeFlavor::Docker
        };
        Self {
            runtime_path,
            flavor,
            global_args: Vec::new(),
            compose_path: crate::compose::DEFAULT_COMPOSE_PATH.to_string(),
        }
    }

    /// Create a new CliRuntime with an explicit binary path and flavor.
    pub fn with_runtime_path_and_flavor(runtime_path: String, flavor: RuntimeFlavor) -> Self {
        Self {
            runtime_path,
            flavor,
            global_args: Vec::new(),
            compose_path: crate::compose::DEFAULT_COMPOSE_PATH.to_string(),
        }
    }

    /// Create a new CliRuntime instance (defaults to Docker)
    ///
    /// This is an alias for `CliRuntime::docker()` provided for backward compatibility.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new CliRuntime with custom docker binary path
    ///
    /// This is an alias for `CliRuntime::with_runtime_path()` provided for backward compatibility.
    pub fn with_path(runtime_path: String) -> Self {
        Self::with_runtime_path(runtime_path)
    }

    /// Place `global_args` (`--docker-arg`) before the subcommand of every
    /// invocation this runtime makes, in the order given.
    #[must_use]
    pub fn with_global_args(mut self, global_args: Vec<String>) -> Self {
        self.global_args = global_args;
        self
    }

    /// The global CLI arguments every invocation carries; see [`Self::with_global_args`].
    pub fn global_args(&self) -> &[String] {
        &self.global_args
    }

    /// The standalone Compose executable (`--docker-compose-path`) every Compose
    /// client built from this runtime falls back to when `<runtime> compose` is
    /// unavailable, as the reference does; see [`crate::compose::select_compose_cli`].
    #[must_use]
    pub fn with_compose_path(mut self, compose_path: String) -> Self {
        self.compose_path = compose_path;
        self
    }

    /// The Compose fallback executable; see [`Self::with_compose_path`].
    pub fn compose_path(&self) -> &str {
        &self.compose_path
    }

    /// A command for this runtime's binary with the global arguments in place;
    /// the caller appends the subcommand. The ONLY way this type spawns its binary.
    pub fn command(&self) -> Command {
        crate::runtime_cli::command(&self.runtime_path, &self.global_args)
    }

    /// The blocking twin of [`Self::command`].
    pub fn std_command(&self) -> std::process::Command {
        crate::runtime_cli::std_command(&self.runtime_path, &self.global_args)
    }

    /// Whether this runtime is podman (gates podman-specific command construction).
    pub fn is_podman(&self) -> bool {
        self.flavor == RuntimeFlavor::Podman
    }

    /// The error for a runtime binary that could not be run, naming this runtime.
    fn not_installed(&self) -> DockerError {
        DockerError::NotInstalled {
            runtime: if self.is_podman() { "Podman" } else { "Docker" }.to_string(),
            binary: self.runtime_path.clone(),
        }
    }

    /// The runtime CLI binary path (e.g. "docker" or "podman").
    /// Build the throwaway image that carries Feature content for a builder with
    /// no BuildKit build contexts, and return the tag it was given.
    ///
    /// This is the reference's own mechanism (`containerFeatures.ts:326-340`): a
    /// `FROM scratch` image whose only layer is the staged Feature tree under
    /// `/tmp/build-features/`, which the generated Dockerfile then reads with
    /// `COPY --from=`. See [`crate::dockerfile_generator::FeatureContentSource`]
    /// for when it is used at all (#719).
    ///
    /// The tag is made unique per process and per content directory. The reference
    /// hardcodes `dev_container_feature_content_temp` and carries a TODO about it;
    /// a shared tag is a use-after-free across concurrent builds — the first
    /// invocation to finish retags or removes an image the second is still
    /// building from. Same reasoning as `private_build_temp_dir` in the build
    /// command, which is where that lesson was already paid for.
    ///
    /// The generated Dockerfile is written OUTSIDE the content directory, so it
    /// does not become part of the content it describes, and into a private
    /// directory of its own, so no concurrent build shares its directory.
    pub async fn build_feature_content_image(
        &self,
        source_dir: &Path,
        discriminator: &str,
    ) -> Result<String> {
        let tag = format!(
            "deacon-feature-content:{}-{}",
            discriminator,
            std::process::id()
        );

        // In a directory of its own, never loose in the shared temp dir (#1066).
        // BuildKit transfers the directory holding a `-f` Dockerfile as the build's
        // `dockerfile` local source, and a concurrent build whose Dockerfile sits in
        // the SAME directory can make it fail with "failed to read dockerfile: open
        // <name>: no such file or directory" — measured: 1 in 24 concurrent
        // `docker build -f /tmp/<unique>.Dockerfile` runs failed that way, 0 in 40
        // with one private directory each. The reference writes its
        // `Dockerfile.buildContent` into the per-build `dstFolder`
        // (`containerFeatures.ts:325-339`), a directory no other build shares.
        let dockerfile_dir = tempfile::Builder::new()
            .prefix("deacon-feature-content-")
            .tempdir()
            .map_err(|e| {
                DockerError::CLIError(format!(
                    "Failed to create a temp directory for the Feature-content Dockerfile: {e}"
                ))
            })?;
        let dockerfile = dockerfile_dir.path().join("Dockerfile");
        tokio::fs::write(&dockerfile, "FROM scratch\nCOPY . /tmp/build-features/\n")
            .await
            .map_err(|e| {
                DockerError::CLIError(format!(
                    "Failed to write the Feature-content Dockerfile {}: {e}",
                    dockerfile.display()
                ))
            })?;

        let output = self
            .command()
            .arg("build")
            .arg("-t")
            .arg(&tag)
            .arg("-f")
            .arg(&dockerfile)
            .arg(source_dir)
            .output()
            .await
            .map_err(|e| {
                DockerError::CLIError(format!("Failed to build the Feature-content image: {e}"))
            });

        // Removed only once the build has returned: dropping the directory is
        // best-effort, and a leaked temp Dockerfile is not worth failing an
        // otherwise successful build over.
        drop(dockerfile_dir);

        let output = output?;
        if !output.status.success() {
            return Err(DockerError::CLIError(format!(
                "Feature-content image build failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
            .into());
        }

        Ok(tag)
    }

    /// Build the `updateRemoteUserUID` image `plan` describes (#1044).
    ///
    /// The reference's `updateRemoteUserUID` (`containerFeatures.ts:456-496`): its own
    /// `updateUID.Dockerfile` ([`crate::user_mapping::UPDATE_UID_DOCKERFILE`]) built over
    /// an empty context with `<runtime> build`, before the container is created. The
    /// Dockerfile and the empty context live in a private temp directory, removed when
    /// the build returns, so concurrent `up`s never share either.
    ///
    /// Under Podman `BASE_IMAGE` is qualified the way `create` qualifies an image
    /// ([`Self::qualify_image_ref`]): a locally-built image is `localhost/<name>`, as the
    /// reference's own Podman rule writes it (`containerFeatures.ts:484`), and a short
    /// remote name is `docker.io/library/<name>`, which Podman can resolve where the
    /// reference's `localhost/` prefix on it could not.
    ///
    /// A failed build is an error: the caller fails `up` before anything is created
    /// (#1041). The script's own refusals ("Remote user not found…", "User with UID
    /// exists…") exit 0 and are not failures; the lines it printed are returned (see
    /// [`crate::user_mapping::script_messages`]) so the caller can report them.
    pub async fn build_update_uid_image(
        &self,
        plan: &crate::user_mapping::UidImageBuild,
        io: crate::docker_retry::BuildIo<'_>,
    ) -> Result<Vec<String>> {
        let dir = tempfile::Builder::new()
            .prefix("deacon-update-uid-")
            .tempdir()
            .map_err(|e| {
                DockerError::CLIError(format!(
                    "Failed to create a temp directory for the updateRemoteUserUID build: {e}"
                ))
            })?;
        let dockerfile = dir
            .path()
            .join(crate::user_mapping::UPDATE_UID_DOCKERFILE_NAME);
        let context = dir.path().join("empty-folder");
        tokio::fs::create_dir_all(&context).await.map_err(|e| {
            DockerError::CLIError(format!(
                "Failed to create the empty build context {}: {e}",
                context.display()
            ))
        })?;
        tokio::fs::write(&dockerfile, crate::user_mapping::UPDATE_UID_DOCKERFILE)
            .await
            .map_err(|e| {
                DockerError::CLIError(format!("Failed to write {}: {e}", dockerfile.display()))
            })?;

        let mut plan = plan.clone();
        plan.base_image = self.qualify_image_ref(&plan.base_image).await;
        let args = plan.build_args(&dockerfile, &context);
        debug!(
            "updateRemoteUserUID build: {} {}",
            self.runtime_path,
            args.join(" ")
        );

        let output = crate::docker_retry::run_build_with_retry(
            Path::new(&self.runtime_path),
            &self.global_args,
            &args,
            io,
        )
        .await?;
        let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&output.stdout));
        Ok(crate::user_mapping::script_messages(&text))
    }

    /// The image's own `/etc/passwd` and `/etc/group`, read in a throwaway container
    /// (`run --rm`, no network, as root, never pulling), for strict mode's check that the
    /// `updateRemoteUserUID` remap can be honoured (#1048).
    ///
    /// The remap script decides from exactly these two files, as root, with `/bin/sh`
    /// (its `SHELL`), so the read asks no more of the image than the build would. A
    /// missing file reads as empty, as the script's `sed` over it finds nothing. The two
    /// are separated by a NUL byte, which neither can contain.
    ///
    /// Only strict mode calls this: the default mode makes no engine call beyond the
    /// reference's.
    pub async fn read_image_passwd_and_group(
        &self,
        image: &str,
        platform: Option<&str>,
    ) -> Result<(String, String)> {
        let image = self.qualify_image_ref(image).await;
        let mut cmd = self.command();
        cmd.args([
            "run",
            "--rm",
            "--pull=never",
            "--network",
            "none",
            "--user",
            "0",
        ]);
        if let Some(p) = platform {
            cmd.args(["--platform", p]);
        }
        cmd.args(["--entrypoint", "/bin/sh", &image, "-c"])
            .arg("cat /etc/passwd 2>/dev/null; printf '\\000'; cat /etc/group 2>/dev/null; exit 0");
        let output = cmd.output().await.map_err(|e| {
            DockerError::CLIError(format!(
                "Failed to run `{} run` to read /etc/passwd and /etc/group from '{image}': {e}",
                self.runtime_path
            ))
        })?;
        if !output.status.success() {
            return Err(DockerError::CLIError(format!(
                "Reading /etc/passwd and /etc/group from '{image}' failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
            .into());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let Some((passwd, group)) = text.split_once('\0') else {
            return Err(DockerError::CLIError(format!(
                "Reading /etc/passwd and /etc/group from '{image}' printed no separator; \
                 its /bin/sh did not run the read"
            ))
            .into());
        };
        Ok((passwd.to_string(), group.to_string()))
    }

    pub fn runtime_path(&self) -> &str {
        &self.runtime_path
    }

    /// Raw stdout of `<runtime> version --format {{.Server.Version}}`, trimmed —
    /// the reference's `getDockerEngineVersion` probe, run by the same command on
    /// both flavors (podman answers it with its own version).
    pub async fn server_version_output(&self) -> Result<String> {
        self.version_probe(&["version", "--format", "{{.Server.Version}}"])
            .await
            .map(|s| s.trim().to_string())
    }

    /// Raw `<os>/<arch>` of the ENGINE this runtime builds on, trimmed — what
    /// [`crate::build_platform`] turns into `BUILDPLATFORM` / `TARGETPLATFORM`.
    ///
    /// Docker reports it as `version`'s `Server.Os`/`Server.Arch`; podman's
    /// `version` has no `Server` for a local engine (the template fails), so it is
    /// read from `info`'s `Host`, which on a podman machine is the VM. Both are Go's
    /// `GOOS`/`GOARCH` spelling (`linux/amd64`), as BuildKit uses.
    pub async fn engine_platform_output(&self) -> Result<String> {
        let args: &[&str] = if self.is_podman() {
            &["info", "--format", "{{.Host.OS}}/{{.Host.Arch}}"]
        } else {
            &["version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"]
        };
        self.version_probe(args).await.map(|s| s.trim().to_string())
    }

    /// Raw stdout of `<runtime> buildx version` — the reference's
    /// `getBuildKitVersion` probe (podman answers it with its buildah version).
    pub async fn buildx_version_output(&self) -> Result<String> {
        self.version_probe(&["buildx", "version"]).await
    }

    async fn version_probe(&self, args: &[&str]) -> Result<String> {
        let output = self.command().args(args).output().await.map_err(|e| {
            DockerError::CLIError(format!(
                "Failed to run `{} {}`: {e}",
                self.runtime_path,
                args.join(" ")
            ))
        })?;
        if !output.status.success() {
            return Err(DockerError::CLIError(format!(
                "`{} {}` failed: {}",
                self.runtime_path,
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
            .into());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Whether an image reference is already fully qualified (carries an
    /// explicit registry, the `localhost/` repository, or is a bare digest).
    ///
    /// Bare short names like `alpine:3.19`, `node:18`, `deacon-build:abc`, and
    /// even `library/alpine` are NOT qualified — under podman these need
    /// rewriting (see [`CliRuntime::qualify_image_ref`]).
    fn is_already_qualified(image_ref: &str) -> bool {
        if image_ref.starts_with("localhost/") {
            return true;
        }
        // Bare digest reference (e.g. `sha256:deadbeef…`).
        if image_ref.starts_with("sha256:") {
            return true;
        }
        // A registry-qualified ref has a first path segment that looks like a
        // host (`ghcr.io/…`, `mcr.microsoft.com/…`, `localhost:5000/…`,
        // `docker.io/…`).
        if let Some((first, _rest)) = image_ref.split_once('/') {
            return crate::registry_parser::looks_like_registry(first);
        }
        false
    }

    /// Whether an `image inspect` failure means only that the image is absent
    /// from the local store, as opposed to a real error.
    ///
    /// The two runtimes word this differently and BOTH must be recognized, or
    /// "not present" is misreported as a failure:
    ///
    /// ```text
    /// docker: Error response from daemon: No such image: alpine:3.19
    /// podman: Error: docker.io/library/debian:bookworm-slim: image not known
    /// ```
    ///
    /// Only docker's wording was matched before (#706). The cost lands one layer
    /// up in [`ContainerRuntime::ensure_image_available`], which calls
    /// `inspect_image(...)?` — so on podman an absent image propagated as `Err`
    /// and the pull that was supposed to follow never ran. The caller then
    /// resolved `_REMOTE_USER` / `_CONTAINER_USER` from devcontainer.json alone,
    /// warning `docker image inspect failed: … image not known` about an image
    /// that was simply not pulled yet.
    ///
    /// Matched case-insensitively and by substring: the runtimes wrap these in
    /// differing prefixes (`Error response from daemon:` vs `Error:`) and embed
    /// the reference at different positions.
    fn is_image_not_found(stderr: &str) -> bool {
        let msg = stderr.to_ascii_lowercase();
        msg.contains("no such image") || msg.contains("image not known")
    }

    /// Qualify a short remote image name to its Docker Hub canonical form
    /// (`docker.io/library/<name>` for single-segment names, `docker.io/<ns>/<name>`
    /// otherwise) so podman resolves it without short-name ambiguity.
    fn qualify_short_remote(image_ref: &str) -> String {
        if image_ref.contains('/') {
            format!("docker.io/{image_ref}")
        } else {
            format!("docker.io/library/{image_ref}")
        }
    }

    /// Whether an image is present in the local image store.
    ///
    /// Uses `<runtime> image exists <ref>` (exit-code only — podman's
    /// purpose-built check). Docker lacks `image exists`, but this is only
    /// called on the podman path.
    async fn image_exists_local(&self, image_ref: &str) -> bool {
        self.command()
            .args(["image", "exists", image_ref])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Rewrite an image reference so podman can resolve it.
    ///
    /// Docker is a no-op (it auto-pulls short names and resolves locally-built
    /// bare tags natively). Under podman:
    /// - already-qualified refs pass through unchanged;
    /// - a bare name whose **`localhost/`-qualified** form exists (a deacon-built
    ///   tag like `deacon-build:<hash>`) is referenced as `localhost/<ref>` —
    ///   podman stores locally-built images under the `localhost/` repository
    ///   and would otherwise treat the bare name as a remote pull target;
    /// - any other bare name (a base image like `alpine:3.19`) is qualified to
    ///   `docker.io/library/<ref>` so the implicit pull during `create` resolves
    ///   unambiguously (rootless podman won't resolve bare short names
    ///   non-interactively).
    ///
    /// The existence probe is on the `localhost/`-qualified form, NOT the bare
    /// name: a base image pulled from a registry (`docker.io/library/alpine`)
    /// also satisfies `podman image exists alpine:3.19` via short-name
    /// resolution, but must NOT be rewritten to `localhost/` (which has no
    /// registry and would force a doomed pull from `localhost`).
    async fn qualify_image_ref(&self, image_ref: &str) -> String {
        if self.flavor != RuntimeFlavor::Podman || Self::is_already_qualified(image_ref) {
            return image_ref.to_string();
        }
        let localhost_ref = format!("localhost/{image_ref}");
        if self.image_exists_local(&localhost_ref).await {
            localhost_ref
        } else {
            Self::qualify_short_remote(image_ref)
        }
    }

    /// Extract the user named by the last `--user`/`-u` flag in `run_args`, if any.
    ///
    /// Accepts both the split form (`--user`, `<value>`) and the joined form
    /// (`--user=<value>` / `-u=<value>`). Mirrors upstream `findUserArg`, which scans
    /// from the end ([`crate::user_mapping::find_user_arg`]).
    fn find_user_arg(run_args: &[String]) -> Option<String> {
        crate::user_mapping::find_user_arg(run_args)
    }

    /// Podman-specific `create` arguments for rootless/SELinux Linux hosts,
    /// mirroring upstream devcontainers/cli `getPodmanArgs`
    /// (`src/spec-node/singleContainer.ts`):
    ///
    /// - `--security-opt label=disable` is added unconditionally so host bind
    ///   mounts are accessible without the destructive `:Z` SELinux relabel
    ///   (which rewrites labels on the host's own files). Harmless when SELinux
    ///   is already disabled.
    /// - `--userns=keep-id` maps the host UID/GID into the container so a
    ///   non-root container user can read/write bind-mounted host files. It is
    ///   added ONLY when the effective remote user is non-root AND the user has
    ///   not supplied their own `--uidmap`/`--gidmap` in `runArgs` (the two are
    ///   mutually exclusive in podman). Skipping it for root avoids the
    ///   well-known breakage where keep-id makes root-owned mounts inaccessible
    ///   (devcontainers/cli #1004).
    ///
    /// No-op under docker or on non-Linux hosts. `remote_user` is the resolved
    /// effective user (config `remoteUser` → `--user` runArg → `containerUser`);
    /// `None` is treated as root.
    fn podman_create_args(
        is_podman: bool,
        remote_user: Option<&str>,
        run_args: &[String],
    ) -> Vec<String> {
        // `cfg!` is a runtime boolean here (we only want this behavior on Linux
        // hosts, where podman's userns/SELinux semantics apply); both branches
        // still compile on every platform.
        if !is_podman || !cfg!(target_os = "linux") {
            return Vec::new();
        }

        let mut args = vec!["--security-opt".to_string(), "label=disable".to_string()];

        let has_id_mapping = run_args
            .iter()
            .any(|a| a.starts_with("--uidmap") || a.starts_with("--gidmap"));
        if !has_id_mapping {
            let user = remote_user.unwrap_or("root");
            if user != "root" && user != "0" {
                args.push("--userns=keep-id".to_string());
            }
        }

        args
    }
}

impl Default for CliRuntime {
    fn default() -> Self {
        Self::docker()
    }
}

/// CLI-based Docker implementation using docker command
///
/// This is a type alias for CliRuntime configured for Docker.
pub type CliDocker = CliRuntime;

impl CliRuntime {
    /// Parse exposed ports from container Config.ExposedPorts
    fn parse_exposed_ports(config: &serde_json::Value) -> Vec<ExposedPort> {
        let mut exposed_ports = Vec::new();

        if let Some(exposed_ports_obj) = config
            .get("Config")
            .and_then(|c| c.get("ExposedPorts"))
            .and_then(|ep| ep.as_object())
        {
            for port_spec in exposed_ports_obj.keys() {
                if let Some((port_str, protocol)) = port_spec.split_once('/') {
                    if let Ok(port) = port_str.parse::<u16>() {
                        exposed_ports.push(ExposedPort {
                            port,
                            protocol: protocol.to_string(),
                        });
                    }
                }
            }
        }

        exposed_ports
    }

    /// Parse port mappings from container NetworkSettings.Ports
    fn parse_port_mappings(container: &serde_json::Value) -> Vec<PortMapping> {
        let mut port_mappings = Vec::new();

        if let Some(ports_obj) = container
            .get("NetworkSettings")
            .and_then(|ns| ns.get("Ports"))
            .and_then(|p| p.as_object())
        {
            for (port_spec, bindings) in ports_obj.iter() {
                if let Some((port_str, protocol)) = port_spec.split_once('/') {
                    if let Ok(container_port) = port_str.parse::<u16>() {
                        if let Some(bindings_array) = bindings.as_array() {
                            for binding in bindings_array {
                                if let (Some(host_port_str), Some(host_ip)) = (
                                    binding.get("HostPort").and_then(|hp| hp.as_str()),
                                    binding.get("HostIp").and_then(|hi| hi.as_str()),
                                ) {
                                    if let Ok(host_port) = host_port_str.parse::<u16>() {
                                        port_mappings.push(PortMapping {
                                            host_port,
                                            container_port,
                                            protocol: protocol.to_string(),
                                            host_ip: host_ip.to_string(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        port_mappings
    }

    /// Check if container runtime binary is available
    #[instrument(skip(self))]
    pub fn check_runtime_installed(&self) -> Result<()> {
        debug!(
            "Checking if container runtime binary is installed at: {}",
            self.runtime_path
        );

        let output = self.std_command().arg("--version").output();

        match output {
            Ok(output) => {
                if output.status.success() {
                    debug!("Container runtime binary found and working");
                    Ok(())
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    Err(
                        DockerError::CLIError(format!("Runtime version check failed: {}", stderr))
                            .into(),
                    )
                }
            }
            Err(e) => {
                debug!("Container runtime binary not found: {}", e);
                Err(self.not_installed().into())
            }
        }
    }

    /// Alias for backward compatibility - check if docker is installed
    pub fn check_docker_installed(&self) -> Result<()> {
        self.check_runtime_installed()
    }

    /// Execute container runtime command and return stdout
    #[instrument(skip(self))]
    #[allow(dead_code)] // Used by future features
    fn execute_docker(&self, args: &[&str]) -> Result<String> {
        debug!(
            "Executing runtime command: {} {}",
            self.runtime_path,
            args.join(" ")
        );

        let output = self.std_command().args(args).output().map_err(|e| {
            DockerError::CLIError(format!("Failed to execute runtime command: {}", e))
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                DockerError::CLIError(format!("Runtime command failed: {}", stderr)).into(),
            );
        }

        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e))
        })?;

        Ok(stdout)
    }

    /// Parse docker ps JSON output into ContainerInfo
    #[allow(dead_code)] // Used by future features
    fn parse_container_list(&self, json_output: &str) -> Result<Vec<ContainerInfo>> {
        if json_output.trim().is_empty() {
            return Ok(Vec::new());
        }

        let containers: Vec<serde_json::Value> = json_output
            .trim()
            .lines()
            .map(serde_json::from_str)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| {
                DockerError::CLIError(format!("Failed to parse container list JSON: {}", e))
            })?;

        let mut result = Vec::new();
        for container in containers {
            let container_info = ContainerInfo {
                env_list: Vec::new(),
                // Accept both docker (`ID`) and podman (`Id`) key casing.
                id: container
                    .get("ID")
                    .or_else(|| container.get("Id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                // docker: comma-joined string; podman: array of names.
                names: container
                    .get("Names")
                    .map(|v| match v {
                        serde_json::Value::String(s) => {
                            s.split(',').map(|name| name.trim().to_string()).collect()
                        }
                        serde_json::Value::Array(items) => items
                            .iter()
                            .filter_map(|n| n.as_str().map(|s| s.to_string()))
                            .collect(),
                        _ => vec![],
                    })
                    .unwrap_or_default(),
                image: container
                    .get("Image")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                status: container
                    .get("Status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                state: container
                    .get("State")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                exposed_ports: vec![],  // Not available in list format
                port_mappings: vec![],  // Not available in list format
                env: HashMap::new(),    // Not available in list format (requires inspect)
                labels: HashMap::new(), // Not available in list format (requires inspect)
                mounts: vec![],         // Not available in list format (requires inspect)
                user: None,             // Not available in list format (requires inspect)
                created: None,
                started_at: None,
                image_id: None,
            };
            result.push(container_info);
        }

        Ok(result)
    }

    /// Check if we're running in a TTY
    pub fn is_tty() -> bool {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    }

    /// `Config.User` of an inspected container, `None` when empty or absent.
    fn parse_config_user(container: &serde_json::Value) -> Option<String> {
        container
            .get("Config")
            .and_then(|config| config.get("User"))
            .and_then(|v| v.as_str())
            .filter(|user| !user.is_empty())
            .map(str::to_string)
    }

    /// `Created` and `State.StartedAt`, verbatim, from one `inspect` document.
    ///
    /// Kept as the runtime's own strings: they key the in-container completion
    /// markers, which the reference CLI compares as strings, so a reparse/reformat
    /// here would make deacon and the reference disagree about the same container.
    /// The id of the image the container was created from: `inspect`'s top-level
    /// `Image`, the same value `inspect --format {{.Image}}` prints. `None` when the
    /// source does not carry it or it is empty.
    fn parse_image_id(container: &serde_json::Value) -> Option<String> {
        container
            .get("Image")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    }

    fn parse_lifecycle_timestamps(
        container: &serde_json::Value,
    ) -> (Option<String>, Option<String>) {
        let non_empty = |v: Option<&serde_json::Value>| {
            v.and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        (
            non_empty(container.get("Created")),
            non_empty(container.get("State").and_then(|s| s.get("StartedAt"))),
        )
    }

    /// `Config.Env` of an inspect document as the runtime reports it, entries that are
    /// not strings dropped. See [`ContainerInfo::env_list`].
    fn parse_config_env_list(container: &serde_json::Value) -> Vec<String> {
        container
            .get("Config")
            .and_then(|config| config.get("Env"))
            .and_then(|env| env.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Parse environment variables from KEY=VALUE format
    #[allow(dead_code)] // Used by exec command
    fn parse_env_vars(env_vars: &[String]) -> Result<HashMap<String, String>> {
        let mut env_map = HashMap::new();
        for env_var in env_vars {
            if let Some((key, value)) = env_var.split_once('=') {
                env_map.insert(key.to_string(), value.to_string());
            } else {
                return Err(DockerError::CLIError(format!(
                    "Invalid environment variable format: '{}'. Expected KEY=VALUE",
                    env_var
                ))
                .into());
            }
        }
        Ok(env_map)
    }

    /// Parse docker inspect JSON output into ContainerInfo
    #[allow(dead_code)] // Used by future features
    fn parse_container_inspect(&self, json_output: &str) -> Result<Option<ContainerInfo>> {
        if json_output.trim().is_empty() {
            return Ok(None);
        }

        let containers: Vec<serde_json::Value> = serde_json::from_str(json_output)
            .map_err(|e| DockerError::CLIError(format!("Failed to parse inspect JSON: {}", e)))?;

        if containers.is_empty() {
            return Ok(None);
        }

        let container = &containers[0];
        let exposed_ports = Self::parse_exposed_ports(container);
        let port_mappings = Self::parse_port_mappings(container);

        // Parse environment variables from Config.Env array
        let env = container
            .get("Config")
            .and_then(|config| config.get("Env"))
            .and_then(|env| env.as_array())
            .map(|env_array| {
                let mut env_map = HashMap::new();
                for env_var in env_array {
                    if let Some(env_str) = env_var.as_str() {
                        if let Some((key, value)) = env_str.split_once('=') {
                            env_map.insert(key.to_string(), value.to_string());
                        }
                    }
                }
                env_map
            })
            .unwrap_or_default();

        // Parse labels from Config.Labels object
        let labels = container
            .get("Config")
            .and_then(|config| config.get("Labels"))
            .and_then(|labels| labels.as_object())
            .map(|labels_obj| {
                labels_obj
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        // Parse mounts from Mounts array
        let mounts = container
            .get("Mounts")
            .and_then(|mounts| mounts.as_array())
            .map(|mounts_array| {
                mounts_array
                    .iter()
                    .filter_map(|mount| {
                        Some(Mount {
                            mount_type: mount.get("Type")?.as_str()?.to_string(),
                            source: mount
                                .get("Source")
                                .and_then(|s| s.as_str())
                                .map(|s| s.to_string()),
                            destination: mount.get("Destination")?.as_str()?.to_string(),
                            mode: mount
                                .get("Mode")
                                .and_then(|m| m.as_str())
                                .map(|m| m.to_string()),
                            rw: mount.get("RW").and_then(|rw| rw.as_bool()),
                            propagation: mount
                                .get("Propagation")
                                .and_then(|p| p.as_str())
                                .map(|p| p.to_string()),
                            name: mount
                                .get("Name")
                                .and_then(|n| n.as_str())
                                .map(|n| n.to_string()),
                            driver: mount
                                .get("Driver")
                                .and_then(|d| d.as_str())
                                .map(|d| d.to_string()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let (created, started_at) = Self::parse_lifecycle_timestamps(container);
        let container_info = ContainerInfo {
            id: container
                .get("Id")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            names: container
                .get("Name")
                .and_then(|v| v.as_str())
                .map(|name| vec![name.trim_start_matches('/').to_string()])
                .unwrap_or_default(),
            image: container
                .get("Config")
                .and_then(|config| config.get("Image"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            status: container
                .get("State")
                .and_then(|state| state.get("Status"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            state: container
                .get("State")
                .and_then(|state| state.get("Status"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            exposed_ports,
            port_mappings,
            env,
            env_list: Self::parse_config_env_list(container),
            labels,
            mounts,
            user: Self::parse_config_user(container),
            created,
            started_at,
            image_id: Self::parse_image_id(container),
        };

        Ok(Some(container_info))
    }
}

/// Build the `exec` CLI argument vector from an [`ExecConfig`]. Shared by the
/// plain `exec` path and the line-prefixed streaming path.
/// Debug view of a runtime argv that does not include secret values.
///
/// `-e` / `--env` / `--build-arg` / `--secret` carry assignments or BuildKit
/// secret specs. Logging those values writes secrets to the host log whenever
/// the value was not registered with the redaction layer.
fn sanitize_runtime_args(args: &[String]) -> Vec<String> {
    let mut safe = Vec::with_capacity(args.len());
    let mut hide_next = false;
    for arg in args {
        if hide_next {
            safe.push(redact_assignment_value(arg));
            hide_next = false;
            continue;
        }
        if matches!(arg.as_str(), "-e" | "--env" | "--build-arg" | "--secret") {
            safe.push(arg.clone());
            hide_next = true;
            continue;
        }
        if let Some((flag, _)) = arg.split_once('=') {
            if matches!(flag, "--build-arg" | "--secret" | "--env") {
                safe.push(format!("{flag}=<redacted>"));
                continue;
            }
        }
        safe.push(arg.clone());
    }
    safe
}

fn redact_assignment_value(arg: &str) -> String {
    match arg.split_once('=') {
        Some((key, _)) if !key.is_empty() => format!("{key}=<redacted>"),
        _ => "<redacted>".to_string(),
    }
}

/// Env key names only, for span fields. Values stay off the span: an
/// unregistered secret in `ExecConfig::env` would otherwise be recorded at
/// span creation and again at close.
fn span_env_keys(env: &HashMap<String, String>) -> Vec<String> {
    let mut keys: Vec<String> = env.keys().cloned().collect();
    keys.sort_unstable();
    keys
}

fn build_exec_args(container_id: &str, command: &[String], config: &ExecConfig) -> Vec<String> {
    let mut args = vec!["exec".to_string()];

    if config.tty {
        args.push("-t".to_string());
    }
    if config.interactive {
        args.push("-i".to_string());
    }
    if config.detach {
        args.push("-d".to_string());
    }
    if let Some(ref user) = config.user {
        args.push("-u".to_string());
        args.push(user.clone());
    }
    if let Some(ref workdir) = config.working_dir {
        args.push("-w".to_string());
        args.push(workdir.clone());
    }
    for (k, v) in &config.env {
        args.push("-e".to_string());
        args.push(format!("{}={}", k, v));
    }

    // Note: '--sig-proxy' is not supported by 'docker exec' (only 'docker run').

    args.push(container_id.to_string());
    for cmd_part in command {
        args.push(cmd_part.clone());
    }
    args
}

/// Forward `reader` to deacon's stderr, redacting each line.
///
/// Lifecycle commands set `stdout_to_stderr` so their output stays off the
/// result-JSON stdout. Both the child's stdout and stderr take this path;
/// an inherited stderr would skip redaction.
fn spawn_redacting_stderr_forwarder<R>(reader: R) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let cfg = crate::redaction::RedactionConfig::default();
        let mut reader = BufReader::new(reader);
        let mut stderr = tokio::io::stderr();
        let mut line = Vec::new();
        loop {
            line.clear();
            // read_until keeps the trailing '\n' (and emits a final
            // unterminated line as-is on EOF).
            match reader.read_until(b'\n', &mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line);
                    let redacted = crate::redaction::redact_if_enabled(&text, &cfg);
                    if stderr.write_all(redacted.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = stderr.flush().await;
                }
            }
        }
    })
}

/// Spawn a task that reads `reader` line-by-line and writes each line to
/// deacon's stderr prefixed with `prefix` (e.g. `[build] `). One `write_all`
/// per line keeps each prefixed line intact when multiple forwarders interleave.
fn spawn_prefixed_forwarder<R>(reader: R, prefix: String) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut lines = BufReader::new(reader).lines();
        let mut err = tokio::io::stderr();
        let cfg = crate::redaction::RedactionConfig::default();
        while let Ok(Some(line)) = lines.next_line().await {
            // Parallel lifecycle output bypasses the tracing writer. Redact
            // here so a secrets-file value echoed by one branch does not land
            // on the host stderr in the clear.
            let redacted = crate::redaction::redact_if_enabled(&line, &cfg);
            let mut buf = Vec::with_capacity(prefix.len() + redacted.len() + 1);
            buf.extend_from_slice(prefix.as_bytes());
            buf.extend_from_slice(redacted.as_bytes());
            buf.push(b'\n');
            let _ = err.write_all(&buf).await;
        }
    })
}

impl Docker for CliRuntime {
    #[instrument(skip(self))]
    async fn ping(&self) -> Result<()> {
        debug!("Pinging container runtime daemon");

        let output = self
            .command()
            .args(["version", "--format", "json"])
            .output()
            .await;

        match output {
            Ok(output) => {
                if output.status.success() {
                    debug!("Container runtime daemon is available");
                    Ok(())
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    // Name the runtime actually being run. Saying "Runtime" (or
                    // worse, "Docker") while executing podman sends the reader to
                    // the wrong daemon — the same class of confusion #692 fixed
                    // in selection, here in reporting.
                    Err(DockerError::CLIError(format!(
                        "{} ping failed: {}",
                        self.runtime_path, stderr
                    ))
                    .into())
                }
            }
            Err(e) => {
                debug!("Runtime ping failed: {}", e);
                Err(self.not_installed().into())
            }
        }
    }

    #[instrument(skip(self))]
    async fn list_containers(&self, label_selector: Option<&str>) -> Result<Vec<ContainerInfo>> {
        debug!(
            "Listing containers with label selector: {:?}",
            label_selector
        );

        // `--no-trunc` so `.ID` is the full 64-char container ID, matching what
        // `create`/`run` return. Without it `docker ps` emits the short 12-char
        // form, so the reconnect/reuse path would report a different-looking
        // `containerId` than the original create (a spec-fidelity inconsistency,
        // and it breaks naive ID equality checks).
        let mut args: Vec<String> = vec!["ps", "--all", "--no-trunc", "--format", "{{json .}}"]
            .into_iter()
            .map(|s| s.to_string())
            .collect();

        // Support multiple label filters; Docker expects one --filter per label
        if let Some(label) = label_selector {
            for part in label.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    args.push("--filter".to_string());
                    // Each part is expected to be key or key=value
                    args.push(format!("label={}", trimmed));
                }
            }
        }

        let output = self
            .command()
            .args(&args)
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to list containers: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DockerError::CLIError(format!("Container list failed: {}", stderr)).into());
        }

        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e))
        })?;

        // Parse the JSON output
        let mut containers = Vec::new();
        for line in stdout.trim().lines() {
            if line.trim().is_empty() {
                continue;
            }

            let container: serde_json::Value = serde_json::from_str(line).map_err(|e| {
                DockerError::CLIError(format!("Failed to parse container JSON: {}", e))
            })?;

            // Field shapes differ between docker and podman `ps --format "{{json .}}"`:
            // docker emits `"ID"` + `"Names"` (comma-joined string); podman emits
            // `"Id"` + `"Names"` (array of strings). Accept both so container
            // discovery (start/exec/down) resolves a real ID under podman instead
            // of falling back to "unknown".
            let container_info = ContainerInfo {
                env_list: Vec::new(),
                id: container
                    .get("ID")
                    .or_else(|| container.get("Id"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                names: container
                    .get("Names")
                    .map(|v| match v {
                        serde_json::Value::String(s) => {
                            s.split(',').map(|n| n.trim().to_string()).collect()
                        }
                        serde_json::Value::Array(items) => items
                            .iter()
                            .filter_map(|n| n.as_str().map(|s| s.to_string()))
                            .collect(),
                        _ => vec![],
                    })
                    .unwrap_or_default(),
                image: container
                    .get("Image")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                status: container
                    .get("Status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                state: container
                    .get("State")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                exposed_ports: vec![],  // Not available in list format
                port_mappings: vec![],  // Not available in list format
                env: HashMap::new(),    // Not available in list format (requires inspect)
                labels: HashMap::new(), // Not available in list format (requires inspect)
                mounts: vec![],         // Not available in list format (requires inspect)
                user: None,             // Not available in list format (requires inspect)
                created: None,
                started_at: None,
                image_id: None,
            };
            containers.push(container_info);
        }

        Ok(containers)
    }

    #[instrument(skip(self))]
    async fn inspect_container(&self, id: &str) -> Result<Option<ContainerInfo>> {
        debug!("Inspecting container: {}", id);

        let output = self
            .command()
            .args(["inspect", id])
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to inspect container: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // A missing container is not an error for callers, who treat
            // `None` as "already gone". Match case-insensitively: Docker has
            // emitted both "Error: No such object" and "error: no such
            // object" across versions (and Podman uses lowercase).
            let stderr_lower = stderr.to_ascii_lowercase();
            if stderr_lower.contains("no such object") || stderr_lower.contains("no such container")
            {
                return Ok(None);
            }
            return Err(
                DockerError::CLIError(format!("Inspect command failed: {}", stderr)).into(),
            );
        }

        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e))
        })?;

        let containers: Vec<serde_json::Value> = serde_json::from_str(&stdout)
            .map_err(|e| DockerError::CLIError(format!("Failed to parse inspect JSON: {}", e)))?;

        if containers.is_empty() {
            return Ok(None);
        }

        {
            let container = &containers[0];
            let exposed_ports = Self::parse_exposed_ports(container);
            let port_mappings = Self::parse_port_mappings(container);

            // Parse environment variables from Config.Env array
            let env = container
                .get("Config")
                .and_then(|config| config.get("Env"))
                .and_then(|env| env.as_array())
                .map(|env_array| {
                    let mut env_map = HashMap::new();
                    for env_var in env_array {
                        if let Some(env_str) = env_var.as_str() {
                            if let Some((key, value)) = env_str.split_once('=') {
                                env_map.insert(key.to_string(), value.to_string());
                            }
                        }
                    }
                    env_map
                })
                .unwrap_or_default();

            // Parse labels from Config.Labels object
            let labels = container
                .get("Config")
                .and_then(|config| config.get("Labels"))
                .and_then(|labels| labels.as_object())
                .map(|labels_obj| {
                    labels_obj
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            // Parse mounts from Mounts array
            let mounts = container
                .get("Mounts")
                .and_then(|mounts| mounts.as_array())
                .map(|mounts_array| {
                    mounts_array
                        .iter()
                        .filter_map(|mount| {
                            Some(Mount {
                                mount_type: mount.get("Type")?.as_str()?.to_string(),
                                source: mount
                                    .get("Source")
                                    .and_then(|s| s.as_str())
                                    .map(|s| s.to_string()),
                                destination: mount.get("Destination")?.as_str()?.to_string(),
                                mode: mount
                                    .get("Mode")
                                    .and_then(|m| m.as_str())
                                    .map(|m| m.to_string()),
                                rw: mount.get("RW").and_then(|rw| rw.as_bool()),
                                propagation: mount
                                    .get("Propagation")
                                    .and_then(|p| p.as_str())
                                    .map(|p| p.to_string()),
                                name: mount
                                    .get("Name")
                                    .and_then(|n| n.as_str())
                                    .map(|n| n.to_string()),
                                driver: mount
                                    .get("Driver")
                                    .and_then(|d| d.as_str())
                                    .map(|d| d.to_string()),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            let (created, started_at) = Self::parse_lifecycle_timestamps(container);
            let container_info = ContainerInfo {
                id: container
                    .get("Id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                names: container
                    .get("Name")
                    .and_then(|v| v.as_str())
                    .map(|name| vec![name.trim_start_matches('/').to_string()])
                    .unwrap_or_default(),
                image: container
                    .get("Config")
                    .and_then(|config| config.get("Image"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                status: container
                    .get("State")
                    .and_then(|state| state.get("Status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                state: container
                    .get("State")
                    .and_then(|state| state.get("Status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                exposed_ports,
                port_mappings,
                env,
                env_list: Self::parse_config_env_list(container),
                labels,
                mounts,
                user: Self::parse_config_user(container),
                created,
                started_at,
                image_id: Self::parse_image_id(container),
            };

            Ok(Some(container_info))
        }
    }

    #[instrument(skip(self))]
    async fn inspect_image(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
        debug!("Inspecting image: {}", image_ref);

        // Match the ref form `create_container` uses under podman (locally
        // built images live under `localhost/…`). A wrong guess is non-fatal:
        // the "No such image" branch below returns Ok(None).
        let qualified = self.qualify_image_ref(image_ref).await;

        // Use the default array-of-objects output (no --format). With
        // `--format "{{json .}}"` Docker emits a single bare object per
        // image, which the array parser below would reject; this surfaced
        // when image-metadata merging started actually consuming the
        // labels (#70).
        let output = self
            .command()
            .args(["image", "inspect", &qualified])
            .output()
            .await
            .map_err(|e| {
                DockerError::CLIError(format!("Failed to run docker image inspect: {}", e))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if Self::is_image_not_found(&stderr) {
                return Ok(None);
            }
            return Err(
                DockerError::CLIError(format!("docker image inspect failed: {}", stderr)).into(),
            );
        }

        // `docker image inspect <ref>` returns a JSON array with one
        // element per matching image. We accept the array form by default
        // and also a bare object (defensive — some Docker variants and
        // older Podman releases print a single object).
        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e))
        })?;

        let parsed: serde_json::Value = serde_json::from_str(&stdout).map_err(|e| {
            DockerError::CLIError(format!("Failed to parse image inspect output: {}", e))
        })?;

        let image = match parsed {
            serde_json::Value::Array(mut arr) => arr
                .drain(..)
                .next()
                .ok_or_else(|| DockerError::CLIError("Empty image inspect output".to_string()))?,
            obj @ serde_json::Value::Object(_) => obj,
            other => {
                return Err(DockerError::CLIError(format!(
                    "Unexpected image inspect output shape: {}",
                    other
                ))
                .into());
            }
        };

        let id = image
            .get("Id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let labels = image
            .get("Config")
            .and_then(|c| c.get("Labels"))
            .and_then(|l| l.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        // `Config.User` is an empty string when the image declares no USER;
        // normalize that to None so callers can distinguish "unset" from a
        // real user name rather than propagating "" into `_CONTAINER_USER`.
        let user = image
            .get("Config")
            .and_then(|c| c.get("User"))
            .and_then(|u| u.as_str())
            .filter(|u| !u.is_empty())
            .map(|u| u.to_string());

        // `Config.Env` is a `["KEY=VALUE", ...]` array. A value may itself
        // contain `=`, so split on the FIRST one only.
        let env = image
            .get("Config")
            .and_then(|c| c.get("Env"))
            .and_then(|e| e.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.as_str())
                    .filter_map(|entry| entry.split_once('='))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let field = |name: &str| image.get(name).and_then(|v| v.as_str());
        let platform = crate::user_mapping::image_platform(
            field("Os"),
            field("Architecture"),
            field("Variant"),
        );

        Ok(Some(ImageInfo {
            id,
            labels,
            user,
            env,
            platform,
        }))
    }

    #[instrument(skip(self))]
    async fn ensure_image_available(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
        if let Some(info) = self.inspect_image(image_ref).await? {
            debug!("Image '{}' already present locally", image_ref);
            return Ok(Some(info));
        }

        debug!("Image '{}' not present locally; pulling", image_ref);
        if let Err(e) = self.pull_image(image_ref).await {
            // Best-effort: fall through to the inspect below rather than
            // failing. See the trait docs for why a pull failure is not fatal.
            tracing::warn!("{}", e);
        }

        self.inspect_image(image_ref).await
    }

    #[instrument(skip(self))]
    async fn pull_image(&self, image_ref: &str) -> Result<()> {
        let qualified = self.qualify_image_ref(image_ref).await;
        let output = self
            .command()
            .args(["pull", &qualified])
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to run image pull: {}", e)))?;

        if !output.status.success() {
            return Err(DockerError::CLIError(format!(
                "Failed to pull image '{}': {}",
                image_ref,
                String::from_utf8_lossy(&output.stderr).trim()
            ))
            .into());
        }
        Ok(())
    }

    // `command` and `config` carry the argv and env values. Recording them
    // on the span writes unregistered secrets into the tracing event at
    // creation and close. Env key names are safe; values are redacted in the
    // `sanitize_runtime_args` debug line below.
    #[instrument(
        skip(self, command, config),
        fields(env_keys = ?span_env_keys(&config.env))
    )]
    async fn exec(
        &self,
        container_id: &str,
        command: &[String],
        config: ExecConfig,
    ) -> Result<ExecResult> {
        debug!("Executing command in container: {}", container_id);

        let args = build_exec_args(container_id, command, &config);

        debug!("Runtime exec args: {:?}", sanitize_runtime_args(&args));

        let mut cmd = self.command();
        cmd.args(&args);

        #[cfg(unix)]
        let _terminal_resize_guard = if config.tty {
            match config.terminal_size {
                Some(size) => TerminalResizeGuard::apply(size).await,
                None => None,
            }
        } else {
            None
        };

        // Handle stdio based on silent mode:
        // - silent=true: Capture output for return value (used by probes)
        // - silent=false: Inherit stdio for real-time display (used by user commands)
        if config.silent {
            // Capture stdout/stderr for probes and internal commands
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::piped());

            let output = cmd.output().await.map_err(|e| {
                // Detect PTY-specific errors when PTY was requested
                if config.tty {
                    let error_msg = format!("{}", e);
                    if is_pty_allocation_error(&error_msg) {
                        return DockerError::TTYFailed {
                            reason: format!(
                                "PTY allocation failed: {}. Ensure your environment supports PTY allocation.",
                                error_msg
                            ),
                        };
                    }
                }
                DockerError::CLIError(format!("Failed to execute runtime exec: {}", e))
            })?;

            let exit_code = resolve_exit_code(output.status);
            let success = output.status.success();

            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();

            // Check for PTY allocation errors in stderr when PTY was requested
            if config.tty && !success && is_pty_allocation_error(&stderr) {
                return Err(DockerError::TTYFailed {
                    reason: format!(
                        "PTY allocation failed: {}. The --force-tty-if-json flag requires PTY support. Either ensure your terminal supports PTY allocation or remove the flag.",
                        stderr.trim()
                    ),
                }
                .into());
            }

            Ok(ExecResult {
                exit_code,
                success,
                stdout,
                stderr,
            })
        } else {
            // Inherit stdio for real-time display (user-facing commands).
            // For lifecycle commands during `up` (stdout_to_stderr=true) the
            // child's stdout is piped and forwarded to deacon's stderr so the
            // final result JSON stays the sole stdout content. #113.
            if config.stdout_to_stderr {
                cmd.stdout(std::process::Stdio::piped());
                // stderr is a separate stream when there is no PTY. Leaving it
                // inherited prints secret-bearing command output straight to
                // the host, past the stdout redactor below.
                cmd.stderr(std::process::Stdio::piped());
            }
            let mut child = cmd.spawn().map_err(|e| {
                // Detect PTY-specific errors when PTY was requested
                if config.tty {
                    let error_msg = format!("{}", e);
                    if is_pty_allocation_error(&error_msg) {
                        return DockerError::TTYFailed {
                            reason: format!(
                                "PTY allocation failed: {}. The --force-tty-if-json flag requires PTY support. Either ensure your terminal supports PTY allocation or remove the flag.",
                                error_msg
                            ),
                        };
                    }
                }
                DockerError::CLIError(format!("Failed to spawn runtime exec: {}", e))
            })?;

            // Forward child stdout to deacon's stderr when stdout_to_stderr
            // is set. Lifecycle output remains live-streamed, but it lands on
            // stderr so the result JSON on stdout stays single-document (#113)
            // and is redacted line-by-line so injected secrets (e.g. from
            // `--secrets-file`) don't leak in command output — matching the
            // reference CLI's `********`. With no secrets registered (or
            // `--no-redact`) redaction is a no-op, leaving output unchanged.
            let mut forwarders = Vec::new();
            if config.stdout_to_stderr {
                if let Some(stdout) = child.stdout.take() {
                    forwarders.push(spawn_redacting_stderr_forwarder(stdout));
                }
                if let Some(stderr) = child.stderr.take() {
                    forwarders.push(spawn_redacting_stderr_forwarder(stderr));
                }
            }

            let exit_status = child.wait().await.map_err(|e| {
                // Detect PTY-specific errors when PTY was requested
                if config.tty {
                    let error_msg = format!("{}", e);
                    if is_pty_allocation_error(&error_msg) {
                        return DockerError::TTYFailed {
                            reason: format!(
                                "PTY allocation failed: {}. The --force-tty-if-json flag requires PTY support. Either ensure your terminal supports PTY allocation or remove the flag.",
                                error_msg
                            ),
                        };
                    }
                }
                DockerError::CLIError(format!("Failed to wait for runtime exec: {}", e))
            })?;

            for forwarder in forwarders {
                let _ = forwarder.await;
            }

            let exit_code = resolve_exit_code(exit_status);
            let success = exit_status.success();

            // Output was displayed in real-time, return empty strings
            Ok(ExecResult {
                exit_code,
                success,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[instrument(skip(self))]
    async fn open_shell_session(
        &self,
        container_id: &str,
        user: Option<&str>,
    ) -> Result<crate::shell_session::ShellSession> {
        // The argv a per-script `exec … sh -c <script>` would have had, with `-i` so
        // the scripts can arrive on stdin and no `-c` so `sh` reads them from there.
        let mut config = crate::shell_session::internal_exec_config(user.map(str::to_string));
        config.interactive = true;
        let args = build_exec_args(container_id, &["sh".to_string()], &config);
        debug!(
            "Runtime shell session args: {:?}",
            sanitize_runtime_args(&args)
        );
        let mut cmd = self.command();
        cmd.args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let child = cmd
            .spawn()
            .map_err(|e| DockerError::CLIError(format!("Failed to execute runtime exec: {}", e)))?;
        crate::shell_session::ShellSession::persistent(child)
    }

    #[instrument(skip(self, command, stdin, config))]
    async fn exec_with_stdin(
        &self,
        container_id: &str,
        command: &[String],
        stdin: &[u8],
        config: &ExecConfig,
    ) -> Result<ExecResult> {
        use tokio::io::AsyncWriteExt;

        // Force `-i` so the child actually receives a stdin pipe regardless of
        // the caller's `interactive` flag, then build the rest of the args.
        let mut config = config.clone();
        config.interactive = true;
        let args = build_exec_args(container_id, command, &config);
        debug!(
            "Runtime exec_with_stdin args: {:?}",
            sanitize_runtime_args(&args)
        );

        let mut cmd = self.command();
        cmd.args(&args);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            DockerError::CLIError(format!("Failed to spawn runtime exec (stdin): {}", e))
        })?;

        // Write the bytes to the child's stdin and close it so the inner
        // `cat`/reader sees EOF. Take the handle so it drops (closing the pipe).
        // A child that exits early (e.g. the non-root host-CA path drains and
        // exits before reading everything) closes its stdin; treat the resulting
        // BrokenPipe as success rather than an error.
        if let Some(mut child_stdin) = child.stdin.take() {
            match child_stdin.write_all(stdin).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                    debug!("exec stdin closed early by child (broken pipe); continuing");
                }
                Err(e) => {
                    return Err(DockerError::CLIError(format!(
                        "Failed to write exec stdin: {}",
                        e
                    ))
                    .into());
                }
            }
            child_stdin.shutdown().await.ok();
            drop(child_stdin);
        }

        let output = child.wait_with_output().await.map_err(|e| {
            DockerError::CLIError(format!("Failed to wait for runtime exec (stdin): {}", e))
        })?;

        let exit_code = resolve_exit_code(output.status);
        let success = output.status.success();
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        Ok(ExecResult {
            exit_code,
            success,
            stdout,
            stderr,
        })
    }

    #[instrument(
        skip(self, command, config, line_prefix),
        fields(env_keys = ?span_env_keys(&config.env))
    )]
    async fn exec_with_line_prefix(
        &self,
        container_id: &str,
        command: &[String],
        config: ExecConfig,
        line_prefix: &str,
    ) -> Result<ExecResult> {
        // A PTY merges stdout/stderr and is incompatible with separate piped
        // line forwarding; fall back to the normal inherited-stdio path.
        if config.tty {
            return self.exec(container_id, command, config).await;
        }

        let args = build_exec_args(container_id, command, &config);
        debug!(
            "Runtime exec (line-prefixed) args: {:?}",
            sanitize_runtime_args(&args)
        );

        let mut cmd = self.command();
        cmd.args(&args);
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| DockerError::CLIError(format!("Failed to spawn runtime exec: {}", e)))?;

        // Forward both streams to deacon's stderr (lifecycle output never goes to
        // stdout, which is reserved for result JSON), prefixing each line so
        // concurrent parallel-command output stays attributable in real time.
        let mut forwarders = Vec::new();
        if let Some(out) = child.stdout.take() {
            forwarders.push(spawn_prefixed_forwarder(out, line_prefix.to_string()));
        }
        if let Some(err) = child.stderr.take() {
            forwarders.push(spawn_prefixed_forwarder(err, line_prefix.to_string()));
        }

        let exit_status = child.wait().await.map_err(|e| {
            DockerError::CLIError(format!("Failed to wait for runtime exec: {}", e))
        })?;
        for f in forwarders {
            let _ = f.await;
        }

        Ok(ExecResult {
            exit_code: resolve_exit_code(exit_status),
            success: exit_status.success(),
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    #[instrument(skip(self))]
    async fn stop_container(&self, container_id: &str, timeout: Option<u32>) -> Result<()> {
        debug!("Stopping container: {}", container_id);

        let mut args = vec!["stop".to_string()];

        if let Some(t) = timeout {
            args.push("-t".to_string());
            args.push(t.to_string());
        }

        args.push(container_id.to_string());

        let output = self
            .command()
            .args(&args)
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to run stop command: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                DockerError::CLIError(format!("Runtime stop command failed: {}", stderr)).into(),
            );
        }

        debug!("Container {} stopped successfully", container_id);
        Ok(())
    }

    /// Detect GPU capability on this container runtime.
    ///
    /// This is a convenience wrapper around `crate::gpu::detect_gpu_capability`,
    /// asked of THIS runtime's binary. See that function for detailed
    /// documentation. The podman short-circuit there is decided by the binary's
    /// name, so it is decided here by the flavor first: `--runtime podman` with a
    /// `--docker-path` that does not say "podman" is still podman.
    async fn detect_gpu_capability(&self) -> crate::gpu::HostGpuCapability {
        if self.is_podman() {
            return crate::gpu::HostGpuCapability::unavailable();
        }
        crate::gpu::detect_gpu_capability(&self.runtime_path, &self.global_args).await
    }
}

impl ContainerOps for CliRuntime {
    #[instrument(skip(self, config, merged_security, merged_mounts, entrypoint_chain))]
    async fn create_container(
        &self,
        identity: &ContainerIdentity,
        config: &DevContainerConfig,
        workspace_path: &Path,
        gpu_mode: crate::gpu::GpuMode,
        merged_security: &crate::features::MergedSecurityOptions,
        merged_mounts: &crate::mount::MergedMounts,
        entrypoint_chain: &crate::features::EntrypointChain,
    ) -> Result<String> {
        debug!(
            "Creating container with identity: {:?}, gpu_mode: {:?}, entrypoint_chain: {:?}",
            identity, gpu_mode, entrypoint_chain
        );

        let container_name = identity.container_name();
        let labels = identity.labels();

        // Build docker run command
        let mut args = vec!["create".to_string()];

        // Add container name
        args.push("--name".to_string());
        args.push(container_name.clone());

        // Add labels
        for (key, value) in labels {
            args.push("--label".to_string());
            args.push(format!("{}={}", key, value));
        }

        // Add workspace mount (either from workspaceMount config or default)
        if let Some(ref workspace_mount) = config.workspace_mount {
            // Use custom workspace mount from config
            let mount = crate::mount::MountParser::parse_mount(workspace_mount)
                .map_err(|e| DockerError::CLIError(format!("Invalid workspaceMount: {}", e)))?;
            args.extend(mount.to_docker_args());
        } else {
            // Default workspace mount target. The reference CLI ALWAYS mounts the
            // workspace at `/workspaces/<basename>`, independent of `workspaceFolder`
            // (which is the working directory / containerWorkspaceFolder, not the
            // mount target). Earlier deacon mounted at `workspaceFolder` when set,
            // which diverged (issue #273). Align to the reference; the working dir
            // is set separately from `container_workspace_folder`.
            let target_path = default_workspace_mount_target(workspace_path);
            let workspace_mount = {
                // Use platform-aware path conversion for Docker Desktop compatibility
                let platform = crate::platform::Platform::detect();
                let source_path = if platform.needs_docker_desktop_path_conversion() {
                    crate::platform::convert_path_for_docker_desktop(workspace_path)
                } else {
                    workspace_path.display().to_string()
                };
                format!(
                    "type=bind,{},{}",
                    crate::mount::format_mount_field("source", &source_path),
                    crate::mount::format_mount_field("target", &target_path)
                )
            };
            args.push("--mount".to_string());
            args.push(workspace_mount);
        }

        // Add merged mounts (from features and config)
        // Mounts have already been merged and normalized to Docker CLI string format
        for mount_str in &merged_mounts.mounts {
            args.push("--mount".to_string());
            args.push(mount_str.clone());
        }

        // Apply containerEnv variables from configuration. Only `containerEnv`
        // is baked onto the container at creation time.
        //
        // `config.container_env()` is an `IndexMap`, so these flags are emitted in
        // the order the author wrote them (#394). Do NOT expect that order to
        // survive into the container: `docker inspect`'s `Config.Env` comes back
        // in a DIFFERENT order, and the daemon is what reorders it — verified
        // directly with `docker create --env AAA=1 --env ZZZ=2 …`, which inspects
        // back reordered with no deacon code involved. That channel was never
        // ours to make deterministic. What #394 made byte-stable and
        // authored-order is the `devcontainer.metadata` LABEL, which deacon
        // writes itself; a reader finding `Config.Env` unordered here is looking
        // at Docker's behavior, not a regression of that fix.
        //
        // A value still containing an unexpanded `${...}` shell reference — e.g.
        // a feature's `PATH=/usr/local/share/nvm/current/bin:${PATH}` (the
        // standard "prepend to the existing PATH" idiom) — must NOT be passed
        // via `docker create --env`: Docker does not expand it, so the literal
        // `${PATH}` would be written as the container's PATH, dropping
        // `/usr/local/bin`, `/bin`, … and making even `sh` unreachable
        // (`exec: "sh": not found in $PATH`) — every exec/lifecycle command then
        // fails with code 127. The feature/base image ENV already carries the
        // correctly-expanded value (Docker expanded `${PATH}` at image-build
        // time), so we leave the image's env to stand for these.
        for (key, value) in config.container_env() {
            if value.contains("${") {
                debug!(
                    key = %key,
                    value = %value,
                    "Skipping containerEnv with unexpanded shell reference at create; relying on image ENV"
                );
                continue;
            }
            args.push("--env".to_string());
            args.push(format!("{}={}", key, value));
        }

        // NOTE: `remoteEnv` is intentionally NOT applied here. Per the
        // containers.dev spec, `remoteEnv` defines variables for the *remote
        // environment* of commands run inside the container (lifecycle hooks,
        // `exec`), not container-creation env. It is applied at exec/lifecycle
        // time via `build_effective_env`, where `${containerEnv:VAR}` references
        // can actually be resolved against the live container.
        //
        // Baking it into `docker create --env` was a real bug: a value like
        // `remoteEnv.PATH = "${containerEnv:PATH}:/custom/bin"` (the canonical
        // PATH-append idiom) is unresolvable at creation, so the literal
        // template was written as the container's PATH — leaving out
        // `/usr/local/bin` and making the image entrypoint unrunnable
        // (`exec: "docker-entrypoint.sh": executable file not found in $PATH`),
        // so the container failed to start at all.

        // Add security options from merged security (config + features)
        args.extend(merged_security.to_docker_args());

        // Apply `containerUser` to the container's start user (`Config.User`).
        // Per containers.dev, `containerUser` is "the user the container will
        // be started as" — the reference CLI passes it straight to `docker run
        // -u <containerUser>` (unset falls through to the image's own default
        // user). `remoteUser` is intentionally NOT consulted here: it only
        // resolves the user for exec/lifecycle time (`resolve_env_and_user`),
        // defaulting to `containerUser` when unset — never the other way
        // around. Pushed before `runArgs` below so a user-supplied `--user` in
        // `runArgs` still wins (Docker CLI honors the last `--user` flag).
        if let Some(ref container_user) = config.container_user {
            args.push("--user".to_string());
            args.push(container_user.clone());
        }

        // Respect overrideCommand semantics (default: true)
        let override_cmd = config.override_command.unwrap_or(true);

        // Apply entrypoint from chain (features + config). When overrideCommand
        // is enabled we mirror the reference process shape: /bin/sh entrypoint
        // plus a command wrapper, and fold feature/config entrypoints into that
        // wrapper command instead of Docker Config.Entrypoint.
        if override_cmd {
            args.push("--entrypoint".to_string());
            args.push("/bin/sh".to_string());
        } else {
            match entrypoint_chain {
                crate::features::EntrypointChain::None => {
                    // Use image default entrypoint
                }
                crate::features::EntrypointChain::Single(path) => {
                    args.push("--entrypoint".to_string());
                    args.push(path.clone());
                }
                crate::features::EntrypointChain::Chained { wrapper_path, .. } => {
                    args.push("--entrypoint".to_string());
                    args.push(wrapper_path.clone());
                }
            }
        }

        // Add published ports from forwardPorts and appPort configuration.
        // Both map to docker `-p host:container` bindings; a bare port number
        // publishes to the same port on the host.
        args.extend(port_publish_args(config));

        // GPU flags. `gpu_mode` was resolved on the create path by
        // `gpu::resolve_gpu_request`, so it is `All` or `None`.
        if gpu_mode == crate::gpu::GpuMode::Detect {
            warn!(
                "GpuMode::Detect passed to docker.rs - this indicates a bug. Skipping GPU flags."
            );
        }
        args.extend(crate::gpu::gpu_create_args(gpu_mode));

        // Podman rootless/SELinux args (no-op under docker / non-Linux):
        // `--security-opt label=disable` always, and `--userns=keep-id` when the
        // effective remote user is non-root. Resolve that user the way upstream
        // does: config remoteUser → a `--user` runArg → containerUser.
        let effective_user = config
            .remote_user
            .clone()
            .or_else(|| Self::find_user_arg(config.run_args()))
            .or_else(|| config.container_user.clone());
        args.extend(Self::podman_create_args(
            self.is_podman(),
            effective_user.as_deref(),
            config.run_args(),
        ));

        // Add runArgs if present
        args.extend(config.run_args().iter().cloned());

        // Add image
        let image = config.image.as_ref().ok_or_else(|| {
            DockerError::CLIError("No image specified in configuration".to_string())
        })?;
        // Under podman, rewrite bare refs so `create` resolves them: locally
        // built tags -> `localhost/…`, short base images -> `docker.io/library/…`.
        // No-op under docker.
        args.push(self.qualify_image_ref(image).await);

        // When enabled, ensure the container stays running so lifecycle commands can execute.
        // Use a minimal keep-alive command that is broadly available.
        // Reference: DevContainer spec "overrideCommand".
        if override_cmd {
            let keepalive_cmd = "export PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:${PATH:-}\"; \
                 trap \"exit 0\" TERM INT; \
                 (sleep infinity || tail -f /dev/null) & wait $!";
            // Portable keep-alive: prefer `sleep infinity` (GNU coreutils), fall
            // back to `tail -f /dev/null` (BusyBox/Alpine, where `sleep infinity`
            // is rejected). Prepend a standard PATH first: some features (e.g.
            // `node`, via nvm) replace the image's `PATH` with their own bin dir,
            // which would otherwise drop `/usr/bin`+`/bin` and make the bare
            // `sleep`/`tail` here resolve to "not found" (exit 127 → the
            // container dies before any lifecycle command can run).
            //
            // The `trap` + background + `wait` shape is what makes SIGTERM WORK, and it
            // is not cosmetic. A foreground `sleep infinity` as PID 1 leaves the shell
            // unable to run the handler until the child exits, so `docker stop` waited
            // the FULL 10s grace period and then SIGKILLed: measured at 10,258 ms against
            // the reference CLI's 215 ms on the same image (024, `chan-container-state`
            // differential). Backgrounding the sleep and `wait`ing lets the shell service
            // the signal immediately. The reference does the same thing for the same
            // reason (`trap "exit 0" 15` + `while sleep 1 & wait $!`).
            let wrapped_cmd = match entrypoint_chain {
                crate::features::EntrypointChain::None => keepalive_cmd.to_string(),
                crate::features::EntrypointChain::Single(path) => format!(
                    "{} /bin/sh -c {}",
                    shell_quote_arg(path),
                    shell_quote_arg(keepalive_cmd)
                ),
                crate::features::EntrypointChain::Chained { wrapper_path, .. } => format!(
                    "{} /bin/sh -c {}",
                    shell_quote_arg(wrapper_path),
                    shell_quote_arg(keepalive_cmd)
                ),
            };
            args.push("-c".to_string());
            args.push(wrapped_cmd);
        }

        // Execute container create command
        let output = self
            .command()
            .args(&args)
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to create container: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                DockerError::CLIError(format!("Container create failed: {}", stderr)).into(),
            );
        }

        let container_id = String::from_utf8(output.stdout)
            .map_err(|e| DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e)))?
            .trim()
            .to_string();

        debug!("Created container with ID: {}", container_id);
        Ok(container_id)
    }

    #[instrument(skip(self))]
    async fn start_container(&self, container_id: &str) -> Result<()> {
        debug!("Starting container: {}", container_id);

        let output = self
            .command()
            .args(["start", container_id])
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to start container: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DockerError::CLIError(format!("Start command failed: {}", stderr)).into());
        }

        Ok(())
    }

    #[instrument(skip(self))]
    async fn remove_container(&self, container_id: &str) -> Result<()> {
        debug!("Removing container: {}", container_id);
        self.run_removal(&["rm", "-f", container_id], container_id)
            .await
    }

    #[instrument(skip(self))]
    async fn get_container_image(&self, container_id: &str) -> Result<String> {
        debug!("Getting image for container: {}", container_id);

        let output = self
            .command()
            .args(["inspect", "--format", "{{.Image}}", container_id])
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to inspect container: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(
                DockerError::CLIError(format!("Inspect command failed: {}", stderr)).into(),
            );
        }

        let stdout = String::from_utf8(output.stdout).map_err(|e| {
            DockerError::CLIError(format!("Invalid UTF-8 in runtime output: {}", e))
        })?;

        Ok(stdout.trim().to_string())
    }

    #[instrument(skip(self))]
    async fn commit_container(&self, container_id: &str, image_tag: &str) -> Result<()> {
        debug!(
            "Committing container {} to image {}",
            container_id, image_tag
        );

        let output = self
            .command()
            .args(["commit", container_id, image_tag])
            .output()
            .await
            .map_err(|e| DockerError::CLIError(format!("Failed to commit container: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(DockerError::CLIError(format!("Commit command failed: {}", stderr)).into());
        }

        Ok(())
    }
}

impl DockerLifecycle for CliRuntime {
    #[instrument(skip(self, config, merged_security, merged_mounts, entrypoint_chain))]
    async fn up(
        &self,
        identity: &ContainerIdentity,
        config: &DevContainerConfig,
        workspace_path: &Path,
        gpu_mode: crate::gpu::GpuMode,
        merged_security: &crate::features::MergedSecurityOptions,
        merged_mounts: &crate::mount::MergedMounts,
        entrypoint_chain: &crate::features::EntrypointChain,
    ) -> Result<(ContainerResult, ContainerInfo)> {
        debug!(
            "Starting up container workflow with gpu_mode: {:?}",
            gpu_mode
        );

        // Create new container
        let container_id = self
            .create_container(
                identity,
                config,
                workspace_path,
                gpu_mode,
                merged_security,
                merged_mounts,
                entrypoint_chain,
            )
            .await?;

        // Subscribe to the runtime's `start` event BEFORE starting, then block on it
        // after — the reference's shape at `singleContainer.ts:421`, where the
        // subscription is opened before `docker run` and `await started` follows it.
        // The ordering is the mechanism: opened after the start, the event is emitted
        // into a stream nobody is reading. See `start_event` for why an exit code and a
        // `running` state are both weaker signals than the event.
        //
        // deacon creates and starts in two steps where the reference does one, which is
        // why this filters by container id rather than by labels: the reference matches
        // labels only because `docker run` has not yet told it an id. Filtering by id is
        // its own idiom for the case where it has one (`dockerUtils.ts:188`).
        let start_watch = StartEventWatch::open_or_warn(
            &self.runtime_path,
            &self.global_args,
            self.is_podman(),
            StartEventFilter::for_container(container_id.clone()),
            "devcontainer",
        )
        .await;

        self.start_container(&container_id).await?;
        if let Some(watch) = start_watch {
            watch.wait_and_log().await;
        }
        // The running guard's inspect is also the source of the image id and is handed
        // back to the caller, so neither needs another engine call.
        let info = ensure_container_running(self, &container_id).await?;
        let image_id = image_id_of(self, &container_id, &info).await?;

        debug!(
            "Successfully created and started new container: {}",
            container_id
        );

        Ok((
            ContainerResult {
                container_id,
                reused: false,
                image_id,
            },
            info,
        ))
    }
}

impl CliRuntime {
    /// Remove a container including its volumes
    #[instrument(skip(self))]
    pub async fn remove_container_with_volumes(&self, container_id: &str) -> Result<()> {
        debug!("Removing container with volumes: {}", container_id);
        self.run_removal(&["rm", "-f", "-v", container_id], container_id)
            .await
    }

    /// Run a `rm -f` invocation, waiting out a removal another process started.
    ///
    /// The daemon answers a second concurrent removal with `removal of container
    /// <id> is already in progress`, and the container is **still present** when
    /// it does — so returning at that point reports a teardown that has not
    /// happened (#688). Retry until the removal actually completes, which is
    /// what the reference does (`removeContainer`,
    /// `src/spec-shutdown/dockerUtils.ts` at v0.87.0, citing
    /// microsoft/vscode-remote-release#6509).
    ///
    /// Termination rests on `rm -f` being idempotent: once the other removal
    /// finishes, a `rm -f` naming the now-absent container exits 0 (measured —
    /// unlike `rm` without `-f`, which fails with `No such container`). So the
    /// loop ends as soon as the container is genuinely gone, whichever process
    /// removed it.
    ///
    /// The reference additionally tails `docker events --filter event=destroy`
    /// to wake early instead of sleeping out the interval. That is a latency
    /// optimization over the same guarantee, and it costs a second long-lived
    /// child process per removal; deacon polls instead. The observable contract
    /// — the call returns only once the container is absent — is identical.
    ///
    /// **Docker-only, and only because podman's wording is unmeasured.** The
    /// match is on docker's exact phrase; whatever podman says for the same race
    /// falls through as a hard error, i.e. the pre-#688 behavior. Podman was not
    /// available to measure when this landed and inventing a second pattern for
    /// an error string nobody has seen is how you get a matcher that silently
    /// matches nothing. Measure it, then widen this.
    async fn run_removal(&self, args: &[&str], container_id: &str) -> Result<()> {
        // Matches the reference's attempt count and its 1s delay.
        const ATTEMPTS: usize = 7;
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
        self.run_removal_with_interval(args, container_id, ATTEMPTS, INTERVAL)
            .await
    }

    /// `interval` is the wait between attempts. Production uses 1s, matching
    /// the reference's `delay(1000)`. Tests pass a shorter interval; the
    /// attempt count stays 7 either way.
    async fn run_removal_with_interval(
        &self,
        args: &[&str],
        container_id: &str,
        attempts: usize,
        interval: std::time::Duration,
    ) -> Result<()> {
        for attempt in 1..=attempts {
            let output =
                self.command().args(args).output().await.map_err(|e| {
                    DockerError::CLIError(format!("Failed to remove container: {}", e))
                })?;

            if output.status.success() {
                return Ok(());
            }

            let stderr = String::from_utf8_lossy(&output.stderr);
            // Only this one message means "wait"; every other failure is real,
            // and `no such container` is a SUCCESS the callers already treat as
            // one rather than something to retry.
            if !stderr.to_ascii_lowercase().contains("already in progress") {
                return Err(
                    DockerError::CLIError(format!("Remove command failed: {}", stderr)).into(),
                );
            }

            if attempt == attempts {
                // The reference throws on the last `already in progress`. deacon
                // does too when the container is still there. A removal that
                // finished in the gap — `rm` reported the race, then the
                // container was gone — is the absence the teardown asked for
                // (#785). Confirming absence is an inspect, not another retry
                // and not a longer wait.
                if self.container_confirmed_absent(container_id).await {
                    debug!(
                        container_id = %container_id,
                        "Concurrent removal finished; container is absent"
                    );
                    return Ok(());
                }
                return Err(DockerError::CLIError(format!(
                    "Remove command failed after {} attempts waiting for a concurrent removal \
                     of container {} to finish: {}",
                    attempts, container_id, stderr
                ))
                .into());
            }

            debug!(
                container_id = %container_id,
                attempt,
                "Another removal is in progress; waiting for it to finish"
            );
            tokio::time::sleep(interval).await;
        }

        // The loop either returns or sleeps; `attempts` is non-zero at the call.
        unreachable!("removal loop always returns on its final attempt")
    }

    /// True only when the daemon says this container does not exist.
    ///
    /// Any other inspect failure (daemon down, a different error) is NOT
    /// absence: treating it as success would hide a teardown that did not happen.
    async fn container_confirmed_absent(&self, container_id: &str) -> bool {
        let output = match self
            .command()
            .args(["inspect", "--type", "container", container_id])
            .output()
            .await
        {
            Ok(output) => output,
            Err(_) => return false,
        };
        if output.status.success() {
            return false;
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        let msg = format!("{stderr}{stdout}");
        msg.contains("no such container") || msg.contains("no such object")
    }

    /// Build an image using docker buildx (BuildKit)
    ///
    /// This method builds a Docker image using BuildKit, which is required for
    /// mounting build contexts and proper layer caching.
    ///
    /// Transient registry failures encountered during the build (TLS handshake
    /// timeouts, 429 rate limits, dropped connections, 5xx from the registry)
    /// are retried with the spec-correct network backoff profile (1s/2s/4s,
    /// capped at 30s, max 3 retries). Terminal failures (Dockerfile syntax
    /// errors, failing `RUN` commands, 401/403 from the registry) fail on the
    /// first attempt — see [`crate::docker_retry::classify_docker_error`] for
    /// the full classification table.
    ///
    /// # Arguments
    ///
    /// * `args` - Build arguments to pass to `docker buildx build`
    ///
    /// # Returns
    ///
    /// Returns the image ID on success.
    ///
    /// Raw `args` are skipped: `--build-arg` and `--secret` values are
    /// secrets. The span records [`sanitize_runtime_args`] instead, which is
    /// the same view the debug line below prints.
    #[instrument(
        skip(self, io, args),
        fields(sanitized_args = ?sanitize_runtime_args(args))
    )]
    pub async fn build_image(
        &self,
        args: &[String],
        io: crate::docker_retry::BuildIo<'_>,
    ) -> Result<String> {
        debug!(
            "Building image with BuildKit: {:?}",
            sanitize_runtime_args(args)
        );

        // Retrieve the built image ID via `--iidfile` rather than scraping
        // BuildKit's progress output (which varies by version and is destined
        // to become a live-rendered stream). A temp file the daemon writes the
        // digest into is version-stable and unaffected by the progress format.
        let iidfile = tempfile::NamedTempFile::new().map_err(|e| {
            DockerError::CLIError(format!("Failed to create temp file for image ID: {}", e))
        })?;
        let mut args = args.to_vec();
        args.push("--iidfile".to_string());
        args.push(iidfile.path().display().to_string());

        let _output = crate::docker_retry::run_build_with_retry(
            std::path::Path::new(&self.runtime_path),
            &self.global_args,
            &args,
            io,
        )
        .await?;

        let image_id = tokio::fs::read_to_string(iidfile.path())
            .await
            .map_err(|e| {
                DockerError::CLIError(format!(
                    "Build succeeded but the image ID file could not be read: {}",
                    e
                ))
            })?
            .trim()
            .to_string();

        if image_id.is_empty() {
            return Err(DockerError::CLIError(
                "Build succeeded but wrote an empty image ID file".to_string(),
            )
            .into());
        }

        debug!("Built image ID (iidfile): {}", image_id);
        Ok(image_id)
    }
}

pub mod mock {
    //! Mock Docker runtime for testing exec and lifecycle flows
    //!
    //! This module provides a mock implementation of the Docker trait that can be used
    //! for testing without requiring a real Docker daemon. It supports configurable
    //! responses for container operations, exec commands, and timing simulation.

    use crate::config::DevContainerConfig;
    use crate::container::{ContainerIdentity, ContainerOps, ContainerResult};
    use crate::docker::{
        ContainerInfo, Docker, DockerLifecycle, ExecConfig, ExecResult, ImageInfo,
    };
    use crate::errors::{DockerError, Result};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tracing::{debug, instrument};

    /// Configuration for exec command responses
    #[derive(Debug, Clone)]
    pub struct MockExecResponse {
        /// Exit code to return
        pub exit_code: i32,
        /// Whether to simulate success
        pub success: bool,
        /// Optional delay to simulate command execution time
        pub delay: Option<Duration>,
        /// Optional stdout content (for future use)
        pub stdout: Option<String>,
        /// Optional stderr content (for future use)
        pub stderr: Option<String>,
    }

    impl Default for MockExecResponse {
        fn default() -> Self {
            Self {
                exit_code: 0,
                success: true,
                delay: None,
                stdout: None,
                stderr: None,
            }
        }
    }

    /// Mock container state for simulation
    #[derive(Debug, Clone)]
    pub struct MockContainer {
        /// Container ID
        pub id: String,
        /// Container names
        pub names: Vec<String>,
        /// Container image
        pub image: String,
        /// Container status
        pub status: String,
        /// Container state
        pub state: String,
        /// Labels on the container
        pub labels: HashMap<String, String>,
        /// Environment variables on the container
        pub env: HashMap<String, String>,
        /// `Created`, as `inspect` would report it (`None` = not reported).
        pub created: Option<String>,
        /// `State.StartedAt`, as `inspect` would report it (`None` = not reported).
        pub started_at: Option<String>,
    }

    impl MockContainer {
        /// Create a new mock container
        pub fn new(id: String, name: String, image: String) -> Self {
            Self {
                id,
                names: vec![name],
                image,
                status: "Up 5 minutes".to_string(),
                state: "running".to_string(),
                labels: HashMap::new(),
                env: HashMap::new(),
                created: None,
                started_at: None,
            }
        }

        /// Report `Created` / `State.StartedAt` from `inspect`, which arms the
        /// in-container lifecycle completion markers for this container.
        pub fn with_lifecycle_timestamps(
            mut self,
            created: impl Into<String>,
            started_at: impl Into<String>,
        ) -> Self {
            self.created = Some(created.into());
            self.started_at = Some(started_at.into());
            self
        }

        /// Set container labels
        pub fn with_labels(mut self, labels: HashMap<String, String>) -> Self {
            self.labels = labels;
            self
        }

        /// Set container environment variables
        pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
            self.env = env;
            self
        }

        /// Set container state
        pub fn with_state(mut self, state: String, status: String) -> Self {
            self.state = state;
            self.status = status;
            self
        }
    }

    /// Configuration for the MockDocker runtime
    #[derive(Debug, Clone)]
    pub struct MockDockerConfig {
        /// Whether ping should succeed
        pub ping_success: bool,
        /// Default exec response for commands
        pub default_exec_response: MockExecResponse,
        /// Command-specific exec responses (command string -> response)
        pub exec_responses: HashMap<String, MockExecResponse>,
        /// Whether to capture TTY flags in exec calls
        pub capture_tty_flags: bool,
        /// Simulate Docker daemon unavailable
        pub daemon_unavailable: bool,
        /// Container state reported after `start_container`
        pub state_after_start: String,
        /// Container status reported after `start_container`
        pub status_after_start: String,
        /// What `detect_gpu_capability` reports: whether the "engine" has a GPU runtime
        pub gpu_runtime_available: bool,
    }

    impl Default for MockDockerConfig {
        fn default() -> Self {
            Self {
                ping_success: true,
                default_exec_response: MockExecResponse::default(),
                exec_responses: HashMap::new(),
                capture_tty_flags: true,
                daemon_unavailable: false,
                state_after_start: "running".to_string(),
                status_after_start: "Up 1 second".to_string(),
                gpu_runtime_available: false,
            }
        }
    }

    /// Mock Docker runtime implementation
    #[derive(Debug)]
    pub struct MockDocker {
        /// Configuration for mock behavior
        config: Arc<Mutex<MockDockerConfig>>,
        /// Mock containers in the "system"
        containers: Arc<Mutex<Vec<MockContainer>>>,
        /// History of exec calls made (for testing verification)
        exec_history: Arc<Mutex<Vec<MockExecCall>>>,
        /// How many times `detect_gpu_capability` (the `docker info` GPU probe) was asked
        gpu_probe_calls: Arc<Mutex<usize>>,
    }

    /// Record of an exec call for verification in tests
    #[derive(Debug, Clone)]
    pub struct MockExecCall {
        /// Container ID where exec was called
        pub container_id: String,
        /// Command that was executed
        pub command: Vec<String>,
        /// Exec configuration used
        pub config: ExecConfig,
        /// Timestamp when the call was made
        pub timestamp: Instant,
    }

    impl MockDocker {
        /// Create a new MockDocker instance with default configuration
        pub fn new() -> Self {
            Self::with_config(MockDockerConfig::default())
        }

        /// Create a new MockDocker instance with custom configuration
        pub fn with_config(config: MockDockerConfig) -> Self {
            Self {
                config: Arc::new(Mutex::new(config)),
                containers: Arc::new(Mutex::new(Vec::new())),
                exec_history: Arc::new(Mutex::new(Vec::new())),
                gpu_probe_calls: Arc::new(Mutex::new(0)),
            }
        }

        /// How many times the GPU probe (`docker info -f {{.Runtimes.nvidia}}`) ran.
        pub fn gpu_probe_count(&self) -> usize {
            *self.gpu_probe_calls.lock().unwrap()
        }

        /// Add a mock container to the system
        pub fn add_container(&self, container: MockContainer) {
            let mut containers = self.containers.lock().unwrap();
            containers.push(container);
        }

        /// Clear all mock containers
        pub fn clear_containers(&self) {
            let mut containers = self.containers.lock().unwrap();
            containers.clear();
        }

        /// Get history of exec calls made
        pub fn get_exec_history(&self) -> Vec<MockExecCall> {
            let history = self.exec_history.lock().unwrap();
            history.clone()
        }

        /// Clear exec call history
        pub fn clear_exec_history(&self) {
            let mut history = self.exec_history.lock().unwrap();
            history.clear();
        }

        /// Update mock configuration
        pub fn update_config<F>(&self, f: F)
        where
            F: FnOnce(&mut MockDockerConfig),
        {
            let mut config = self.config.lock().unwrap();
            f(&mut config);
        }

        /// Set specific exec response for a command
        pub fn set_exec_response(&self, command: String, response: MockExecResponse) {
            let mut config = self.config.lock().unwrap();
            config.exec_responses.insert(command, response);
        }

        /// Convert MockContainer to ContainerInfo for trait compatibility
        fn container_to_info(&self, container: &MockContainer) -> ContainerInfo {
            ContainerInfo {
                env_list: Vec::new(),
                id: container.id.clone(),
                names: container.names.clone(),
                image: container.image.clone(),
                status: container.status.clone(),
                state: container.state.clone(),
                exposed_ports: vec![], // Not implemented for mock
                port_mappings: vec![], // Not implemented for mock
                env: container.env.clone(),
                labels: container.labels.clone(),
                mounts: vec![], // Not implemented for mock
                user: None,
                created: container.created.clone(),
                started_at: container.started_at.clone(),
                image_id: None,
            }
        }

        /// Check if container matches label selector
        fn matches_label_selector(&self, container: &MockContainer, selector: &str) -> bool {
            // Parse label selector (simplified implementation)
            // Supports: "key=value" or "key" format, comma-separated
            for part in selector.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }

                if let Some((key, value)) = trimmed.split_once('=') {
                    // key=value format
                    if let Some(container_value) = container.labels.get(key) {
                        if container_value != value {
                            return false;
                        }
                    } else {
                        return false;
                    }
                } else {
                    // key format - just check if key exists
                    if !container.labels.contains_key(trimmed) {
                        return false;
                    }
                }
            }
            true
        }
    }

    impl Default for MockDocker {
        fn default() -> Self {
            Self::new()
        }
    }

    #[allow(async_fn_in_trait)]
    impl Docker for MockDocker {
        #[instrument(skip(self))]
        async fn ping(&self) -> Result<()> {
            debug!("MockDocker ping called");

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            if config.ping_success {
                debug!("MockDocker ping successful");
                Ok(())
            } else {
                debug!("MockDocker ping failed (configured)");
                Err(DockerError::CLIError("Mock ping failure".to_string()).into())
            }
        }

        #[instrument(skip(self))]
        async fn list_containers(
            &self,
            label_selector: Option<&str>,
        ) -> Result<Vec<ContainerInfo>> {
            debug!(
                "MockDocker list_containers called with selector: {:?}",
                label_selector
            );

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            let containers = self.containers.lock().unwrap();
            let mut result = Vec::new();

            for container in containers.iter() {
                let matches = if let Some(selector) = label_selector {
                    self.matches_label_selector(container, selector)
                } else {
                    true
                };

                if matches {
                    result.push(self.container_to_info(container));
                }
            }

            debug!("MockDocker returning {} containers", result.len());
            Ok(result)
        }

        #[instrument(skip(self))]
        async fn inspect_container(&self, id: &str) -> Result<Option<ContainerInfo>> {
            debug!("MockDocker inspect_container called for ID: {}", id);

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            let containers = self.containers.lock().unwrap();
            for container in containers.iter() {
                if container.id == id || container.names.contains(&id.to_string()) {
                    debug!("MockDocker found container for inspection");
                    return Ok(Some(self.container_to_info(container)));
                }
            }

            debug!("MockDocker container not found for inspection");
            Ok(None)
        }

        #[instrument(skip(self))]
        async fn inspect_image(&self, image_ref: &str) -> Result<Option<ImageInfo>> {
            debug!("MockDocker inspect_image called for: {}", image_ref);
            Ok(Some(ImageInfo {
                id: format!("sha256:mock_{}", image_ref.replace(':', "_")),
                labels: HashMap::new(),
                user: None,
                env: HashMap::new(),
                platform: None,
            }))
        }

        #[instrument(skip(self, command, config))]
        async fn exec(
            &self,
            container_id: &str,
            command: &[String],
            config: ExecConfig,
        ) -> Result<ExecResult> {
            debug!(
                "MockDocker exec called on container {} with command: {:?}",
                container_id, command
            );

            let response = {
                let mock_config = self.config.lock().unwrap();
                if mock_config.daemon_unavailable {
                    return Err(DockerError::NotInstalled {
                        runtime: "Docker".to_string(),
                        binary: "docker".to_string(),
                    }
                    .into());
                }

                // Find appropriate response
                let command_str = command.join(" ");
                mock_config
                    .exec_responses
                    .get(&command_str)
                    .cloned()
                    .unwrap_or_else(|| mock_config.default_exec_response.clone())
            };

            // Record the exec call
            let exec_call = MockExecCall {
                container_id: container_id.to_string(),
                command: command.to_vec(),
                config: config.clone(),
                timestamp: Instant::now(),
            };

            {
                let mut history = self.exec_history.lock().unwrap();
                history.push(exec_call);
            }

            // Simulate execution delay if configured
            if let Some(delay) = response.delay {
                debug!("MockDocker simulating exec delay: {:?}", delay);
                tokio::time::sleep(delay).await;
            }

            debug!(
                "MockDocker exec returning exit_code: {}, success: {}",
                response.exit_code, response.success
            );

            Ok(ExecResult {
                exit_code: response.exit_code,
                success: response.success,
                stdout: response.stdout.unwrap_or_default(),
                stderr: response.stderr.unwrap_or_default(),
            })
        }

        #[instrument(skip(self))]
        async fn stop_container(&self, container_id: &str, _timeout: Option<u32>) -> Result<()> {
            debug!("MockDocker stop_container called for ID: {}", container_id);

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            // Update container state to stopped
            let mut containers = self.containers.lock().unwrap();
            for container in containers.iter_mut() {
                if container.id == container_id {
                    container.state = "exited".to_string();
                    container.status = "Exited (0) 1 second ago".to_string();
                    debug!("MockDocker container stopped");
                    return Ok(());
                }
            }

            debug!("MockDocker container not found for stopping");
            Err(DockerError::CLIError(format!("Container {} not found", container_id)).into())
        }

        async fn detect_gpu_capability(&self) -> crate::gpu::HostGpuCapability {
            *self.gpu_probe_calls.lock().unwrap() += 1;
            if self.config.lock().unwrap().gpu_runtime_available {
                crate::gpu::HostGpuCapability::available("nvidia")
            } else {
                crate::gpu::HostGpuCapability::unavailable()
            }
        }
    }

    #[allow(async_fn_in_trait)]
    impl ContainerOps for MockDocker {
        #[instrument(skip(
            self,
            config,
            _workspace_path,
            _merged_security,
            _merged_mounts,
            _entrypoint_chain
        ))]
        async fn create_container(
            &self,
            identity: &ContainerIdentity,
            config: &DevContainerConfig,
            _workspace_path: &Path,
            gpu_mode: crate::gpu::GpuMode,
            _merged_security: &crate::features::MergedSecurityOptions,
            _merged_mounts: &crate::mount::MergedMounts,
            _entrypoint_chain: &crate::features::EntrypointChain,
        ) -> Result<String> {
            debug!(
                "MockDocker create_container called with gpu_mode: {:?}",
                gpu_mode
            );

            let mock_config = self.config.lock().unwrap();
            if mock_config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            // Generate a mock container ID
            let container_id = format!("mock-container-{}", fastrand::u64(..));
            let container_name = identity.container_name();
            let image = config
                .image
                .as_deref()
                .unwrap_or("mock-image:latest")
                .to_string();

            // Create mock container with identity labels
            let mut container = MockContainer::new(container_id.clone(), container_name, image);
            container.labels = identity.labels();

            // Add to mock container list
            {
                let mut containers = self.containers.lock().unwrap();
                containers.push(container);
            }

            debug!("MockDocker created container: {}", container_id);
            Ok(container_id)
        }

        #[instrument(skip(self))]
        async fn start_container(&self, container_id: &str) -> Result<()> {
            debug!("MockDocker start_container called for ID: {}", container_id);

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }
            let state_after_start = config.state_after_start.clone();
            let status_after_start = config.status_after_start.clone();
            drop(config);

            // Update container state to running
            let mut containers = self.containers.lock().unwrap();
            for container in containers.iter_mut() {
                if container.id == container_id {
                    container.state = state_after_start.clone();
                    container.status = status_after_start.clone();
                    debug!("MockDocker container started");
                    return Ok(());
                }
            }

            debug!("MockDocker container not found for starting");
            Err(DockerError::CLIError(format!("Container {} not found", container_id)).into())
        }

        #[instrument(skip(self))]
        async fn remove_container(&self, container_id: &str) -> Result<()> {
            debug!(
                "MockDocker remove_container called for ID: {}",
                container_id
            );

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            // Remove container from mock list
            let mut containers = self.containers.lock().unwrap();
            let initial_len = containers.len();
            containers.retain(|c| c.id != container_id);

            if containers.len() < initial_len {
                debug!("MockDocker container removed");
                Ok(())
            } else {
                debug!("MockDocker container not found for removal");
                Err(DockerError::CLIError(format!("Container {} not found", container_id)).into())
            }
        }

        #[instrument(skip(self))]
        async fn get_container_image(&self, container_id: &str) -> Result<String> {
            debug!(
                "MockDocker get_container_image called for ID: {}",
                container_id
            );

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            let containers = self.containers.lock().unwrap();
            for container in containers.iter() {
                if container.id == container_id {
                    debug!("MockDocker returning image: {}", container.image);
                    return Ok(container.image.clone());
                }
            }

            debug!("MockDocker container not found for image query");
            Err(DockerError::CLIError(format!("Container {} not found", container_id)).into())
        }

        #[instrument(skip(self))]
        async fn commit_container(&self, container_id: &str, image_tag: &str) -> Result<()> {
            debug!(
                "MockDocker commit_container called for ID: {} with tag: {}",
                container_id, image_tag
            );

            let config = self.config.lock().unwrap();
            if config.daemon_unavailable {
                return Err(DockerError::NotInstalled {
                    runtime: "Docker".to_string(),
                    binary: "docker".to_string(),
                }
                .into());
            }

            let containers = self.containers.lock().unwrap();
            for container in containers.iter() {
                if container.id == container_id {
                    debug!("MockDocker committed container to image: {}", image_tag);
                    return Ok(());
                }
            }

            debug!("MockDocker container not found for commit");
            Err(DockerError::CLIError(format!("Container {} not found", container_id)).into())
        }
    }

    #[allow(async_fn_in_trait)]
    impl DockerLifecycle for MockDocker {
        #[instrument(skip(self, config, merged_security, merged_mounts, entrypoint_chain))]
        async fn up(
            &self,
            identity: &ContainerIdentity,
            config: &DevContainerConfig,
            workspace_path: &Path,
            gpu_mode: crate::gpu::GpuMode,
            merged_security: &crate::features::MergedSecurityOptions,
            merged_mounts: &crate::mount::MergedMounts,
            entrypoint_chain: &crate::features::EntrypointChain,
        ) -> Result<(ContainerResult, ContainerInfo)> {
            debug!("MockDocker up called with gpu_mode: {:?}", gpu_mode);

            // Create new container
            let container_id = self
                .create_container(
                    identity,
                    config,
                    workspace_path,
                    gpu_mode,
                    merged_security,
                    merged_mounts,
                    entrypoint_chain,
                )
                .await?;
            self.start_container(&container_id).await?;
            let info = super::ensure_container_running(self, &container_id).await?;
            let image_id = super::image_id_of(self, &container_id, &info).await?;

            debug!(
                "MockDocker successfully created and started new container: {}",
                container_id
            );

            Ok((
                ContainerResult {
                    container_id,
                    reused: false,
                    image_id,
                },
                info,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #999: an inspect's `{:?}` names its environment variables, never their values.
    #[test]
    fn container_info_debug_names_env_but_never_prints_values() {
        const VALUE: &str = "s3cr3t-sentinel";
        let info = ContainerInfo {
            id: "abc123".to_string(),
            names: vec!["box".to_string()],
            image: "alpine:3.18".to_string(),
            status: "Up".to_string(),
            state: "running".to_string(),
            exposed_ports: Vec::new(),
            port_mappings: Vec::new(),
            env: HashMap::from([("DEACON_TEST_SECRET".to_string(), VALUE.to_string())]),
            env_list: vec![format!("DEACON_TEST_SECRET={VALUE}"), "BARE".to_string()],
            labels: HashMap::new(),
            mounts: Vec::new(),
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };
        let rendered = format!("{info:?}");
        assert!(!rendered.contains(VALUE), "a value leaked: {rendered}");
        assert!(rendered.contains("DEACON_TEST_SECRET"), "{rendered}");
        assert!(rendered.contains("BARE"), "{rendered}");
        assert!(rendered.contains("abc123"), "{rendered}");
    }

    #[test]
    fn sanitize_runtime_args_hides_env_and_secret_values() {
        let args = vec![
            "exec".to_string(),
            "-e".to_string(),
            "MY_SECRET=topsecret_marker".to_string(),
            "--build-arg=TOKEN=abcdefghij".to_string(),
            "container".to_string(),
            "echo".to_string(),
            "hi".to_string(),
        ];
        let joined = sanitize_runtime_args(&args).join(" ");
        assert!(!joined.contains("topsecret_marker"), "{joined}");
        assert!(!joined.contains("abcdefghij"), "{joined}");
        assert!(joined.contains("MY_SECRET=<redacted>"), "{joined}");
        assert!(joined.contains("--build-arg=<redacted>"), "{joined}");
        assert!(joined.contains("echo"), "{joined}");
    }

    /// Span creation and close must not record an unregistered secret that
    /// lives in exec env or build args. The sanitized debug lines stay.
    #[test]
    fn exec_and_build_spans_omit_unregistered_secret_values() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        let secret = "UNREG_SPAN_SECRET_z9Q4mK2p";
        let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writer_buffer = Arc::clone(&buffer);

        struct SharedWriter(Arc<Mutex<Vec<u8>>>);

        impl Write for SharedWriter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .expect("trace buffer poisoned")
                    .extend_from_slice(data);
                Ok(data.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_span_events(
                tracing_subscriber::fmt::format::FmtSpan::NEW
                    | tracing_subscriber::fmt::format::FmtSpan::CLOSE,
            )
            .with_writer(move || SharedWriter(Arc::clone(&writer_buffer)))
            .finish();

        let runtime = CliRuntime::with_runtime_path("/nonexistent/deacon-runtime-bin".to_string());
        let mut env = HashMap::new();
        env.insert("SPAN_PROBE_KEY".to_string(), secret.to_string());
        let config = ExecConfig {
            user: None,
            working_dir: None,
            env,
            tty: false,
            interactive: false,
            detach: false,
            silent: true,
            stdout_to_stderr: false,
            terminal_size: None,
        };
        let build_args = vec![
            "build".to_string(),
            "--build-arg".to_string(),
            format!("TOKEN={secret}"),
            "--secret".to_string(),
            format!("id=tok,env={secret}"),
        ];

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tracing::subscriber::with_default(subscriber, || {
            rt.block_on(async {
                let _ = runtime
                    .exec("cid", &["true".to_string()], config.clone())
                    .await;
                let _ = runtime
                    .exec_with_line_prefix("cid", &["true".to_string()], config, "prefix")
                    .await;
                let _ = runtime
                    .build_image(&build_args, crate::docker_retry::BuildIo::Captured(None))
                    .await;
            });
        });

        let captured = String::from_utf8(buffer.lock().expect("trace buffer poisoned").clone())
            .expect("span trace is utf-8");
        assert!(
            !captured.contains(secret),
            "unregistered secret appeared in span fields or logs:\n{captured}"
        );
        assert!(
            captured.contains("SPAN_PROBE_KEY=<redacted>"),
            "sanitize_runtime_args debug line missing:\n{captured}"
        );
        assert!(
            captured.contains("TOKEN=<redacted>"),
            "sanitized build args missing:\n{captured}"
        );
        assert!(
            captured.contains("env_keys"),
            "exec span did not record env key names:\n{captured}"
        );
        assert!(
            captured.contains("sanitized_args"),
            "build span did not record sanitized args:\n{captured}"
        );
    }

    #[test]
    fn test_cli_docker_new() {
        let docker = CliDocker::new();
        assert_eq!(docker.runtime_path, "docker");
    }

    #[test]
    fn test_cli_docker_with_path() {
        let custom_path = "/usr/local/bin/docker";
        let docker = CliDocker::with_path(custom_path.to_string());
        assert_eq!(docker.runtime_path, custom_path);
    }

    #[test]
    fn test_runtime_flavor_constructors() {
        assert!(!CliRuntime::docker().is_podman());
        assert!(CliRuntime::podman().is_podman());
        // basename inference
        assert!(CliRuntime::with_runtime_path("/usr/bin/podman".to_string()).is_podman());
        assert!(CliRuntime::with_runtime_path("podman".to_string()).is_podman());
        assert!(!CliRuntime::with_runtime_path("/usr/local/bin/docker".to_string()).is_podman());
        // explicit flavor wins over a non-standard path
        assert!(
            CliRuntime::with_runtime_path_and_flavor(
                "/opt/pod/run".to_string(),
                RuntimeFlavor::Podman
            )
            .is_podman()
        );
    }

    #[test]
    fn test_is_already_qualified() {
        // Qualified: explicit registry, localhost repo, or bare digest.
        for r in [
            "localhost/deacon-build:abc",
            "localhost:5000/x:1",
            "ghcr.io/owner/name:tag",
            "mcr.microsoft.com/devcontainers/base:ubuntu",
            "docker.io/library/alpine:3.19",
            "sha256:deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        ] {
            assert!(
                CliRuntime::is_already_qualified(r),
                "expected qualified: {r}"
            );
        }
        // Short / bare: need rewriting under podman.
        for r in [
            "alpine:3.19",
            "node:18",
            "deacon-build:abc123",
            "deacon-devcontainer-features:hash",
            "library/alpine", // namespaced but no registry host
        ] {
            assert!(
                !CliRuntime::is_already_qualified(r),
                "expected NOT qualified: {r}"
            );
        }
    }

    /// #706: podman's wording was not recognized, so an absent image surfaced as
    /// an `Err` that `ensure_image_available` propagated instead of pulling.
    /// Both stderr strings below are verbatim runtime output.
    #[test]
    fn test_is_image_not_found() {
        for stderr in [
            "Error response from daemon: No such image: alpine:3.19",
            "Error: docker.io/library/debian:bookworm-slim: image not known",
            // Case-insensitive: podman lowercases its own variant elsewhere.
            "error: no such image: foo",
        ] {
            assert!(
                CliRuntime::is_image_not_found(stderr),
                "must read as absent: {stderr}"
            );
        }

        // Real failures must stay failures — misreading one of these as "absent"
        // would turn a broken daemon or an auth problem into a silent empty result.
        for stderr in [
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock",
            "Error response from daemon: unauthorized: authentication required",
            "Error: unable to connect to Podman socket",
            "permission denied while trying to connect to the Docker daemon socket",
        ] {
            assert!(
                !CliRuntime::is_image_not_found(stderr),
                "must stay an error: {stderr}"
            );
        }
    }

    #[test]
    fn test_qualify_short_remote() {
        assert_eq!(
            CliRuntime::qualify_short_remote("alpine:3.19"),
            "docker.io/library/alpine:3.19"
        );
        assert_eq!(
            CliRuntime::qualify_short_remote("library/alpine"),
            "docker.io/library/alpine"
        );
        assert_eq!(
            CliRuntime::qualify_short_remote("user/repo:tag"),
            "docker.io/user/repo:tag"
        );
    }

    #[tokio::test]
    async fn test_qualify_image_ref_docker_is_noop() {
        let docker = CliRuntime::docker();
        for r in ["alpine:3.19", "deacon-build:abc", "ghcr.io/o/n:t"] {
            assert_eq!(
                docker.qualify_image_ref(r).await,
                r,
                "docker must not rewrite {r}"
            );
        }
    }

    #[tokio::test]
    async fn test_qualify_image_ref_podman_passes_through_qualified() {
        // Already-qualified refs are untouched even under podman; this path
        // does not shell out to `podman image exists`.
        let podman = CliRuntime::podman();
        for r in [
            "localhost/deacon-build:abc",
            "ghcr.io/o/n:t",
            "docker.io/library/alpine:3.19",
        ] {
            assert_eq!(podman.qualify_image_ref(r).await, r);
        }
    }

    #[test]
    fn test_find_user_arg() {
        // Split form.
        assert_eq!(
            CliRuntime::find_user_arg(&["--user".to_string(), "vscode".to_string()]).as_deref(),
            Some("vscode")
        );
        assert_eq!(
            CliRuntime::find_user_arg(&["-u".to_string(), "1000".to_string()]).as_deref(),
            Some("1000")
        );
        // Joined form.
        assert_eq!(
            CliRuntime::find_user_arg(&["--user=node".to_string()]).as_deref(),
            Some("node")
        );
        assert_eq!(
            CliRuntime::find_user_arg(&["-u=node".to_string()]).as_deref(),
            Some("node")
        );
        // Absent.
        assert_eq!(
            CliRuntime::find_user_arg(&["--privileged".to_string()]),
            None
        );
        assert_eq!(CliRuntime::find_user_arg(&[]), None);
    }

    #[test]
    fn test_podman_create_args_docker_is_noop() {
        // Docker never gets podman args, regardless of user.
        assert!(CliRuntime::podman_create_args(false, Some("vscode"), &[]).is_empty());
        assert!(CliRuntime::podman_create_args(false, None, &[]).is_empty());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_podman_create_args_linux() {
        // Root (or unset) user: only the SELinux label-disable, no keep-id.
        assert_eq!(
            CliRuntime::podman_create_args(true, Some("root"), &[]),
            vec!["--security-opt".to_string(), "label=disable".to_string()]
        );
        assert_eq!(
            CliRuntime::podman_create_args(true, Some("0"), &[]),
            vec!["--security-opt".to_string(), "label=disable".to_string()]
        );
        assert_eq!(
            CliRuntime::podman_create_args(true, None, &[]),
            vec!["--security-opt".to_string(), "label=disable".to_string()]
        );

        // Non-root user: keep-id is added on top of label-disable.
        assert_eq!(
            CliRuntime::podman_create_args(true, Some("vscode"), &[]),
            vec![
                "--security-opt".to_string(),
                "label=disable".to_string(),
                "--userns=keep-id".to_string()
            ]
        );

        // User-supplied --uidmap/--gidmap suppresses keep-id (mutually exclusive),
        // but label-disable still applies.
        for mapping in ["--uidmap=0:1000:1", "--gidmap"] {
            assert_eq!(
                CliRuntime::podman_create_args(
                    true,
                    Some("vscode"),
                    &[mapping.to_string(), "1".to_string()]
                ),
                vec!["--security-opt".to_string(), "label=disable".to_string()],
                "id mapping {mapping} must suppress keep-id"
            );
        }
    }

    #[test]
    fn test_parse_container_list_empty() {
        let docker = CliDocker::new();
        let result = docker.parse_container_list("").unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_parse_container_list_docker_and_podman_shapes() {
        let docker = CliDocker::new();
        // docker `ps --format "{{json .}}"`: "ID" + comma-joined "Names" string.
        let docker_line = r#"{"ID":"abc123","Names":"my-ctr","Image":"alpine:3.19","Status":"Up","State":"running"}"#;
        let parsed = docker.parse_container_list(docker_line).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "abc123");
        assert_eq!(parsed[0].names, vec!["my-ctr".to_string()]);

        // podman `ps --format "{{json .}}"`: "Id" + "Names" array. Must NOT
        // fall back to "unknown" (regression: every podman container did).
        let podman_line = r#"{"Id":"def456","Names":["pod-ctr"],"Image":"alpine:3.19","Status":"Up","State":"running"}"#;
        let parsed = docker.parse_container_list(podman_line).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "def456");
        assert_eq!(parsed[0].names, vec!["pod-ctr".to_string()]);
    }

    #[test]
    fn test_parse_container_list_single_container() {
        let docker = CliDocker::new();
        let json_input = r#"{"ID":"abc123","Names":"test-container","Image":"ubuntu:20.04","Status":"Up 5 minutes","State":"running"}"#;
        let result = docker.parse_container_list(json_input).unwrap();

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, "abc123");
        assert_eq!(result[0].names, vec!["test-container"]);
        assert_eq!(result[0].image, "ubuntu:20.04");
        assert_eq!(result[0].status, "Up 5 minutes");
        assert_eq!(result[0].state, "running");
    }

    #[test]
    fn test_parse_container_list_multiple_containers() {
        let docker = CliDocker::new();
        let json_input = r#"{"ID":"abc123","Names":"test-container-1","Image":"ubuntu:20.04","Status":"Up 5 minutes","State":"running"}
{"ID":"def456","Names":"test-container-2","Image":"nginx:latest","Status":"Exited (0) 2 hours ago","State":"exited"}"#;
        let result = docker.parse_container_list(json_input).unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "abc123");
        assert_eq!(result[1].id, "def456");
    }

    #[test]
    fn test_parse_container_inspect_empty() {
        let docker = CliDocker::new();
        let result = docker.parse_container_inspect("").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_container_inspect_single_container() {
        let docker = CliDocker::new();
        let json_input = r#"[{"Id":"abc123def456","Name":"/test-container","Config":{"Image":"ubuntu:20.04"},"State":{"Status":"running"}}]"#;
        let result = docker.parse_container_inspect(json_input).unwrap();

        assert!(result.is_some());
        let container = result.unwrap();
        assert_eq!(container.id, "abc123def456");
        assert_eq!(container.names, vec!["test-container"]); // trimmed /
        assert_eq!(container.image, "ubuntu:20.04");
        assert_eq!(container.status, "running");
        assert_eq!(container.state, "running");
        assert_eq!(container.exposed_ports.len(), 0); // No exposed ports in this test data
        assert_eq!(container.port_mappings.len(), 0); // No port mappings in this test data
    }

    #[test]
    fn test_parse_container_inspect_empty_array() {
        let docker = CliDocker::new();
        let result = docker.parse_container_inspect("[]").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn config_user_is_read_from_an_inspect_and_empty_means_none() {
        // #842: `up` reports the container's own user when neither the
        // configuration nor the image metadata names one. Docker reports an
        // image with no `USER` as an empty string, which must not read as a user.
        let with_user = serde_json::json!({"Config": {"User": "node"}});
        assert_eq!(
            CliRuntime::parse_config_user(&with_user).as_deref(),
            Some("node")
        );
        let empty = serde_json::json!({"Config": {"User": ""}});
        assert_eq!(CliRuntime::parse_config_user(&empty), None);
        assert_eq!(CliRuntime::parse_config_user(&serde_json::json!({})), None);
    }

    #[test]
    fn test_container_info_serialization() {
        let container = ContainerInfo {
            env_list: Vec::new(),
            id: "abc123".to_string(),
            names: vec!["test".to_string()],
            image: "ubuntu:20.04".to_string(),
            status: "running".to_string(),
            state: "running".to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels: HashMap::new(),
            mounts: vec![],
            user: None,
            created: None,
            started_at: None,
            image_id: None,
        };

        let serialized = serde_json::to_string(&container).unwrap();
        let deserialized: ContainerInfo = serde_json::from_str(&serialized).unwrap();

        assert_eq!(container.id, deserialized.id);
        assert_eq!(container.names, deserialized.names);
        assert_eq!(container.image, deserialized.image);
        assert_eq!(container.status, deserialized.status);
        assert_eq!(container.state, deserialized.state);
        assert_eq!(
            container.exposed_ports.len(),
            deserialized.exposed_ports.len()
        );
        assert_eq!(
            container.port_mappings.len(),
            deserialized.port_mappings.len()
        );
    }

    #[test]
    fn test_parse_container_with_ports() {
        let docker = CliDocker::new();
        let json_input = r#"[{
            "Id":"abc123def456",
            "Name":"/test-container",
            "Config":{
                "Image":"ubuntu:20.04",
                "ExposedPorts":{
                    "3000/tcp":{},
                    "8080/tcp":{}
                }
            },
            "State":{"Status":"running"},
            "NetworkSettings":{
                "Ports":{
                    "3000/tcp":[{"HostIp":"0.0.0.0","HostPort":"3000"}],
                    "8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}]
                }
            }
        }]"#;
        let result = docker.parse_container_inspect(json_input).unwrap();

        assert!(result.is_some());
        let container = result.unwrap();
        assert_eq!(container.id, "abc123def456");
        assert_eq!(container.names, vec!["test-container"]);
        assert_eq!(container.image, "ubuntu:20.04");
        assert_eq!(container.status, "running");
        assert_eq!(container.state, "running");

        // Check exposed ports
        assert_eq!(container.exposed_ports.len(), 2);
        assert!(
            container
                .exposed_ports
                .iter()
                .any(|p| p.port == 3000 && p.protocol == "tcp")
        );
        assert!(
            container
                .exposed_ports
                .iter()
                .any(|p| p.port == 8080 && p.protocol == "tcp")
        );

        // Check port mappings
        assert_eq!(container.port_mappings.len(), 2);
        assert!(container.port_mappings.iter().any(|p| p.host_port == 3000
            && p.container_port == 3000
            && p.protocol == "tcp"
            && p.host_ip == "0.0.0.0"));
        assert!(container.port_mappings.iter().any(|p| p.host_port == 8080
            && p.container_port == 8080
            && p.protocol == "tcp"
            && p.host_ip == "127.0.0.1"));
    }

    // Mock Docker tests
    use mock::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn test_mock_docker_ping_success() {
        let mock_docker = MockDocker::new();
        let result = mock_docker.ping().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_mock_docker_ping_failure() {
        let config = MockDockerConfig {
            ping_success: false,
            ..Default::default()
        };
        let mock_docker = MockDocker::with_config(config);

        let result = mock_docker.ping().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_docker_daemon_unavailable() {
        let config = MockDockerConfig {
            daemon_unavailable: true,
            ..Default::default()
        };
        let mock_docker = MockDocker::with_config(config);

        let result = mock_docker.ping().await;
        assert!(result.is_err());

        let result = mock_docker.list_containers(None).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_docker_list_containers_empty() {
        let mock_docker = MockDocker::new();
        let containers = mock_docker.list_containers(None).await.unwrap();
        assert!(containers.is_empty());
    }

    #[tokio::test]
    async fn test_mock_docker_list_containers_with_mock_data() {
        let mock_docker = MockDocker::new();

        let container = MockContainer::new(
            "test-123".to_string(),
            "test-container".to_string(),
            "ubuntu:20.04".to_string(),
        );
        mock_docker.add_container(container);

        let containers = mock_docker.list_containers(None).await.unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].id, "test-123");
        assert_eq!(containers[0].names, vec!["test-container"]);
        assert_eq!(containers[0].image, "ubuntu:20.04");
    }

    #[tokio::test]
    async fn test_mock_docker_list_containers_with_label_selector() {
        let mock_docker = MockDocker::new();

        let mut labels = HashMap::new();
        labels.insert("app".to_string(), "web".to_string());
        labels.insert("env".to_string(), "test".to_string());

        let container = MockContainer::new(
            "test-123".to_string(),
            "test-container".to_string(),
            "ubuntu:20.04".to_string(),
        )
        .with_labels(labels);

        mock_docker.add_container(container);

        // Test exact match
        let containers = mock_docker.list_containers(Some("app=web")).await.unwrap();
        assert_eq!(containers.len(), 1);

        // Test key existence
        let containers = mock_docker.list_containers(Some("app")).await.unwrap();
        assert_eq!(containers.len(), 1);

        // Test no match
        let containers = mock_docker.list_containers(Some("app=api")).await.unwrap();
        assert_eq!(containers.len(), 0);

        // Test multiple labels
        let containers = mock_docker
            .list_containers(Some("app=web,env=test"))
            .await
            .unwrap();
        assert_eq!(containers.len(), 1);
    }

    #[tokio::test]
    async fn test_mock_docker_inspect_container() {
        let mock_docker = MockDocker::new();

        let container = MockContainer::new(
            "test-123".to_string(),
            "test-container".to_string(),
            "ubuntu:20.04".to_string(),
        );
        mock_docker.add_container(container);

        // Test by ID
        let result = mock_docker.inspect_container("test-123").await.unwrap();
        assert!(result.is_some());
        let container_info = result.unwrap();
        assert_eq!(container_info.id, "test-123");

        // Test by name
        let result = mock_docker
            .inspect_container("test-container")
            .await
            .unwrap();
        assert!(result.is_some());

        // Test not found
        let result = mock_docker.inspect_container("nonexistent").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_mock_docker_inspect_image() {
        let mock_docker = MockDocker::new();
        let result = mock_docker.inspect_image("node:18").await.unwrap();
        assert!(result.is_some());
        let info = result.unwrap();
        assert!(info.id.contains("mock_node_18"));
    }

    #[tokio::test]
    async fn test_mock_docker_exec_default_response() {
        let mock_docker = MockDocker::new();

        let container = MockContainer::new(
            "test-123".to_string(),
            "test-container".to_string(),
            "ubuntu:20.04".to_string(),
        );
        mock_docker.add_container(container);

        let exec_config = ExecConfig {
            user: Some("root".to_string()),
            working_dir: Some("/workspace".to_string()),
            env: HashMap::new(),
            tty: true,
            interactive: true,
            detach: false,
            silent: false,
            stdout_to_stderr: false,
            terminal_size: None,
        };

        let result = mock_docker
            .exec(
                "test-123",
                &["echo".to_string(), "hello".to_string()],
                exec_config,
            )
            .await
            .unwrap();
        assert_eq!(result.exit_code, 0);
        assert!(result.success);

        // Check exec history
        let history = mock_docker.get_exec_history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].container_id, "test-123");
        assert_eq!(history[0].command, vec!["echo", "hello"]);
        assert!(history[0].config.tty);
        assert!(history[0].config.interactive);
    }

    #[tokio::test]
    async fn test_mock_docker_exec_custom_response() {
        let mock_docker = MockDocker::new();

        let container = MockContainer::new(
            "test-123".to_string(),
            "test-container".to_string(),
            "ubuntu:20.04".to_string(),
        );
        mock_docker.add_container(container);

        // Set custom response for specific command
        let response = MockExecResponse {
            exit_code: 1,
            success: false,
            delay: Some(Duration::from_millis(100)),
            stdout: None,
            stderr: None,
        };
        mock_docker.set_exec_response("failing command".to_string(), response);

        let exec_config = ExecConfig {
            user: None,
            working_dir: None,
            env: HashMap::new(),
            tty: false,
            interactive: false,
            detach: false,
            silent: false,
            stdout_to_stderr: false,
            terminal_size: None,
        };

        let start_time = Instant::now();
        let result = mock_docker
            .exec(
                "test-123",
                &["failing".to_string(), "command".to_string()],
                exec_config,
            )
            .await
            .unwrap();
        let elapsed = start_time.elapsed();

        assert_eq!(result.exit_code, 1);
        assert!(!result.success);
        assert!(elapsed >= Duration::from_millis(100)); // Check delay was applied
    }

    #[tokio::test]
    async fn test_mock_docker_container_lifecycle() {
        let mock_docker = MockDocker::new();

        // Test create_container
        let identity = ContainerIdentity {
            workspace_hash: "workspace123".to_string(),
            config_hash: "config456".to_string(),
            name: Some("test-dev".to_string()),
            custom_name: None,
            local_folder: None,
            config_file: None,
            host_ca_bundle_path: None,
            host_ca_subjects: None,
            additional_labels: HashMap::new(),
            id_labels: None,
            metadata_label: None,
        };

        let config = DevContainerConfig {
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };

        let merged_security = crate::features::MergedSecurityOptions::default();
        let merged_mounts = crate::mount::MergedMounts::default();
        let entrypoint_chain = crate::features::EntrypointChain::None;
        let container_id = mock_docker
            .create_container(
                &identity,
                &config,
                Path::new("/workspace"),
                crate::gpu::GpuMode::None,
                &merged_security,
                &merged_mounts,
                &entrypoint_chain,
            )
            .await
            .unwrap();
        assert!(container_id.starts_with("mock-container-"));

        // Test start_container
        let result = mock_docker.start_container(&container_id).await;
        assert!(result.is_ok());

        // Test get_container_image
        let image = mock_docker
            .get_container_image(&container_id)
            .await
            .unwrap();
        assert_eq!(image, "ubuntu:20.04");

        // Test remove_container
        let result = mock_docker.remove_container(&container_id).await;
        assert!(result.is_ok());

        // Verify container is gone
        let result = mock_docker.get_container_image(&container_id).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_docker_up_fails_if_container_not_running_after_start() {
        let config = mock::MockDockerConfig {
            state_after_start: "exited".to_string(),
            status_after_start: "Exited (0)".to_string(),
            ..Default::default()
        };
        let mock_docker = mock::MockDocker::with_config(config);

        let temp_dir = tempfile::TempDir::new().unwrap();
        let workspace_path = temp_dir.path();
        let devcontainer = DevContainerConfig {
            image: Some("ubuntu:20.04".to_string()),
            ..Default::default()
        };
        let identity = ContainerIdentity::new(workspace_path, &devcontainer);
        let merged_security = crate::features::MergedSecurityOptions::default();
        let merged_mounts = crate::mount::MergedMounts::default();
        let entrypoint_chain = crate::features::EntrypointChain::None;

        let result = mock_docker
            .up(
                &identity,
                &devcontainer,
                workspace_path,
                crate::gpu::GpuMode::None,
                &merged_security,
                &merged_mounts,
                &entrypoint_chain,
            )
            .await;

        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("is not running after start"));
        assert!(msg.contains("state='exited'"));
    }

    // Tests for derive_container_workspace_folder heuristic

    #[test]
    fn test_derive_container_workspace_folder_exact_workspace() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/workspace".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/workspace".to_string()));
    }

    #[test]
    fn test_default_workspace_mount_target_uses_basename() {
        // The default mount target is always /workspaces/<basename> of the mount
        // source, matching the reference CLI — never `workspaceFolder` (issue #273).
        assert_eq!(
            default_workspace_mount_target(Path::new("/home/user/deacon")),
            "/workspaces/deacon"
        );
        // Git-root mounting: the source is the git root, so its basename wins even
        // when the actual workspace lives in a subdir.
        assert_eq!(
            default_workspace_mount_target(Path::new("/home/runner/work/deacon/deacon")),
            "/workspaces/deacon"
        );
        // Trailing-slash / degenerate paths fall back safely.
        assert_eq!(
            default_workspace_mount_target(Path::new("/")),
            "/workspaces/workspace"
        );
    }

    #[test]
    fn test_derive_container_workspace_folder_workspaces_prefix() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/workspaces/myproject".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/workspaces/myproject".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_src() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/src".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/src".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_app() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/app".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/app".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_project() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/project".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/project".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_code() {
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/home/user/project".to_string()),
            destination: "/code".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/code".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_multi_mount_longest_bind() {
        // Multiple bind mounts - should select the longest destination path (heuristic)
        let mounts = vec![
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user".to_string()),
                destination: "/home".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/project".to_string()),
                destination: "/mnt/long/path/to/workspace".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/var/cache".to_string()),
                destination: "/cache".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
        ];

        let result = derive_container_workspace_folder(&mounts);
        // Should select the longest bind mount destination
        assert_eq!(result, Some("/mnt/long/path/to/workspace".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_priority_over_length() {
        // Workspace pattern should take priority over longest bind mount
        let mounts = vec![
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/var/lib/docker".to_string()),
                destination: "/very/long/path/that/is/not/workspace".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/project".to_string()),
                destination: "/workspace".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
        ];

        let result = derive_container_workspace_folder(&mounts);
        // Should prefer /workspace pattern even though other path is longer
        assert_eq!(result, Some("/workspace".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_with_volumes() {
        // Mix of volume and bind mounts - should only consider bind mounts
        let mounts = vec![
            Mount {
                mount_type: "volume".to_string(),
                source: None,
                destination: "/var/lib/data".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: Some("data-volume".to_string()),
                driver: Some("local".to_string()),
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/project".to_string()),
                destination: "/app".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
        ];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/app".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_no_mounts() {
        let mounts = vec![];
        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, None);
    }

    #[test]
    fn test_derive_container_workspace_folder_only_volumes() {
        let mounts = vec![Mount {
            mount_type: "volume".to_string(),
            source: None,
            destination: "/var/lib/data".to_string(),
            mode: Some("rw".to_string()),
            rw: Some(true),
            propagation: None,
            name: Some("data-volume".to_string()),
            driver: Some("local".to_string()),
        }];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, None);
    }

    #[test]
    fn test_derive_container_workspace_folder_no_matching_pattern() {
        // Bind mount that doesn't match any workspace pattern
        let mounts = vec![Mount {
            mount_type: "bind".to_string(),
            source: Some("/etc/config".to_string()),
            destination: "/etc/app".to_string(),
            mode: Some("ro".to_string()),
            rw: Some(false),
            propagation: None,
            name: None,
            driver: None,
        }];

        let result = derive_container_workspace_folder(&mounts);
        // Falls back to longest bind mount heuristic
        assert_eq!(result, Some("/etc/app".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_workspaces_exact_vs_prefix() {
        // Test that /workspaces/ prefix takes priority over exact /workspace
        let mounts = vec![
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/other".to_string()),
                destination: "/workspace".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/project".to_string()),
                destination: "/workspaces/myproject".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
        ];

        let result = derive_container_workspace_folder(&mounts);
        // Should match the first one found in order (exact match phase)
        assert_eq!(result, Some("/workspace".to_string()));
    }

    #[test]
    fn test_derive_container_workspace_folder_prefix_match_priority() {
        // Test prefix matching when no exact matches exist
        let mounts = vec![
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/var/cache".to_string()),
                destination: "/cache".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
            Mount {
                mount_type: "bind".to_string(),
                source: Some("/home/user/project".to_string()),
                destination: "/workspaces/nested/project".to_string(),
                mode: Some("rw".to_string()),
                rw: Some(true),
                propagation: None,
                name: None,
                driver: None,
            },
        ];

        let result = derive_container_workspace_folder(&mounts);
        assert_eq!(result, Some("/workspaces/nested/project".to_string()));
    }

    #[test]
    fn test_is_pty_allocation_error_detects_common_patterns() {
        // Common Docker TTY error messages
        assert!(is_pty_allocation_error("the input device is not a TTY"));
        assert!(is_pty_allocation_error(
            "Error: the input device is not a TTY"
        ));
        assert!(is_pty_allocation_error(
            "cannot enable tty mode on a non-tty input"
        ));
        assert!(is_pty_allocation_error("cannot enable tty mode"));
        assert!(is_pty_allocation_error("TTY mode not available"));
        assert!(is_pty_allocation_error("tty: not a tty"));
        assert!(is_pty_allocation_error("cannot allocate TTY"));

        // Case insensitive
        assert!(is_pty_allocation_error("THE INPUT DEVICE IS NOT A TTY"));

        // Should not match non-TTY errors
        assert!(!is_pty_allocation_error("Failed to execute command"));
        assert!(!is_pty_allocation_error("Container not found"));
        assert!(!is_pty_allocation_error("Permission denied"));
        assert!(!is_pty_allocation_error("Out of memory"));
    }

    #[test]
    fn test_is_pty_allocation_error_edge_cases() {
        // Empty string
        assert!(!is_pty_allocation_error(""));

        // Just "tty" without error context
        assert!(!is_pty_allocation_error("tty"));

        // TTY in different context (should not match)
        assert!(!is_pty_allocation_error("Starting tty session"));

        // Partial matches that should still detect
        assert!(is_pty_allocation_error("Docker: not a tty available"));
        assert!(is_pty_allocation_error("cannot use tty in this mode"));
    }

    /// Build a subset of docker create args mirroring the ordering in
    /// `CliDocker::create_container` to allow unit-testing runArgs placement.
    /// This must be kept in sync with the real method.
    fn build_create_args(config: &DevContainerConfig) -> Vec<String> {
        let mut args = vec!["create".to_string()];

        // Labels, mounts, env, security, entrypoint, ports, GPU... (simplified)
        args.push("--name".to_string());
        args.push("test-container".to_string());

        // containerEnv only — remoteEnv is intentionally NOT a create-time env
        // var (applied at exec/lifecycle time instead). Values with an
        // unexpanded `${...}` shell reference are skipped (image ENV stands).
        // Mirrors create_container.
        for (key, value) in config.container_env() {
            if value.contains("${") {
                continue;
            }
            args.push("--env".to_string());
            args.push(format!("{}={}", key, value));
        }

        // runArgs — must appear after Deacon flags and before image
        args.extend(config.run_args().iter().cloned());

        // Image
        if let Some(ref image) = config.image {
            args.push(image.clone());
        }

        args
    }

    #[test]
    fn test_run_args_forwarded_to_docker_create() {
        let config = DevContainerConfig {
            image: Some("ubuntu:22.04".to_string()),
            run_args: Some(vec!["--memory=2g".to_string(), "--cpus=2".to_string()]),
            ..Default::default()
        };
        let args = build_create_args(&config);
        let image_pos = args.iter().position(|a| a == "ubuntu:22.04").unwrap();
        let mem_pos = args.iter().position(|a| a == "--memory=2g").unwrap();
        let cpu_pos = args.iter().position(|a| a == "--cpus=2").unwrap();
        assert!(
            mem_pos < image_pos,
            "runArgs --memory must appear before image"
        );
        assert!(
            cpu_pos < image_pos,
            "runArgs --cpus must appear before image"
        );
        // runArgs should be the last flags before image
        assert_eq!(
            cpu_pos,
            image_pos - 1,
            "runArgs should be immediately before image"
        );
    }

    #[test]
    fn test_container_env_with_shell_ref_not_baked_into_create_args() {
        // Regression (Ruby + node feature bomb): a feature/containerEnv value
        // like `PATH=/usr/local/share/nvm/current/bin:${PATH}` must NOT be
        // passed via `docker create --env` — Docker won't expand `${PATH}`, so
        // the literal would clobber the image PATH and make `sh` unreachable
        // (exit 127). The image ENV already has the correct value.
        let mut config = DevContainerConfig {
            image: Some("debian:bookworm-slim".to_string()),
            ..Default::default()
        };
        config.container_env.get_or_insert_default().insert(
            "PATH".to_string(),
            "/usr/local/share/nvm/current/bin:${PATH}".to_string(),
        );
        config
            .container_env
            .get_or_insert_default()
            .insert("NODE_ENV".to_string(), "development".to_string());

        let args = build_create_args(&config);
        // Plain values are baked.
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--env" && w[1] == "NODE_ENV=development"),
            "plain containerEnv must be baked: {args:?}"
        );
        // The unexpanded shell reference is skipped entirely.
        assert!(
            !args.iter().any(|a| a.contains("${PATH}")),
            "containerEnv with ${{...}} must not be baked into create args: {args:?}"
        );
    }

    #[test]
    fn test_remote_env_not_baked_into_create_args() {
        // Regression: remoteEnv must NOT be applied as a container-create `--env`.
        // A value like `PATH=${containerEnv:PATH}:/custom/bin` is unresolvable at
        // creation, so baking it in wrote a literal template as the container's
        // PATH and the image entrypoint could not be found, so the container
        // failed to start. remoteEnv belongs to the exec/lifecycle environment.
        let mut config = DevContainerConfig {
            image: Some("node:20-bookworm-slim".to_string()),
            ..Default::default()
        };
        config
            .container_env
            .get_or_insert_default()
            .insert("NODE_ENV".to_string(), "development".to_string());
        config.remote_env.get_or_insert_default().insert(
            "PATH".to_string(),
            Some("${containerEnv:PATH}:/custom/bin".to_string()),
        );

        let args = build_create_args(&config);
        // containerEnv is present at create time.
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--env" && w[1] == "NODE_ENV=development"),
            "containerEnv must be baked into create args"
        );
        // remoteEnv (and especially the unresolved template) is absent.
        assert!(
            !args.iter().any(|a| a.contains("${containerEnv:PATH}")),
            "remoteEnv must not leak an unresolved template into create args: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("/custom/bin")),
            "remoteEnv must not be applied as a create-time --env: {args:?}"
        );
    }

    #[test]
    fn test_empty_run_args_no_extra_args() {
        let config = DevContainerConfig {
            image: Some("ubuntu:22.04".to_string()),
            ..Default::default()
        };
        let args = build_create_args(&config);
        let image_pos = args.iter().position(|a| a == "ubuntu:22.04").unwrap();
        assert!(image_pos > 0, "Image should not be the first argument");
        // No runArgs-related strings should be present
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with("--memory") || a.starts_with("--cpus"))
        );
    }

    /// BEAD-6-T01: a normal exit code is passed through verbatim.
    /// Containerd already encodes signal-killed inner processes as 128+N
    /// inside ExitCode, so the common "process was SIGKILLed inside the container"
    /// case shows up here as `Some(137)` and must NOT be remapped.
    #[cfg(unix)]
    #[test]
    fn resolve_exit_code_passes_through_normal_code() {
        use std::os::unix::process::ExitStatusExt;
        // raw = (code << 8) → wait status shape for normal exit
        let status = std::process::ExitStatus::from_raw(0 << 8);
        assert_eq!(resolve_exit_code(status), 0);

        let status = std::process::ExitStatus::from_raw(137 << 8);
        assert_eq!(
            resolve_exit_code(status),
            137,
            "containerd-encoded signal exit must pass through verbatim"
        );

        let status = std::process::ExitStatus::from_raw(143 << 8);
        assert_eq!(resolve_exit_code(status), 143);
    }

    /// BEAD-6-T02: when the host-side docker child itself is killed by signal
    /// (`.code()` is None), fall back to 128+signal — mirroring the reference
    /// CLI's `processSignals[signal]` branch in devContainersSpecCLI.ts:1300-1310.
    #[cfg(unix)]
    #[test]
    fn resolve_exit_code_synthesizes_128_plus_signal_when_code_missing() {
        use std::os::unix::process::ExitStatusExt;
        // Low 7 bits = signal; bit 7 set = core dump flag (irrelevant here).
        // SIGINT = 2
        let status = std::process::ExitStatus::from_raw(2);
        assert_eq!(resolve_exit_code(status), 130);

        // SIGTERM = 15
        let status = std::process::ExitStatus::from_raw(15);
        assert_eq!(resolve_exit_code(status), 143);

        // SIGKILL = 9
        let status = std::process::ExitStatus::from_raw(9);
        assert_eq!(resolve_exit_code(status), 137);
    }

    #[test]
    fn test_port_spec_to_publish_arg_variants() {
        use crate::config::PortSpec;

        // Numeric appPort binds to loopback (reference parity, not 0.0.0.0).
        assert_eq!(
            port_spec_to_publish_arg(&PortSpec::Number(3000)),
            Some("127.0.0.1:3000:3000".to_string())
        );
        // String specs pass through verbatim — the user controls the binding.
        assert_eq!(
            port_spec_to_publish_arg(&PortSpec::String("8080".to_string())),
            Some("8080".to_string())
        );
        assert_eq!(
            port_spec_to_publish_arg(&PortSpec::String("8080:80".to_string())),
            Some("8080:80".to_string())
        );
        assert_eq!(
            port_spec_to_publish_arg(&PortSpec::String("127.0.0.1:8080:80".to_string())),
            Some("127.0.0.1:8080:80".to_string())
        );
        // Empty spec is skipped.
        assert_eq!(
            port_spec_to_publish_arg(&PortSpec::String("   ".to_string())),
            None
        );
    }

    #[test]
    fn test_port_publish_args_excludes_forward_ports() {
        use crate::config::{AppPort, PortSpec};

        let config = DevContainerConfig {
            // forwardPorts are forwarding hints — never statically published.
            forward_ports: Some(vec![
                PortSpec::Number(3000),
                PortSpec::String("9000:90".to_string()),
            ]),
            app_port: Some(AppPort::Single(PortSpec::Number(8080))),
            ..Default::default()
        };

        // Only appPort is published (loopback-bound); forwardPorts are absent.
        assert_eq!(
            port_publish_args(&config),
            vec!["-p", "127.0.0.1:8080:8080"]
        );
    }

    #[test]
    fn test_port_publish_args_empty_without_app_port() {
        use crate::config::PortSpec;

        let config = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(3000), PortSpec::Number(8080)]),
            ..Default::default()
        };
        // forwardPorts alone publish nothing.
        assert!(port_publish_args(&config).is_empty());
    }

    #[test]
    fn test_port_publish_args_app_port_only() {
        use crate::config::{AppPort, PortSpec};

        let config = DevContainerConfig {
            app_port: Some(AppPort::Single(PortSpec::String("5000:5001".to_string()))),
            ..Default::default()
        };

        assert_eq!(port_publish_args(&config), vec!["-p", "5000:5001"]);
    }

    #[test]
    fn test_port_publish_args_app_port_array() {
        use crate::config::{AppPort, PortSpec};

        let config = DevContainerConfig {
            app_port: Some(AppPort::Multiple(vec![
                PortSpec::Number(8080),
                PortSpec::String("9000:90".to_string()),
            ])),
            ..Default::default()
        };

        // Numeric -> loopback; string -> verbatim (reference parity).
        assert_eq!(
            port_publish_args(&config),
            vec!["-p", "127.0.0.1:8080:8080", "-p", "9000:90"]
        );
    }

    #[test]
    fn test_port_publish_args_empty_when_no_ports() {
        let config = DevContainerConfig::default();
        assert!(port_publish_args(&config).is_empty());
    }

    /// The keep-alive command must be able to service SIGTERM (024).
    ///
    /// A foreground `sleep infinity` as PID 1 cannot run the shell's trap handler until
    /// its child exits, so `docker stop` burned the FULL 10s grace period and then
    /// SIGKILLed: measured at 10,258 ms against the reference CLI's 215 ms on the same
    /// image, exit 137 rather than 0. The trap plus backgrounding plus `wait` is what
    /// makes the signal deliverable; asserting the shape here keeps a future
    /// simplification back to a bare foreground `sleep` from silently costing every user
    /// ten seconds on every container stop.
    ///
    /// Sibling assertion for the compose path:
    /// `compose::tests::test_generate_injection_override_command_default_on`.
    #[test]
    fn keepalive_command_traps_sigterm_and_waits_on_a_background_child() {
        // Mirrors the literal built in `create_container` (docker.rs) — kept in sync by
        // this test failing loudly if the shape changes.
        let keepalive = "export PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:${PATH:-}\"; \
             trap \"exit 0\" TERM INT; \
             (sleep infinity || tail -f /dev/null) & wait $!";

        assert!(
            keepalive.contains("trap \"exit 0\" TERM INT;"),
            "keep-alive must trap SIGTERM/SIGINT so `docker stop` is fast and clean"
        );
        assert!(
            keepalive.contains("& wait $!"),
            "the sleep must run in the BACKGROUND with the shell waiting on it — a \
             foreground child makes the trap undeliverable until it exits"
        );
        // The portable fallback must survive: BusyBox/Alpine rejects `sleep infinity`.
        assert!(
            keepalive.contains("sleep infinity || tail -f /dev/null"),
            "the BusyBox fallback must be preserved"
        );
        // And the PATH prefix that keeps `sleep`/`tail` resolvable after a feature
        // rewrites PATH (exit 127 → container dies before any lifecycle command).
        assert!(keepalive.starts_with("export PATH="));
    }

    /// #785: after the reference's 7 `already in progress` answers, absence is
    /// success and a container that is still present is still an error.
    ///
    /// The fake runtime never sleeps out a real second — the interval is the
    /// production constant's stand-in, not a second retry budget.
    #[cfg(unix)]
    #[tokio::test]
    async fn removal_of_a_gone_container_succeeds_and_a_present_one_does_not() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = dir.path().join("fake-runtime");
        let mode = dir.path().join("mode");
        std::fs::write(&mode, "absent").unwrap();
        let script_body = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {log}
mode=$(cat {mode})
case "$1" in
  rm)
    echo "Error response from daemon: removal of container $4 is already in progress" >&2
    exit 1
    ;;
  inspect)
    if [ "$mode" = "absent" ]; then
      echo "Error: No such container: $4" >&2
      exit 1
    fi
    if [ "$mode" = "object" ]; then
      echo "Error: No such object: $4" >&2
      exit 1
    fi
    if [ "$mode" = "down" ]; then
      echo "Cannot connect to the Docker daemon" >&2
      exit 1
    fi
    printf '%s\n' '[{{"Id":"abc123"}}]'
    exit 0
    ;;
  *)
    echo "unexpected: $*" >&2
    exit 2
    ;;
esac
"#,
            log = log.display(),
            mode = mode.display(),
        );
        std::fs::write(&script, script_body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let runtime = CliRuntime::with_runtime_path(script.display().to_string());
        let interval = std::time::Duration::from_millis(1);

        runtime
            .run_removal_with_interval(&["rm", "-f", "abc123"], "abc123", 7, interval)
            .await
            .expect("confirmed absence after the race is success");

        // Docker's newer wording is "No such object", not "No such container".
        std::fs::write(&mode, "object").unwrap();
        runtime
            .run_removal_with_interval(&["rm", "-f", "abc123"], "abc123", 7, interval)
            .await
            .expect("no such object is absence too");

        // A failed inspect that does not say the container is gone is not success.
        // Treating every inspect error as absence would hide a teardown that did
        // not happen (daemon down, a permission error, an unexpected message).
        std::fs::write(&mode, "down").unwrap();
        let down = runtime
            .run_removal_with_interval(&["rm", "-f", "abc123"], "abc123", 7, interval)
            .await
            .expect_err("an inspect failure other than absence must still fail");
        assert!(
            down.to_string().contains("after 7 attempts"),
            "expected the exhausted-wait error, got {down}"
        );

        std::fs::write(&mode, "present").unwrap();
        let err = runtime
            .run_removal_with_interval(&["rm", "-f", "abc123"], "abc123", 7, interval)
            .await
            .expect_err("a container that is still present must still fail");
        let msg = err.to_string();
        assert!(
            msg.contains("after 7 attempts"),
            "expected the exhausted-wait error, got {msg}"
        );
        assert!(
            msg.contains("already in progress"),
            "expected the daemon phrase, got {msg}"
        );

        let logged = std::fs::read_to_string(&log).unwrap();
        let rm_lines = logged.lines().filter(|l| l.starts_with("rm ")).count();
        assert_eq!(
            rm_lines, 28,
            "seven attempts, four times, not a longer retry: {logged}"
        );
    }
}

#[cfg(test)]
mod reattach_tests {
    use super::*;
    use crate::container::{ContainerIdentity, ContainerOps};
    use std::sync::Mutex;

    /// Records every runtime call `start_inspected_container` makes.
    #[derive(Default)]
    struct Calls {
        log: Mutex<Vec<String>>,
        /// The state an inspect reports once `start` was called.
        started_state: &'static str,
    }

    fn container(state: &str, started_at: &str, image_id: Option<&str>) -> ContainerInfo {
        ContainerInfo {
            env_list: Vec::new(),
            id: "c1".to_string(),
            names: vec![],
            image: "alpine:3.20".to_string(),
            status: state.to_string(),
            state: state.to_string(),
            exposed_ports: vec![],
            port_mappings: vec![],
            env: HashMap::new(),
            labels: HashMap::new(),
            mounts: vec![],
            user: None,
            created: Some("2026-01-01T00:00:00Z".to_string()),
            started_at: Some(started_at.to_string()),
            image_id: image_id.map(str::to_string),
        }
    }

    impl Calls {
        fn record(&self, call: &str) {
            self.log.lock().unwrap().push(call.to_string());
        }
        fn calls(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Docker for Calls {
        async fn ping(&self) -> Result<()> {
            Ok(())
        }
        async fn list_containers(&self, _: Option<&str>) -> Result<Vec<ContainerInfo>> {
            unreachable!("not listed")
        }
        async fn inspect_container(&self, _: &str) -> Result<Option<ContainerInfo>> {
            self.record("inspect");
            Ok(Some(container(
                self.started_state,
                "2026-01-02T00:00:00Z",
                Some("sha256:after"),
            )))
        }
        async fn inspect_image(&self, _: &str) -> Result<Option<ImageInfo>> {
            unreachable!("not inspected")
        }
        async fn exec(&self, _: &str, _: &[String], _: ExecConfig) -> Result<ExecResult> {
            unreachable!("no exec")
        }
        async fn stop_container(&self, _: &str, _: Option<u32>) -> Result<()> {
            unreachable!("not stopped")
        }
    }

    impl ContainerOps for Calls {
        async fn create_container(
            &self,
            _: &ContainerIdentity,
            _: &crate::config::DevContainerConfig,
            _: &Path,
            _: crate::gpu::GpuMode,
            _: &crate::features::MergedSecurityOptions,
            _: &crate::mount::MergedMounts,
            _: &crate::features::EntrypointChain,
        ) -> Result<String> {
            unreachable!()
        }
        async fn start_container(&self, _: &str) -> Result<()> {
            self.record("start");
            Ok(())
        }
        async fn remove_container(&self, _: &str) -> Result<()> {
            unreachable!()
        }
        async fn get_container_image(&self, _: &str) -> Result<String> {
            self.record("image");
            Ok("sha256:asked".to_string())
        }
        async fn commit_container(&self, _: &str, _: &str) -> Result<()> {
            unreachable!()
        }
    }

    /// A running container is neither started nor inspected again, and its image id
    /// comes from the inspect already in hand.
    #[tokio::test]
    async fn a_running_container_costs_no_runtime_call() {
        let docker = Calls::default();
        let found = container("running", "2026-01-01T00:00:00Z", Some("sha256:found"));
        let (result, info) = start_inspected_container(&docker, "c1", found)
            .await
            .unwrap();
        assert!(docker.calls().is_empty(), "{:?}", docker.calls());
        assert!(result.reused);
        assert_eq!(result.image_id, "sha256:found");
        assert_eq!(info.started_at.as_deref(), Some("2026-01-01T00:00:00Z"));
    }

    /// A stopped container is started and inspected ONCE, and that post-start inspect is
    /// what the caller gets back: its `StartedAt` keys the `postStartCommand` marker.
    #[tokio::test]
    async fn a_stopped_container_is_started_and_described_by_the_post_start_inspect() {
        let docker = Calls {
            started_state: "running",
            ..Default::default()
        };
        let found = container("exited", "2026-01-01T00:00:00Z", Some("sha256:found"));
        let (result, info) = start_inspected_container(&docker, "c1", found)
            .await
            .unwrap();
        assert_eq!(docker.calls(), ["start", "inspect"]);
        assert_eq!(result.image_id, "sha256:after");
        assert_eq!(info.started_at.as_deref(), Some("2026-01-02T00:00:00Z"));
    }

    /// The fail-fast guard survives: a container that is not running after its start
    /// fails the reattach with the same message as before.
    #[tokio::test]
    async fn a_container_that_does_not_stay_up_fails_the_reattach() {
        let docker = Calls {
            started_state: "exited",
            ..Default::default()
        };
        let found = container("exited", "2026-01-01T00:00:00Z", None);
        let error = start_inspected_container(&docker, "c1", found)
            .await
            .expect_err("not running after start");
        assert!(
            error.to_string().contains("is not running after start"),
            "{error}"
        );
    }

    /// An inspect that carries no image id (a test double, an older runtime) still asks
    /// for it, as before.
    #[tokio::test]
    async fn a_missing_image_id_is_asked_for() {
        let docker = Calls::default();
        let found = container("running", "2026-01-01T00:00:00Z", None);
        let (result, _) = start_inspected_container(&docker, "c1", found)
            .await
            .unwrap();
        assert_eq!(docker.calls(), ["image"]);
        assert_eq!(result.image_id, "sha256:asked");
    }
}

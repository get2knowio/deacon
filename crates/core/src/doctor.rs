//! Doctor command implementation for environment diagnostics and support bundles
//!
//! This module provides functionality to collect system information, Docker details,
//! configuration discovery results, and create support bundles for troubleshooting.

use crate::errors::{DeaconError, IoError, Result};
use crate::runtime::{RuntimeFactory, RuntimeKind};
use bytesize::ByteSize;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tracing::{debug, info, warn};

/// Write one redacted line to `$out`, returning early with the write error.
///
/// Writes to a caller-supplied `io::Write` rather than `println!`, so a closed
/// stdout is an error for the caller to report, never a panic (#867).
macro_rules! writeln_redacted {
    ($out:expr_2021, $config:expr_2021, $fmt:expr_2021) => {
        let output = format!($fmt);
        let redacted = crate::redaction::redact_if_enabled(&output, $config);
        writeln!($out, "{}", redacted)?;
    };
    ($out:expr_2021, $config:expr_2021, $fmt:expr_2021, $($arg:tt)*) => {
        let output = format!($fmt, $($arg)*);
        let redacted = crate::redaction::redact_if_enabled(&output, $config);
        writeln!($out, "{}", redacted)?;
    };
}

/// Simple context for doctor command
#[derive(Debug, Clone)]
pub struct DoctorContext {
    /// Workspace folder path
    pub workspace_folder: Option<PathBuf>,
    /// Configuration file path
    pub config: Option<PathBuf>,
    /// Container runtime selected by the global `--runtime` flag (already
    /// resolved against `DEACON_CONTAINER_RUNTIME` by clap's `env=` at the CLI
    /// tier), or `None` for the default.
    ///
    /// `doctor` probes THIS runtime. Reporting one runtime while probing
    /// another is the defect this field exists to prevent (#516).
    pub runtime: Option<RuntimeKind>,
    /// Host-side user data folder. `None` uses the default `~/.deacon` root.
    /// Doctor only reads the trust store; it never adds or removes entries.
    pub user_data_folder: Option<PathBuf>,
    /// Strict mode this invocation resolved to (`--strict` > `DEACON_STRICT` >
    /// the `strict` setting > reference; #916), or the reason it could not be
    /// resolved (a corrupt settings file). Doctor reports it, never fails on it.
    pub strictness: std::result::Result<crate::strict::Strictness, String>,
}

/// Doctor information collected from the system
#[derive(Debug, Serialize, Deserialize)]
pub struct DoctorInfo {
    /// CLI version information
    pub cli_version: String,
    /// Host operating system details
    pub host_os: HostOsInfo,
    /// Platform support information
    pub platform: PlatformInfo,
    /// Docker version and status
    pub docker_info: DockerDiagnostics,
    /// Available disk space information
    pub disk_space: DiskSpaceInfo,
    /// Configuration discovery results
    pub config_discovery: ConfigDiscoveryInfo,
    /// Available features list
    pub features: Vec<String>,
    /// Last build hash if available
    pub last_build_hash: Option<String>,
    /// Cache statistics
    pub cache_stats: CacheStats,
    /// Environment information
    pub environment: EnvironmentInfo,
    /// Runtime configuration details
    pub runtime_config: RuntimeConfig,
    /// System resource usage
    pub resources: ResourceInfo,
    /// Read-only summary of the persisted workspace-trust allowlist.
    ///
    /// Diagnostic only: doctor never writes the trust store.
    #[serde(default)]
    pub trust_store: TrustStoreSummary,
    /// Resolved strict mode (#916): `reference` (the default) or `strict`.
    #[serde(default)]
    pub strict_mode: StrictModeSummary,
    /// Capability probes. Each entry is `pass`, `fail`, or `skip` with a cause.
    ///
    /// A skip is never reported as a pass, and a missing tool does not fail the
    /// whole `doctor` command.
    #[serde(default)]
    pub probes: Vec<DoctorProbe>,
}

/// One named capability check (runtime, context, socket, BuildKit, Compose).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorProbe {
    /// Stable name: `runtime`, `context`, `socket`, `buildkit`, `compose`.
    pub name: String,
    /// `pass`, `fail`, or `skip`.
    pub status: String,
    /// Version string or the skip/fail cause.
    pub detail: String,
    /// Optional human hint. Omitted when there is nothing to add.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

impl DoctorProbe {
    fn pass(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            status: "pass".to_string(),
            detail: detail.into(),
            remediation: None,
        }
    }

    fn fail(name: &str, detail: impl Into<String>, remediation: Option<String>) -> Self {
        Self {
            name: name.to_string(),
            status: "fail".to_string(),
            detail: detail.into(),
            remediation,
        }
    }

    fn skip(name: &str, detail: impl Into<String>, remediation: Option<String>) -> Self {
        Self {
            name: name.to_string(),
            status: "skip".to_string(),
            detail: detail.into(),
            remediation,
        }
    }
}

/// Read-only view of `{user_data_folder}/trusted_workspaces.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustStoreSummary {
    /// Path of the trust store that was read.
    pub path: String,
    /// Number of persisted workspace entries. Zero when the file is missing
    /// or unreadable.
    pub entry_count: usize,
    /// Set when the store could not be read (corrupt JSON or I/O). Absent
    /// when the store is missing (treated as empty) or readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The strict mode a run would use (#916).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StrictModeSummary {
    /// `reference` (match the reference CLI, warn on tolerated mistakes) or
    /// `strict` (reject them). `unknown` when it could not be resolved.
    pub mode: String,
    /// Set when the mode could not be resolved (e.g. a corrupt settings file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for StrictModeSummary {
    fn default() -> Self {
        Self::from_resolved(&Ok(crate::strict::Strictness::Reference))
    }
}

impl StrictModeSummary {
    /// Summarize a resolution result.
    pub fn from_resolved(
        resolved: &std::result::Result<crate::strict::Strictness, String>,
    ) -> Self {
        match resolved {
            Ok(crate::strict::Strictness::Reference) => Self {
                mode: "reference".to_string(),
                error: None,
            },
            Ok(crate::strict::Strictness::Strict) => Self {
                mode: "strict".to_string(),
                error: None,
            },
            Err(e) => Self {
                mode: "unknown".to_string(),
                error: Some(e.clone()),
            },
        }
    }
}

/// Host operating system information
#[derive(Debug, Serialize, Deserialize)]
pub struct HostOsInfo {
    pub name: String,
    pub version: String,
    pub arch: String,
}

/// Platform support information
#[derive(Debug, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub platform_type: String,
    pub is_wsl: bool,
    pub supports_full_capabilities: bool,
    pub supports_full_user_remapping: bool,
    pub needs_docker_desktop_path_conversion: bool,
}

/// Docker diagnostics information
#[derive(Debug, Serialize, Deserialize)]
pub struct DockerDiagnostics {
    /// The runtime CLI these facts were probed from, e.g. `docker` or `podman`.
    ///
    /// The JSON key of the block itself stays `docker_info` (renaming it would
    /// break every consumer of `doctor --json`), so this field is what makes
    /// the block self-describing when `--runtime podman` selected something
    /// else. It always agrees with `runtime_config.container_runtime` — both
    /// come from the one runtime the CLI resolved.
    #[serde(default)]
    pub runtime: String,
    pub installed: bool,
    pub version: Option<String>,
    pub daemon_running: bool,
    pub info_summary: Option<DockerInfoSummary>,
    /// Probes that produced no value, each with the reason why.
    ///
    /// Omitted when every probe reported — an always-present empty list would
    /// say nothing. See [`SkippedProbe`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_probes: Vec<SkippedProbe>,
}

/// A diagnostic probe that produced no value, and why.
///
/// `doctor` shells out to the container runtime for several facts, and any of
/// those calls can take unbounded time on a loaded daemon. Every one of them is
/// therefore bounded by [`PROBE_TIMEOUT`]. A probe that is bounded out, fails,
/// or cannot be launched is **reported here** — never silently omitted, and
/// never replaced with a fabricated value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkippedProbe {
    /// Stable probe identifier, e.g. `docker_info`.
    pub probe: String,
    /// Always `"skipped"`, so an entry read on its own is self-describing.
    pub status: String,
    /// Why the probe produced nothing, e.g.
    /// ``"`docker info --format json` exceeded the 10s probe timeout"``.
    pub reason: String,
}

impl SkippedProbe {
    /// Record a skipped probe. Construction is also the point where the skip is
    /// logged, so a skip can never be reported in the output without also being
    /// audible in the logs.
    fn new(probe: impl Into<String>, reason: impl Into<String>) -> Self {
        let probe = probe.into();
        let reason = reason.into();
        warn!(probe = %probe, reason = %reason, "doctor probe skipped");
        Self {
            probe,
            status: "skipped".to_string(),
            reason,
        }
    }
}

/// Summarized Docker info (not full docker info to avoid sensitive data)
#[derive(Debug, Serialize, Deserialize)]
pub struct DockerInfoSummary {
    pub containers_running: Option<u32>,
    pub containers_paused: Option<u32>,
    pub containers_stopped: Option<u32>,
    pub images: Option<u32>,
    pub server_version: Option<String>,
    pub storage_driver: Option<String>,
}

/// Disk space information
#[derive(Debug, Serialize, Deserialize)]
pub struct DiskSpaceInfo {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    /// Error message if disk space check failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Configuration discovery information
#[derive(Debug, Serialize, Deserialize)]
pub struct ConfigDiscoveryInfo {
    pub config_files_found: Vec<String>,
    pub workspace_folder: Option<String>,
    pub primary_config: Option<String>,
}

/// Cache statistics
#[derive(Debug, Serialize, Deserialize)]
pub struct CacheStats {
    pub docker_cache_size: Option<u64>,
    pub build_cache_size: Option<u64>,
}

/// Environment information
#[derive(Debug, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    /// Selected environment variables (redacted values for sensitive ones)
    pub variables: std::collections::HashMap<String, String>,
    /// Shell information
    pub shell: Option<String>,
    /// User home directory
    pub home: Option<String>,
    /// Path environment variable
    pub path: Option<String>,
}

/// Runtime configuration details
#[derive(Debug, Serialize, Deserialize)]
pub struct RuntimeConfig {
    /// Log level setting
    pub log_level: String,
    /// Log format (json or text)
    pub log_format: String,
    /// Redaction enabled status
    pub redaction_enabled: bool,
    /// Container runtime (docker, podman, etc)
    pub container_runtime: String,
}

/// System resource usage information
#[derive(Debug, Serialize, Deserialize)]
pub struct ResourceInfo {
    /// Total system memory in bytes
    pub total_memory: u64,
    /// Available system memory in bytes
    pub available_memory: u64,
    /// CPU count
    pub cpu_count: usize,
    /// System load average (1, 5, 15 minutes) - Linux/macOS only
    pub load_average: Option<(f64, f64, f64)>,
}

/// Wall-clock bound for a single `doctor` probe that shells out to the
/// container runtime.
///
/// Matches the container environment probe's existing bound
/// ([`crate::container_env_probe`]'s `probe_timeout`), so deacon has one answer
/// to "how long may a diagnostic probe take".
///
/// Sized against measurement rather than taste (#507). On the daemon that
/// motivated the bound — ~4.1k images, ~300 volumes, 81 containers —
/// `docker info` and `docker version` each cost ~0.3s, so 10s leaves better
/// than an order of magnitude of headroom: a far more loaded daemon still
/// reports rather than being skipped. It also keeps `doctor`'s worst case at
/// three bounded probes (~30s) instead of unbounded, comfortably inside the
/// parity suite's 120s per-invocation limit.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for a killed probe to be reaped before handing it to
/// tokio's orphan reaper. SIGKILL is prompt unless the child is stuck in
/// uninterruptible sleep, which is exactly the case this bound exists for.
const REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// Cap on how much of a probe's output is read.
///
/// The probes read small JSON documents; anything beyond this is a runtime
/// misbehaving, and reading it unbounded would put megabytes into a diagnostic
/// report (and, via `reason`, into a support bundle).
const MAX_PROBE_OUTPUT: u64 = 1 << 20;

/// Outcome of a bounded probe process.
enum ProbeOutcome {
    /// The process exited within the bound.
    Completed {
        status: std::process::ExitStatus,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The process exceeded the bound and was killed and reaped.
    TimedOut,
}

/// What a bounded probe produced: a value, or the reason there is none.
enum Probed<T> {
    /// The probe reported.
    Value(T),
    /// The probe ran (or was launched) but produced nothing usable.
    Skipped(SkippedProbe),
    /// The program could not be launched at all — the runtime CLI is absent.
    NotLaunched(String),
}

/// Run `program args…` with a hard wall-clock bound.
///
/// The single place `doctor` shells out to a subprocess. Two properties matter
/// and neither is free:
///
/// * **On timeout the child is killed _and reaped_.** [`tokio::process::Child::kill`]
///   signals and then waits, so a hung daemon call leaves no zombie behind.
/// * **stdout and stderr are drained concurrently with the wait.** Waiting on
///   exit without reading the pipes deadlocks any process that outfills a pipe
///   buffer.
async fn run_bounded_probe(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<ProbeOutcome> {
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    // `spawn` with piped stdio always populates these; a missing pipe is an I/O
    // condition to report, not something to unwrap.
    // Capped so a runtime that floods a pipe cannot put megabytes into a
    // diagnostic report (and, via `reason`, into a support bundle).
    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("probe stdout pipe missing"))?
        .take(MAX_PROBE_OUTPUT);
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("probe stderr pipe missing"))?
        .take(MAX_PROBE_OUTPUT);

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    let waited = tokio::time::timeout(timeout, async {
        let (out, err, status) = tokio::join!(
            stdout_pipe.read_to_end(&mut stdout),
            stderr_pipe.read_to_end(&mut stderr),
            child.wait(),
        );
        out?;
        err?;
        status
    })
    .await;

    match waited {
        Ok(Ok(status)) => Ok(ProbeOutcome::Completed {
            status,
            stdout,
            stderr,
        }),
        Ok(Err(e)) => Err(e),
        Err(_elapsed) => {
            // Kill AND reap in one call: `kill` sends SIGKILL then waits. The
            // wait is itself bounded, because it is the last thing in this
            // module that could block forever — a child wedged in uninterruptible
            // sleep (a dead `DOCKER_HOST` over a stuck mount) never reaps. If
            // that bound trips, `kill_on_drop` hands the corpse to tokio's
            // orphan reaper instead, so it is still collected, just not here.
            match tokio::time::timeout(REAP_TIMEOUT, child.kill()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => debug!("Failed to reap timed-out probe `{}`: {}", program, e),
                Err(_) => debug!(
                    "Timed-out probe `{}` did not reap within {:?}; leaving it to kill_on_drop",
                    program, REAP_TIMEOUT
                ),
            }
            Ok(ProbeOutcome::TimedOut)
        }
    }
}

/// Run a bounded probe and reduce it to its stdout bytes or a recorded skip.
///
/// Every `doctor` runtime probe goes through here, so the skip vocabulary
/// (timeout, non-zero exit, absent binary) is written once.
async fn probe_stdout(
    probe: &str,
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Probed<Vec<u8>> {
    let display = format!(
        "`{}`",
        std::iter::once(program)
            .chain(args.iter().copied())
            .collect::<Vec<_>>()
            .join(" ")
    );
    match run_bounded_probe(program, args, timeout).await {
        Ok(ProbeOutcome::Completed { status, stdout, .. }) if status.success() => {
            Probed::Value(stdout)
        }
        Ok(ProbeOutcome::Completed { status, stderr, .. }) => Probed::Skipped(SkippedProbe::new(
            probe,
            format!(
                "{} exited with {}: {}",
                display,
                status,
                summarize_stderr(&stderr)
            ),
        )),
        // `{:?}` on a `Duration` renders "10s" / "250ms" — the bound is stated
        // in the reason so the reader can tell a slow daemon from a broken one.
        Ok(ProbeOutcome::TimedOut) => Probed::Skipped(SkippedProbe::new(
            probe,
            format!("{} exceeded the {:?} probe timeout", display, timeout),
        )),
        // Only an ABSENT (or unexecutable) binary means "the runtime is not
        // installed" — that verdict makes `doctor` report `installed: false`,
        // so it must not absorb every other I/O condition. A fork failure under
        // load or a broken pipe mid-read is a probe that FAILED, and gets
        // reported as such rather than silently reclassified.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            Probed::NotLaunched(format!("{} could not be launched: {}", display, e))
        }
        Err(e) => Probed::Skipped(SkippedProbe::new(
            probe,
            format!("{} failed: {}", display, e),
        )),
    }
}

/// Reduce a probe's stderr to a bounded, single-line fragment for its reason.
///
/// The reason string travels into `--json`, the text report and the support
/// bundle, so an unbounded copy of a noisy runtime's stderr would land in all
/// three. Keep the tail short enough to read.
fn summarize_stderr(stderr: &[u8]) -> String {
    const MAX_REASON_STDERR: usize = 512;

    let text = String::from_utf8_lossy(stderr);
    let trimmed = text.trim();
    match trimmed.char_indices().nth(MAX_REASON_STDERR) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

/// Run the doctor command to collect diagnostics and optionally create a bundle
///
/// The report is written to `out` (the binary passes stdout). A failed write,
/// such as a closed stdout, is returned as [`DeaconError::Output`] instead of
/// panicking the way `println!` would (#867).
pub async fn run_doctor(
    json_output: bool,
    bundle_path: Option<PathBuf>,
    context: DoctorContext,
    redaction_config: crate::redaction::RedactionConfig,
    out: &mut (dyn Write + Send),
) -> Result<()> {
    info!("Running diagnostics...");

    // Collect all diagnostic information. A failure before the document is
    // printed still owes a JSON document when `--json` was requested.
    let mut doctor_info = match collect_diagnostics(&context).await {
        Ok(info) => info,
        Err(e) => {
            if json_output {
                emit_doctor_json_error(out, &e.to_string());
            }
            return Err(e);
        }
    };
    // Strip URL-embedded credentials before any serialization path. Registered
    // redaction alone is not enough — env credentials are often unregistered.
    sanitize_doctor_info_credentials(&mut doctor_info);

    // Output results with redaction applied
    if json_output {
        let json_output = match serde_json::to_string_pretty(&doctor_info) {
            Ok(json) => json,
            Err(e) => {
                let message = format!("Failed to serialize doctor info to JSON: {e}");
                emit_doctor_json_error(out, &message);
                return Err(DeaconError::Internal(
                    crate::errors::InternalError::Generic { message },
                ));
            }
        };
        // Apply redaction to JSON output
        let redacted_output = crate::redaction::redact_if_enabled(&json_output, &redaction_config);
        writeln!(out, "{}", redacted_output)
            .and_then(|()| out.flush())
            .map_err(|e| DeaconError::Output(IoError::Write(e)))?;
    } else {
        write_text_output_with_redaction(out, &doctor_info, &redaction_config)
            .map_err(|e| DeaconError::Output(IoError::Write(e)))?;
    }

    // Create bundle if requested. The diagnostic document is already on stdout
    // in JSON mode, so a bundle failure must not print a second document.
    if let Some(bundle_path) = bundle_path {
        let bundle_path_clone = bundle_path.clone();
        create_support_bundle(doctor_info, bundle_path, &context, redaction_config).await?;
        info!("Support bundle created at: {}", bundle_path_clone.display());
    }

    Ok(())
}

fn emit_doctor_json_error(out: &mut dyn Write, message: &str) {
    let doc = serde_json::json!({
        "outcome": "error",
        "message": message,
        "description": message,
    });
    if let Ok(json) = serde_json::to_string(&doc) {
        // The caller is already returning the doctor error; a closed stdout
        // must not replace it (#867).
        if let Err(e) = writeln!(out, "{json}").and_then(|()| out.flush()) {
            warn!(error = %e, "could not write the doctor JSON failure document");
        }
    }
}

/// Collect all diagnostic information
async fn collect_diagnostics(context: &DoctorContext) -> Result<DoctorInfo> {
    debug!("Collecting diagnostic information");

    // One runtime decision, used for BOTH the probes and the reported name.
    // `create_runtime(...).cli_docker()` reuses the single kind → binary
    // mapping that `runtime.rs` already owns, rather than restringing
    // "docker"/"podman" here.
    // `doctor` has no `--docker-path`, so it resolves the default binary — through the
    // SAME decision every other command makes, so a podman-only host is reported as the
    // podman host the other commands will treat it as.
    let (runtime_kind, runtime_binary) =
        RuntimeFactory::resolve(context.runtime, crate::runtime::DEFAULT_DOCKER_PATH, &[]).await;
    let runtime_cli =
        RuntimeFactory::create_runtime_with_path(runtime_kind, &runtime_binary).cli_docker();
    let runtime_path = runtime_cli.runtime_path();

    let cli_version = crate::version().to_string();
    let host_os = collect_host_os_info();
    let platform = collect_platform_info();
    let docker_info = collect_docker_info(runtime_path, PROBE_TIMEOUT).await;
    // `df` (PowerShell on Windows) blocks: keep it off the runtime's workers (#1088).
    let disk_space = tokio::task::spawn_blocking(collect_disk_space_info)
        .await
        .unwrap_or_else(|e| {
            let error_msg = format!("Failed to get disk space information: {e}");
            warn!("{}", error_msg);
            DiskSpaceInfo {
                total_bytes: 0,
                available_bytes: 0,
                used_bytes: 0,
                error: Some(error_msg),
            }
        });
    let config_discovery = collect_config_discovery_info(context);
    let features = collect_features_info();
    let last_build_hash = collect_last_build_hash();
    let cache_stats = collect_cache_stats().await;
    let environment = collect_environment_info();
    let runtime_config = collect_runtime_config(runtime_kind);
    let resources = collect_resource_info();
    let trust_store = collect_trust_store_summary(context.user_data_folder.as_deref()).await;
    let probes = collect_capability_probes(&docker_info, runtime_path, PROBE_TIMEOUT).await;
    let strict_mode = StrictModeSummary::from_resolved(&context.strictness);

    Ok(DoctorInfo {
        cli_version,
        host_os,
        platform,
        docker_info,
        disk_space,
        config_discovery,
        features,
        last_build_hash,
        cache_stats,
        environment,
        runtime_config,
        resources,
        trust_store,
        strict_mode,
        probes,
    })
}

/// Runtime, context, socket, BuildKit, and Compose probes.
///
/// None of these fail the command. A missing binary or plugin is `skip` with
/// a cause; a probe that ran and reported an error is `fail`.
async fn collect_capability_probes(
    docker_info: &DockerDiagnostics,
    runtime: &str,
    timeout: Duration,
) -> Vec<DoctorProbe> {
    let runtime_probe = classify_runtime_probe(docker_info);
    let installed = docker_info.installed;
    let context = probe_context(runtime, installed, timeout).await;
    let socket = probe_socket(docker_info, installed);
    let buildkit = probe_tool(
        "buildkit",
        runtime,
        &["buildx", "version"],
        installed,
        timeout,
        "BuildKit / buildx is not installed",
    )
    .await;
    let compose = probe_tool(
        "compose",
        runtime,
        &["compose", "version"],
        installed,
        timeout,
        "Compose is not installed for the selected runtime",
    )
    .await;
    vec![runtime_probe, context, socket, buildkit, compose]
}

fn classify_runtime_probe(info: &DockerDiagnostics) -> DoctorProbe {
    if !info.installed {
        return DoctorProbe::skip(
            "runtime",
            "binary missing",
            Some(
                "Install the selected container runtime, or pass --runtime for the one that is installed"
                    .to_string(),
            ),
        );
    }
    if info.daemon_running {
        let detail = info
            .version
            .clone()
            .unwrap_or_else(|| "daemon reachable".to_string());
        DoctorProbe::pass("runtime", detail)
    } else {
        DoctorProbe::fail(
            "runtime",
            "runtime binary is installed but the daemon ping failed",
            Some("Start the container runtime and confirm its socket is reachable".to_string()),
        )
    }
}

async fn probe_context(runtime: &str, installed: bool, timeout: Duration) -> DoctorProbe {
    if !installed {
        return DoctorProbe::skip("context", "container runtime binary is missing", None);
    }
    if let Ok(ctx) = std::env::var("DOCKER_CONTEXT") {
        let ctx = ctx.trim();
        if !ctx.is_empty() {
            return DoctorProbe::pass("context", format!("DOCKER_CONTEXT={ctx}"));
        }
    }
    match probe_stdout("context", runtime, &["context", "show"], timeout).await {
        Probed::Value(out) => {
            let name = String::from_utf8_lossy(&out).trim().to_string();
            if name.is_empty() {
                DoctorProbe::skip("context", "`context show` returned an empty name", None)
            } else {
                DoctorProbe::pass("context", name)
            }
        }
        Probed::NotLaunched(reason) => DoctorProbe::skip("context", reason, None),
        Probed::Skipped(skip) => {
            if looks_uninstalled(&skip.reason) {
                DoctorProbe::skip(
                    "context",
                    skip.reason,
                    Some("The selected runtime has no context command".to_string()),
                )
            } else {
                DoctorProbe::skip(
                    "context",
                    skip.reason,
                    Some("Context is unavailable for this runtime".to_string()),
                )
            }
        }
    }
}

fn configured_socket() -> Option<String> {
    for (var, label) in [
        ("DOCKER_HOST", "DOCKER_HOST"),
        ("CONTAINER_HOST", "CONTAINER_HOST"),
    ] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(format!("{label}={}", sanitize_url_credentials(value)));
            }
        }
    }
    None
}

/// Strip `user:password@` (and username-only) userinfo from a URL-shaped value.
///
/// Used for `DOCKER_HOST` / `CONTAINER_HOST` / proxy URLs so credentials never
/// appear in doctor JSON, text output, or support bundles — even when the
/// secret was never registered with the redaction registry.
fn sanitize_url_credentials(raw: &str) -> String {
    match reqwest::Url::parse(raw) {
        Ok(mut url) => {
            let had_userinfo = !url.username().is_empty() || url.password().is_some();
            if !had_userinfo {
                return raw.to_string();
            }
            let _ = url.set_username("");
            let _ = url.set_password(None);
            let mut sanitized = url.to_string();
            // `Url` may add a trailing `/`; keep the caller's form when possible.
            if !raw.ends_with('/') && sanitized.ends_with('/') {
                sanitized.pop();
            }
            sanitized
        }
        Err(_) => strip_userinfo_heuristic(raw),
    }
}

/// Best-effort strip of `scheme://userinfo@rest` when `Url::parse` rejects the
/// value (unusual Docker host schemes).
fn strip_userinfo_heuristic(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let after = &raw[scheme_end + 3..];
    let Some(at) = after.find('@') else {
        return raw.to_string();
    };
    let userinfo = &after[..at];
    // Require something that looks like userinfo (has `:` or no `/`).
    if !(userinfo.contains(':') || !userinfo.contains('/')) {
        return raw.to_string();
    }
    format!("{}{}", &raw[..=scheme_end + 2], &after[at + 1..])
}

/// Env vars whose values are URL-shaped and may carry embedded credentials.
fn env_var_may_carry_url_credentials(name: &str) -> bool {
    matches!(
        name,
        "DOCKER_HOST"
            | "CONTAINER_HOST"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "http_proxy"
            | "https_proxy"
            | "all_proxy"
    )
}

/// Remove URL-embedded credentials from doctor diagnostics before any
/// serialization (JSON stdout, text, or support-bundle members).
fn sanitize_doctor_info_credentials(info: &mut DoctorInfo) {
    for (key, value) in info.environment.variables.iter_mut() {
        if env_var_may_carry_url_credentials(key) {
            *value = sanitize_url_credentials(value);
        }
    }
    for probe in &mut info.probes {
        // Probe details embed `DOCKER_HOST=tcp://…` rather than a bare URL.
        probe.detail = scrub_embedded_url_credentials(&probe.detail);
    }
    for skipped in &mut info.docker_info.skipped_probes {
        skipped.reason = scrub_embedded_url_credentials(&skipped.reason);
    }
}

/// Replace every `scheme://userinfo@` occurrence inside `text` with
/// `scheme://`, dropping embedded credentials from free-form diagnostics.
fn scrub_embedded_url_credentials(text: &str) -> String {
    // userinfo is everything after `://` up to the first `@`, excluding `/`
    // so path-only URLs are left alone.
    let Ok(re) = Regex::new(r#"(?P<pre>[a-zA-Z][a-zA-Z0-9+.-]*://)[^/@\s'"]+@"#) else {
        return text.to_string();
    };
    re.replace_all(text, "$pre").into_owned()
}

fn probe_socket(info: &DockerDiagnostics, installed: bool) -> DoctorProbe {
    if !installed {
        return DoctorProbe::skip("socket", "container runtime binary is missing", None);
    }
    let configured = configured_socket();
    if info.daemon_running {
        if let Some(summary) = configured {
            DoctorProbe::pass("socket", summary)
        } else {
            DoctorProbe::pass(
                "socket",
                "daemon reachable; no DOCKER_HOST or CONTAINER_HOST override (default socket)",
            )
        }
    } else if let Some(summary) = configured {
        // A configured host that does not answer is unreachable, not a pass.
        DoctorProbe::fail(
            "socket",
            format!("daemon unreachable ({summary})"),
            Some("Start the container runtime and confirm this socket answers".to_string()),
        )
    } else {
        DoctorProbe::fail(
            "socket",
            "daemon unreachable and no DOCKER_HOST or CONTAINER_HOST is set",
            Some("Set DOCKER_HOST or start the runtime so its default socket answers".to_string()),
        )
    }
}

async fn probe_tool(
    name: &str,
    runtime: &str,
    args: &[&str],
    installed: bool,
    timeout: Duration,
    missing_hint: &str,
) -> DoctorProbe {
    if !installed {
        return DoctorProbe::skip(
            name,
            "container runtime binary is missing",
            Some(missing_hint.to_string()),
        );
    }
    match probe_stdout(name, runtime, args, timeout).await {
        Probed::Value(out) => {
            let text = String::from_utf8_lossy(&out);
            let detail = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("present")
                .trim()
                .to_string();
            DoctorProbe::pass(name, detail)
        }
        Probed::NotLaunched(reason) => {
            DoctorProbe::skip(name, reason, Some(missing_hint.to_string()))
        }
        Probed::Skipped(skip) => {
            if looks_uninstalled(&skip.reason) {
                DoctorProbe::skip(name, skip.reason, Some(missing_hint.to_string()))
            } else {
                DoctorProbe::fail(
                    name,
                    skip.reason,
                    Some(format!("`{runtime} {}` failed", args.join(" "))),
                )
            }
        }
    }
}

fn looks_uninstalled(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "unknown command",
        "not a docker command",
        "executable file not found",
        "no such file",
        "compose provider",
        "could not find",
        "is not installed",
        "could not be launched",
    ]
    .iter()
    .any(|needle| reason.contains(needle))
}

/// Collect host operating system information
fn collect_host_os_info() -> HostOsInfo {
    let name = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();

    // Try to get more detailed version info
    let version = if cfg!(target_os = "linux") {
        fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|content| {
                content
                    .lines()
                    .find(|line| line.starts_with("PRETTY_NAME="))
                    .map(|line| {
                        line.trim_start_matches("PRETTY_NAME=")
                            .trim_matches('"')
                            .to_string()
                    })
            })
            .unwrap_or_else(|| "Unknown".to_string())
    } else if cfg!(target_os = "macos") {
        "macOS".to_string()
    } else if cfg!(target_os = "windows") {
        "Windows".to_string()
    } else {
        "Unknown".to_string()
    };

    HostOsInfo {
        name,
        version,
        arch,
    }
}

/// Collect platform support information
fn collect_platform_info() -> PlatformInfo {
    let platform = crate::platform::Platform::detect();

    PlatformInfo {
        platform_type: match platform {
            crate::platform::Platform::Linux => "Linux".to_string(),
            crate::platform::Platform::MacOS => "macOS".to_string(),
            crate::platform::Platform::Windows => "Windows".to_string(),
            crate::platform::Platform::WSL => "WSL".to_string(),
        },
        is_wsl: matches!(platform, crate::platform::Platform::WSL),
        supports_full_capabilities: platform.supports_full_capabilities(),
        supports_full_user_remapping: platform.supports_full_user_remapping(),
        needs_docker_desktop_path_conversion: platform.needs_docker_desktop_path_conversion(),
    }
}

/// Collect container runtime diagnostics information.
///
/// `runtime` is the CLI binary the caller selected (`docker`, `podman`, …) —
/// every probe below targets THAT binary, so the facts reported here can never
/// come from a runtime other than the one `doctor` says it inspected (#516).
///
/// Every call into the container runtime here is bounded by `timeout` (see
/// [`PROBE_TIMEOUT`]), and every bounded-out or failed probe is reported in
/// `skipped_probes` rather than dropped.
async fn collect_docker_info(runtime: &str, timeout: Duration) -> DockerDiagnostics {
    debug!(runtime = %runtime, "Collecting container runtime information");

    let mut skipped_probes = Vec::new();

    // Probe 1 — the CLI binary itself. A launch failure here IS the "not
    // installed" signal, so this one bounded async call replaces the previous
    // pairing of a *blocking* `check_docker_installed()` (a `std::process`
    // call inside an async fn) with a second, duplicate `--version` exec.
    let version = match probe_stdout("runtime_version", runtime, &["--version"], timeout).await {
        Probed::Value(out) => Some(String::from_utf8_lossy(&out).trim().to_string()),
        Probed::Skipped(skip) => {
            skipped_probes.push(skip);
            None
        }
        Probed::NotLaunched(reason) => {
            debug!("Container runtime not installed: {}", reason);
            return DockerDiagnostics {
                runtime: runtime.to_string(),
                installed: false,
                version: None,
                daemon_running: false,
                info_summary: None,
                skipped_probes,
            };
        }
    };

    // Probe 2 — daemon reachability. `<runtime> version` (unlike `--version`)
    // round-trips to the daemon, so it is the ping.
    let daemon_running = match probe_stdout(
        "daemon_ping",
        runtime,
        &["version", "--format", "json"],
        timeout,
    )
    .await
    {
        Probed::Value(_) => true,
        Probed::Skipped(skip) => {
            skipped_probes.push(skip);
            false
        }
        Probed::NotLaunched(reason) => {
            skipped_probes.push(SkippedProbe::new("daemon_ping", reason));
            false
        }
    };

    // Probe 3 — daemon counters, via `<runtime> info`.
    //
    // NOT `<runtime> system df`, which this probe used to run: `system df`
    // walks the disk usage of every image, container, volume and build-cache
    // record and was measured in *minutes* on a loaded daemon (#507), while
    // `info` returns these very fields in ~0.3s on the same host. The old code
    // also discarded `system df`'s output entirely and returned hardcoded
    // zeros and a hardcoded storage driver, so bounding it alone would have
    // produced a fast fabrication rather than an answer.
    let info_summary = if daemon_running {
        match probe_stdout(
            "docker_info",
            runtime,
            &["info", "--format", "json"],
            timeout,
        )
        .await
        {
            Probed::Value(out) => match parse_info_summary(&out) {
                Ok(summary) => Some(summary),
                Err(e) => {
                    skipped_probes.push(SkippedProbe::new(
                        "docker_info",
                        format!("could not parse `{} info --format json`: {}", runtime, e),
                    ));
                    None
                }
            },
            Probed::Skipped(skip) => {
                skipped_probes.push(skip);
                None
            }
            Probed::NotLaunched(reason) => {
                skipped_probes.push(SkippedProbe::new("docker_info", reason));
                None
            }
        }
    } else {
        skipped_probes.push(SkippedProbe::new(
            "docker_info",
            "the container runtime daemon is not reachable",
        ));
        None
    };

    DockerDiagnostics {
        runtime: runtime.to_string(),
        installed: true,
        version,
        daemon_running,
        info_summary,
        skipped_probes,
    }
}

/// The subset of `<runtime> info --format json` that [`DockerInfoSummary`]
/// reports. Everything else the daemon returns (registry credentials, proxy
/// settings, plugin paths) is deliberately not read.
#[derive(Deserialize)]
struct DockerInfoRaw {
    #[serde(rename = "ContainersRunning")]
    containers_running: Option<u32>,
    #[serde(rename = "ContainersPaused")]
    containers_paused: Option<u32>,
    #[serde(rename = "ContainersStopped")]
    containers_stopped: Option<u32>,
    #[serde(rename = "Images")]
    images: Option<u32>,
    #[serde(rename = "ServerVersion")]
    server_version: Option<String>,
    #[serde(rename = "Driver")]
    storage_driver: Option<String>,
}

/// Why `<runtime> info --format json` could not be turned into a summary.
#[derive(Debug, thiserror::Error)]
enum InfoParseError {
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    /// The document parsed but carried none of the fields the summary reports —
    /// e.g. podman's `info`, which nests its counters under `store`/`host`
    /// rather than using Docker's `types.Info` keys. Every field being
    /// `Option`, this would otherwise deserialize "successfully" into a summary
    /// of nothings, which the text report would then render as zeros.
    #[error("no recognized fields (not a Docker `info` document)")]
    NoRecognizedFields,
}

/// Parse `<runtime> info --format json` into the reported summary.
fn parse_info_summary(stdout: &[u8]) -> std::result::Result<DockerInfoSummary, InfoParseError> {
    let raw: DockerInfoRaw = serde_json::from_slice(stdout)?;
    if raw.containers_running.is_none()
        && raw.containers_paused.is_none()
        && raw.containers_stopped.is_none()
        && raw.images.is_none()
        && raw.server_version.is_none()
        && raw.storage_driver.is_none()
    {
        return Err(InfoParseError::NoRecognizedFields);
    }
    Ok(DockerInfoSummary {
        containers_running: raw.containers_running,
        containers_paused: raw.containers_paused,
        containers_stopped: raw.containers_stopped,
        images: raw.images,
        server_version: raw.server_version,
        storage_driver: raw.storage_driver,
    })
}

/// Collect disk space information for current directory
fn collect_disk_space_info() -> DiskSpaceInfo {
    debug!("Collecting disk space information");

    // Get disk space for current working directory
    let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // Use the same real disk space implementation as host_requirements
    match crate::host_requirements::get_disk_space_for_path(&current_dir) {
        Ok(available_bytes) => {
            // For total bytes, we can estimate based on available space
            // This is a conservative estimate - in practice available is usually 70-90% of total
            let estimated_total = (available_bytes as f64 / 0.8) as u64;
            let used_bytes = estimated_total.saturating_sub(available_bytes);

            DiskSpaceInfo {
                total_bytes: estimated_total,
                available_bytes,
                used_bytes,
                error: None,
            }
        }
        Err(e) => {
            let error_msg = format!("Failed to get disk space information: {}", e);
            warn!("{}", error_msg);
            DiskSpaceInfo {
                total_bytes: 0,
                available_bytes: 0,
                used_bytes: 0,
                error: Some(error_msg),
            }
        }
    }
}

/// Collect configuration discovery information
fn collect_config_discovery_info(context: &DoctorContext) -> ConfigDiscoveryInfo {
    debug!("Collecting configuration discovery information");

    let mut config_files_found = Vec::new();
    let workspace_folder = context
        .workspace_folder
        .as_ref()
        .map(|p| p.display().to_string());

    // Look for common devcontainer config files
    let possible_configs = [
        ".devcontainer/devcontainer.json",
        ".devcontainer.json",
        "devcontainer.json",
    ];

    let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let base_path = context.workspace_folder.as_ref().unwrap_or(&current_dir);

    for config_path in &possible_configs {
        let full_path = base_path.join(config_path);
        if full_path.exists() {
            config_files_found.push(config_path.to_string());
        }
    }

    let primary_config = if let Some(config_override) = &context.config {
        Some(config_override.display().to_string())
    } else {
        config_files_found.first().cloned()
    };

    ConfigDiscoveryInfo {
        config_files_found,
        workspace_folder,
        primary_config,
    }
}

/// Collect features information
fn collect_features_info() -> Vec<String> {
    debug!("Collecting features information");

    // Placeholder - in a real implementation this would scan for available features
    vec![
        "docker-in-docker".to_string(),
        "node".to_string(),
        "python".to_string(),
        "git".to_string(),
    ]
}

/// Collect last build hash if available
fn collect_last_build_hash() -> Option<String> {
    debug!("Collecting last build hash");

    // Placeholder - in a real implementation this would check for build artifacts
    None
}

/// Collect cache statistics
async fn collect_cache_stats() -> CacheStats {
    debug!("Collecting cache statistics");

    // Placeholder - in a real implementation this would check Docker cache and build cache
    CacheStats {
        docker_cache_size: None,
        build_cache_size: None,
    }
}

/// Read the trust store for the diagnostic summary. Never writes.
async fn collect_trust_store_summary(
    user_data_folder: Option<&std::path::Path>,
) -> TrustStoreSummary {
    let path = match crate::trust::trust_store_path(user_data_folder) {
        Ok(path) => path,
        Err(e) => {
            return TrustStoreSummary {
                path: String::new(),
                entry_count: 0,
                error: Some(e.to_string()),
            };
        }
    };
    match crate::trust::load_trust_store(&path).await {
        Ok(store) => TrustStoreSummary {
            path: path.display().to_string(),
            entry_count: store.workspaces.len(),
            error: None,
        },
        Err(e) => TrustStoreSummary {
            path: path.display().to_string(),
            entry_count: 0,
            error: Some(e.to_string()),
        },
    }
}

/// How many bytes of `PATH` the environment snapshot keeps.
const PATH_SNAPSHOT_MAX_BYTES: usize = 200;

/// `value` cut to at most `max_bytes` bytes, never inside a UTF-8 character, with
/// `...` appended when anything was cut. Slicing at a fixed byte offset panics on
/// a multi-byte character (a non-ASCII directory name in `PATH`).
fn truncate_on_char_boundary(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

/// What the environment snapshot records for a secret-bearing variable that is set.
pub const PRESENCE_ONLY_VALUE: &str = "<set>";

/// Collect environment information
fn collect_environment_info() -> EnvironmentInfo {
    debug!("Collecting environment information");

    let mut variables = std::collections::HashMap::new();

    // Collect key environment variables relevant for diagnostics
    // Only collect non-sensitive ones or mark sensitive ones for redaction
    let env_vars_to_collect = [
        "HOME",
        "USER",
        "SHELL",
        "PATH",
        "LANG",
        "LC_ALL",
        "TERM",
        "DEACON_LOG_LEVEL",
        "DEACON_LOG_FORMAT",
        "DEACON_CONTAINER_RUNTIME",
        "DEACON_NO_REDACT",
        // Env-only (no clap flag): the older spelling of workspace-trust
        // `deny`. Reporting whether it and DEACON_WORKSPACE_TRUST are set is
        // how a support bundle explains a host-hook refusal (the gate is off
        // unless one of them, a flag or the setting enables it; #892).
        "DEACON_NO_PROMPT",
        "DEACON_WORKSPACE_TRUST",
        // Strict mode (#916): set, it turns tolerated mistakes into errors,
        // which a support bundle must be able to explain.
        "DEACON_STRICT",
        // A policy knob with no backing flag, so `--help` never mentions it and
        // its effect (a refused `up`/`build`) reads like a configuration error
        // to anyone who did not set it. Reporting whether it is set is the only
        // way a support bundle can explain that refusal (#675).
        "DEACON_DISALLOWED_FEATURES",
        "DOCKER_HOST",
        "CONTAINER_HOST",
        "DOCKER_CONFIG",
        // Not a secret: it only says which GitHub host GITHUB_TOKEN belongs to,
        // which decides whether that token is sent to ghcr.io (#823).
        "GITHUB_HOST",
        "DOCKER_CERT_PATH",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
    ];

    // Secret-bearing variables deacon reads for registry credentials. Each one
    // changes which credential every Feature pull sends, so whether it is set is
    // worth a support bundle's attention; its VALUE never is. Reported as the
    // literal `<set>` and nothing else (#826).
    let presence_only_vars = [
        "DEACON_REGISTRY_TOKEN",
        "DEACON_REGISTRY_USER",
        "DEACON_REGISTRY_PASS",
        "DEVCONTAINERS_OCI_AUTH",
        "GITHUB_TOKEN",
    ];
    for var_name in &presence_only_vars {
        // An empty value is unset, exactly as the credential resolver reads it
        // (`CredentialEnv::var`), so the bundle never reports a source as present
        // that no pull would use.
        if std::env::var_os(var_name).is_some_and(|value| !value.is_empty()) {
            variables.insert(var_name.to_string(), PRESENCE_ONLY_VALUE.to_string());
        }
    }

    for var_name in &env_vars_to_collect {
        if let Ok(value) = std::env::var(var_name) {
            // For PATH, only include first 200 chars to avoid overly long values
            let value = if *var_name == "PATH" {
                truncate_on_char_boundary(&value, PATH_SNAPSHOT_MAX_BYTES)
            } else if env_var_may_carry_url_credentials(var_name) {
                sanitize_url_credentials(&value)
            } else {
                value
            };
            variables.insert(var_name.to_string(), value);
        }
    }

    // Cross-platform shell detection: SHELL on Unix, COMSPEC on Windows
    let shell = std::env::var("SHELL")
        .ok()
        .or_else(|| std::env::var("COMSPEC").ok());

    // Cross-platform home directory detection
    let home = std::env::var("HOME").ok().or_else(|| {
        // Try USERPROFILE on Windows
        std::env::var("USERPROFILE").ok().or_else(|| {
            // Fall back to HOMEDRIVE + HOMEPATH on Windows
            match (
                std::env::var("HOMEDRIVE").ok(),
                std::env::var("HOMEPATH").ok(),
            ) {
                (Some(drive), Some(path)) => Some(format!("{}{}", drive, path)),
                _ => None,
            }
        })
    });

    let path = std::env::var("PATH").ok();

    EnvironmentInfo {
        variables,
        shell,
        home,
        path,
    }
}

/// Collect runtime configuration details.
///
/// `runtime` is the runtime the CLI resolved — the same one
/// [`collect_docker_info`] probed. It is NOT re-read from
/// `DEACON_CONTAINER_RUNTIME` here: that variable backs the `--runtime` flag
/// and clap owns its precedence (flag > env > default), so reading it again
/// below the CLI layer would ignore an explicit `--runtime docker` (#516).
fn collect_runtime_config(runtime: RuntimeKind) -> RuntimeConfig {
    debug!("Collecting runtime configuration");

    let log_level = std::env::var("DEACON_LOG_LEVEL").unwrap_or_else(|_| "info".to_string());
    let log_format = std::env::var("DEACON_LOG_FORMAT").unwrap_or_else(|_| "text".to_string());

    // Redaction is enabled by default unless explicitly disabled
    let redaction_enabled = std::env::var("DEACON_NO_REDACT")
        .map(|v| v != "1" && v.to_lowercase() != "true")
        .unwrap_or(true);

    let container_runtime = runtime.as_str().to_string();

    RuntimeConfig {
        log_level,
        log_format,
        redaction_enabled,
        container_runtime,
    }
}

/// Collect system resource information
fn collect_resource_info() -> ResourceInfo {
    debug!("Collecting system resource information");

    use sysinfo::System;

    // sysinfo 0.40 made `System` construction fallible; it only fails on targets with no
    // sysinfo backend (`Unsupported`). Diagnostics must not fail, so on error the counters
    // are 0, which is what sysinfo 0.39 reported there. This is NOT this file's usual way of
    // representing missing data (elsewhere absent values are omitted, not zeroed), but
    // `ResourceInfo`'s fields are not `Option`, and making them so would change the JSON shape.
    let (total_memory, available_memory, cpu_count) = match System::new_all() {
        Ok(mut sys) => {
            sys.refresh_all();
            (sys.total_memory(), sys.available_memory(), sys.cpus().len())
        }
        Err(e) => {
            debug!("System information unavailable: {}", e);
            (0, 0, 0)
        }
    };

    // Load average is only available on Unix-like systems
    let load_average = if cfg!(unix) {
        // Redundant first call, kept from the pre-0.40 code; its result is unused.
        let _ = sysinfo::System::load_average();
        match sysinfo::System::load_average() {
            Ok(load_avg) => Some((load_avg.one, load_avg.five, load_avg.fifteen)),
            Err(e) => {
                debug!("Load average unavailable: {}", e);
                None
            }
        }
    } else {
        None
    };

    ResourceInfo {
        total_memory,
        available_memory,
        cpu_count,
        load_average,
    }
}

/// Write diagnostic information in human-readable text format, with redaction
/// applied, to `out`.
fn write_text_output_with_redaction(
    out: &mut dyn Write,
    info: &DoctorInfo,
    redaction_config: &crate::redaction::RedactionConfig,
) -> std::io::Result<()> {
    writeln_redacted!(out, redaction_config, "Deacon Doctor Diagnostics");
    writeln_redacted!(out, redaction_config, "========================");
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "CLI Version: {}", info.cli_version);
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Host OS:");
    writeln_redacted!(out, redaction_config, "  Name: {}", info.host_os.name);
    writeln_redacted!(out, redaction_config, "  Version: {}", info.host_os.version);
    writeln_redacted!(
        out,
        redaction_config,
        "  Architecture: {}",
        info.host_os.arch
    );
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Platform:");
    writeln_redacted!(
        out,
        redaction_config,
        "  Type: {}",
        info.platform.platform_type
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  WSL Environment: {}",
        info.platform.is_wsl
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Full Capabilities: {}",
        info.platform.supports_full_capabilities
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Full User Remapping: {}",
        info.platform.supports_full_user_remapping
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Docker Desktop Path Conversion: {}",
        info.platform.needs_docker_desktop_path_conversion
    );
    writeln!(out)?;

    // The heading names the runtime that was actually probed. A fixed "Docker:"
    // here read as a docker report even when `--runtime podman` was in force
    // (#516) — the one thing this section must never do.
    writeln_redacted!(
        out,
        redaction_config,
        "Container Runtime ({}):",
        info.docker_info.runtime
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Installed: {}",
        info.docker_info.installed
    );
    if let Some(version) = &info.docker_info.version {
        writeln_redacted!(out, redaction_config, "  Version: {}", version);
    }
    writeln_redacted!(
        out,
        redaction_config,
        "  Daemon Running: {}",
        info.docker_info.daemon_running
    );
    if let Some(summary) = &info.docker_info.info_summary {
        // Each line only where the daemon actually reported the field. An
        // `unwrap_or(0)` here would print "Images: 0" on a host with thousands
        // — the same fabrication this probe was fixed to stop producing.
        if let Some(running) = summary.containers_running {
            writeln_redacted!(out, redaction_config, "  Containers Running: {}", running);
        }
        if let Some(images) = summary.images {
            writeln_redacted!(out, redaction_config, "  Images: {}", images);
        }
        if let Some(server_version) = &summary.server_version {
            writeln_redacted!(
                out,
                redaction_config,
                "  Server Version: {}",
                server_version
            );
        }
        if let Some(storage) = &summary.storage_driver {
            writeln_redacted!(out, redaction_config, "  Storage Driver: {}", storage);
        }
    }
    // A skipped probe is stated, not silently dropped: without these lines the
    // text report is indistinguishable from a runtime that had nothing to say.
    for line in skipped_probe_lines(&info.docker_info.skipped_probes) {
        writeln_redacted!(out, redaction_config, "{}", line);
    }
    if !info.probes.is_empty() {
        writeln_redacted!(out, redaction_config, "Capability Probes:");
        for probe in &info.probes {
            writeln_redacted!(
                out,
                redaction_config,
                "  {}: {} — {}",
                probe.name,
                probe.status,
                probe.detail
            );
            if let Some(hint) = &probe.remediation {
                writeln_redacted!(out, redaction_config, "    hint: {}", hint);
            }
        }
    }
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Disk Space:");
    if let Some(error) = &info.disk_space.error {
        writeln_redacted!(out, redaction_config, "  Error: {}", error);
        writeln_redacted!(out, redaction_config, "  (Showing 0 bytes as fallback)");
    }
    writeln_redacted!(
        out,
        redaction_config,
        "  Total: {}",
        ByteSize(info.disk_space.total_bytes)
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Available: {}",
        ByteSize(info.disk_space.available_bytes)
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Used: {}",
        ByteSize(info.disk_space.used_bytes)
    );
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Configuration Discovery:");
    if let Some(workspace) = &info.config_discovery.workspace_folder {
        writeln_redacted!(out, redaction_config, "  Workspace: {}", workspace);
    }
    if let Some(primary) = &info.config_discovery.primary_config {
        writeln_redacted!(out, redaction_config, "  Primary Config: {}", primary);
    }
    writeln_redacted!(
        out,
        redaction_config,
        "  Config Files Found: {:?}",
        info.config_discovery.config_files_found
    );
    writeln!(out)?;

    writeln_redacted!(
        out,
        redaction_config,
        "Available Features: {:?}",
        info.features
    );
    writeln!(out)?;

    if let Some(hash) = &info.last_build_hash {
        writeln_redacted!(out, redaction_config, "Last Build Hash: {}", hash);
        writeln!(out)?;
    }

    writeln_redacted!(out, redaction_config, "Environment:");
    if let Some(shell) = &info.environment.shell {
        writeln_redacted!(out, redaction_config, "  Shell: {}", shell);
    }
    if let Some(home) = &info.environment.home {
        writeln_redacted!(out, redaction_config, "  Home: {}", home);
    }
    writeln_redacted!(
        out,
        redaction_config,
        "  Key Variables: {} collected",
        info.environment.variables.len()
    );
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Workspace Trust:");
    writeln_redacted!(out, redaction_config, "  Store: {}", info.trust_store.path);
    writeln_redacted!(
        out,
        redaction_config,
        "  Entries: {}",
        info.trust_store.entry_count
    );
    if let Some(error) = &info.trust_store.error {
        writeln_redacted!(out, redaction_config, "  Error: {}", error);
    }
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Strict Mode:");
    writeln_redacted!(out, redaction_config, "  Mode: {}", info.strict_mode.mode);
    if let Some(error) = &info.strict_mode.error {
        writeln_redacted!(out, redaction_config, "  Error: {}", error);
    }
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "Runtime Configuration:");
    writeln_redacted!(
        out,
        redaction_config,
        "  Log Level: {}",
        info.runtime_config.log_level
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Log Format: {}",
        info.runtime_config.log_format
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Redaction Enabled: {}",
        info.runtime_config.redaction_enabled
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Container Runtime: {}",
        info.runtime_config.container_runtime
    );
    writeln!(out)?;

    writeln_redacted!(out, redaction_config, "System Resources:");
    writeln_redacted!(
        out,
        redaction_config,
        "  Total Memory: {}",
        ByteSize(info.resources.total_memory)
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  Available Memory: {}",
        ByteSize(info.resources.available_memory)
    );
    writeln_redacted!(
        out,
        redaction_config,
        "  CPU Count: {}",
        info.resources.cpu_count
    );
    if let Some((one, five, fifteen)) = info.resources.load_average {
        writeln_redacted!(
            out,
            redaction_config,
            "  Load Average: {:.2}, {:.2}, {:.2}",
            one,
            five,
            fifteen
        );
    }
    writeln!(out)?;
    out.flush()
}

/// Create a support bundle with diagnostic information and configuration files
///
/// The whole bundle build (std::fs::File::create, ZipWriter writes, the
/// inner config-file reads, ZipWriter::finish) is synchronous; the `zip`
/// crate has no async surface. We offload the entire block to
/// `spawn_blocking` so we don't block the runtime threadpool on the
/// archive write.
async fn create_support_bundle(
    mut doctor_info: DoctorInfo,
    bundle_path: PathBuf,
    context: &DoctorContext,
    redaction: crate::redaction::RedactionConfig,
) -> Result<()> {
    info!("Creating support bundle at: {}", bundle_path.display());
    // Defense in depth: callers may construct a DoctorInfo without going
    // through `run_doctor` (tests, future entry points). Always scrub here.
    sanitize_doctor_info_credentials(&mut doctor_info);

    let workspace_folder: Option<PathBuf> = context.workspace_folder.clone();

    tokio::task::spawn_blocking(move || -> Result<()> {
        let redaction = redaction;
        use std::io::Write;

        let file = std::fs::File::create(&bundle_path).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to create bundle file: {}", e),
            })
        })?;

        let mut zip = zip::ZipWriter::new(file);
        let options: zip::write::FileOptions<()> =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Add doctor.json to bundle
        zip.start_file("doctor.json", options).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to add doctor.json to bundle: {}", e),
            })
        })?;
        let doctor_json = serde_json::to_string_pretty(&doctor_info).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to serialize doctor info: {}", e),
            })
        })?;
        // Redact, as `environment.json` below already does. A bundle exists to
        // be sent to someone else, and this document now carries a runtime's
        // verbatim stderr in `skipped_probes[].reason` — which routinely names
        // `DOCKER_HOST`, proxy URLs and registry-auth detail.
        let doctor_json = crate::redaction::redact_if_enabled(&doctor_json, &redaction);
        zip.write_all(doctor_json.as_bytes()).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to write doctor.json: {}", e),
            })
        })?;

        // Add sanitized config files if they exist
        let current_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let base_path = workspace_folder.as_ref().unwrap_or(&current_dir);

        for config_file in &doctor_info.config_discovery.config_files_found {
            let config_path = base_path.join(config_file);
            if let Ok(content) = fs::read_to_string(&config_path) {
                let sanitized_content = sanitize_secrets(&content)?;
                zip.start_file(format!("configs/{}", config_file), options)
                    .map_err(|e| {
                        DeaconError::Internal(crate::errors::InternalError::Generic {
                            message: format!("Failed to add config file to bundle: {}", e),
                        })
                    })?;
                zip.write_all(sanitized_content.as_bytes()).map_err(|e| {
                    DeaconError::Internal(crate::errors::InternalError::Generic {
                        message: format!("Failed to write config file: {}", e),
                    })
                })?;
            }
        }

        // Add truncated docker info if available
        if doctor_info.docker_info.daemon_running {
            zip.start_file("docker-info-summary.json", options)
                .map_err(|e| {
                    DeaconError::Internal(crate::errors::InternalError::Generic {
                        message: format!("Failed to add docker info to bundle: {}", e),
                    })
                })?;
            if let Some(summary) = &doctor_info.docker_info.info_summary {
                let summary_json = serde_json::to_string_pretty(summary).map_err(|e| {
                    DeaconError::Internal(crate::errors::InternalError::Generic {
                        message: format!("Failed to serialize Docker info summary: {}", e),
                    })
                })?;
                zip.write_all(summary_json.as_bytes()).map_err(|e| {
                    DeaconError::Internal(crate::errors::InternalError::Generic {
                        message: format!("Failed to write docker info: {}", e),
                    })
                })?;
            }
        }

        // Add environment information
        zip.start_file("environment.json", options).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to add environment info to bundle: {}", e),
            })
        })?;
        let env_json = serde_json::to_string_pretty(&doctor_info.environment).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to serialize environment info: {}", e),
            })
        })?;
        // Apply redaction to environment variables
        let redacted_env = crate::redaction::redact_if_enabled(&env_json, &redaction);
        zip.write_all(redacted_env.as_bytes()).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to write environment info: {}", e),
            })
        })?;

        // Add runtime configuration
        zip.start_file("runtime-config.json", options)
            .map_err(|e| {
                DeaconError::Internal(crate::errors::InternalError::Generic {
                    message: format!("Failed to add runtime config to bundle: {}", e),
                })
            })?;
        let runtime_json =
            serde_json::to_string_pretty(&doctor_info.runtime_config).map_err(|e| {
                DeaconError::Internal(crate::errors::InternalError::Generic {
                    message: format!("Failed to serialize runtime config: {}", e),
                })
            })?;
        zip.write_all(runtime_json.as_bytes()).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to write runtime config: {}", e),
            })
        })?;

        // Add system resources information
        zip.start_file("resources.json", options).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to add resources info to bundle: {}", e),
            })
        })?;
        let resources_json = serde_json::to_string_pretty(&doctor_info.resources).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to serialize resources info: {}", e),
            })
        })?;
        zip.write_all(resources_json.as_bytes()).map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to write resources info: {}", e),
            })
        })?;

        zip.finish().map_err(|e| {
            DeaconError::Internal(crate::errors::InternalError::Generic {
                message: format!("Failed to finish bundle: {}", e),
            })
        })?;
        Ok(())
    })
    .await
    .map_err(|e| {
        DeaconError::Internal(crate::errors::InternalError::Generic {
            message: format!("create_support_bundle join error: {}", e),
        })
    })??;

    Ok(())
}

/// Sanitize secrets from configuration content
/// Replaces values of keys matching regex (PASS|TOKEN|SECRET) with the shared
/// redaction placeholder (`********`)
pub fn sanitize_secrets(content: &str) -> Result<String> {
    debug!("Sanitizing secrets from content");

    // Regex to match keys containing PASS, TOKEN, or SECRET (case-insensitive)
    let secret_key_regex = Regex::new(r#"(?i)("[^"]*(?:pass|token|secret)[^"]*"\s*:\s*)"[^"]*""#)
        .map_err(|e| {
        DeaconError::Internal(crate::errors::InternalError::Generic {
            message: format!("Failed to compile secret key regex: {}", e),
        })
    })?;

    // Also handle non-quoted keys
    let secret_key_regex_unquoted = Regex::new(
        r#"(?i)([a-zA-Z_][a-zA-Z0-9_]*(?:pass|token|secret)[a-zA-Z0-9_]*\s*[:=]\s*)"[^"]*""#,
    )
    .map_err(|e| {
        DeaconError::Internal(crate::errors::InternalError::Generic {
            message: format!("Failed to compile unquoted secret key regex: {}", e),
        })
    })?;

    let mut sanitized = content.to_string();
    let replacement = format!(r#"$1"{}""#, crate::redaction::REDACTION_PLACEHOLDER);

    // Replace quoted keys
    sanitized = secret_key_regex
        .replace_all(&sanitized, replacement.as_str())
        .to_string();

    // Replace unquoted keys
    sanitized = secret_key_regex_unquoted
        .replace_all(&sanitized, replacement.as_str())
        .to_string();

    Ok(sanitized)
}

/// Render skipped probes for the human-readable report.
///
/// The text mode's counterpart to the `skipped_probes` array in `--json`: the
/// two modes must agree that a probe was skipped and why, so this is the single
/// definition of the text shape and the printer emits exactly what it returns.
fn skipped_probe_lines(skipped: &[SkippedProbe]) -> Vec<String> {
    skipped
        .iter()
        .map(|skip| format!("  Probe {}: {} ({})", skip.probe, skip.status, skip.reason))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A realistic `docker info --format json` payload, trimmed to the keys the
    /// summary reads plus a few it must ignore.
    const INFO_JSON: &str = r#"{
        "Containers": 81,
        "ContainersRunning": 79,
        "ContainersPaused": 1,
        "ContainersStopped": 1,
        "Images": 4068,
        "ServerVersion": "29.6.2-1",
        "Driver": "overlayfs",
        "RegistryConfig": {"IndexConfigs": {}},
        "HttpProxy": "http://proxy.example:3128"
    }"#;

    #[test]
    fn test_parse_info_summary_reports_what_the_daemon_said() {
        let summary = parse_info_summary(INFO_JSON.as_bytes()).expect("info json should parse");

        // The point of the change behind #507: these are the daemon's numbers,
        // not the hardcoded zeros the `system df` probe used to fabricate.
        assert_eq!(summary.containers_running, Some(79));
        assert_eq!(summary.containers_paused, Some(1));
        assert_eq!(summary.containers_stopped, Some(1));
        assert_eq!(summary.images, Some(4068));
        assert_eq!(summary.server_version.as_deref(), Some("29.6.2-1"));
        assert_eq!(summary.storage_driver.as_deref(), Some("overlayfs"));
    }

    #[test]
    fn test_parse_info_summary_rejects_non_json() {
        assert!(parse_info_summary(b"Cannot connect to the Docker daemon").is_err());
    }

    /// A well-formed JSON document carrying none of the fields — podman's
    /// `info`, which nests its counters under `store`/`host` — must be a
    /// recorded failure, not a summary of nothings that renders as zeros.
    #[test]
    fn test_parse_info_summary_rejects_unrecognized_shape() {
        let podman_shaped = br#"{
            "host": {"arch": "amd64"},
            "store": {"graphDriverName": "overlay",
                      "imageStore": {"number": 12},
                      "containerStore": {"number": 3, "running": 2}},
            "version": {"Version": "5.0.0"}
        }"#;

        let err = parse_info_summary(podman_shaped)
            .expect_err("a document with no recognized fields must not parse to all-None");
        assert!(
            err.to_string().contains("no recognized fields"),
            "got: {err}"
        );
    }

    /// A partially-populated document is still usable — the fields are
    /// genuinely optional, and `None` is reported as absent rather than zero.
    #[test]
    fn test_parse_info_summary_accepts_partial() {
        let summary = parse_info_summary(br#"{"Images": 7}"#).expect("a known field should parse");
        assert_eq!(summary.images, Some(7));
        assert_eq!(summary.containers_running, None);
    }

    /// Only an absent binary means "not installed". Every other I/O condition
    /// is a probe that FAILED, and must be reported rather than reclassified
    /// into `installed: false` with no reason attached.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_unexecutable_binary_is_not_launched() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("wedged-runtime");
        fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).expect("chmod");

        let probed = probe_stdout(
            "runtime_version",
            &script.to_string_lossy(),
            &["--version"],
            Duration::from_secs(5),
        )
        .await;

        assert!(
            matches!(probed, Probed::NotLaunched(_)),
            "a non-executable runtime binary is 'not installed', not a failed probe"
        );
    }

    /// Stderr in a reason is bounded — it travels into `--json`, the text
    /// report and the support bundle.
    #[test]
    fn test_stderr_summary_is_bounded() {
        let noisy = "x".repeat(10_000);
        let summarized = summarize_stderr(noisy.as_bytes());

        assert!(
            summarized.chars().count() <= 513,
            "reason stderr must be capped, got {} chars",
            summarized.chars().count()
        );
        assert!(summarized.ends_with('…'));
    }

    #[test]
    fn test_stderr_summary_passes_short_output_through() {
        assert_eq!(
            summarize_stderr(b"  Cannot connect to the Docker daemon\n"),
            "Cannot connect to the Docker daemon"
        );
    }

    /// The bound must actually bound: a probe that outlives it returns promptly
    /// rather than waiting for the child.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_bounded_probe_times_out_instead_of_hanging() {
        let started = std::time::Instant::now();
        let outcome = run_bounded_probe("sleep", &["30"], Duration::from_millis(200))
            .await
            .expect("spawning `sleep` should succeed");

        assert!(matches!(outcome, ProbeOutcome::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the bound did not take effect: probe took {:?}",
            started.elapsed()
        );
    }

    /// A timed-out probe is killed AND reaped. Without the reap, every slow
    /// `doctor` run would leave a zombie behind.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_timed_out_probe_leaves_no_zombie() {
        let outcome = run_bounded_probe("sleep", &["30"], Duration::from_millis(200))
            .await
            .expect("spawning `sleep` should succeed");
        assert!(matches!(outcome, ProbeOutcome::TimedOut));

        let own_pid = std::process::id();
        let mut zombies = Vec::new();
        for entry in fs::read_dir("/proc")
            .expect("/proc should be readable")
            .flatten()
        {
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // `stat` is "pid (comm) state ppid …"; comm can contain spaces and
            // parens, so split after the final ')'.
            let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
                continue;
            };
            let fields: Vec<&str> = rest.split_whitespace().collect();
            let (Some(state), Some(ppid)) = (fields.first(), fields.get(1)) else {
                continue;
            };
            if *state == "Z" && ppid.parse::<u32>() == Ok(own_pid) {
                zombies.push(entry.file_name().to_string_lossy().to_string());
            }
        }

        assert!(
            zombies.is_empty(),
            "timed-out probe was not reaped; zombie children: {:?}",
            zombies
        );
    }

    /// A timed-out probe becomes a reported skip naming the probe and the bound.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_timed_out_probe_is_reported_as_skipped() {
        let probed =
            probe_stdout("docker_info", "sleep", &["30"], Duration::from_millis(200)).await;

        let Probed::Skipped(skip) = probed else {
            panic!("a probe that outran its bound must be reported as skipped");
        };
        assert_eq!(skip.probe, "docker_info");
        assert_eq!(skip.status, "skipped");
        assert!(
            skip.reason.contains("exceeded the 200ms probe timeout"),
            "the reason must state the bound, got: {}",
            skip.reason
        );
    }

    /// A non-zero exit is a skip too — reported, not silently swallowed.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_failing_probe_is_reported_as_skipped() {
        let probed = probe_stdout("docker_info", "false", &[], Duration::from_secs(5)).await;

        let Probed::Skipped(skip) = probed else {
            panic!("a probe exiting non-zero must be reported as skipped");
        };
        assert_eq!(skip.probe, "docker_info");
        assert!(skip.reason.contains("exited with"), "got: {}", skip.reason);
    }

    /// An absent binary is distinguishable from a slow one — that distinction is
    /// what lets `collect_docker_info` report `installed: false`.
    #[tokio::test]
    async fn test_absent_binary_is_not_launched() {
        let probed = probe_stdout(
            "runtime_version",
            "deacon-no-such-runtime-binary",
            &["--version"],
            Duration::from_secs(5),
        )
        .await;

        assert!(matches!(probed, Probed::NotLaunched(_)));
    }

    /// Both output modes must carry the skip. JSON mode: the array is present
    /// with the self-describing entry shape.
    #[test]
    fn test_json_mode_carries_skipped_probe_shape() {
        let diagnostics = DockerDiagnostics {
            runtime: "docker".to_string(),
            installed: true,
            version: Some("Docker version 29.6.2".to_string()),
            daemon_running: true,
            info_summary: None,
            skipped_probes: vec![SkippedProbe::new(
                "docker_info",
                "`docker info --format json` exceeded the 10s probe timeout",
            )],
        };

        let json = serde_json::to_value(&diagnostics).expect("diagnostics should serialize");
        let entry = &json["skipped_probes"][0];
        assert_eq!(entry["probe"], "docker_info");
        assert_eq!(entry["status"], "skipped");
        assert_eq!(
            entry["reason"],
            "`docker info --format json` exceeded the 10s probe timeout"
        );
        // A skip is never a fabricated value.
        assert!(json["info_summary"].is_null());
    }

    /// …and nothing is claimed when nothing was skipped.
    #[test]
    fn test_json_mode_omits_empty_skipped_probes() {
        let diagnostics = DockerDiagnostics {
            runtime: "docker".to_string(),
            installed: true,
            version: None,
            daemon_running: true,
            info_summary: None,
            skipped_probes: Vec::new(),
        };

        let json = serde_json::to_value(&diagnostics).expect("diagnostics should serialize");
        assert!(json.get("skipped_probes").is_none());
    }

    /// Text mode: the same fact, in the human report.
    #[test]
    fn test_text_mode_carries_skipped_probe_shape() {
        let lines = skipped_probe_lines(&[SkippedProbe::new(
            "docker_info",
            "`docker info --format json` exceeded the 10s probe timeout",
        )]);

        assert_eq!(
            lines,
            vec![
                "  Probe docker_info: skipped (`docker info --format json` exceeded the 10s probe timeout)"
                    .to_string()
            ]
        );
    }

    #[test]
    fn test_text_mode_says_nothing_when_nothing_skipped() {
        assert!(skipped_probe_lines(&[]).is_empty());
    }

    /// The reported runtime name comes from the resolved CLI selection, not
    /// from a second, hand-rolled read of `DEACON_CONTAINER_RUNTIME` — which is
    /// what let `--runtime podman` be reported while docker was probed (#516).
    #[test]
    fn test_runtime_config_reports_the_selected_runtime() {
        assert_eq!(
            collect_runtime_config(RuntimeKind::Docker).container_runtime,
            "docker"
        );
        assert_eq!(
            collect_runtime_config(RuntimeKind::Podman).container_runtime,
            "podman"
        );
    }

    /// An absent runtime binary is reported as absent *for the runtime that was
    /// asked for* — never backfilled from whatever else is installed.
    #[tokio::test]
    async fn test_collect_docker_info_names_the_probed_runtime() {
        let diagnostics =
            collect_docker_info("deacon-no-such-runtime-binary", Duration::from_secs(5)).await;

        assert_eq!(diagnostics.runtime, "deacon-no-such-runtime-binary");
        assert!(!diagnostics.installed);
        assert!(diagnostics.version.is_none());
        assert!(!diagnostics.daemon_running);
        assert!(diagnostics.info_summary.is_none());
    }

    #[test]
    fn test_sanitize_secrets_quoted_keys() {
        let content = r#"
        {
            "password": "secret123",
            "api_token": "abc123def",
            "database_secret": "mysecret",
            "regular_field": "not_secret"
        }
        "#;

        let sanitized = sanitize_secrets(content).unwrap();

        assert!(sanitized.contains(r#""password": "********""#));
        assert!(sanitized.contains(r#""api_token": "********""#));
        assert!(sanitized.contains(r#""database_secret": "********""#));
        assert!(sanitized.contains(r#""regular_field": "not_secret""#));
    }

    #[test]
    fn test_sanitize_secrets_case_insensitive() {
        let content = r#"
        {
            "PASSWORD": "secret123",
            "Token": "abc123def",
            "MY_SECRET": "mysecret"
        }
        "#;

        let sanitized = sanitize_secrets(content).unwrap();

        assert!(sanitized.contains(r#""PASSWORD": "********""#));
        assert!(sanitized.contains(r#""Token": "********""#));
        assert!(sanitized.contains(r#""MY_SECRET": "********""#));
    }

    #[test]
    fn test_sanitize_secrets_no_secrets() {
        let content = r#"
        {
            "name": "test",
            "version": "1.0.0",
            "description": "A test configuration"
        }
        "#;

        let sanitized = sanitize_secrets(content).unwrap();

        // Content should remain unchanged
        assert_eq!(sanitized.trim(), content.trim());
    }

    #[test]
    fn test_sanitize_secrets_partial_matches() {
        let content = r#"
        {
            "user_password_hash": "hash123",
            "token_expiry": "2024-01-01",
            "secret_key": "key123",
            "password_reset_url": "url123"
        }
        "#;

        let sanitized = sanitize_secrets(content).unwrap();

        assert!(sanitized.contains(r#""user_password_hash": "********""#));
        assert!(sanitized.contains(r#""token_expiry": "********""#));
        assert!(sanitized.contains(r#""secret_key": "********""#));
        assert!(sanitized.contains(r#""password_reset_url": "********""#));
    }

    #[test]
    fn doctor_env_snapshot_includes_deacon_no_prompt_when_set() {
        temp_env::with_var("DEACON_NO_PROMPT", Some("1"), || {
            let info = collect_environment_info();
            assert_eq!(
                info.variables.get("DEACON_NO_PROMPT").map(String::as_str),
                Some("1")
            );
        });
    }

    #[test]
    fn path_truncation_never_splits_a_multibyte_character() {
        // 199 ASCII bytes, then a 3-byte character straddling the 200-byte cut.
        let value = format!("{}€/bin", "a".repeat(199));
        let truncated = truncate_on_char_boundary(&value, PATH_SNAPSHOT_MAX_BYTES);
        assert_eq!(truncated, format!("{}...", "a".repeat(199)));
        assert_eq!(truncate_on_char_boundary("short", 200), "short");
        let exact = "b".repeat(200);
        assert_eq!(truncate_on_char_boundary(&exact, 200), exact);

        // Through the snapshot itself, as a non-ASCII directory in PATH would.
        temp_env::with_var("PATH", Some(value.as_str()), || {
            let info = collect_environment_info();
            assert_eq!(
                info.variables.get("PATH").map(String::as_str),
                Some(format!("{}...", "a".repeat(199)).as_str())
            );
        });
    }

    #[test]
    fn doctor_env_snapshot_treats_an_empty_registry_variable_as_unset() {
        temp_env::with_vars(
            [
                ("GITHUB_TOKEN", Some("")),
                ("DEACON_REGISTRY_TOKEN", Some("")),
            ],
            || {
                let info = collect_environment_info();
                assert!(!info.variables.contains_key("GITHUB_TOKEN"));
                assert!(!info.variables.contains_key("DEACON_REGISTRY_TOKEN"));
            },
        );
    }

    #[test]
    fn doctor_env_snapshot_reports_registry_secrets_by_presence_only() {
        let sentinel = "doctor-sentinel-secret-826";
        let vars = [
            "DEACON_REGISTRY_TOKEN",
            "DEACON_REGISTRY_USER",
            "DEACON_REGISTRY_PASS",
            "DEVCONTAINERS_OCI_AUTH",
            "GITHUB_TOKEN",
        ];
        temp_env::with_vars(vars.map(|v| (v, Some(sentinel))), || {
            let info = collect_environment_info();
            for var in vars {
                assert_eq!(
                    info.variables.get(var).map(String::as_str),
                    Some(PRESENCE_ONLY_VALUE),
                    "{var} must be reported as present"
                );
            }
            let json = serde_json::to_string(&info).unwrap();
            assert!(!json.contains(sentinel), "a registry secret leaked");
        });
        temp_env::with_vars(vars.map(|v| (v, None::<&str>)), || {
            let info = collect_environment_info();
            for var in vars {
                assert!(!info.variables.contains_key(var), "{var} is unset");
            }
        });
    }

    #[tokio::test]
    async fn trust_store_summary_counts_entries_and_does_not_write() {
        let tmp = tempfile::TempDir::new().unwrap();
        let summary = collect_trust_store_summary(Some(tmp.path())).await;
        assert!(summary.path.ends_with("trusted_workspaces.json"));
        assert_eq!(summary.entry_count, 0);
        assert!(summary.error.is_none());
        assert!(!tmp.path().join("trusted_workspaces.json").exists());

        let store_path = tmp.path().join("trusted_workspaces.json");
        std::fs::write(
            &store_path,
            r#"{"workspaces":[{"path":"/a","lastTrustedAt":"2026-12-12T21:00:00Z"},{"path":"/b","lastTrustedAt":"2026-12-12T21:00:01Z"}]}"#,
        )
        .unwrap();
        let summary = collect_trust_store_summary(Some(tmp.path())).await;
        assert_eq!(summary.entry_count, 2);
        assert!(summary.error.is_none());

        std::fs::write(&store_path, b"{not-json").unwrap();
        let summary = collect_trust_store_summary(Some(tmp.path())).await;
        assert_eq!(summary.entry_count, 0);
        assert!(summary.error.is_some());
        assert_eq!(std::fs::read(&store_path).unwrap(), b"{not-json");
    }

    #[test]
    fn runtime_probe_skips_when_the_binary_is_missing_and_fails_when_the_daemon_does() {
        let missing = DockerDiagnostics {
            runtime: "podman".to_string(),
            installed: false,
            version: None,
            daemon_running: false,
            info_summary: None,
            skipped_probes: Vec::new(),
        };
        let skip = classify_runtime_probe(&missing);
        assert_eq!(skip.name, "runtime");
        assert_eq!(skip.status, "skip");
        assert!(skip.detail.contains("binary missing"));

        let down = DockerDiagnostics {
            runtime: "docker".to_string(),
            installed: true,
            version: Some("Docker version 29".to_string()),
            daemon_running: false,
            info_summary: None,
            skipped_probes: Vec::new(),
        };
        let fail = classify_runtime_probe(&down);
        assert_eq!(fail.status, "fail");
        assert!(fail.remediation.is_some());

        temp_env::with_vars(
            [
                ("DOCKER_HOST", Some("tcp://127.0.0.1:9")),
                ("CONTAINER_HOST", None::<&str>),
            ],
            || {
                let probe = probe_socket(&down, true);
                assert_eq!(probe.status, "fail", "{}", probe.detail);
                assert!(probe.detail.contains("unreachable"), "{}", probe.detail);
                let missing = probe_socket(&down, false);
                assert_eq!(missing.status, "skip");
                let reachable = DockerDiagnostics {
                    daemon_running: true,
                    runtime: down.runtime.clone(),
                    installed: true,
                    version: down.version.clone(),
                    info_summary: None,
                    skipped_probes: Vec::new(),
                };
                let probe = probe_socket(&reachable, true);
                assert_eq!(probe.status, "pass");
                assert!(probe.detail.contains("DOCKER_HOST"), "{}", probe.detail);
            },
        );

        // Unregistered credentials in DOCKER_HOST must never appear in the
        // probe detail — redaction registry registration is not required.
        let secret = "unregistered-docker-host-credential-023";
        let credentialed_host = format!("tcp://robot:{secret}@127.0.0.1:9");
        temp_env::with_vars(
            [
                ("DOCKER_HOST", Some(credentialed_host.as_str())),
                ("CONTAINER_HOST", None::<&str>),
            ],
            || {
                let probe = probe_socket(&down, true);
                assert!(
                    !probe.detail.contains(secret),
                    "raw DOCKER_HOST credential leaked into probe detail: {}",
                    probe.detail
                );
                assert!(
                    probe.detail.contains("DOCKER_HOST=tcp://127.0.0.1:9")
                        || (probe.detail.contains("DOCKER_HOST=")
                            && probe.detail.contains("127.0.0.1")),
                    "sanitized host should remain visible: {}",
                    probe.detail
                );
            },
        );

        let up = DockerDiagnostics {
            daemon_running: true,
            ..down
        };
        assert_eq!(classify_runtime_probe(&up).status, "pass");
    }

    #[test]
    fn uninstalled_tool_reasons_are_skips() {
        assert!(looks_uninstalled(
            "`docker buildx version` exited with exit status: 1: docker: unknown command: docker buildx"
        ));
        assert!(looks_uninstalled("looking up compose provider failed"));
        assert!(!looks_uninstalled(
            "`docker buildx version` exceeded the 10s probe timeout"
        ));
    }

    #[test]
    fn json_error_document_is_one_object() {
        let doc = serde_json::json!({
            "outcome": "error",
            "message": "boom",
            "description": "boom",
        });
        let text = serde_json::to_string(&doc).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["outcome"], "error");
    }

    fn fixture_info(secret: &str) -> DoctorInfo {
        DoctorInfo {
            cli_version: "0.0.0-test".to_string(),
            host_os: HostOsInfo {
                name: "linux".to_string(),
                version: "test".to_string(),
                arch: "x86_64".to_string(),
            },
            platform: PlatformInfo {
                platform_type: "Linux".to_string(),
                is_wsl: false,
                supports_full_capabilities: true,
                supports_full_user_remapping: true,
                needs_docker_desktop_path_conversion: false,
            },
            docker_info: DockerDiagnostics {
                runtime: "docker".to_string(),
                installed: false,
                version: None,
                daemon_running: false,
                info_summary: None,
                skipped_probes: Vec::new(),
            },
            disk_space: DiskSpaceInfo {
                total_bytes: 0,
                available_bytes: 0,
                used_bytes: 0,
                error: None,
            },
            config_discovery: ConfigDiscoveryInfo {
                config_files_found: Vec::new(),
                workspace_folder: None,
                primary_config: None,
            },
            features: Vec::new(),
            last_build_hash: None,
            cache_stats: CacheStats {
                docker_cache_size: None,
                build_cache_size: None,
            },
            environment: EnvironmentInfo {
                variables: [(
                    "HTTP_PROXY".to_string(),
                    format!("http://user:{secret}@proxy.example:3128"),
                )]
                .into_iter()
                .collect(),
                shell: None,
                home: None,
                path: None,
            },
            runtime_config: RuntimeConfig {
                log_level: "warn".to_string(),
                log_format: "text".to_string(),
                redaction_enabled: true,
                container_runtime: "docker".to_string(),
            },
            resources: ResourceInfo {
                total_memory: 0,
                available_memory: 0,
                cpu_count: 1,
                load_average: None,
            },
            trust_store: TrustStoreSummary::default(),
            strict_mode: StrictModeSummary::default(),
            probes: vec![DoctorProbe::skip("runtime", "binary missing", None)],
        }
    }

    #[tokio::test]
    async fn support_bundle_strips_unregistered_url_credentials() {
        // Credentials embedded in URL-shaped env vars must be scrubbed even
        // when they were never added to the redaction registry.
        let secret = "synth-secret-023-bundle-token";
        let redaction = crate::redaction::RedactionConfig::default();
        let dir = tempfile::TempDir::new().unwrap();
        let bundle = dir.path().join("bundle.zip");
        let context = DoctorContext {
            workspace_folder: None,
            config: None,
            runtime: None,
            user_data_folder: None,
            strictness: Ok(crate::strict::Strictness::Reference),
        };
        create_support_bundle(fixture_info(secret), bundle.clone(), &context, redaction)
            .await
            .unwrap();

        let file = std::fs::File::open(&bundle).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut all = String::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut entry, &mut buf).unwrap();
            all.push_str(&buf);
        }
        assert!(
            !all.contains(secret),
            "unregistered URL credential leaked into the support bundle"
        );
    }

    #[test]
    fn sanitize_url_credentials_strips_userinfo() {
        assert_eq!(
            sanitize_url_credentials("tcp://robot:s3cret@127.0.0.1:2376"),
            "tcp://127.0.0.1:2376"
        );
        assert_eq!(
            sanitize_url_credentials("unix:///var/run/docker.sock"),
            "unix:///var/run/docker.sock"
        );
        assert_eq!(
            scrub_embedded_url_credentials("daemon unreachable (DOCKER_HOST=tcp://u:p@h:1)"),
            "daemon unreachable (DOCKER_HOST=tcp://h:1)"
        );
    }
}

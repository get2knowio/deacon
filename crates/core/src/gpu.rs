//! GPU mode handling for devcontainer operations
//!
//! This module provides types for managing GPU resource requests and detection
//! during devcontainer lifecycle operations, particularly for the `up` command.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use tracing::{debug, info, instrument, warn};

/// Represents how GPU requests should be handled during devcontainer operations.
///
/// This enum controls whether GPU resources are requested when creating containers,
/// with support for automatic detection of host GPU capabilities.
///
/// # CLI Integration
///
/// When using this type in CLI arguments, implement `clap::ValueEnum` in the binary crate
/// to enable parsing from command-line strings. The `FromStr` implementation here provides
/// the underlying parsing logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GpuMode {
    /// Always request GPU resources regardless of host capabilities.
    All,
    /// Probe host GPU capability; request if available, else warn and skip.
    Detect,
    /// Never request GPU resources (default behavior).
    #[default]
    None,
}

impl fmt::Display for GpuMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GpuMode::All => write!(f, "all"),
            GpuMode::Detect => write!(f, "detect"),
            GpuMode::None => write!(f, "none"),
        }
    }
}

impl FromStr for GpuMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "all" => Ok(GpuMode::All),
            "detect" => Ok(GpuMode::Detect),
            "none" => Ok(GpuMode::None),
            _ => Err(format!(
                "Invalid GPU mode: '{}'. Valid values are: all, detect, none",
                s
            )),
        }
    }
}

/// Result of probing the host system for GPU capabilities.
///
/// This struct captures whether a GPU-capable runtime was detected on the host,
/// along with optional diagnostic information about the runtime or any probe failures.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostGpuCapability {
    /// Whether a GPU-capable runtime is detected on the host.
    pub available: bool,

    /// Name of the detected GPU runtime (e.g., "nvidia", "amd").
    ///
    /// This field is only present when `available` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_name: Option<String>,

    /// Warning detail if GPU detection fails.
    ///
    /// This field is mutually exclusive with `available == true` and provides
    /// diagnostic information when probing encounters errors but execution can continue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_error: Option<String>,
}

impl HostGpuCapability {
    /// Create a new capability indicating GPU is available with the given runtime.
    pub fn available(runtime_name: impl Into<String>) -> Self {
        Self {
            available: true,
            runtime_name: Some(runtime_name.into()),
            probe_error: None,
        }
    }

    /// Create a new capability indicating GPU is not available.
    pub fn unavailable() -> Self {
        Self {
            available: false,
            runtime_name: None,
            probe_error: None,
        }
    }

    /// Create a new capability indicating probe failed with the given error.
    pub fn probe_failed(error: impl Into<String>) -> Self {
        Self {
            available: false,
            runtime_name: None,
            probe_error: Some(error.into()),
        }
    }
}

/// Tracks how a selected GPU mode is applied during a single operation.
///
/// This struct captures the application of GPU resource requests across different
/// execution paths (run, build, compose) and whether warnings were emitted for
/// unavailable GPU capabilities.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpGpuApplication {
    /// The GPU mode selected for this operation (user-specified or defaulted).
    pub selected_mode: GpuMode,

    /// Whether GPU requests were applied to docker run operations.
    pub applies_to_run: bool,

    /// Whether GPU requests were applied to docker build operations.
    pub applies_to_build: bool,

    /// Whether GPU requests were applied to compose service invocations.
    pub applies_to_compose: bool,

    /// Whether a warning was emitted for missing GPU capabilities in detect mode.
    pub warning_emitted: bool,
}

impl UpGpuApplication {
    /// Create a new GPU application tracker with the given mode.
    pub fn new(selected_mode: GpuMode) -> Self {
        Self {
            selected_mode,
            applies_to_run: false,
            applies_to_build: false,
            applies_to_compose: false,
            warning_emitted: false,
        }
    }
}

/// Whether a runtime binary path refers to podman, by basename (mirrors the flavor inference used by `CliRuntime::with_runtime_path` in `docker.rs`).
fn runtime_path_is_podman(runtime_path: &str) -> bool {
    std::path::Path::new(runtime_path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|name| name.contains("podman"))
        .unwrap_or(false)
}

/// Detect GPU capability on the host by checking for GPU-capable runtimes.
///
/// This function queries the Docker daemon for available runtimes and checks
/// if GPU-capable runtimes (such as `nvidia`) are present.
///
/// # Arguments
/// * `runtime_path` - Path to the container runtime binary (e.g., "docker" or "podman")
/// * `global_args` - Global CLI arguments (`--docker-arg`) placed before `info`
///
/// # Returns
/// * `HostGpuCapability` indicating whether GPU support is available, unavailable,
///   or if detection failed
///
/// # Best-Effort Detection
/// This detection is best-effort and will not fail the overall operation:
/// - If the runtime command fails, returns `HostGpuCapability::probe_failed()`
/// - If no GPU runtime is found, returns `HostGpuCapability::unavailable()`
/// - If a GPU runtime is found, returns `HostGpuCapability::available(runtime_name)`
#[instrument(skip(runtime_path, global_args))]
pub async fn detect_gpu_capability(
    runtime_path: &str,
    global_args: &[String],
) -> HostGpuCapability {
    debug!("Detecting GPU capability using runtime: {}", runtime_path);

    // Podman has no `.Runtimes` field in `podman info`, so the docker-shaped
    // `--format {{json .Runtimes}}` query below errors ("can't evaluate field
    // Runtimes in type *define.Info"). Podman exposes GPUs via CDI devices, not
    // an OCI-runtime registry, so there is nothing equivalent to probe here.
    // Treat it as "no GPU runtime detected" (a clean, non-error result) so
    // `--gpu detect` proceeds without acceleration and without a noisy WARN.
    if runtime_path_is_podman(runtime_path) {
        debug!(
            "GPU runtime detection is not supported on podman ({}); treating as unavailable",
            runtime_path
        );
        return HostGpuCapability::unavailable();
    }

    // The reference's own probe (`devContainersSpecCLI.js`, `Mf`): `docker info -f
    // {{.Runtimes.nvidia}}`, available when its output names `nvidia-container-runtime`.
    // A host without the runtime prints `<no value>` and exits 0: a clean negative.
    let output = crate::runtime_cli::command(runtime_path, global_args)
        .arg("info")
        .arg("-f")
        .arg("{{.Runtimes.nvidia}}")
        .output()
        .await;

    match output {
        Ok(output) => {
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let error_msg =
                    format!("Failed to query container runtime info: {}", stderr.trim());
                debug!("{}", error_msg);
                return HostGpuCapability::probe_failed(error_msg);
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stdout_names_nvidia_runtime(&stdout) {
                debug!("Found nvidia runtime");
                HostGpuCapability::available("nvidia")
            } else {
                debug!("No GPU-capable runtime found");
                HostGpuCapability::unavailable()
            }
        }
        Err(e) => {
            let error_msg = format!("Failed to execute runtime info command: {}", e);
            debug!("{}", error_msg);
            HostGpuCapability::probe_failed(error_msg)
        }
    }
}

/// The reference's availability test on the probe's output:
/// `stdout.includes("nvidia-container-runtime")`.
fn stdout_names_nvidia_runtime(stdout: &str) -> bool {
    stdout.contains("nvidia-container-runtime")
}

/// What a configuration's `hostRequirements.gpu` asks for.
///
/// The reference CLI decides everything GPU-related on the JavaScript TRUTHINESS of this
/// one value (`devContainersSpecCLI.js` 0.93.0, `GU` for a single container and `IU` for
/// Compose): a falsy value (absent, `null`, `false`, `0`, `""`) asks for nothing, so
/// nothing is probed and no GPU is requested; `"optional"` asks for one without warning
/// when there is none; every other value asks for a required GPU. The spec defines only
/// a boolean, `"optional"` or an object, and deacon warns about any other value
/// ([`GpuRequirement::from_config`]), or rejects it under `--strict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuRequirement {
    /// `hostRequirements.gpu` is absent or falsy (`false`, and the undefined `null`, `0`
    /// and `""`).
    NotRequested,
    /// `true`, an object (`{"cores": 2}`, even `{}`), and any other truthy value the spec
    /// does not define (`"maybe"`, `1`, `[]`).
    Required,
    /// `"optional"`.
    Optional,
}

impl GpuRequirement {
    /// Classify a `hostRequirements.gpu` value the way the reference does, by
    /// JavaScript truthiness, accepting any value. Use [`GpuRequirement::from_config`]
    /// where the value is first read, so an undefined value is warned about (or rejected
    /// under `--strict`) exactly once.
    pub fn classify(value: Option<&serde_json::Value>) -> Self {
        use serde_json::Value;
        match value {
            None | Some(Value::Null) | Some(Value::Bool(false)) => Self::NotRequested,
            Some(Value::String(s)) if s == "optional" => Self::Optional,
            Some(Value::String(s)) if s.is_empty() => Self::NotRequested,
            Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Self::NotRequested,
            Some(_) => Self::Required,
        }
    }

    /// Classify an authored `hostRequirements.gpu` value, checking its shape against the
    /// spec (a boolean, `"optional"` or an object).
    ///
    /// A value the spec does not define is tolerated as the reference tolerates it
    /// ([`GpuRequirement::classify`]) with ONE warning recommending strict mode; under
    /// `--strict` / `DEACON_STRICT` it is rejected with the validation error deacon has
    /// always given.
    pub fn from_config(
        value: Option<&serde_json::Value>,
        strictness: crate::strict::Strictness,
    ) -> crate::errors::Result<Self> {
        use crate::errors::ConfigError;
        let classified = Self::classify(value);
        let Some(message) = undefined_shape_message(value) else {
            return Ok(classified);
        };
        let treated_as = match classified {
            Self::NotRequested => "as not asking for a GPU",
            Self::Required => "as requiring a GPU",
            Self::Optional => "as an optional GPU",
        };
        strictness
            .tolerate(format!(
                "{message} Treating it {treated_as}, as the reference CLI does; \
                 use --strict (or DEACON_STRICT=1) to reject it."
            ))
            .map_err(|_| ConfigError::Validation { message })?;
        Ok(classified)
    }

    /// Whether the configuration asks for a GPU at all (the reference's truthiness test).
    pub fn is_requested(self) -> bool {
        !matches!(self, Self::NotRequested)
    }
}

/// The validation error for a `hostRequirements.gpu` value the spec does not define, or
/// `None` for a boolean, `"optional"`, an object, or an absent value.
fn undefined_shape_message(value: Option<&serde_json::Value>) -> Option<String> {
    use serde_json::Value;
    match value? {
        Value::Bool(_) | Value::Object(_) => None,
        Value::String(s) if s == "optional" => None,
        Value::String(s) => Some(format!(
            "Invalid hostRequirements.gpu string '{}'. Expected 'optional'.",
            s
        )),
        other => Some(format!(
            "Invalid hostRequirements.gpu value: expected boolean, 'optional', or object, got {}.",
            json_type_name(other)
        )),
    }
}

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

/// The `docker create` arguments a resolved GPU mode adds: `--gpus all` for
/// [`GpuMode::All`], the reference's own flag (`GU`); nothing otherwise. `Detect` is never
/// passed here resolved, and adds nothing.
pub fn gpu_create_args(mode: GpuMode) -> Vec<String> {
    match mode {
        GpuMode::All => vec!["--gpus".to_string(), "all".to_string()],
        GpuMode::None | GpuMode::Detect => Vec::new(),
    }
}

/// The reference's warning when a required GPU is not available (`GU` / `IU`).
pub const GPU_REQUIRED_BUT_MISSING_WARNING: &str =
    "No GPU support found yet a GPU was required - consider marking it as \"optional\"";

/// Decide whether the container about to be CREATED gets GPU access, probing the host only
/// when the answer depends on it.
///
/// Call this on the create path only: a container that already exists keeps whatever it
/// was created with, and the reference asks nothing on reattach. The returned mode is
/// always resolved, [`GpuMode::All`] or [`GpuMode::None`], never `Detect`.
///
/// The rule, measured from `@devcontainers/cli` 0.93.0 (`GU`, `IU` and `Mf` in
/// `dist/spec-node/devContainersSpecCLI.js`):
///
/// * `hostRequirements.gpu` absent or falsy: no probe, no GPU, whatever
///   `--gpu-availability` says. `all` only answers the availability question for a
///   configuration that asks; it never adds a GPU to one that does not.
/// * Asked for (`true`, `"optional"`, an object, any other truthy value): `--gpu-availability all` means
///   available and `none` means unavailable, both without a probe; `detect` (the default)
///   runs `docker info -f {{.Runtimes.nvidia}}`. A probe that fails warns and counts as
///   unavailable.
/// * Available: request the GPU. Unavailable and not `"optional"`: warn
///   ([`GPU_REQUIRED_BUT_MISSING_WARNING`]) and create the container without one. Never
///   an error: `hostRequirements` are advisory.
///
/// `suppress_warning` is `--ignore-host-requirements`, which downgrades the
/// unmet-requirement warning to a debug log as it does for cpus, memory and storage.
pub async fn resolve_gpu_request<D>(
    docker: &D,
    requested: GpuMode,
    requirement: GpuRequirement,
    suppress_warning: bool,
) -> GpuMode
where
    D: crate::docker::Docker + ?Sized,
{
    if !requirement.is_requested() {
        debug!("Configuration does not ask for a GPU (hostRequirements.gpu); not probing");
        return GpuMode::None;
    }

    let available = match requested {
        GpuMode::All => true,
        GpuMode::None => false,
        GpuMode::Detect => {
            let capability = docker.detect_gpu_capability().await;
            if let Some(error) = &capability.probe_error {
                warn!(
                    "Could not detect GPU support: {}. Use '--gpu-availability all' to enable GPU support.",
                    error
                );
            }
            capability.available
        }
    };

    if available {
        info!("GPU support found, add GPU flags to docker call.");
        return GpuMode::All;
    }
    if requirement == GpuRequirement::Required {
        if suppress_warning {
            debug!("{}", GPU_REQUIRED_BUT_MISSING_WARNING);
        } else {
            warn!("{}", GPU_REQUIRED_BUT_MISSING_WARNING);
        }
    }
    GpuMode::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gpu_mode_default() {
        assert_eq!(GpuMode::default(), GpuMode::None);
    }

    #[test]
    fn test_gpu_mode_display() {
        assert_eq!(GpuMode::All.to_string(), "all");
        assert_eq!(GpuMode::Detect.to_string(), "detect");
        assert_eq!(GpuMode::None.to_string(), "none");
    }

    #[test]
    fn test_gpu_mode_from_str() {
        assert_eq!("all".parse::<GpuMode>().unwrap(), GpuMode::All);
        assert_eq!("detect".parse::<GpuMode>().unwrap(), GpuMode::Detect);
        assert_eq!("none".parse::<GpuMode>().unwrap(), GpuMode::None);
        assert_eq!("ALL".parse::<GpuMode>().unwrap(), GpuMode::All);
        assert_eq!("Detect".parse::<GpuMode>().unwrap(), GpuMode::Detect);
        assert!("invalid".parse::<GpuMode>().is_err());
    }

    #[test]
    fn test_gpu_mode_serde() {
        let mode = GpuMode::Detect;
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(json, r#""detect""#);
        let parsed: GpuMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, mode);
    }

    #[test]
    fn test_host_gpu_capability_available() {
        let cap = HostGpuCapability::available("nvidia");
        assert!(cap.available);
        assert_eq!(cap.runtime_name, Some("nvidia".to_string()));
        assert_eq!(cap.probe_error, None);
    }

    #[test]
    fn test_host_gpu_capability_unavailable() {
        let cap = HostGpuCapability::unavailable();
        assert!(!cap.available);
        assert_eq!(cap.runtime_name, None);
        assert_eq!(cap.probe_error, None);
    }

    #[test]
    fn test_host_gpu_capability_probe_failed() {
        let cap = HostGpuCapability::probe_failed("runtime error");
        assert!(!cap.available);
        assert_eq!(cap.runtime_name, None);
        assert_eq!(cap.probe_error, Some("runtime error".to_string()));
    }

    #[test]
    fn test_host_gpu_capability_serde() {
        let cap = HostGpuCapability::available("nvidia");
        let json = serde_json::to_string(&cap).unwrap();
        let parsed: HostGpuCapability = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.available, cap.available);
        assert_eq!(parsed.runtime_name, cap.runtime_name);

        // Test that None fields are omitted
        let cap_unavailable = HostGpuCapability::unavailable();
        let json = serde_json::to_string(&cap_unavailable).unwrap();
        assert!(!json.contains("runtimeName"));
        assert!(!json.contains("probeError"));
    }

    #[test]
    fn test_up_gpu_application_new() {
        let app = UpGpuApplication::new(GpuMode::Detect);
        assert_eq!(app.selected_mode, GpuMode::Detect);
        assert!(!app.applies_to_run);
        assert!(!app.applies_to_build);
        assert!(!app.applies_to_compose);
        assert!(!app.warning_emitted);
    }

    #[test]
    fn test_up_gpu_application_default() {
        let app = UpGpuApplication::default();
        assert_eq!(app.selected_mode, GpuMode::None);
    }

    #[tokio::test]
    async fn test_detect_gpu_capability_with_invalid_runtime() {
        // Test with a non-existent runtime binary
        let result = detect_gpu_capability("nonexistent-docker-binary-xyz", &[]).await;
        assert!(!result.available);
        assert!(result.probe_error.is_some());
        assert!(
            result
                .probe_error
                .unwrap()
                .contains("Failed to execute runtime info command")
        );
    }

    #[test]
    fn test_runtime_path_is_podman() {
        assert!(runtime_path_is_podman("podman"));
        assert!(runtime_path_is_podman("/usr/bin/podman"));
        assert!(runtime_path_is_podman("podman-remote"));
        assert!(!runtime_path_is_podman("docker"));
        assert!(!runtime_path_is_podman("/usr/local/bin/docker"));
    }

    #[tokio::test]
    async fn test_detect_gpu_capability_podman_is_unavailable_not_error() {
        // Podman short-circuits to a clean "unavailable" result without shelling
        // out (the binary name need not exist) and without surfacing a probe
        // error — so `--gpu detect` proceeds quietly without acceleration.
        let result = detect_gpu_capability("/nonexistent/path/podman", &[]).await;
        assert!(!result.available);
        assert!(
            result.probe_error.is_none(),
            "podman GPU detection must not report a probe error: {:?}",
            result.probe_error
        );
    }

    // ---- When to probe, and what the created container gets (reference `GU`/`IU`/`Mf`) ----

    use crate::docker::mock::{MockDocker, MockDockerConfig};
    use serde_json::json;

    fn engine(gpu_runtime_available: bool) -> MockDocker {
        MockDocker::with_config(MockDockerConfig {
            gpu_runtime_available,
            ..Default::default()
        })
    }

    async fn decide(
        docker: &MockDocker,
        requested: GpuMode,
        gpu: Option<serde_json::Value>,
    ) -> GpuMode {
        let requirement = GpuRequirement::classify(gpu.as_ref());
        resolve_gpu_request(docker, requested, requirement, false).await
    }

    /// The forms the reference treats as asking for a GPU: JS truthiness of
    /// `hostRequirements.gpu`, so an empty object counts.
    fn truthy_forms() -> Vec<serde_json::Value> {
        vec![
            json!(true),
            json!("optional"),
            json!({}),
            json!({"cores": 2, "memory": "4gb"}),
            // Values the spec does not define, which the reference treats as required.
            json!("maybe"),
            json!(1),
            json!([]),
        ]
    }

    #[tokio::test]
    async fn no_gpu_requirement_never_probes_and_requests_nothing() {
        // Even on a GPU host: the configuration did not ask, so the default `detect`
        // asks the engine nothing and the container gets no `--gpus`.
        for gpu in [None, Some(json!(false))] {
            for requested in [GpuMode::Detect, GpuMode::None] {
                let docker = engine(true);
                let mode = decide(&docker, requested, gpu.clone()).await;
                assert_eq!(docker.gpu_probe_count(), 0, "{requested} / {gpu:?}");
                assert_eq!(mode, GpuMode::None, "{requested} / {gpu:?}");
                assert!(gpu_create_args(mode).is_empty());
            }
        }
    }

    #[tokio::test]
    async fn gpu_availability_all_adds_no_gpu_to_a_configuration_that_does_not_ask() {
        // The reference's `all` (`Mf`) only answers "is a GPU available?", and `GU`/`IU`
        // never ask that unless `hostRequirements.gpu` is truthy: no probe, no `--gpus`.
        for gpu in [None, Some(json!(false)), Some(json!(0)), Some(json!(""))] {
            let docker = engine(true);
            let mode = decide(&docker, GpuMode::All, gpu.clone()).await;
            assert_eq!(docker.gpu_probe_count(), 0, "{gpu:?}");
            assert_eq!(mode, GpuMode::None, "{gpu:?}");
            assert!(gpu_create_args(mode).is_empty(), "{gpu:?}");
        }
    }

    #[tokio::test]
    async fn every_truthy_form_probes_once_and_requests_the_gpu_when_available() {
        for gpu in truthy_forms() {
            let docker = engine(true);
            let mode = decide(&docker, GpuMode::Detect, Some(gpu.clone())).await;
            assert_eq!(docker.gpu_probe_count(), 1, "{gpu}");
            assert_eq!(mode, GpuMode::All, "{gpu}");
            assert_eq!(gpu_create_args(mode), ["--gpus", "all"], "{gpu}");
        }
    }

    #[tokio::test]
    async fn every_truthy_form_proceeds_without_a_gpu_when_none_is_available() {
        for gpu in truthy_forms() {
            let docker = engine(false);
            let mode = decide(&docker, GpuMode::Detect, Some(gpu.clone())).await;
            assert_eq!(docker.gpu_probe_count(), 1, "{gpu}");
            assert_eq!(mode, GpuMode::None, "{gpu}");
            assert!(gpu_create_args(mode).is_empty(), "{gpu}");
        }
    }

    #[tokio::test]
    async fn explicit_availability_answers_the_question_without_a_probe() {
        // The reference's `Mf`: `all` is available and `none` unavailable, before any
        // `docker info`.
        for gpu in truthy_forms() {
            let docker = engine(false);
            assert_eq!(
                decide(&docker, GpuMode::All, Some(gpu.clone())).await,
                GpuMode::All
            );
            let docker_none = engine(true);
            assert_eq!(
                decide(&docker_none, GpuMode::None, Some(gpu.clone())).await,
                GpuMode::None
            );
            assert_eq!(docker.gpu_probe_count() + docker_none.gpu_probe_count(), 0);
        }
    }

    #[tokio::test]
    async fn a_runtime_without_a_probe_reports_a_failure_not_a_quiet_no() {
        struct NoProbe;
        #[allow(async_fn_in_trait)]
        impl crate::docker::Docker for NoProbe {
            async fn ping(&self) -> crate::errors::Result<()> {
                Ok(())
            }
            async fn list_containers(
                &self,
                _: Option<&str>,
            ) -> crate::errors::Result<Vec<crate::docker::ContainerInfo>> {
                Ok(Vec::new())
            }
            async fn inspect_container(
                &self,
                _: &str,
            ) -> crate::errors::Result<Option<crate::docker::ContainerInfo>> {
                Ok(None)
            }
            async fn inspect_image(
                &self,
                _: &str,
            ) -> crate::errors::Result<Option<crate::docker::ImageInfo>> {
                Ok(None)
            }
            async fn exec(
                &self,
                _: &str,
                _: &[String],
                _: crate::docker::ExecConfig,
            ) -> crate::errors::Result<crate::docker::ExecResult> {
                unreachable!()
            }
            async fn stop_container(&self, _: &str, _: Option<u32>) -> crate::errors::Result<()> {
                Ok(())
            }
        }
        let capability = crate::docker::Docker::detect_gpu_capability(&NoProbe).await;
        assert!(!capability.available);
        assert!(capability.probe_error.is_some());
        // ... and a required GPU then proceeds without one, as on a failed `docker info`.
        let mode =
            resolve_gpu_request(&NoProbe, GpuMode::Detect, GpuRequirement::Required, false).await;
        assert_eq!(mode, GpuMode::None);
    }

    #[test]
    fn gpu_requirement_classifies_like_the_references_truthiness() {
        use GpuRequirement::*;
        let cases = [
            (None, NotRequested),
            (Some(json!(null)), NotRequested),
            (Some(json!(false)), NotRequested),
            (Some(json!(0)), NotRequested),
            (Some(json!(0.0)), NotRequested),
            (Some(json!("")), NotRequested),
            (Some(json!(true)), Required),
            (Some(json!({})), Required),
            (Some(json!({"cores": 2})), Required),
            (Some(json!("optional")), Optional),
            (Some(json!("maybe")), Required),
            (Some(json!("Optional")), Required),
            (Some(json!(1)), Required),
            (Some(json!(-1)), Required),
            (Some(json!([])), Required),
        ];
        for (value, expected) in cases {
            assert_eq!(
                GpuRequirement::classify(value.as_ref()),
                expected,
                "{value:?}"
            );
        }
    }

    #[test]
    fn a_spec_defined_gpu_value_is_accepted_in_both_modes() {
        use crate::strict::Strictness;
        for strictness in [Strictness::Reference, Strictness::Strict] {
            for value in [
                None,
                Some(json!(true)),
                Some(json!(false)),
                Some(json!("optional")),
                Some(json!({})),
                Some(json!({"cores": 2})),
            ] {
                assert_eq!(
                    GpuRequirement::from_config(value.as_ref(), strictness).unwrap(),
                    GpuRequirement::classify(value.as_ref()),
                    "{strictness:?} / {value:?}"
                );
            }
        }
    }

    #[test]
    fn an_undefined_gpu_value_is_tolerated_as_the_reference_does_by_default() {
        use crate::strict::Strictness;
        let cases = [
            (json!("maybe"), GpuRequirement::Required),
            (json!(1), GpuRequirement::Required),
            (json!([]), GpuRequirement::Required),
            (json!(0), GpuRequirement::NotRequested),
            (json!(""), GpuRequirement::NotRequested),
        ];
        for (value, expected) in cases {
            assert_eq!(
                GpuRequirement::from_config(Some(&value), Strictness::Reference).unwrap(),
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn an_undefined_gpu_value_is_rejected_under_strict_with_the_validation_error() {
        use crate::strict::Strictness;
        let err = GpuRequirement::from_config(Some(&json!("maybe")), Strictness::Strict)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Invalid hostRequirements.gpu string 'maybe'. Expected 'optional'."),
            "{err}"
        );
        for value in [json!(1), json!(0), json!([]), json!("")] {
            assert!(
                GpuRequirement::from_config(Some(&value), Strictness::Strict).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn the_default_mode_warning_names_the_value_and_recommends_strict_mode() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            GpuRequirement::from_config(
                Some(&json!("maybe")),
                crate::strict::Strictness::Reference,
            )
            .unwrap();
        });
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert_eq!(out.matches("WARN").count(), 1, "{out}");
        assert!(out.contains("'maybe'"), "{out}");
        assert!(out.contains("as requiring a GPU"), "{out}");
        assert!(out.contains("--strict"), "{out}");
    }

    #[test]
    fn the_probe_output_test_is_the_references_substring_match() {
        // `docker info -f {{.Runtimes.nvidia}}` on a host with the runtime registered...
        assert!(stdout_names_nvidia_runtime(
            "{nvidia-container-runtime [] <nil>}\n"
        ));
        // ...and on one without it.
        assert!(!stdout_names_nvidia_runtime("<no value>\n"));
        assert!(!stdout_names_nvidia_runtime(""));
    }

    // Note: Integration tests with real Docker commands should be in
    // crates/core/tests/gpu_detection_integration.rs or similar
}

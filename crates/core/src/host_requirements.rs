//! Host requirements evaluation and validation
//!
//! This module provides functionality to evaluate whether the host system meets
//! the minimum requirements specified in the devcontainer configuration.
//!
//! Uses the sysinfo crate to inspect actual system resources and compares them
//! against the requirements specified in HostRequirements.

use crate::config::HostRequirements;
use crate::errors::{ConfigError, Result};
use serde::Serialize;
use sysinfo::System;
use tracing::{debug, warn};

/// Trait for abstracting filesystem operations to enable testing
pub trait FilesystemProvider {
    /// Get available disk space in bytes for the given path
    fn get_available_space(&self, path: &std::path::Path) -> Result<u64>;
}

/// Default filesystem provider that uses real system calls
pub struct DefaultFilesystemProvider;

impl FilesystemProvider for DefaultFilesystemProvider {
    fn get_available_space(&self, path: &std::path::Path) -> Result<u64> {
        get_disk_space_for_path(path)
    }
}

/// Get disk space information for a given path using platform-specific APIs
pub fn get_disk_space_for_path(path: &std::path::Path) -> Result<u64> {
    #[cfg(unix)]
    {
        use std::process::Command;

        // Try to canonicalize path, fall back to parent or current directory if path doesn't exist
        let canonical_path = path.canonicalize().unwrap_or_else(|_| {
            // If path doesn't exist, try parent directory
            path.parent()
                .and_then(|p| p.canonicalize().ok())
                .unwrap_or_else(|| std::path::PathBuf::from("."))
        });

        // Try df with different options depending on the platform
        let result = if cfg!(target_os = "macos") {
            // macOS df doesn't support -B option, use -k (kilobytes)
            Command::new("df").arg("-k").arg(&canonical_path).output()
        } else {
            // Linux and other Unix systems support -B1 (bytes)
            Command::new("df").arg("-B1").arg(&canonical_path).output()
        };

        let output = result.map_err(|e| ConfigError::Validation {
            message: format!("Failed to execute df command: {}", e),
        })?;

        if !output.status.success() {
            // Try fallback with basic df command
            warn!(
                "df command failed for {}, trying fallback",
                canonical_path.display()
            );

            let fallback_output =
                Command::new("df")
                    .arg(&canonical_path)
                    .output()
                    .map_err(|e| ConfigError::Validation {
                        message: format!("Failed to execute fallback df command: {}", e),
                    })?;

            if !fallback_output.status.success() {
                return Err(ConfigError::Validation {
                    message: format!(
                        "df command failed for {}: {}",
                        canonical_path.display(),
                        String::from_utf8_lossy(&fallback_output.stderr)
                    ),
                }
                .into());
            }

            return parse_df_output(
                &String::from_utf8_lossy(&fallback_output.stdout),
                &canonical_path,
                false,
            );
        }

        let output_str = String::from_utf8_lossy(&output.stdout);
        let is_kilobytes = cfg!(target_os = "macos");
        parse_df_output(&output_str, &canonical_path, is_kilobytes)
    }

    #[cfg(windows)]
    {
        use std::process::Command;

        // Try to canonicalize path, fall back to parent or current directory if path doesn't exist
        let canonical_path = path.canonicalize().unwrap_or_else(|_| {
            // If path doesn't exist, try parent directory
            path.parent()
                .and_then(|p| p.canonicalize().ok())
                .unwrap_or_else(|| std::path::PathBuf::from("."))
        });

        // Extract drive letter from path, handling extended-length paths (\\?\D:\...)
        let path_str = canonical_path.to_string_lossy();
        let drive_letter = if path_str.starts_with(r"\\?\") && path_str.len() >= 5 {
            // Extended-length path: \\?\D:\... - drive letter is at index 4
            path_str.chars().nth(4).unwrap_or('C')
        } else {
            // Normal path: D:\... - drive letter is first char
            path_str.chars().next().unwrap_or('C')
        };

        // Use PowerShell to get free space
        let script = format!(
            "Get-WmiObject -Class Win32_LogicalDisk | Where-Object {{ $_.DeviceID -eq '{}:' }} | Select-Object -ExpandProperty FreeSpace",
            drive_letter
        );

        let output = Command::new("powershell")
            .args(["-Command", &script])
            .output()
            .map_err(|e| ConfigError::Validation {
                message: format!("Failed to execute PowerShell command: {}", e),
            })?;

        if !output.status.success() {
            return Err(ConfigError::Validation {
                message: format!(
                    "PowerShell command failed for {}: {}",
                    canonical_path.display(),
                    String::from_utf8_lossy(&output.stderr)
                ),
            }
            .into());
        }

        let output_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
        output_str.parse::<u64>().map_err(|e| {
            ConfigError::Validation {
                message: format!(
                    "Could not parse PowerShell output for {}: {}",
                    canonical_path.display(),
                    e
                ),
            }
            .into()
        })
    }

    #[cfg(not(any(unix, windows)))]
    {
        Err(ConfigError::Validation {
            message: format!(
                "Disk space checking not implemented for this platform: {}",
                path.display()
            ),
        }
        .into())
    }
}

/// Parse df command output to extract available space
fn parse_df_output(
    output_str: &str,
    canonical_path: &std::path::Path,
    is_kilobytes: bool,
) -> Result<u64> {
    let lines: Vec<&str> = output_str.lines().collect();

    // df output format varies but generally:
    // Line 1: Headers (e.g., "Filesystem 1024-blocks Used Available Use% Mounted on")
    // Line 2+: Data
    if lines.len() >= 2 {
        let data_line = lines[1];
        let fields: Vec<&str> = data_line.split_whitespace().collect();

        // Different df formats might have different column counts
        // Try to find the available space column (typically 3rd or 4th column)
        let available_column = if fields.len() >= 4 {
            3
        } else if fields.len() >= 3 {
            2
        } else {
            return Err(ConfigError::Validation {
                message: format!(
                    "Could not parse df output format for {}: {}",
                    canonical_path.display(),
                    data_line
                ),
            }
            .into());
        };

        if let Ok(available_value) = fields[available_column].parse::<u64>() {
            let available_bytes = if is_kilobytes {
                available_value * 1024 // Convert from KB to bytes
            } else {
                available_value // Already in bytes (from -B1)
            };
            return Ok(available_bytes);
        }
    }

    // Return error if parsing fails
    Err(ConfigError::Validation {
        message: format!(
            "Could not parse df output for {}: insufficient data in output",
            canonical_path.display()
        ),
    }
    .into())
}

/// Host system information collected for requirements evaluation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostInfo {
    /// Number of logical CPU cores
    pub cpu_cores: f64,
    /// Total system memory in bytes  
    pub total_memory: u64,
    /// Available storage space in bytes (for current working directory)
    pub available_storage: u64,
}

/// Result of host requirements evaluation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostRequirementsEvaluation {
    /// Host system information
    pub host_info: HostInfo,
    /// Requirements that were evaluated
    pub requirements: HostRequirements,
    /// Whether all requirements are met
    pub requirements_met: bool,
    /// Detailed evaluation results for each requirement
    pub cpu_evaluation: Option<RequirementEvaluation>,
    pub memory_evaluation: Option<RequirementEvaluation>,
    pub storage_evaluation: Option<RequirementEvaluation>,
    pub gpu_evaluation: Option<RequirementEvaluation>,
}

/// Evaluation result for a specific requirement.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequirementEvaluation {
    /// Required value (in appropriate units)
    pub required: f64,
    /// Available value (in appropriate units)
    pub available: f64,
    /// Whether this specific requirement is met
    pub met: bool,
    /// Human-readable description
    pub description: String,
}

/// Build the system snapshot, keeping the failure reason instead of panicking.
fn init_system() -> std::result::Result<System, String> {
    let mut system = System::new_all().map_err(|e| e.to_string())?;
    system.refresh_all();
    Ok(system)
}

/// Host requirements evaluator that can inspect system resources.
pub struct HostRequirementsEvaluator<F: FilesystemProvider = DefaultFilesystemProvider> {
    /// System snapshot, or the reason it could not be initialised. sysinfo 0.40 made
    /// `System` construction fallible; the constructors stay infallible and the failure
    /// surfaces from `get_host_info` / `evaluate_requirements`, which already return `Result`.
    system: std::result::Result<System, String>,
    filesystem_provider: F,
}

impl HostRequirementsEvaluator {
    /// Create a new evaluator with system information.
    pub fn new() -> Self {
        Self {
            system: init_system(),
            filesystem_provider: DefaultFilesystemProvider,
        }
    }
}

/// [`HostRequirementsEvaluator::validate_requirements`] with a fresh evaluator,
/// on a blocking thread.
///
/// Both halves block: building the evaluator reads the system's memory and CPU
/// counts, and a `storage` requirement runs `df` (PowerShell on Windows). `up`
/// and `build` evaluate from async code, so this keeps that work off the
/// runtime's worker threads (#1088). The caller's span is carried over, so the
/// advisory warning is logged as it was.
pub async fn validate_requirements_blocking(
    requirements: HostRequirements,
    workspace_path: Option<std::path::PathBuf>,
    suppress_warning: bool,
) -> Result<HostRequirementsEvaluation> {
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || {
        span.in_scope(|| {
            HostRequirementsEvaluator::new().validate_requirements(
                &requirements,
                workspace_path.as_deref(),
                suppress_warning,
            )
        })
    })
    .await
    .map_err(|e| {
        crate::errors::DeaconError::Internal(crate::errors::InternalError::Generic {
            message: format!("Host requirements evaluation did not complete: {e}"),
        })
    })?
}

impl<F: FilesystemProvider> HostRequirementsEvaluator<F> {
    /// Create a new evaluator with a custom filesystem provider (for testing).
    pub fn with_filesystem_provider<P: FilesystemProvider>(
        filesystem_provider: P,
    ) -> HostRequirementsEvaluator<P> {
        HostRequirementsEvaluator {
            system: init_system(),
            filesystem_provider,
        }
    }

    /// Get current host system information.
    pub fn get_host_info(&mut self, workspace_path: Option<&std::path::Path>) -> Result<HostInfo> {
        // `HostInfo` has fixed (non-optional) CPU/memory fields. When `System` could not be
        // initialised (sysinfo's `Unsupported` error on targets without a backend), report
        // 0 for both, as sysinfo 0.39 did there. `evaluate_requirements*` does not evaluate
        // CPU/memory against these placeholders.
        let (cpu_cores, total_memory) = match self.system.as_mut() {
            Ok(system) => {
                // Refresh system information
                system.refresh_all();

                let cpu_cores = System::physical_core_count().unwrap_or_else(|e| {
                    debug!("Physical core count unavailable ({e}); using logical CPU count");
                    system.cpus().len()
                }) as f64;
                (cpu_cores, system.total_memory())
            }
            Err(reason) => {
                debug!("Host system information unavailable: {reason}");
                (0.0, 0)
            }
        };

        // Get available storage for the workspace path or current directory
        let available_storage = self.get_available_storage(workspace_path)?;

        debug!(
            "Host info: {} CPU cores, {} bytes memory, {} bytes storage",
            cpu_cores, total_memory, available_storage
        );

        Ok(HostInfo {
            cpu_cores,
            total_memory,
            available_storage,
        })
    }

    /// Evaluate host requirements against actual system capabilities.
    pub fn evaluate_requirements(
        &mut self,
        requirements: &HostRequirements,
        workspace_path: Option<&std::path::Path>,
    ) -> Result<HostRequirementsEvaluation> {
        self.evaluate_requirements_with_gpu_availability(requirements, workspace_path, None)
    }

    /// Evaluate host requirements against actual system capabilities and a known
    /// GPU availability result.
    pub fn evaluate_requirements_with_gpu_availability(
        &mut self,
        requirements: &HostRequirements,
        workspace_path: Option<&std::path::Path>,
        gpu_available: Option<bool>,
    ) -> Result<HostRequirementsEvaluation> {
        let host_info = self.get_host_info(workspace_path)?;

        // CPU/memory can only be evaluated when `System` initialised. Otherwise leave them
        // out of the evaluation (hostRequirements stay advisory) rather than compare
        // against placeholder values; storage and gpu are unaffected.
        let system_available = self.system.is_ok();
        if !system_available && (requirements.cpus.is_some() || requirements.memory.is_some()) {
            warn!(
                "CPU/memory host requirements could not be evaluated on this platform \
                 (system information unavailable); skipping them"
            );
        }

        let cpu_evaluation = requirements
            .cpus
            .as_ref()
            .filter(|_| system_available)
            .map(|req| {
                // An unparseable `cpus` was reported when the configuration was
                // loaded (`config_schema`, #1020); it requires nothing here.
                let required = req.parse_cpu_cores().unwrap_or(0.0);
                let available = host_info.cpu_cores;
                let met = available >= required;

                RequirementEvaluation {
                    required,
                    available,
                    met,
                    description: format!(
                        "CPU: {} cores required, {} cores available",
                        required, available
                    ),
                }
            });

        let memory_evaluation = requirements
            .memory
            .as_ref()
            .filter(|_| system_available)
            .and_then(|req| match req.parse_bytes() {
                Ok(required) => {
                    let available = host_info.total_memory;
                    let met = available >= required;

                    Some(RequirementEvaluation {
                        required: required as f64,
                        available: available as f64,
                        met,
                        description: format!(
                            "Memory: {} bytes required, {} bytes available",
                            required, available
                        ),
                    })
                }
                Err(e) => {
                    // Reported once when the configuration is loaded (warned, or under
                    // `--strict` refused: `config_schema`, #1020), so not again here.
                    debug!("Failed to parse memory requirement: {}", e);
                    None
                }
            });

        let storage_evaluation =
            requirements
                .storage
                .as_ref()
                .and_then(|req| match req.parse_bytes() {
                    Ok(required) => {
                        let available = host_info.available_storage;
                        let met = available >= required;

                        Some(RequirementEvaluation {
                            required: required as f64,
                            available: available as f64,
                            met,
                            description: format!(
                                "Storage: {} bytes required, {} bytes available",
                                required, available
                            ),
                        })
                    }
                    Err(e) => {
                        // Reported once when the configuration is loaded (warned, or under
                        // `--strict` refused: `config_schema`, #1020), so not again here.
                        debug!("Failed to parse storage requirement: {}", e);
                        None
                    }
                });

        let gpu_evaluation =
            Self::evaluate_gpu_requirement(requirements.gpu.as_ref(), gpu_available)?;

        let requirements_met = [
            &cpu_evaluation,
            &memory_evaluation,
            &storage_evaluation,
            &gpu_evaluation,
        ]
        .iter()
        .filter_map(|&eval| eval.as_ref())
        .all(|eval| eval.met);

        Ok(HostRequirementsEvaluation {
            host_info,
            requirements: requirements.clone(),
            requirements_met,
            cpu_evaluation,
            memory_evaluation,
            storage_evaluation,
            gpu_evaluation,
        })
    }

    fn evaluate_gpu_requirement(
        requirement: Option<&serde_json::Value>,
        gpu_available: Option<bool>,
    ) -> Result<Option<RequirementEvaluation>> {
        let Some(requirement) = requirement else {
            return Ok(None);
        };

        let available = if gpu_available.unwrap_or(false) {
            1.0
        } else {
            0.0
        };
        let availability = if available >= 1.0 {
            "available"
        } else {
            "not available"
        };
        // Classified as the reference does, by truthiness. The value's SHAPE is checked (and,
        // under `--strict`, rejected) by the caller through `GpuRequirement::from_config`,
        // which knows the run's strictness.
        let evaluation = match crate::gpu::GpuRequirement::classify(Some(requirement)) {
            crate::gpu::GpuRequirement::NotRequested => RequirementEvaluation {
                required: 0.0,
                available,
                met: true,
                description: "GPU: not required".to_string(),
            },
            crate::gpu::GpuRequirement::Optional => RequirementEvaluation {
                required: 0.0,
                available,
                met: true,
                description: format!("GPU: optional, {}", availability),
            },
            crate::gpu::GpuRequirement::Required => RequirementEvaluation {
                required: 1.0,
                available,
                met: available >= 1.0,
                description: if requirement.is_object() {
                    format!("GPU: resources required, {}", availability)
                } else {
                    format!("GPU: required, {}", availability)
                },
            },
        };
        Ok(Some(evaluation))
    }

    /// Evaluate host requirements, warning (never failing) when they are not met.
    ///
    /// Per the containers.dev spec, `hostRequirements` are advisory: a tool
    /// "will be presented with a warning if the requirements are not met" — it
    /// does not refuse to start. This is the main entry point for requirement
    /// evaluation; unmet requirements are logged as a warning and execution
    /// proceeds. When `suppress_warning` is true the warning is downgraded to a
    /// debug log (the `--ignore-host-requirements` flag).
    pub fn validate_requirements(
        &mut self,
        requirements: &HostRequirements,
        workspace_path: Option<&std::path::Path>,
        suppress_warning: bool,
    ) -> Result<HostRequirementsEvaluation> {
        self.validate_requirements_with_gpu_availability(
            requirements,
            workspace_path,
            suppress_warning,
            None,
        )
    }

    /// Evaluate host requirements (advisory) with a known GPU availability result.
    ///
    /// Unmet requirements never error: per spec they are advisory, so this warns
    /// (or debug-logs when `suppress_warning` is set) and returns the evaluation.
    pub fn validate_requirements_with_gpu_availability(
        &mut self,
        requirements: &HostRequirements,
        workspace_path: Option<&std::path::Path>,
        suppress_warning: bool,
        gpu_available: Option<bool>,
    ) -> Result<HostRequirementsEvaluation> {
        let evaluation = self.evaluate_requirements_with_gpu_availability(
            requirements,
            workspace_path,
            gpu_available,
        )?;

        if !evaluation.requirements_met {
            let failed_requirements: Vec<String> = [
                &evaluation.cpu_evaluation,
                &evaluation.memory_evaluation,
                &evaluation.storage_evaluation,
                &evaluation.gpu_evaluation,
            ]
            .iter()
            .filter_map(|&eval| eval.as_ref())
            .filter(|eval| !eval.met)
            .map(|eval| eval.description.clone())
            .collect();

            // Advisory per containers.dev spec: warn and proceed, never refuse
            // to start. The reference CLI and VS Code behave the same way.
            let message = format!(
                "Host requirements not met: {}. Proceeding anyway (hostRequirements are advisory).",
                failed_requirements.join(", ")
            );

            if suppress_warning {
                debug!("{}", message);
            } else {
                warn!("{}", message);
            }
        }

        Ok(evaluation)
    }

    /// Get available storage space for the given path.
    fn get_available_storage(&mut self, workspace_path: Option<&std::path::Path>) -> Result<u64> {
        let path = workspace_path.unwrap_or_else(|| std::path::Path::new("."));
        self.filesystem_provider.get_available_space(path)
    }
}

impl Default for HostRequirementsEvaluator<DefaultFilesystemProvider> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResourceSpec;
    use std::collections::HashMap;

    /// Mock filesystem provider for testing
    pub struct MockFilesystemProvider {
        space_map: HashMap<String, u64>,
    }

    impl MockFilesystemProvider {
        pub fn new() -> Self {
            Self {
                space_map: HashMap::new(),
            }
        }

        pub fn set_available_space(&mut self, path: &str, bytes: u64) {
            self.space_map.insert(path.to_string(), bytes);
        }
    }

    impl FilesystemProvider for MockFilesystemProvider {
        fn get_available_space(&self, path: &std::path::Path) -> Result<u64> {
            let path_str = path.to_string_lossy().to_string();
            self.space_map
                .get(&path_str)
                .copied()
                .or_else(|| self.space_map.get(".").copied())
                .ok_or_else(|| {
                    ConfigError::Validation {
                        message: format!("No space configured for path: {}", path_str),
                    }
                    .into()
                })
        }
    }

    #[test]
    fn test_system_unavailable_skips_cpu_and_memory_only() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 10 * 1024 * 1024 * 1024);
        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );
        evaluator.system = Err("unsupported".into());

        let requirements = HostRequirements {
            cpus: Some(ResourceSpec::Number(1000.0)),
            memory: Some(ResourceSpec::String("1TB".to_string())),
            storage: Some(ResourceSpec::String("1MB".to_string())),
            gpu: None,
        };
        let evaluation = evaluator
            .evaluate_requirements(&requirements, None)
            .expect("system init failure must not be an error");
        assert!(evaluation.cpu_evaluation.is_none());
        assert!(evaluation.memory_evaluation.is_none());
        let storage = evaluation.storage_evaluation.expect("storage evaluated");
        assert!(storage.met);
        assert!(evaluation.requirements_met);

        // Storage-only requirements are unaffected, and an unmet one still fails.
        let storage_only = HostRequirements {
            cpus: None,
            memory: None,
            storage: Some(ResourceSpec::String("1TB".to_string())),
            gpu: None,
        };
        let evaluation = evaluator
            .evaluate_requirements(&storage_only, None)
            .expect("evaluates");
        assert!(!evaluation.requirements_met);
    }

    #[test]
    fn test_resource_spec_parsing() {
        // Test number parsing
        let spec = ResourceSpec::Number(4.0);
        assert_eq!(spec.parse_cpu_cores().unwrap(), 4.0);
        assert_eq!(spec.parse_bytes().unwrap(), 4);

        // Test string parsing for CPU
        let spec = ResourceSpec::String("2.5".to_string());
        assert_eq!(spec.parse_cpu_cores().unwrap(), 2.5);

        // Test string parsing for memory/storage. kb/mb/gb/tb are 1024-based per upstream
        // `parseBytes` (devcontainers/cli `src/spec-node/imageMetadata.ts`).
        let spec = ResourceSpec::String("4GB".to_string());
        assert_eq!(spec.parse_bytes().unwrap(), 4_u64 * 1024 * 1024 * 1024);

        let spec = ResourceSpec::String("512MB".to_string());
        assert_eq!(spec.parse_bytes().unwrap(), 512_u64 * 1024 * 1024);

        // Explicit-binary aliases are equivalent to the short form.
        let spec = ResourceSpec::String("1GiB".to_string());
        assert_eq!(spec.parse_bytes().unwrap(), 1_073_741_824);
    }

    #[test]
    fn test_filesystem_provider_abstraction() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 2_000_000_000); // 2GB

        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let result = evaluator.get_available_storage(None);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 2_000_000_000);
    }

    #[test]
    fn test_storage_evaluation_with_mock_provider() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 1_500_000_000); // 1.5GB

        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: Some(ResourceSpec::Number(1.0)),
            memory: Some(ResourceSpec::String("100MB".to_string())),
            storage: Some(ResourceSpec::String("1GB".to_string())), // Should pass
            gpu: None,
        };

        let result = evaluator.evaluate_requirements(&requirements, None);
        assert!(result.is_ok());

        let evaluation = result.unwrap();
        assert!(evaluation.storage_evaluation.is_some());
        let storage_eval = evaluation.storage_evaluation.unwrap();
        assert!(storage_eval.met);
        // 1GB is 1024-based per upstream parseBytes alignment.
        assert_eq!(storage_eval.required, 1_073_741_824.0);
        assert_eq!(storage_eval.available, 1_500_000_000.0);
    }

    #[test]
    fn test_storage_evaluation_insufficient_space() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 500_000_000); // 500MB

        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: Some(ResourceSpec::String("1GB".to_string())), // Should fail
            gpu: None,
        };

        let result = evaluator.evaluate_requirements(&requirements, None);
        assert!(result.is_ok());

        let evaluation = result.unwrap();
        assert!(!evaluation.requirements_met);
        assert!(evaluation.storage_evaluation.is_some());
        let storage_eval = evaluation.storage_evaluation.unwrap();
        assert!(!storage_eval.met);
        // 1GB is 1024-based per upstream parseBytes alignment.
        assert_eq!(storage_eval.required, 1_073_741_824.0);
        assert_eq!(storage_eval.available, 500_000_000.0);
    }

    #[test]
    fn test_validation_with_mock_provider_fail() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 100_000_000); // 100MB

        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: Some(ResourceSpec::String("1GB".to_string())), // Should fail
            gpu: None,
        };

        // Advisory per spec: unmet requirements never error, regardless of the
        // suppress-warning flag. Both calls succeed and report requirements_met=false.
        let result = evaluator.validate_requirements(&requirements, None, false);
        assert!(result.is_ok());
        assert!(!result.unwrap().requirements_met);

        let result = evaluator.validate_requirements(&requirements, None, true);
        assert!(result.is_ok());
        let evaluation = result.unwrap();
        assert!(!evaluation.requirements_met);
    }

    #[test]
    fn test_gpu_requirement_required_fails_when_unavailable() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 2_000_000_000);
        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: None,
            gpu: Some(serde_json::Value::Bool(true)),
        };

        let evaluation = evaluator
            .evaluate_requirements_with_gpu_availability(&requirements, None, Some(false))
            .unwrap();

        assert!(!evaluation.requirements_met);
        assert_eq!(evaluation.gpu_evaluation.unwrap().required, 1.0);
    }

    #[test]
    fn test_gpu_requirement_optional_does_not_fail_when_unavailable() {
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 2_000_000_000);
        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: None,
            gpu: Some(serde_json::Value::String("optional".to_string())),
        };

        let evaluation = evaluator
            .evaluate_requirements_with_gpu_availability(&requirements, None, Some(false))
            .unwrap();

        assert!(evaluation.requirements_met);
        assert!(evaluation.gpu_evaluation.unwrap().met);
    }

    #[test]
    fn test_gpu_requirement_undefined_string_is_evaluated_as_required() {
        // The reference treats any truthy value other than "optional" as a required GPU;
        // the shape check (and its strict-mode rejection) lives in
        // `GpuRequirement::from_config`, which the callers run first.
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 2_000_000_000);
        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: None,
            gpu: Some(serde_json::Value::String("maybe".to_string())),
        };

        let evaluation = evaluator
            .evaluate_requirements_with_gpu_availability(&requirements, None, Some(false))
            .unwrap();

        let gpu = evaluation.gpu_evaluation.unwrap();
        assert!(!gpu.met);
        assert_eq!(gpu.description, "GPU: required, not available");
    }

    #[test]
    // Test-only diagnostics; the stderr ban (#869) is for runtime paths.
    #[allow(clippy::disallowed_macros)]
    fn test_real_disk_space_current_directory() {
        // Test that the real implementation works for current directory
        let result = get_disk_space_for_path(std::path::Path::new("."));
        match result {
            Ok(space) => {
                assert!(space > 0, "Available space should be greater than 0");
                // Should be reasonable amount (more than 1MB, less than 1PB)
                assert!(space > 1_000_000, "Should have more than 1MB available");
                assert!(space < 1_000_000_000_000_000, "Should be less than 1PB");
            }
            Err(e) => {
                // In some test environments, this might fail, which is acceptable
                eprintln!(
                    "Real disk space check failed (expected in some test environments): {}",
                    e
                );
            }
        }
    }

    #[test]
    // Test-only diagnostics; the stderr ban (#869) is for runtime paths.
    #[allow(clippy::disallowed_macros)]
    fn test_real_disk_space_with_workspace_path() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let temp_path = temp_dir.path();

        let result = get_disk_space_for_path(temp_path);
        match result {
            Ok(space) => {
                assert!(space > 0, "Available space should be greater than 0");
            }
            Err(e) => {
                // In some test environments, this might fail, which is acceptable
                eprintln!(
                    "Real disk space check failed for temp dir (expected in some test environments): {}",
                    e
                );
            }
        }
    }

    #[test]
    fn test_host_requirements_evaluation() {
        let mut evaluator = HostRequirementsEvaluator::new();

        // Test with reasonable requirements that should pass
        let requirements = HostRequirements {
            cpus: Some(ResourceSpec::Number(1.0)),
            memory: Some(ResourceSpec::String("100MB".to_string())),
            storage: Some(ResourceSpec::String("1MB".to_string())),
            gpu: None,
        };

        let result = evaluator.evaluate_requirements(&requirements, None);
        assert!(
            result.is_ok(),
            "evaluate_requirements failed: {:?}",
            result.err()
        );

        let evaluation = result.unwrap();
        assert!(evaluation.cpu_evaluation.is_some());
        assert!(evaluation.memory_evaluation.is_some());
        assert!(evaluation.storage_evaluation.is_some());
    }

    #[test]
    fn test_validation_with_ignore_failures() {
        let mut evaluator = HostRequirementsEvaluator::new();

        // Test with unrealistic requirements
        let requirements = HostRequirements {
            cpus: Some(ResourceSpec::Number(1000.0)), // Very high CPU requirement
            memory: Some(ResourceSpec::String("1TB".to_string())), // Very high memory
            storage: Some(ResourceSpec::String("1PB".to_string())), // Impossible storage
            gpu: None,
        };

        // Advisory per spec: never errors, whether or not the warning is suppressed.
        for suppress_warning in [false, true] {
            let result = evaluator.validate_requirements(&requirements, None, suppress_warning);
            assert!(result.is_ok());
            assert!(!result.unwrap().requirements_met);
        }
    }

    #[test]
    fn test_no_silent_fallbacks_on_error() {
        // Test that when filesystem provider returns an error,
        // it propagates up rather than being silently converted to a fallback value
        struct FailingFilesystemProvider;

        impl FilesystemProvider for FailingFilesystemProvider {
            fn get_available_space(&self, _path: &std::path::Path) -> Result<u64> {
                Err(ConfigError::Validation {
                    message: "Simulated filesystem error".to_string(),
                }
                .into())
            }
        }

        let mut evaluator =
            HostRequirementsEvaluator::<FailingFilesystemProvider>::with_filesystem_provider(
                FailingFilesystemProvider,
            );

        // Attempting to get host info should fail, not return a fallback value
        let result = evaluator.get_host_info(None);
        assert!(
            result.is_err(),
            "Expected error to propagate, not silent fallback"
        );

        // Verify error message contains indication of failure (it might be wrapped)
        if let Err(e) = result {
            let error_msg = e.to_string();
            // The error should contain our simulated error or reference to validation/filesystem error
            assert!(
                error_msg.contains("Simulated filesystem error")
                    || error_msg.contains("Configuration error")
                    || error_msg.contains("Validation"),
                "Error message should indicate filesystem error, got: {}",
                error_msg
            );
        }
    }

    #[test]
    fn test_parse_df_output_linux_format() {
        // Test parsing standard Linux df -B1 output
        let df_output = "Filesystem     1B-blocks      Used Available Use% Mounted on\n\
                         /dev/sda1    50000000000 30000000000 20000000000  60% /";
        let path = std::path::Path::new("/");
        let result = parse_df_output(df_output, path, false);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 20000000000);
    }

    #[test]
    fn test_parse_df_output_macos_format() {
        // Test parsing macOS df -k output (kilobytes)
        let df_output = "Filesystem   1024-blocks      Used Available Capacity  Mounted on\n\
                         /dev/disk1s1   244912536 175824536  52248000    78%    /";
        let path = std::path::Path::new("/");
        let result = parse_df_output(df_output, path, true);
        assert!(result.is_ok());
        // 52248000 KB * 1024 = 53501952000 bytes
        assert_eq!(result.unwrap(), 52248000 * 1024);
    }

    #[test]
    fn test_parse_df_output_with_long_device_name() {
        // Test df output where device name wraps to second line
        let df_output = "Filesystem     1B-blocks      Used Available Use% Mounted on\n\
                         /dev/mapper/vg-lv\n\
                                   100000000000 50000000000 50000000000  50% /data";
        let path = std::path::Path::new("/data");
        // This should fail with current simple parsing (line 2 doesn't have enough fields)
        // but we're testing that it returns an error, not a fallback
        let result = parse_df_output(df_output, path, false);
        assert!(result.is_err());
        // The error is wrapped, so just verify it's an error
        assert!(
            result.is_err(),
            "Should return error for malformed df output"
        );
    }

    #[test]
    fn test_parse_df_output_low_disk_space() {
        // Test with very low available space (bytes)
        let df_output = "Filesystem     1B-blocks      Used Available Use% Mounted on\n\
                         /dev/sda1    50000000000 49999000000   1000000  99% /";
        let path = std::path::Path::new("/");
        let result = parse_df_output(df_output, path, false);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 1000000); // 1MB available
    }

    #[test]
    fn test_parse_df_output_insufficient_columns() {
        // Test df output with too few columns
        let df_output = "Filesystem Used\n\
                         /dev/sda1  50%";
        let path = std::path::Path::new("/");
        let result = parse_df_output(df_output, path, false);
        assert!(
            result.is_err(),
            "Should return error for insufficient columns"
        );
    }

    #[test]
    fn test_parse_df_output_empty() {
        // Test empty df output
        let df_output = "";
        let path = std::path::Path::new("/");
        let result = parse_df_output(df_output, path, false);
        assert!(result.is_err(), "Should return error for empty df output");
    }

    #[test]
    fn test_low_disk_threshold_validation() {
        // Low disk space is reported as unmet but, per spec, is advisory: it
        // must never error — only mark requirements_met=false and warn.
        let mut mock_provider = MockFilesystemProvider::new();
        mock_provider.set_available_space(".", 100_000_000); // 100MB available

        let mut evaluator =
            HostRequirementsEvaluator::<MockFilesystemProvider>::with_filesystem_provider(
                mock_provider,
            );

        let requirements = HostRequirements {
            cpus: None,
            memory: None,
            storage: Some(ResourceSpec::String("10GB".to_string())), // Need 10GB
            gpu: None,
        };

        // Advisory: succeeds and marks as not met whether or not the warning is suppressed.
        for suppress_warning in [false, true] {
            let result = evaluator.validate_requirements(&requirements, None, suppress_warning);
            assert!(
                result.is_ok(),
                "hostRequirements are advisory; validation must not error (suppress_warning={suppress_warning})"
            );
            let evaluation = result.unwrap();
            assert!(!evaluation.requirements_met);
            let storage_eval = evaluation.storage_evaluation.unwrap();
            assert!(!storage_eval.met);
        }
    }

    #[test]
    fn test_powershell_error_propagation() {
        // Test that PowerShell-like errors propagate properly
        // This simulates what would happen on Windows with a failed PowerShell command
        struct PowerShellErrorProvider;

        impl FilesystemProvider for PowerShellErrorProvider {
            fn get_available_space(&self, path: &std::path::Path) -> Result<u64> {
                Err(ConfigError::Validation {
                    message: format!(
                        "PowerShell command failed for {}: Access denied",
                        path.display()
                    ),
                }
                .into())
            }
        }

        let mut evaluator =
            HostRequirementsEvaluator::<PowerShellErrorProvider>::with_filesystem_provider(
                PowerShellErrorProvider,
            );

        let result = evaluator.get_host_info(None);
        assert!(
            result.is_err(),
            "PowerShell errors should propagate without fallback"
        );
    }

    #[test]
    fn test_call_sites_propagate_errors() {
        // Test that get_host_info and evaluate_requirements properly propagate errors
        struct AlwaysFailProvider;

        impl FilesystemProvider for AlwaysFailProvider {
            fn get_available_space(&self, _path: &std::path::Path) -> Result<u64> {
                Err(ConfigError::Validation {
                    message: "Test error from filesystem provider".to_string(),
                }
                .into())
            }
        }

        let mut evaluator =
            HostRequirementsEvaluator::<AlwaysFailProvider>::with_filesystem_provider(
                AlwaysFailProvider,
            );

        // get_host_info should propagate the error
        let result = evaluator.get_host_info(None);
        assert!(result.is_err());

        // evaluate_requirements should also propagate the error
        let requirements = HostRequirements {
            cpus: Some(ResourceSpec::Number(1.0)),
            memory: Some(ResourceSpec::String("1GB".to_string())),
            storage: Some(ResourceSpec::String("1GB".to_string())),
            gpu: None,
        };
        let result = evaluator.evaluate_requirements(&requirements, None);
        assert!(result.is_err());

        // validate_requirements should propagate the error regardless of ignore flag
        let result = evaluator.validate_requirements(&requirements, None, false);
        assert!(result.is_err());

        let result = evaluator.validate_requirements(&requirements, None, true);
        assert!(result.is_err());
    }
}

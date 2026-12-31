//! Response types for the up command.
//!
//! This module contains:
//! - `UpSuccess` - Success response structure
//! - `UpError` - Error response structure
//! - `UpResult` - Union type for up command results
//! - `UpContainerInfo` - Internal container information structure
//! - `EffectiveMount` - Mount specification with source/target/options

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Represents a mount that was injected into the primary service.
///
/// Per the contract in `specs/005-compose-mount-env/contracts/up.yaml`,
/// this structure represents an effective mount with source, target, and options.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct EffectiveMount {
    /// Host path for the bind mount or volume name
    pub source: String,

    /// Container path where the mount appears
    pub target: String,

    /// Mount options (e.g., "ro", "rw", "consistency=cached")
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// Success response for the up command, emitted as JSON to stdout.
///
/// Per the `deacon up` contract (specs/001-up-gap-spec/contracts/up.md),
/// exactly one JSON document MUST be written to stdout on success with exit code 0.
/// All logs go to stderr.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpSuccess {
    /// Always "success" for successful outcomes
    pub outcome: String,

    /// ID of the created or reused container
    pub container_id: String,

    /// Compose project name (only present for compose-based configurations)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose_project_name: Option<String>,

    /// Remote user inside the container
    pub remote_user: String,

    /// Remote workspace folder path inside the container
    pub remote_workspace_folder: String,

    /// Mounts that were injected into the primary service
    /// Per contract: `specs/005-compose-mount-env/contracts/up.yaml` lines 77-89
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_mounts: Option<Vec<EffectiveMount>>,

    /// Environment variables injected into the primary service
    /// Per contract: `specs/005-compose-mount-env/contracts/up.yaml` lines 90-93
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_env: Option<HashMap<String, String>>,

    /// Profiles that were activated for this compose project
    /// Per contract: `specs/005-compose-mount-env/contracts/up.yaml` lines 94-97
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles_applied: Option<Vec<String>>,

    /// External volumes that were preserved (not created/modified)
    /// Per contract: `specs/005-compose-mount-env/contracts/up.yaml` lines 100-103
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_volumes_preserved: Option<Vec<String>>,

    /// Configuration object (only when includeConfiguration flag is set)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<serde_json::Value>,

    /// Merged configuration object (only when includeMergedConfiguration flag is set)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_configuration: Option<serde_json::Value>,

    /// What OCI auth hardening would have refused, observed over this
    /// invocation's registry traffic (#843). Always present, as in the reference.
    #[serde(default)]
    pub oci_auth_diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,

    /// Subject DNs of corporate CAs injected into the container (016, FR-028).
    /// Additive and **omitted** when host-CA injection was off or yielded zero
    /// certs, so the default unconfigured output stays byte-stable (FR-029).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub injected_ca_subjects: Option<Vec<String>>,
}

/// Error response for the up command, emitted as JSON to stdout.
///
/// Per the `deacon up` contract (specs/001-up-gap-spec/contracts/up.md),
/// exactly one JSON document MUST be written to stdout on error with exit code 1.
/// All logs go to stderr. Secrets must be redacted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpError {
    /// Always "error" for error outcomes
    pub outcome: String,

    /// Short error message
    pub message: String,

    /// Detailed error description
    pub description: String,

    /// Container ID (if container was created before error)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,

    /// Disallowed feature ID (if error was due to disallowed feature)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disallowed_feature_id: Option<String>,

    /// Whether the container was stopped during error handling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub did_stop_container: Option<bool>,

    /// Optional URL for more information
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learn_more_url: Option<String>,

    /// What OCI auth hardening would have refused, observed over this
    /// invocation's registry traffic (#843). Present on the error document too:
    /// the reference reports it whether `up` succeeded or not.
    #[serde(default)]
    pub oci_auth_diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,
}

/// Union type for up command results to enforce stdout JSON contract.
///
/// The contract requires exactly one JSON document on stdout (success or error).
/// This type provides builder methods and serialization helpers to emit the correct format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum UpResult {
    Success(Box<UpSuccess>),
    Error(UpError),
}

impl UpResult {
    /// Create a success result
    pub fn success(
        container_id: String,
        remote_user: String,
        remote_workspace_folder: String,
    ) -> Self {
        UpResult::Success(Box::new(UpSuccess {
            outcome: "success".to_string(),
            container_id,
            compose_project_name: None,
            remote_user,
            remote_workspace_folder,
            effective_mounts: None,
            effective_env: None,
            profiles_applied: None,
            external_volumes_preserved: None,
            configuration: None,
            merged_configuration: None,
            oci_auth_diagnostics: Default::default(),
            injected_ca_subjects: None,
        }))
    }

    /// Create an error result
    pub fn error(message: String, description: String) -> Self {
        UpResult::Error(UpError {
            outcome: "error".to_string(),
            message,
            description,
            container_id: None,
            disallowed_feature_id: None,
            did_stop_container: None,
            learn_more_url: None,
            oci_auth_diagnostics: Default::default(),
        })
    }

    /// Add compose project name to a success result
    pub fn with_compose_project_name(mut self, project_name: String) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.compose_project_name = Some(project_name);
        }
        self
    }

    /// Add configuration to a success result
    pub fn with_configuration(mut self, configuration: serde_json::Value) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.configuration = Some(configuration);
        }
        self
    }

    /// Add merged configuration to a success result
    pub fn with_merged_configuration(mut self, merged_configuration: serde_json::Value) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.merged_configuration = Some(merged_configuration);
        }
        self
    }

    /// Add effective mounts to a success result
    pub fn with_effective_mounts(mut self, mounts: Vec<EffectiveMount>) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.effective_mounts = Some(mounts);
        }
        self
    }

    /// Add effective environment variables to a success result
    pub fn with_effective_env(mut self, env: HashMap<String, String>) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.effective_env = Some(env);
        }
        self
    }

    /// Add applied profiles to a success result
    pub fn with_profiles_applied(mut self, profiles: Vec<String>) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.profiles_applied = Some(profiles);
        }
        self
    }

    /// Add preserved external volumes to a success result
    pub fn with_external_volumes_preserved(mut self, volumes: Vec<String>) -> Self {
        if let UpResult::Success(ref mut success) = self {
            success.external_volumes_preserved = Some(volumes);
        }
        self
    }

    /// Add injected corporate-CA subjects to a success result (016). A no-op for
    /// an empty list so the field stays omitted (byte-stable default output).
    pub fn with_injected_ca_subjects(mut self, subjects: Vec<String>) -> Self {
        if let UpResult::Success(ref mut success) = self {
            if !subjects.is_empty() {
                success.injected_ca_subjects = Some(subjects);
            }
        }
        self
    }

    /// Attach the invocation's OCI auth diagnostics, to either outcome (#843).
    pub fn with_oci_auth_diagnostics(
        mut self,
        diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,
    ) -> Self {
        match self {
            UpResult::Success(ref mut success) => success.oci_auth_diagnostics = diagnostics,
            UpResult::Error(ref mut error) => error.oci_auth_diagnostics = diagnostics,
        }
        self
    }

    /// Add container ID to an error result
    pub fn with_container_id(mut self, container_id: String) -> Self {
        match self {
            UpResult::Success(_) => self,
            UpResult::Error(ref mut error) => {
                error.container_id = Some(container_id);
                self
            }
        }
    }

    /// Add disallowed feature ID to an error result
    pub fn with_disallowed_feature_id(mut self, feature_id: String) -> Self {
        if let UpResult::Error(ref mut error) = self {
            error.disallowed_feature_id = Some(feature_id);
        }
        self
    }

    /// Mark that container was stopped during error handling
    #[allow(dead_code)] // TODO: Will be used in T011 for error scenarios
    pub fn with_did_stop_container(mut self, stopped: bool) -> Self {
        if let UpResult::Error(ref mut error) = self {
            error.did_stop_container = Some(stopped);
        }
        self
    }

    /// Add learn more URL to an error result
    #[allow(dead_code)] // TODO: Will be used in T011 for error scenarios
    pub fn with_learn_more_url(mut self, url: String) -> Self {
        if let UpResult::Error(ref mut error) = self {
            error.learn_more_url = Some(url);
        }
        self
    }

    /// Emit this result as JSON to stdout and return appropriate exit code.
    ///
    /// Per contract: stdout receives exactly one JSON document, stderr receives logs.
    /// Returns 0 for success, 1 for error.
    #[allow(dead_code)] // TODO: Alternative to inline JSON emission in cli.rs
    pub fn emit(&self) -> Result<i32> {
        let json = serde_json::to_string(self)?;
        crate::commands::shared::stdout_document::write_stdout_document(&json)?;

        match self {
            UpResult::Success(_) => Ok(0),
            UpResult::Error(_) => Ok(1),
        }
    }

    /// Serialize this result on ONE line after redacting every string in the
    /// JSON tree.
    ///
    /// One line because the reference CLI writes its `up` result as
    /// `JSON.stringify(result)` plus a newline (#893): a caller reading the last
    /// line of stdout gets the whole document.
    ///
    /// Serializing first and then scanning the text misses a secret that
    /// contains `"`, `\`, or a newline: those bytes are escaped in the JSON
    /// document, and parsing the document recovers the original secret.
    /// [`deacon_core::redaction::redact_json_if_enabled`] runs on the value
    /// tree, then the redacted tree is serialized.
    pub fn to_redacted_json(
        &self,
        redaction: &deacon_core::redaction::RedactionConfig,
    ) -> Result<String> {
        let mut value = serde_json::to_value(self)?;
        deacon_core::redaction::redact_json_if_enabled(&mut value, redaction);
        Ok(serde_json::to_string(&value)?)
    }

    /// Check if this is a success result
    #[allow(dead_code)] // TODO: Helper method for future use
    pub fn is_success(&self) -> bool {
        matches!(self, UpResult::Success(_))
    }

    /// Check if this is an error result
    #[allow(dead_code)] // TODO: Helper method for future use
    pub fn is_error(&self) -> bool {
        matches!(self, UpResult::Error(_))
    }

    /// Map an anyhow::Error to a standardized user-facing error message.
    ///
    /// This provides consistent, actionable error messages following the contract
    /// in specs/001-up-gap-spec/contracts/up.md and the fail-fast validation strategy
    /// from research.md.
    ///
    /// Error categories:
    /// - Config errors (NotFound, Validation, Parsing): User-facing messages for invalid inputs
    /// - Docker/Runtime errors: Clear messages about container/image issues
    /// - Feature errors: Disallowed features or feature resolution failures
    /// - Network/Authentication: Connection and auth issues
    /// - Generic errors: Fallback with debug info
    pub fn from_error(error: anyhow::Error) -> Self {
        use deacon_core::errors::{ConfigError, DeaconError, DockerError};

        // A failure after the container existed names it, as the reference's
        // error document does (#843). Unwrapped FIRST so everything below maps
        // the underlying error exactly as it would without a container.
        let error = match error.downcast::<FailedWithContainer>() {
            Ok(failed) => {
                return Self::from_error(failed.source).with_container_id(failed.container_id);
            }
            Err(error) => error,
        };

        // A `--frozen-lockfile` refusal is the reference's bare sentence, with the
        // reference's generic description (#990): it throws a plain `Error`, which
        // its `up` wraps in a `ContainerError` with that description.
        if let Some(refusal) =
            error.downcast_ref::<crate::commands::shared::lockfile::LockfileRefusal>()
        {
            return UpResult::error(
                refusal.sentence().to_string(),
                "An error occurred setting up the container.".to_string(),
            );
        }

        // A builder that exited non-zero is the reference's `Command failed: <cmd>
        // <args>` (`spec-common/commonUtils.ts:151`), described by the stage it failed
        // in (#1062). A build with no stage recorded is one the reference reaches from
        // its single-container setup — an image extended with Features, the
        // `updateRemoteUserUID` image — and `createSetupError` describes those
        // (`singleContainer.ts:64`).
        if let Some(command) = failed_build_command(&error) {
            let description = error
                .downcast_ref::<BuildStage>()
                .map_or(SETTING_UP_THE_CONTAINER, |stage| stage.0);
            return UpResult::error(
                format!("Command failed: {command}"),
                description.to_string(),
            );
        }

        // Try to downcast to DeaconError for specific handling
        if let Some(deacon_error) = error.downcast_ref::<DeaconError>() {
            match deacon_error {
                DeaconError::Config(config_error) => match config_error {
                    // The reference's sentence, as both `message` and
                    // `description` (#988): its `ContainerError` carries only a
                    // description, which becomes the message too.
                    ConfigError::NotFound { .. } | ConfigError::DockerfileNotFound { .. } => {
                        let sentence = config_error.to_string();
                        UpResult::error(sentence.clone(), sentence)
                    }
                    ConfigError::Validation { message } => UpResult::error(
                        "Invalid configuration or arguments".to_string(),
                        message.clone(),
                    ),
                    // The reference names the blocked Feature in a structured
                    // `disallowedFeatureId` alongside the prose, so a caller
                    // parsing the JSON never has to scrape the message. deacon
                    // modelled the field from the start and never filled it
                    // (#675).
                    ConfigError::DisallowedFeature {
                        feature_id,
                        matched,
                        refused_by,
                        documentation_url,
                    } => {
                        let mut result = UpResult::error(
                            format!("Cannot use the '{}' Feature", feature_id),
                            format!(
                                "Feature '{}' is disallowed by {} (matched '{}'). Remove it from your configuration, or from --additional-features, before continuing.{}",
                                feature_id,
                                refused_by,
                                matched,
                                documentation_url
                                    .as_ref()
                                    .map(|u| format!(" See {u} to learn more."))
                                    .unwrap_or_default(),
                            ),
                        )
                        .with_disallowed_feature_id(feature_id.clone());
                        // The reference emits `learnMoreUrl` alongside
                        // `disallowedFeatureId`; a manifest entry is the only
                        // source that can carry one.
                        if let Some(url) = documentation_url {
                            result = result.with_learn_more_url(url.clone());
                        }
                        result
                    }
                    // The reference reports the same sentence as both message and
                    // description.
                    e @ ConfigError::VariableNameMissing { .. } => {
                        UpResult::error(e.to_string(), e.to_string())
                    }
                    ConfigError::Parsing { message } => UpResult::error(
                        "Failed to parse configuration file".to_string(),
                        message.clone(),
                    ),
                    ConfigError::ExtendsCycle { chain } => UpResult::error(
                        "Configuration extends cycle detected".to_string(),
                        format!("Cycle in extends chain: {}", chain),
                    ),
                    ConfigError::ExtendsTooDeep { max, chain } => UpResult::error(
                        "Configuration extends chain too deep".to_string(),
                        format!("Maximum depth {} exceeded: {}", max, chain),
                    ),
                    ConfigError::NotImplemented { feature } => UpResult::error(
                        "Feature not implemented".to_string(),
                        format!("Feature '{}' is not yet implemented", feature),
                    ),
                    ConfigError::MultipleConfigs { paths } => UpResult::error(
                        "Multiple devcontainer configurations found".to_string(),
                        format!(
                            "Use --config to specify one:\n{}",
                            paths
                                .iter()
                                .map(|p| format!("  {}", p))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                    ),
                    ConfigError::Io(io_err) => UpResult::error(
                        "Failed to read configuration file".to_string(),
                        format!("{}", io_err),
                    ),
                },
                DeaconError::Docker(docker_error) => match docker_error {
                    DockerError::NotInstalled { runtime, binary } => UpResult::error(
                        format!("{runtime} is not installed or not accessible"),
                        format!(
                            "Could not run `{binary}`. Please ensure {runtime} is installed and running"
                        ),
                    ),
                    DockerError::CLIError(msg) => {
                        UpResult::error("Docker CLI operation failed".to_string(), msg.clone())
                    }
                    DockerError::ContainerNotFound { id } => UpResult::error(
                        "Container not found".to_string(),
                        format!("Container with ID '{}' was not found", id),
                    ),
                    DockerError::ExecFailed { code } => UpResult::error(
                        "Container command failed".to_string(),
                        format!("Command exited with code {}", code),
                    ),
                    DockerError::TTYFailed { reason } => {
                        UpResult::error("TTY allocation failed".to_string(), reason.clone())
                    }
                    // Mapped above, by `failed_build_command`.
                    DockerError::BuildFailed { command, .. } => UpResult::error(
                        format!("Command failed: {command}"),
                        SETTING_UP_THE_CONTAINER.to_string(),
                    ),
                },
                DeaconError::Network { message } => {
                    UpResult::error("Network error".to_string(), message.clone())
                }
                DeaconError::Authentication { message } => {
                    UpResult::error("Authentication failed".to_string(), message.clone())
                }
                _ => {
                    // Other DeaconError variants - use generic formatting
                    let message = format!("{}", deacon_error);
                    let description = format!("{:?}", deacon_error);
                    UpResult::error(message, description)
                }
            }
        } else {
            // Generic error fallback
            let message = format!("{:#}", error);
            let description = format!("{:?}", error);
            UpResult::error(message, description)
        }
    }
}

/// The reference's description of a failure in its single-container setup
/// (`createSetupError`, `singleContainer.ts:64`).
const SETTING_UP_THE_CONTAINER: &str = "An error occurred setting up the container.";

/// The stage of `up` an image build failed in, as the reference's `ContainerError`
/// describes it (#1062).
///
/// Attached with [`describe_build_failure`] as anyhow context, so it rides the error
/// to [`UpResult::from_error`] through any further context the call chain adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BuildStage(&'static str);

impl BuildStage {
    /// A Dockerfile configuration's build, with or without Features
    /// (`buildAndExtendImage`, `singleContainer.ts:261`).
    pub(crate) const IMAGE: BuildStage = BuildStage("An error occurred building the image.");
    /// A Compose configuration's build (`buildAndExtendDockerCompose`,
    /// `dockerCompose.ts:302`).
    pub(crate) const COMPOSE_IMAGES: BuildStage =
        BuildStage("An error occurred building the Docker Compose images.");
}

impl std::fmt::Display for BuildStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Record the stage a failed image build happened in, when `error` is one.
///
/// Any other error passes through untouched, so a stage never relabels a failure
/// that is not the builder's.
pub(crate) fn describe_build_failure(error: anyhow::Error, stage: BuildStage) -> anyhow::Error {
    if failed_build_command(&error).is_some() && error.downcast_ref::<BuildStage>().is_none() {
        error.context(stage)
    } else {
        error
    }
}

/// The command of the image build `error` reports, if it is a failed build.
fn failed_build_command(error: &anyhow::Error) -> Option<&str> {
    use deacon_core::errors::{DeaconError, DockerError};
    match error.downcast_ref::<DeaconError>() {
        Some(DeaconError::Docker(DockerError::BuildFailed { command, .. })) => Some(command),
        _ => None,
    }
}

/// An `up` failure that happened once a container had been created or found
/// (#843).
///
/// The reference's error document carries `containerId` whenever its setup
/// failed with a container already in hand — a failing `postCreateCommand` is
/// the everyday case — so a caller can inspect, attach to, or remove what was
/// left behind. [`UpResult::from_error`] unwraps it and records the id.
///
/// Transparent to everything else: it displays as the error it wraps and
/// continues that error's own cause chain, so `{:#}` and `{:?}` print exactly
/// what the unwrapped error would.
#[derive(Debug)]
pub struct FailedWithContainer {
    /// The full id of the container the failed `up` created or found.
    pub container_id: String,
    /// What failed.
    pub source: anyhow::Error,
}

impl FailedWithContainer {
    /// Attach `container_id` to `error`.
    pub fn wrap(error: anyhow::Error, container_id: String) -> anyhow::Error {
        anyhow::Error::new(Self {
            container_id,
            source: error,
        })
    }
}

impl std::fmt::Display for FailedWithContainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.source)
    }
}

impl std::error::Error for FailedWithContainer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // The wrapped error's OWN cause, not the wrapped error itself: this type
        // already displays as it, so returning it would print it twice.
        self.source.source()
    }
}

/// Internal structure to pass container information from execute_up_with_runtime
#[derive(Debug, Clone)]
pub struct UpContainerInfo {
    pub container_id: String,
    pub remote_user: String,
    pub remote_workspace_folder: String,
    pub compose_project_name: Option<String>,
    /// Mounts that were injected into the primary service
    pub effective_mounts: Option<Vec<EffectiveMount>>,
    /// Environment variables injected into the primary service
    pub effective_env: Option<HashMap<String, String>>,
    /// Profiles that were activated for this compose project
    pub profiles_applied: Option<Vec<String>>,
    /// External volumes that were preserved
    pub external_volumes_preserved: Option<Vec<String>>,
    pub configuration: Option<serde_json::Value>,
    pub merged_configuration: Option<serde_json::Value>,
    /// Subject DNs of corporate CAs injected into the container (016). Empty
    /// when injection was off or yielded zero certs.
    pub injected_ca_subjects: Vec<String>,
}

#[cfg(test)]
mod redacted_json_tests {
    use super::*;
    use deacon_core::redaction::{RedactionConfig, SecretRegistry};

    /// Quote, backslash, and newline: long enough to register, and not a
    /// contiguous substring of its own JSON encoding.
    fn escaped_secret() -> &'static str {
        "p@ss\"word\\with\nnewlineXX"
    }

    fn registry_config(secret: &str) -> RedactionConfig {
        let registry = SecretRegistry::new();
        registry.add_secret(secret);
        RedactionConfig::with_custom_registry(registry)
    }

    fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) => out.push(text.clone()),
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_strings(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    out.push(key.clone());
                    collect_strings(child, out);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    fn assert_emitted_json_hides_secret(result: &UpResult, secret: &str) {
        assert!(secret.contains('"') && secret.contains('\\') && secret.contains('\n'));
        let config = registry_config(secret);

        // Scanning the serialized text does not see the secret: JSON escaping
        // breaks the substring, and parsing brings the original string back.
        let raw = serde_json::to_string_pretty(result).unwrap();
        let scanned = deacon_core::redaction::redact_if_enabled(&raw, &config);
        let scanned_parsed: serde_json::Value = serde_json::from_str(&scanned).unwrap();
        let mut scanned_leaves = Vec::new();
        collect_strings(&scanned_parsed, &mut scanned_leaves);
        assert!(
            scanned_leaves.iter().any(|s| s.contains(secret)),
            "fixture no longer shows the escaped-secret gap: {scanned_leaves:?}"
        );

        let json = result.to_redacted_json(&config).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut leaves = Vec::new();
        collect_strings(&parsed, &mut leaves);
        assert!(
            leaves.iter().all(|s| !s.contains(secret)),
            "secret recovered from a parsed JSON string: {leaves:?}\n{json}"
        );
        assert!(
            leaves.iter().any(|s| s.contains("********")),
            "redaction placeholder missing: {leaves:?}"
        );
    }

    #[test]
    fn up_json_success_redacts_escaped_secret_in_configuration_and_env() {
        let secret = escaped_secret();
        let mut configuration = serde_json::json!({
            "remoteEnv": {
                "TOKEN": secret,
                "NOTE": format!("prefix {secret} suffix"),
            },
            "containerEnv": {
                "FLAGS": [secret, "plain-value"]
            }
        });
        configuration["remoteEnv"][secret] = serde_json::Value::String("kept".to_string());

        let mut env = HashMap::new();
        env.insert("MY_SECRET".to_string(), secret.to_string());

        let result = UpResult::success(
            "container-1".to_string(),
            "dev".to_string(),
            "/workspaces/demo".to_string(),
        )
        .with_configuration(configuration)
        .with_effective_env(env);

        assert_emitted_json_hides_secret(&result, secret);
    }

    #[test]
    fn up_json_error_redacts_escaped_secret() {
        let secret = escaped_secret();
        let result = UpResult::error(
            format!("up failed ({secret})"),
            format!("command quoted the secret:\n{secret}"),
        );
        assert_emitted_json_hides_secret(&result, secret);
    }

    /// #893: the reference CLI writes `up`'s result as `JSON.stringify(result)`,
    /// so a caller reading the last line of stdout gets the whole document. A
    /// nested configuration and a value holding a newline must not split it.
    #[test]
    fn up_json_is_one_line() {
        let result = UpResult::success(
            "container-1".to_string(),
            "dev".to_string(),
            "/workspaces/demo".to_string(),
        )
        .with_configuration(serde_json::json!({
            "image": "alpine:3.19",
            "remoteEnv": { "NOTE": "first line\nsecond line" },
            "forwardPorts": [3000, 8080]
        }));
        let json = result
            .to_redacted_json(&RedactionConfig::default())
            .unwrap();
        assert!(!json.contains('\n'), "up result spans lines: {json}");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed["configuration"]["remoteEnv"]["NOTE"],
            "first line\nsecond line"
        );
    }
}

/// #843: the result document's `containerId`-on-error and `ociAuthDiagnostics`.
#[cfg(test)]
mod result_document_843_tests {
    use super::*;

    fn default_diagnostics() -> serde_json::Value {
        // `createOCIAuthDiagnostics()` at oracle 0.92.0, key for key.
        serde_json::json!({
            "authLookupWouldBeBlocked": false,
            "authLookupBlockedKinds": [],
            "authLookupBlockedReasons": [],
            "registryRedirectWouldPreventCredentialForwarding": false,
            "authServerRedirect": false
        })
    }

    /// #990: a frozen-lockfile refusal is the reference's `{message, description}`
    /// pair, measured at 0.93.0 — the bare sentence and `up`'s generic description.
    #[test]
    fn a_frozen_lockfile_refusal_is_the_references_error_document() {
        use crate::commands::shared::lockfile::LockfileRefusal;
        for (refusal, sentence) in [
            (LockfileRefusal::DoesNotExist, "Lockfile does not exist."),
            (LockfileRefusal::DoesNotMatch, "Lockfile does not match."),
        ] {
            let json =
                serde_json::to_value(UpResult::from_error(anyhow::Error::new(refusal))).unwrap();
            assert_eq!(json["outcome"], "error");
            assert_eq!(json["message"], sentence);
            assert_eq!(
                json["description"],
                "An error occurred setting up the container."
            );
        }
    }

    #[test]
    fn both_outcomes_carry_oci_auth_diagnostics_in_the_references_shape() {
        let success = UpResult::success("c".into(), "root".into(), "/w".into());
        let json = serde_json::to_value(&success).unwrap();
        assert_eq!(json["ociAuthDiagnostics"], default_diagnostics());

        let error = UpResult::error("m".into(), "d".into());
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["ociAuthDiagnostics"], default_diagnostics());
    }

    #[test]
    fn observed_diagnostics_reach_either_outcome() {
        let observed = deacon_core::oci::OciAuthDiagnosticsSnapshot {
            auth_lookup_would_be_blocked: true,
            auth_lookup_blocked_kinds: vec![deacon_core::oci::OciAuthLookupKind::Feature],
            auth_lookup_blocked_reasons: vec![
                deacon_core::oci::OciAuthLookupBlockedReason::DifferentHost,
            ],
            ..Default::default()
        };
        for result in [
            UpResult::success("c".into(), "root".into(), "/w".into()),
            UpResult::error("m".into(), "d".into()),
        ] {
            let json =
                serde_json::to_value(result.with_oci_auth_diagnostics(observed.clone())).unwrap();
            assert_eq!(json["ociAuthDiagnostics"]["authLookupWouldBeBlocked"], true);
            assert_eq!(
                json["ociAuthDiagnostics"]["authLookupBlockedKinds"],
                serde_json::json!(["feature"])
            );
            assert_eq!(
                json["ociAuthDiagnostics"]["authLookupBlockedReasons"],
                serde_json::json!(["differentHost"])
            );
        }
    }

    #[test]
    fn a_failure_with_a_container_in_hand_names_it_and_maps_the_error_unchanged() {
        use deacon_core::errors::{DeaconError, DockerError};
        let id = "a".repeat(64);
        let underlying =
            || -> anyhow::Error { DeaconError::Docker(DockerError::ExecFailed { code: 7 }).into() };

        let plain = UpResult::from_error(underlying());
        let wrapped = UpResult::from_error(FailedWithContainer::wrap(underlying(), id.clone()));

        let (UpResult::Error(plain), UpResult::Error(wrapped)) = (plain, wrapped) else {
            panic!("both must be error documents");
        };
        assert_eq!(plain.container_id, None);
        assert_eq!(wrapped.container_id.as_deref(), Some(id.as_str()));
        // Everything but the id is what the unwrapped error produces: the
        // wrapper must not change how a failure is described.
        assert_eq!(wrapped.message, plain.message);
        assert_eq!(wrapped.description, plain.description);

        let json = serde_json::to_value(UpResult::Error(wrapped)).unwrap();
        assert_eq!(json["containerId"], serde_json::json!(id));
    }

    #[test]
    fn the_wrapper_is_transparent_to_display_and_the_cause_chain() {
        let inner = anyhow::anyhow!("root cause").context("postCreateCommand failed");
        let expected_alt = format!("{inner:#}");
        let expected_plain = format!("{inner}");
        let wrapped = FailedWithContainer::wrap(inner, "c".into());
        assert_eq!(format!("{wrapped}"), expected_plain);
        assert_eq!(format!("{wrapped:#}"), expected_alt);
        assert_eq!(wrapped.chain().count(), 2);
    }

    #[test]
    fn an_error_without_a_container_has_no_container_id_key() {
        let json = serde_json::to_value(UpResult::error("m".into(), "d".into())).unwrap();
        assert!(json.get("containerId").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::errors::{DeaconError, DockerError};

    fn failed_build() -> anyhow::Error {
        DeaconError::Docker(DockerError::BuildFailed {
            command: "docker buildx build --load -f Dockerfile .".to_string(),
            detail: "Image build failed: exit code: 17".to_string(),
        })
        .into()
    }

    fn message_and_description(result: UpResult) -> (String, String) {
        match result {
            UpResult::Error(e) => (e.message, e.description),
            UpResult::Success(_) => panic!("expected an error result"),
        }
    }

    /// #1062: a failed image build is the reference's `Command failed: <cmd> <args>`,
    /// described by the stage it failed in — through any context the call chain adds
    /// after the stage is recorded — and by `createSetupError` when none was.
    #[test]
    fn a_failed_build_reports_the_command_and_the_stage() {
        let (message, description) = message_and_description(UpResult::from_error(
            describe_build_failure(
                failed_build().context("image build failed"),
                BuildStage::IMAGE,
            )
            .context("outer context"),
        ));
        assert_eq!(
            message,
            "Command failed: docker buildx build --load -f Dockerfile ."
        );
        assert_eq!(description, "An error occurred building the image.");

        let (_, description) = message_and_description(UpResult::from_error(
            describe_build_failure(failed_build(), BuildStage::COMPOSE_IMAGES),
        ));
        assert_eq!(
            description,
            "An error occurred building the Docker Compose images."
        );

        // The innermost stage wins: a Compose build reached through a nested build
        // keeps the stage recorded first.
        let (_, description) =
            message_and_description(UpResult::from_error(describe_build_failure(
                describe_build_failure(failed_build(), BuildStage::IMAGE),
                BuildStage::COMPOSE_IMAGES,
            )));
        assert_eq!(description, "An error occurred building the image.");

        let (message, description) = message_and_description(UpResult::from_error(failed_build()));
        assert_eq!(
            message,
            "Command failed: docker buildx build --load -f Dockerfile ."
        );
        assert_eq!(description, "An error occurred setting up the container.");
    }

    /// A stage never relabels a failure that is not the builder's.
    #[test]
    fn a_build_stage_leaves_other_errors_alone() {
        let other: anyhow::Error =
            DeaconError::Docker(DockerError::CLIError("no such image".to_string())).into();
        let wrapped = describe_build_failure(other, BuildStage::IMAGE);
        assert!(wrapped.downcast_ref::<BuildStage>().is_none());
        let (message, description) = message_and_description(UpResult::from_error(wrapped));
        assert_eq!(message, "Docker CLI operation failed");
        assert_eq!(description, "no such image");
    }
}

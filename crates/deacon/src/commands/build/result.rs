//! Build command result types
//!
//! This module defines the spec-compliant JSON output structures for `deacon build`.
//! These types conform to the contract defined in `build-cli-contract.yaml`.

use serde::{Deserialize, Serialize};

/// Successful build result conforming to CLI contract.
///
/// This struct represents the JSON payload emitted on stdout when a build succeeds.
/// It matches the `BuildSuccess` schema in the contract.
///
/// # JSON Schema
///
/// ```json
/// {
///   "outcome": "success",
///   "imageName": ["myimage:latest", "myimage:v1.0"],  // an array, except on Compose (#632)
///   "exportPath": "/path/to/export.tar",  // optional
///   "pushed": true  // optional
/// }
/// ```
///
/// On output `imageName` is a JSON array on every configuration shape but one:
/// a Compose build with no `--image-name` reports a single BARE STRING, which is
/// what the reference CLI does there and only there (#632 narrowing #310 — see
/// `ImageNameShape` in the build command). [`ImageNameOutput::Single`] carries
/// that case, and also keeps a bare-string value *deserializing* on input.
#[allow(dead_code)] // Used in Phase 3 implementation
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildSuccess {
    /// Always "success" for successful builds
    outcome: String,

    /// The tag(s) the build produced. An array on every shape except a Compose
    /// build with no `--image-name`, which is a bare string (#632).
    #[serde(skip_serializing_if = "Option::is_none")]
    image_name: Option<ImageNameOutput>,

    /// Destination written when `--output` is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    export_path: Option<String>,

    /// Indicates registry push was attempted and succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pushed: Option<bool>,

    /// What OCI auth hardening would have refused, observed over this build's
    /// registry traffic (#843). Always present on success, as in the reference.
    /// [`BuildError`] deliberately has no such field: the reference's `build`
    /// error document does not carry it.
    #[serde(default)]
    oci_auth_diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,
}

impl BuildSuccess {
    /// Creates a new successful build result with a single image name.
    #[allow(dead_code)] // Used in Phase 3 implementation
    pub fn new_single(image_name: String) -> Self {
        Self {
            outcome: "success".to_string(),
            image_name: Some(ImageNameOutput::Single(image_name)),
            export_path: None,
            pushed: None,
            oci_auth_diagnostics: Default::default(),
        }
    }

    /// Creates a new successful build result with multiple image names.
    pub fn new_multiple(image_names: Vec<String>) -> Self {
        Self {
            outcome: "success".to_string(),
            image_name: Some(ImageNameOutput::Multiple(image_names)),
            export_path: None,
            pushed: None,
            oci_auth_diagnostics: Default::default(),
        }
    }

    /// Sets the export path for the build result.
    #[allow(dead_code)] // Used in Phase 4 for --output support
    pub fn with_export_path(mut self, path: String) -> Self {
        self.export_path = Some(path);
        self
    }

    /// Attaches the invocation's OCI auth diagnostics (#843).
    pub fn with_oci_auth_diagnostics(
        mut self,
        diagnostics: deacon_core::oci::OciAuthDiagnosticsSnapshot,
    ) -> Self {
        self.oci_auth_diagnostics = diagnostics;
        self
    }

    /// Sets the pushed flag for the build result.
    #[allow(dead_code)] // Used in Phase 4 for --push support
    pub fn with_pushed(mut self, pushed: bool) -> Self {
        self.pushed = Some(pushed);
        self
    }

    /// Returns the outcome field.
    #[allow(dead_code)] // Public API accessor
    pub fn outcome(&self) -> &str {
        &self.outcome
    }

    /// Returns the image name, if any.
    #[allow(dead_code)] // Public API accessor
    pub fn image_name(&self) -> Option<&ImageNameOutput> {
        self.image_name.as_ref()
    }

    /// Returns the export path, if any.
    #[allow(dead_code)] // Public API accessor
    pub fn export_path(&self) -> Option<&str> {
        self.export_path.as_deref()
    }

    /// Returns whether the image was pushed.
    #[allow(dead_code)] // Public API accessor
    pub fn pushed(&self) -> Option<bool> {
        self.pushed
    }
}

impl Default for BuildSuccess {
    fn default() -> Self {
        Self {
            outcome: "success".to_string(),
            image_name: None,
            export_path: None,
            pushed: None,
            oci_auth_diagnostics: Default::default(),
        }
    }
}

/// Image name output can be either a single string or an array of strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ImageNameOutput {
    /// Single image name
    Single(String),
    /// Multiple image names
    Multiple(Vec<String>),
}

/// Build error result conforming to CLI contract.
///
/// This struct represents the JSON payload emitted on stdout when a build fails.
/// It matches the `BuildError` schema in the contract.
///
/// # JSON Schema
///
/// ```json
/// {
///   "outcome": "error",
///   "message": "--platform or --push require BuildKit enabled.",
///   "description": "Enable BuildKit or remove --push flag"  // optional
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildError {
    /// Always "error" for failed builds
    outcome: String,

    /// Short validation or failure message matching spec text
    message: String,

    /// Additional context for the error
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl BuildError {
    /// Creates a new build error with just a message.
    #[allow(dead_code)] // Alternative constructor for simple errors
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            outcome: "error".to_string(),
            message: message.into(),
            description: None,
        }
    }

    /// Creates a new build error with message and description.
    pub fn with_description(message: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            outcome: "error".to_string(),
            message: message.into(),
            description: Some(description.into()),
        }
    }

    /// Returns the outcome field.
    #[allow(dead_code)] // Public API accessor
    pub fn outcome(&self) -> &str {
        &self.outcome
    }

    /// Returns the error message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the error description, if any.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(desc) = &self.description {
            write!(f, ": {}", desc)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_success_single_serialization() {
        let result = BuildSuccess::new_single("myimage:latest".to_string());
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""outcome":"success"#));
        assert!(json.contains(r#""imageName":"myimage:latest"#));
    }

    #[test]
    fn test_build_success_multiple_serialization() {
        let result = BuildSuccess::new_multiple(vec![
            "myimage:latest".to_string(),
            "myimage:v1.0".to_string(),
        ]);
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""outcome":"success"#));
        assert!(json.contains(r#""imageName":["myimage:latest","myimage:v1.0"]"#));
    }

    #[test]
    fn test_build_success_single_tag_serializes_as_array() {
        // Every shape but Compose-without-`--image-name` builds imageName via
        // new_multiple even for one tag, so a single custom tag must render as a
        // one-element ARRAY, not a bare string, matching the reference CLI (#310).
        // The one shape that does spell it as a string is the sibling test below.
        let result = BuildSuccess::new_multiple(vec!["myimage:latest".to_string()]);
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""imageName":["myimage:latest"]"#));
        // Guard against the regression this test was written for: an array shape
        // must never collapse to a bare string.
        assert!(!json.contains(r#""imageName":"myimage:latest"#));

        // And it round-trips back to the array variant.
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed["imageName"].is_array());
        assert_eq!(parsed["imageName"][0], "myimage:latest");
    }

    /// #632: the one shape that is NOT an array — a Compose build with no
    /// `--image-name` reports the produced image as a bare string, which is what
    /// the reference CLI does there and only there.
    #[test]
    fn test_build_success_compose_default_name_serializes_as_bare_string() {
        let result = BuildSuccess::new_single("deacon_proj_ab12cd34-app".to_string());
        let json = serde_json::to_string(&result).unwrap();

        assert!(
            json.contains(r#""imageName":"deacon_proj_ab12cd34-app""#),
            "expected a bare-string imageName; got {json}"
        );
        // Pinned from the other side too: the value must not be wrapped, which a
        // `contains` on the name alone would not notice.
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            parsed["imageName"].is_string(),
            "expected a JSON string; got {}",
            parsed["imageName"]
        );
    }

    #[test]
    fn test_build_success_with_export() {
        let result = BuildSuccess::new_single("myimage:latest".to_string())
            .with_export_path("/tmp/export.tar".to_string());
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""exportPath":"/tmp/export.tar"#));
    }

    #[test]
    fn test_build_success_with_pushed() {
        let result = BuildSuccess::new_single("myimage:latest".to_string()).with_pushed(true);
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""pushed":true"#));
    }

    #[test]
    fn test_build_error_serialization() {
        let error = BuildError::new("--platform or --push require BuildKit enabled.");
        let json = serde_json::to_string(&error).unwrap();

        assert!(json.contains(r#""outcome":"error"#));
        assert!(json.contains(r#""message":"--platform or --push require BuildKit enabled."#));
        assert!(!json.contains("description"));
    }

    #[test]
    fn test_build_error_with_description() {
        let error = BuildError::with_description(
            "--platform or --push require BuildKit enabled.",
            "Enable BuildKit or remove --push flag",
        );
        let json = serde_json::to_string(&error).unwrap();

        assert!(json.contains(r#""outcome":"error"#));
        assert!(json.contains(r#""message":"--platform or --push require BuildKit enabled."#));
        assert!(json.contains(r#""description":"Enable BuildKit or remove --push flag"#));
    }

    #[test]
    fn test_build_success_deserialization() {
        let json = r#"{"outcome":"success","imageName":"test:latest"}"#;
        let result: BuildSuccess = serde_json::from_str(json).unwrap();

        assert_eq!(result.outcome, "success");
        assert_eq!(
            result.image_name,
            Some(ImageNameOutput::Single("test:latest".to_string()))
        );
    }

    #[test]
    fn test_build_error_deserialization() {
        let json = r#"{"outcome":"error","message":"Test error"}"#;
        let error: BuildError = serde_json::from_str(json).unwrap();

        assert_eq!(error.outcome, "error");
        assert_eq!(error.message, "Test error");
        assert_eq!(error.description, None);
    }

    /// #843: the reference's `build` success document always carries
    /// `ociAuthDiagnostics` (oracle 0.92.0, `{outcome, imageName,
    /// ociAuthDiagnostics}`); its error document never does. Both halves pinned.
    #[test]
    fn oci_auth_diagnostics_is_on_the_success_document_only() {
        let success = BuildSuccess::new_multiple(vec!["img:1".to_string()]);
        let json = serde_json::to_value(&success).unwrap();
        assert_eq!(
            json["ociAuthDiagnostics"],
            serde_json::json!({
                "authLookupWouldBeBlocked": false,
                "authLookupBlockedKinds": [],
                "authLookupBlockedReasons": [],
                "registryRedirectWouldPreventCredentialForwarding": false,
                "authServerRedirect": false
            })
        );

        let observed = deacon_core::oci::OciAuthDiagnosticsSnapshot {
            auth_server_redirect: true,
            ..Default::default()
        };
        let json = serde_json::to_value(success.with_oci_auth_diagnostics(observed)).unwrap();
        assert_eq!(json["ociAuthDiagnostics"]["authServerRedirect"], true);

        let error = BuildError::with_description("m", "d");
        let json = serde_json::to_value(&error).unwrap();
        assert!(
            json.get("ociAuthDiagnostics").is_none(),
            "the reference's build ERROR document has no ociAuthDiagnostics: {json}"
        );
    }
}

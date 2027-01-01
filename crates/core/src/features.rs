//! DevContainer features system
//!
//! This module handles feature discovery, installation, and lifecycle management.
//!
//! ## API Changes
//!
//! ### OptionValue Enum Extension (v0.1.5)
//!
//! The `OptionValue` enum has been extended to support all JSON types, not just Boolean and String.
//!
//! **Before (v0.1.4 and earlier):**
//! ```ignore
//! pub enum OptionValue {
//!     Boolean(bool),
//!     String(String),
//! }
//! ```
//!
//! **After (v0.1.5+):**
//! ```ignore
//! pub enum OptionValue {
//!     Boolean(bool),
//!     String(String),
//!     Number(serde_json::Number),
//!     Array(Vec<serde_json::Value>),
//!     Object(serde_json::Map<String, serde_json::Value>),
//!     Null,
//! }
//! ```
//!
//! **Migration Notes:**
//! - **Backward Compatible:** Existing code using Boolean and String variants continues to work unchanged.
//! - **New Accessors:** Use `as_number()`, `as_array()`, `as_object()`, and `is_null()` to access new types.
//! - **Pattern Matching:** If you exhaustively match on `OptionValue`, add cases for the new variants:
//!   ```ignore
//!   match option_value {
//!       OptionValue::Boolean(b) => { /* existing code */ }
//!       OptionValue::String(s) => { /* existing code */ }
//!       OptionValue::Number(n) => { /* handle number */ }
//!       OptionValue::Array(a) => { /* handle array */ }
//!       OptionValue::Object(o) => { /* handle object */ }
//!       OptionValue::Null => { /* handle null */ }
//!   }
//!   ```
//! - **Data Preservation:** All option values are now preserved through the pipeline. Previously,
//!   Number, Array, Object, and Null types were silently dropped. This fixes a data loss issue.
//! - **Validation:** Pass-through types (Number, Array, Object, Null) are accepted but not validated
//!   against feature option schemas, as they are not defined in the DevContainer feature spec.

use crate::errors::{FeatureError, Result};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use tracing::{debug, instrument};

/// Canonicalize a feature ID by trimming whitespace
///
/// This ensures consistent feature ID handling across the system.
/// Leading and trailing whitespace is removed from feature identifiers.
pub fn canonicalize_feature_id(input: &str) -> String {
    input.trim().to_string()
}

/// Deduplicate and uppercase-normalize capability strings
///
/// This helper function is used for merging `capAdd` lists from devcontainer config
/// and feature metadata. It performs two operations:
/// 1. Converts all capability strings to uppercase (e.g., "net_admin" → "NET_ADMIN")
/// 2. Deduplicates entries while preserving first occurrence order
///
/// # Arguments
/// * `capabilities` - Iterator of capability string references from config and features
///
/// # Returns
/// Vector of deduplicated, uppercase-normalized capability strings in order of first occurrence
///
/// # Examples
///
/// ```
/// use deacon_core::features::deduplicate_uppercase;
///
/// let caps = vec!["NET_ADMIN", "sys_ptrace", "NET_ADMIN"];
/// let result = deduplicate_uppercase(caps.iter().map(|s| s.as_ref()));
/// assert_eq!(result, vec!["NET_ADMIN", "SYS_PTRACE"]);
/// ```
///
/// ```
/// use deacon_core::features::deduplicate_uppercase;
///
/// // Empty input
/// let result = deduplicate_uppercase(std::iter::empty());
/// assert_eq!(result, Vec::<String>::new());
/// ```
///
/// ```
/// use deacon_core::features::deduplicate_uppercase;
///
/// // Mixed case normalization
/// let caps = vec!["net_admin", "SYS_PTRACE", "Net_Admin"];
/// let result = deduplicate_uppercase(caps.iter().map(|s| s.as_ref()));
/// assert_eq!(result, vec!["NET_ADMIN", "SYS_PTRACE"]);
/// ```
pub fn deduplicate_uppercase<'a, I>(capabilities: I) -> Vec<String>
where
    I: Iterator<Item = &'a str>,
{
    let mut seen = HashSet::new();
    let mut result = Vec::new();

    for cap in capabilities {
        let uppercase_cap = cap.to_uppercase();
        if seen.insert(uppercase_cap.clone()) {
            result.push(uppercase_cap);
        }
    }

    result
}

/// Processed option value supporting different types
///
/// Supports all JSON value types to ensure complete data preservation through
/// the feature option pipeline. Previously only Boolean and String were supported,
/// causing silent data loss for other types.
///
/// # Examples
///
/// ```
/// use deacon_core::features::OptionValue;
///
/// // String and Boolean (always supported)
/// let string_opt = OptionValue::String("latest".to_string());
/// let bool_opt = OptionValue::Boolean(true);
///
/// // Number, Array, Object, Null (added in v0.1.5 to prevent data loss)
/// let number_opt = OptionValue::Number(serde_json::Number::from(300));
/// let array_opt = OptionValue::Array(vec![serde_json::Value::String("item".to_string())]);
/// let null_opt = OptionValue::Null;
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OptionValue {
    Boolean(bool),
    String(String),
    Number(serde_json::Number),
    Array(Vec<serde_json::Value>),
    Object(serde_json::Map<String, serde_json::Value>),
    Null,
}

impl OptionValue {
    /// Get as boolean if it's a boolean value
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            OptionValue::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// Get as string if it's a string value
    pub fn as_str(&self) -> Option<&str> {
        match self {
            OptionValue::String(s) => Some(s),
            _ => None,
        }
    }

    /// Get as number if it's a number value
    pub fn as_number(&self) -> Option<&serde_json::Number> {
        match self {
            OptionValue::Number(n) => Some(n),
            _ => None,
        }
    }

    /// Get as array if it's an array value
    pub fn as_array(&self) -> Option<&Vec<serde_json::Value>> {
        match self {
            OptionValue::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Get as object if it's an object value
    pub fn as_object(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        match self {
            OptionValue::Object(o) => Some(o),
            _ => None,
        }
    }

    /// Check if the value is null
    pub fn is_null(&self) -> bool {
        matches!(self, OptionValue::Null)
    }
}

impl std::fmt::Display for OptionValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OptionValue::Boolean(b) => write!(f, "{}", b),
            OptionValue::String(s) => write!(f, "{}", s),
            OptionValue::Number(n) => write!(f, "{}", n),
            // `serde_json::to_string` on an already-deserialized `Value`
            // (which `OptionValue::Array` / `Object` always carry) is
            // effectively infallible — but per CLAUDE.md's "no silent
            // fallbacks" principle, an empty-string fallback would hide
            // any future violation of that invariant. Use a tagged
            // sentinel + WARN log so the failure is visible.
            OptionValue::Array(a) => match serde_json::to_string(a) {
                Ok(s) => write!(f, "{}", s),
                Err(e) => {
                    tracing::warn!(error = %e, "OptionValue::Array failed to serialize");
                    write!(f, "<array:serialize-error>")
                }
            },
            OptionValue::Object(o) => match serde_json::to_string(o) {
                Ok(s) => write!(f, "{}", s),
                Err(e) => {
                    tracing::warn!(error = %e, "OptionValue::Object failed to serialize");
                    write!(f, "<object:serialize-error>")
                }
            },
            OptionValue::Null => write!(f, "null"),
        }
    }
}

/// Feature option definition
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FeatureOption {
    #[serde(rename = "boolean")]
    Boolean {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
    #[serde(rename = "string")]
    String {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        r#enum: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposals: Option<Vec<String>>,
    },
}

impl FeatureOption {
    /// Get the default value for this option
    pub fn default_value(&self) -> Option<OptionValue> {
        match self {
            FeatureOption::Boolean { default, .. } => default.map(OptionValue::Boolean),
            FeatureOption::String { default, .. } => {
                default.as_ref().map(|s| OptionValue::String(s.clone()))
            }
        }
    }

    /// Validate a value against this option definition.
    ///
    /// The value must have the option's declared `type` — `boolean` or `string`,
    /// the only types the spec defines (`devcontainer-features.md`, `optionId.type`;
    /// "An option's value can be provided as either a `string` or `boolean`") — and
    /// a `string` option that declares an `enum` accepts only those values ("A
    /// strict list of allowed string values. Free-form values are **not**
    /// allowed."). `proposals` are suggestions and constrain nothing.
    ///
    /// The `Err` is a sentence fragment naming the problem, e.g.
    /// `"nightly" is not one of "stable", "beta"` or
    /// `expected a boolean, found the string "yes"`.
    pub fn validate_value(&self, value: &OptionValue) -> std::result::Result<(), String> {
        match (self, value) {
            (FeatureOption::Boolean { .. }, OptionValue::Boolean(_)) => Ok(()),
            (FeatureOption::String { r#enum, .. }, OptionValue::String(s)) => match r#enum {
                Some(allowed) if !allowed.contains(s) => Err(format!(
                    "{} is not one of {}",
                    quote_json_string(s),
                    allowed
                        .iter()
                        .map(|a| quote_json_string(a))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                _ => Ok(()),
            },
            (FeatureOption::Boolean { .. }, other) => Err(format!(
                "expected a boolean, found {}",
                describe_option_value(other)
            )),
            (FeatureOption::String { .. }, other) => Err(format!(
                "expected a string, found {}",
                describe_option_value(other)
            )),
        }
    }
}

/// `s` as a JSON string literal, quotes and escapes included.
fn quote_json_string(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

/// A value's JSON type and, for a scalar, the value: `the string "yes"`,
/// `the boolean true`, `the number 3`, `an array`, `an object`, `null`.
fn describe_option_value(value: &OptionValue) -> String {
    match value {
        OptionValue::Boolean(b) => format!("the boolean {b}"),
        OptionValue::String(s) => format!("the string {}", quote_json_string(s)),
        OptionValue::Number(n) => format!("the number {n}"),
        OptionValue::Array(_) => "an array".to_string(),
        OptionValue::Object(_) => "an object".to_string(),
        OptionValue::Null => "null".to_string(),
    }
}

/// Feature metadata structure representing devcontainer-feature.json
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FeatureMetadata {
    /// Feature identifier (required)
    #[serde(default)]
    pub id: String,

    /// Feature version
    #[serde(default)]
    pub version: Option<String>,

    /// Human-readable name
    #[serde(default)]
    pub name: Option<String>,

    /// Feature description
    #[serde(default)]
    pub description: Option<String>,

    /// Documentation URL.
    ///
    /// Spelled `documentationURL` (not the struct-wide camelCase `documentationUrl`)
    /// because that is the key `devcontainer-feature.json` and the OCI
    /// `dev.containers.metadata` annotation actually use — see
    /// devcontainer-features.md. Without the explicit rename the field never
    /// deserialized and the value was silently dropped.
    #[serde(default, rename = "documentationURL")]
    pub documentation_url: Option<String>,

    /// License URL. Spelled `licenseURL` for the same reason as
    /// [`Self::documentation_url`].
    #[serde(default, rename = "licenseURL")]
    pub license_url: Option<String>,

    /// Feature options, in the order `devcontainer-feature.json` declares them.
    ///
    /// An [`indexmap::IndexMap`], not a `HashMap`: `read-configuration` echoes this
    /// schema under `featuresConfiguration` and the reference keeps the parsed
    /// object's key order, so a `HashMap`'s per-process iteration order reshuffled
    /// the output on every run (#1100). Validation also walks it, so the first
    /// invalid default in declaration order is the one reported.
    #[serde(default)]
    pub options: indexmap::IndexMap<String, FeatureOption>,

    /// Container environment variables
    #[serde(default)]
    pub container_env: indexmap::IndexMap<String, String>,

    /// Product-specific customizations contributed by the feature.
    #[serde(default)]
    pub customizations: Option<serde_json::Value>,

    /// Container mounts
    #[serde(default, deserialize_with = "deserialize_mounts")]
    pub mounts: Vec<serde_json::Value>,

    /// Whether to use init
    #[serde(default)]
    pub init: Option<bool>,

    /// Whether to run privileged
    #[serde(default)]
    pub privileged: Option<bool>,

    /// Capabilities to add
    #[serde(default)]
    pub cap_add: Vec<String>,

    /// Security options
    #[serde(default)]
    pub security_opt: Vec<String>,

    /// Entrypoint override or wrapper
    #[serde(default)]
    pub entrypoint: Option<String>,

    /// Features to install after
    #[serde(default)]
    pub installs_after: Vec<String>,

    /// Feature dependencies, in the order `devcontainer-feature.json` declares them.
    ///
    /// An [`indexmap::IndexMap`] for the same reason as [`Self::options`]:
    /// `read-configuration` echoes it as the resolved Feature's `dependsOn` (#1100).
    #[serde(default)]
    pub depends_on: indexmap::IndexMap<String, serde_json::Value>,

    /// onCreate lifecycle command
    #[serde(default)]
    pub on_create_command: Option<serde_json::Value>,

    /// updateContent lifecycle command
    #[serde(default)]
    pub update_content_command: Option<serde_json::Value>,

    /// postCreate lifecycle command
    #[serde(default)]
    pub post_create_command: Option<serde_json::Value>,

    /// postStart lifecycle command
    #[serde(default)]
    pub post_start_command: Option<serde_json::Value>,

    /// postAttach lifecycle command
    #[serde(default)]
    pub post_attach_command: Option<serde_json::Value>,
}

impl FeatureMetadata {
    /// Check if any lifecycle commands are present
    pub fn has_lifecycle_commands(&self) -> bool {
        self.on_create_command.is_some()
            || self.update_content_command.is_some()
            || self.post_create_command.is_some()
            || self.post_start_command.is_some()
            || self.post_attach_command.is_some()
    }

    /// Validate the feature metadata
    pub fn validate(&self) -> std::result::Result<(), FeatureError> {
        // Required field validation
        if self.id.is_empty() {
            return Err(FeatureError::Validation {
                message: "Feature id is required and cannot be empty".to_string(),
            });
        }

        // Validate option defaults
        for (option_name, option_def) in &self.options {
            if let Some(default_value) = option_def.default_value() {
                if let Err(err) = option_def.validate_value(&default_value) {
                    return Err(FeatureError::Validation {
                        message: format!(
                            "Default value for option '{}' is invalid: {}",
                            option_name, err
                        ),
                    });
                }
            }
        }

        Ok(())
    }
}

fn deserialize_mounts<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw_mounts: Vec<Value> = Vec::deserialize(deserializer)?;
    raw_mounts
        .into_iter()
        .map(|val| match val {
            Value::String(_) => Ok(val),
            Value::Object(ref map) if !map.is_empty() => Ok(val),
            Value::Object(_) => Err(de::Error::custom(
                "Mount object must have at least one field",
            )),
            other => Err(de::Error::custom(format!(
                "Mount entry must be a string or object, got {other:?}"
            ))),
        })
        .collect()
}

/// Convert a preserved feature mount value into a Docker mount syntax string.
pub fn feature_mount_to_string(mount: &serde_json::Value) -> Result<String> {
    match mount {
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Object(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (key, value) in map {
                let value = value.as_str().ok_or_else(|| FeatureError::Validation {
                    message: "Mount object values must be strings".to_string(),
                })?;
                parts.push(format!("{key}={value}"));
            }
            parts.sort();
            Ok(parts.join(","))
        }
        other => Err(FeatureError::Validation {
            message: format!("Mount entry must be a string or object, got {other:?}"),
        }
        .into()),
    }
}

/// Is this Feature reference written as an absolute filesystem path?
///
/// Mirrors Node's `path.isAbsolute`, which the reference CLI calls on the RAW
/// `userFeatureId`: a POSIX root (`/…`), a Windows root (`\…`) or a Windows
/// drive/UNC prefix (`C:\…`, `C:/…`). The reference's `path.isAbsolute` is
/// platform-dependent; deacon tests all three forms on every platform so a
/// config rejected on Linux is rejected on Windows too.
///
/// A single leading letter before `:` is what distinguishes a drive prefix from
/// a registry host with a port — `localhost:5000/ns/feat` has five characters
/// before the colon, and the canonical local id `local:/…` has five as well.
fn is_absolute_feature_reference(reference: &str) -> bool {
    if reference.starts_with('/') || reference.starts_with('\\') {
        return true;
    }
    let mut chars = reference.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(drive), Some(':'), Some('/' | '\\')) if drive.is_ascii_alphabetic()
    )
}

/// Reject a Feature reference written as an absolute path.
///
/// `devcontainer-features-distribution.md` §Locally Referenced Features: "A
/// local Feature may **not** be referenced by absolute path." The reference CLI
/// enforces this unconditionally — its check fires before it ever computes the
/// containment root, so no absolute path is legal regardless of where it points,
/// and it exits 1 with "An Absolute path to a local feature is not allowed."
///
/// deacon accepted absolute local-Feature paths deliberately (#126, for parity
/// with `read-configuration`'s own local dispatch); #495 removed that capability
/// on spec authority. The message therefore carries the migration, not just the
/// refusal: a `./`-relative path under `.devcontainer/` names the same directory
/// and is the only spelling the specification allows.
///
/// The check runs on the reference EXACTLY as the author wrote it — no variable
/// substitution happens first. That is measured, not assumed: neither deacon nor
/// the reference substitutes `features` map keys, so `${localWorkspaceFolder}/…`
/// stays literal on both sides, is not lexically absolute, and falls through to
/// OCI parsing (both exit 1 there, on a fetch failure). Substituting first would
/// invent a rejection the reference does not perform.
pub fn reject_absolute_feature_reference(reference: &str) -> std::result::Result<(), FeatureError> {
    if !is_absolute_feature_reference(reference) {
        return Ok(());
    }
    // Suggest the leaf directory, which is what a `.devcontainer/`-contained
    // Feature is spelled as. A trailing-separator or root-only path has no leaf;
    // fall back to the generic form rather than emitting `./`.
    let suggestion = Path::new(reference)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("'./{name}'"))
        .unwrap_or_else(|| "a './'-prefixed path".to_string());
    Err(FeatureError::Validation {
        message: format!(
            "Absolute path to a local Feature is not allowed: '{reference}'. \
             Use {suggestion} instead — a relative path under the '.devcontainer/' folder, \
             resolved against the directory containing devcontainer.json \
             (devcontainer-features-distribution.md, Locally Referenced Features: \
             \"A local Feature may not be referenced by absolute path.\")"
        ),
    })
}

/// Apply the `features`-map ingress rule to every dependency reference the
/// resolved Feature set declares — `dependsOn` keys and `installsAfter` entries.
///
/// `feature-dependencies.md` gives both properties "the same syntax as the
/// `features` object", and the reference CLI enforces that literally: an entry
/// that is not a local path is run through `getBackwardCompatibleFeatureId`
/// during feature-set assembly, exactly like a `features` map key. So a bare
/// single-segment id is the deprecated v1 (GitHub Release era) form — mapped
/// when it is one of the eighteen ids that survived into the v2 collection, and
/// a fatal error otherwise. A sibling local Feature's *metadata* id is not a
/// reference form at all: `"features": { "base": {} }` does not name the local
/// `./base`, and neither does `"installsAfter": ["base"]`.
///
/// MEASURED at oracle 0.87.0 on four minimal `.devcontainer/`-contained
/// workspaces (#505):
///
/// | reference | reference CLI | deacon before |
/// |---|---|---|
/// | `dependsOn: { "base": {} }`, `./base` a sibling | exit 1, `Legacy feature 'base' not supported` | exit 1, same message |
/// | `installsAfter: ["base"]`, `./base` a sibling AND declared | exit 1, same message | exit 0, ordered `base` before `app` |
/// | `installsAfter: ["nope-not-here"]`, nothing matching | exit 1, same message | exit 0, soft-skipped |
/// | `dependsOn: { "terraform": {} }` / `installsAfter: ["terraform"]` | exit 0, auto-mapped to `ghcr.io/devcontainers/features/terraform:1` | exit 0, same |
///
/// So `dependsOn` was already canonicalized at ingress (#491/#497) and
/// `installsAfter` was not — the soft-ordering nature of `installsAfter` made an
/// illegal reference look like an ordinary non-match and it was silently
/// skipped, the same failure mode #495 found for absolute paths. There is ONE
/// rule, not one per property: this runs both through
/// [`canonicalize_user_feature_id`](crate::feature_ref::canonicalize_user_feature_id),
/// the function the `features` map keys already use.
///
/// The canonical form is deliberately DISCARDED rather than written back: the
/// matcher resolves an entry against the set by canonical id, source and
/// metadata-id alias, and rewriting the authored string would change what
/// `read-configuration` echoes. This is a validating pass, not a rewriting one.
pub fn validate_feature_dependency_references(
    features: &[ResolvedFeature],
) -> std::result::Result<(), FeatureError> {
    for feature in features {
        let referrer = &feature.source;
        for entry in &feature.metadata.installs_after {
            validate_one_dependency_reference(entry, referrer, "installsAfter")?;
        }
        for entry in feature.metadata.depends_on.keys() {
            validate_one_dependency_reference(entry, referrer, "dependsOn")?;
        }
    }
    Ok(())
}

/// One `dependsOn`/`installsAfter` entry, validated the way a `features` map key is.
///
/// A local path (`./`, `../`) is not an OCI reference and passes through to the
/// matcher untouched; an absolute one is rejected first so it names its real
/// cause (#495) instead of falling through to an OCI parse.
fn validate_one_dependency_reference(
    entry: &str,
    referrer: &str,
    property: &str,
) -> std::result::Result<(), FeatureError> {
    reject_absolute_feature_reference(entry)?;
    if entry.starts_with("./") || entry.starts_with("../") {
        return Ok(());
    }
    crate::feature_ref::canonicalize_user_feature_id(entry).map_err(|e| {
        FeatureError::Validation {
            message: format!(
                "Feature '{referrer}' lists '{entry}' in '{property}', which is not a valid \
                 Feature reference. '{property}' entries use the same syntax as the 'features' \
                 object (feature-dependencies.md), so a bare id is the deprecated v1 form. {e}"
            ),
        }
    })?;
    Ok(())
}

/// Resolve a locally-referenced Feature (`./…` or `../…`) to its directory on
/// disk, enforcing the specification's two path rules.
///
/// `config_dir` is the folder holding the ACTIVE `devcontainer.json`: local
/// Feature paths are config-relative, never workspace-relative, so
/// `.devcontainer/devcontainer.json` + `./localFeatureA` and
/// `.devcontainer.json` + `./.devcontainer/localFeatureA` name the same
/// directory. `workspace_root` anchors the containment rule independently of
/// where that config file sits.
///
/// Two clauses of `devcontainer-features-distribution.md` §Locally Referenced
/// Features are enforced here, in the reference CLI's own order:
///
/// 1. "A local Feature may **not** be referenced by absolute path" (#495) —
///    unconditional, before any path resolution.
/// 2. "A local Feature's source code **must** be contained within a sub-folder
///    of the `.devcontainer/ folder`" (#488) — against the anchor the reference
///    uses, `<workspace root>/.devcontainer`.
///
/// Callers still CLASSIFY an absolute id as local (rather than letting it fall
/// through to OCI parsing) precisely so it arrives here and earns the accurate
/// diagnostic instead of a misleading registry 404.
pub fn resolve_local_feature_dir(
    feature_id: &str,
    config_dir: &Path,
    workspace_root: &Path,
) -> Result<PathBuf> {
    reject_absolute_feature_reference(feature_id)?;

    let resolved = config_dir.join(feature_id);
    let canonical_path = resolved
        .canonicalize()
        .map_err(|e| FeatureError::Validation {
            message: format!(
                "Local feature path '{}' (resolved to '{}' relative to {}) is not accessible: {}",
                feature_id,
                resolved.display(),
                config_dir.display(),
                e
            ),
        })?;

    // Compare canonical-to-canonical: the workspace folder frequently reaches us
    // through a symlink (`/tmp` on macOS, a `tempfile` workspace here), and a
    // lexical prefix test against the uncanonicalized root would reject a
    // perfectly contained Feature.
    let containment_root = workspace_root.join(".devcontainer");
    let containment_root = containment_root.canonicalize().unwrap_or_else(|_| {
        // No `.devcontainer` folder at all — every local Feature is outside it.
        // Still canonicalize the workspace so the reported path is the real one.
        workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf())
            .join(".devcontainer")
    });

    if !canonical_path.starts_with(&containment_root) {
        return Err(FeatureError::Validation {
            message: format!(
                "Local file path parse error. Resolved path must be a child of the .devcontainer/ folder. \
                 Feature '{}' resolved to '{}', which is outside '{}' \
                 (devcontainer-features-distribution.md, Locally Referenced Features)",
                feature_id,
                canonical_path.display(),
                containment_root.display()
            ),
        }
        .into());
    }

    Ok(canonical_path)
}

/// Migrate a document's v1-era VS Code properties into `customizations.vscode`.
///
/// Both `devcontainer-feature.json` (#487) and `devcontainer.json` (#486)
/// predate the `customizations` block and let their author declare `extensions`
/// / `settings` at the top level. The reference CLI rewrites them into
/// `customizations.vscode` while READING each document — `Ob()` for a Feature,
/// `Rb()` for a configuration — so every downstream consumer sees exactly one
/// shape. deacon models none of the legacy keys, so without this a Feature's
/// were dropped outright and a configuration's were echoed where they were
/// authored, with no `customizations` block synthesized.
///
/// The merge rules mirror the reference exactly: `extensions` is APPENDED to any
/// already-authored `customizations.vscode.extensions`, and `settings` is merged
/// UNDER them (an already-authored `customizations.vscode.settings` key wins).
/// The legacy keys are removed.
///
/// `migrate_dev_port` is the one place the reference's two readers differ: the
/// CONFIGURATION reader also moves `devPort`, and only when
/// `customizations.vscode.devPort` is absent (an authored one wins and the
/// top-level key then STAYS); the Feature reader does not know the property.
///
/// A `customizations` (or `customizations.vscode`) that is present but not an
/// object is left untouched, legacy keys and all: rewriting it would fabricate
/// structure the author did not write, and the typed parse that follows reports
/// the real mistake.
pub(crate) fn migrate_legacy_vscode_properties(
    value: &mut serde_json::Value,
    migrate_dev_port: bool,
) {
    let Some(root) = value.as_object_mut() else {
        return;
    };
    if !root.contains_key("extensions")
        && !root.contains_key("settings")
        && !(migrate_dev_port && root.contains_key("devPort"))
    {
        return;
    }
    // `customizations` is lifted out so the legacy keys can be removed without
    // borrowing `root` twice; it goes back below, migrated or untouched.
    let had_customizations = root.contains_key("customizations");
    let mut customizations = root
        .remove("customizations")
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

    let mut migrated = false;
    if let Some(block) = customizations.as_object_mut() {
        let vscode = block
            .entry("vscode")
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if let Some(vscode) = vscode.as_object_mut() {
            if let Some(legacy) = root.remove("extensions") {
                let mut merged = match vscode.remove("extensions") {
                    Some(serde_json::Value::Array(existing)) => existing,
                    _ => Vec::new(),
                };
                match legacy {
                    serde_json::Value::Array(items) => merged.extend(items),
                    other => merged.push(other),
                }
                vscode.insert("extensions".to_string(), serde_json::Value::Array(merged));
            }
            if let Some(legacy) = root.remove("settings") {
                let merged = match (legacy, vscode.remove("settings")) {
                    (
                        serde_json::Value::Object(legacy),
                        Some(serde_json::Value::Object(existing)),
                    ) => {
                        let mut merged = legacy;
                        merged.extend(existing); // already-authored customizations win
                        serde_json::Value::Object(merged)
                    }
                    // An authored `customizations.vscode.settings` of any other
                    // shape still wins wholesale, per the reference's spread order.
                    (_, Some(existing)) => existing,
                    (legacy, None) => legacy,
                };
                vscode.insert("settings".to_string(), merged);
            }
            // An authored `customizations.vscode.devPort` wins and the legacy key
            // is NOT removed — the reference deletes it only when it migrates.
            if migrate_dev_port && !vscode.contains_key("devPort") {
                if let Some(legacy) = root.remove("devPort") {
                    vscode.insert("devPort".to_string(), legacy);
                }
            }
            migrated = true;
        }
    }

    if migrated || had_customizations {
        root.insert("customizations".to_string(), customizations);
    }
}

/// Parse feature metadata from a devcontainer-feature.json file
///
/// This function only parses the JSON structure from the file. **Callers are responsible
/// for validating the returned metadata** by calling [`FeatureMetadata::validate()`] before
/// using it in production code paths.
///
/// # Example
/// ```no_run
/// use deacon_core::features::parse_feature_metadata;
/// use std::path::Path;
///
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let path = Path::new("devcontainer-feature.json");
/// let metadata = parse_feature_metadata(path)?;
/// // Always validate before use
/// metadata.validate()?;
/// # Ok(())
/// # }
/// ```
#[instrument(level = "debug")]
pub fn parse_feature_metadata(path: &Path) -> Result<FeatureMetadata> {
    debug!("Parsing feature metadata from: {}", path.display());

    // Check if file exists
    if !path.exists() {
        return Err(FeatureError::NotFound {
            path: path.display().to_string(),
        }
        .into());
    }

    // Read file content
    let content = std::fs::read_to_string(path).map_err(FeatureError::Io)?;
    // The schema checks a Feature's metadata gets, warned once or, under
    // `--strict`, refused (#1024, #1025, #1030).
    crate::config_schema::check_feature_metadata(
        &content,
        path,
        crate::strict::Strictness::invocation(),
    )?;

    // Parse JSON. The document is taken as a `Value` first so the v1-era
    // `extensions` / `settings` properties can be migrated into
    // `customizations.vscode` BEFORE typing — `FeatureMetadata` models neither,
    // so a direct `from_str` dropped whatever the Feature author wrote there
    // (#487). This is the single chokepoint every consumer of a Feature's
    // metadata goes through (the OCI fetcher, every local-Feature ingress), so
    // the migrated shape reaches `featuresConfiguration`, the
    // `devcontainer.metadata` label and lifecycle merging alike.
    let mut raw: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| FeatureError::Parsing {
            message: e.to_string(),
        })?;
    // `devPort` is a configuration-level property the Feature reader does not
    // know — see `migrate_legacy_vscode_properties`.
    migrate_legacy_vscode_properties(&mut raw, false);
    let metadata: FeatureMetadata =
        serde_json::from_value(raw).map_err(|e| FeatureError::Parsing {
            message: e.to_string(),
        })?;

    debug!(
        "Parsed feature: id={:?}, name={:?}",
        metadata.id, metadata.name
    );

    // Log options
    for (option_name, option_def) in &metadata.options {
        debug!("Option '{}': {:?}", option_name, option_def);
    }

    // Log lifecycle presence
    if metadata.has_lifecycle_commands() {
        debug!("Feature has lifecycle commands");
    }

    // Note: Validation is now done separately by the caller
    // metadata.validate()?;

    Ok(metadata)
}

/// Security options merged from config and all resolved features
///
/// This struct combines security options from the devcontainer configuration
/// and all installed features, applying specific merge rules per the DevContainer spec.
///
/// # Merge Rules
///
/// - `privileged`: OR logic - true if ANY source declares privileged
/// - `init`: OR logic - true if ANY source declares init
/// - `cap_add`: Union of all capabilities, deduplicated and uppercase-normalized
/// - `security_opt`: Union of all security options, deduplicated (case-preserved)
///
/// # Examples
///
/// ```
/// use deacon_core::features::MergedSecurityOptions;
///
/// let merged = MergedSecurityOptions {
///     privileged: true,
///     init: false,
///     cap_add: vec!["SYS_PTRACE".to_string(), "NET_ADMIN".to_string()],
///     security_opt: vec!["seccomp:unconfined".to_string()],
/// };
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergedSecurityOptions {
    /// True if ANY source declares privileged (OR logic)
    pub privileged: bool,
    /// True if ANY source declares init (OR logic)
    pub init: bool,
    /// Union of all capabilities, deduplicated and uppercase-normalized
    pub cap_add: Vec<String>,
    /// Union of all security options, deduplicated
    pub security_opt: Vec<String>,
}

impl MergedSecurityOptions {
    /// Convert merged security options to Docker CLI arguments
    ///
    /// # Returns
    /// Vector of Docker CLI arguments representing these security options
    ///
    /// # Example
    /// ```
    /// use deacon_core::features::MergedSecurityOptions;
    ///
    /// let options = MergedSecurityOptions {
    ///     privileged: true,
    ///     init: true,
    ///     cap_add: vec!["SYS_PTRACE".to_string()],
    ///     security_opt: vec!["seccomp:unconfined".to_string()],
    /// };
    ///
    /// let args = options.to_docker_args();
    /// assert!(args.contains(&"--privileged".to_string()));
    /// assert!(args.contains(&"--init".to_string()));
    /// ```
    pub fn to_docker_args(&self) -> Vec<String> {
        let mut args = Vec::new();

        if self.privileged {
            args.push("--privileged".to_string());
        }

        if self.init {
            args.push("--init".to_string());
        }

        for cap in &self.cap_add {
            args.push(format!("--cap-add={}", cap));
        }

        for security_opt in &self.security_opt {
            args.push(format!("--security-opt={}", security_opt));
        }

        args
    }
}

/// Merge security options from devcontainer config and resolved features
///
/// Implements the DevContainer security merging specification with four distinct rules:
///
/// # Rules
///
/// ## Rule 1: Privileged Mode (OR Logic)
/// - Returns `true` if ANY source (config or any feature) has `Some(true)`
/// - Returns `false` otherwise
///
/// ## Rule 2: Init Mode (OR Logic)
/// - Returns `true` if ANY source (config or any feature) has `Some(true)`
/// - Returns `false` otherwise
///
/// ## Rule 3: Capabilities (Union + Deduplicate + Uppercase)
/// - Collects all capability strings from config and features
/// - Converts to uppercase (e.g., "net_admin" → "NET_ADMIN")
/// - Deduplicates while preserving first occurrence order
///
/// ## Rule 4: Security Options (Union + Deduplicate)
/// - Collects all security option strings from config and features
/// - Deduplicates while preserving first occurrence order
/// - Preserves case (security options are case-sensitive)
///
/// # Arguments
/// * `config` - DevContainerConfig with user-specified security options
/// * `features` - Resolved features in installation order
///
/// # Returns
/// MergedSecurityOptions with combined security settings
///
/// # Examples
///
/// ```
/// use deacon_core::features::{merge_security_options, MergedSecurityOptions, ResolvedFeature};
/// use deacon_core::config::DevContainerConfig;
///
/// let config = DevContainerConfig {
///     privileged: Some(true),
///     cap_add: Some(vec!["SYS_PTRACE".to_string()]),
///     ..Default::default()
/// };
/// let features = vec![];
///
/// let merged = merge_security_options(&config, &features);
/// assert_eq!(merged.privileged, true);
/// assert_eq!(merged.cap_add, vec!["SYS_PTRACE"]);
/// ```
pub fn merge_security_options(
    config: &crate::config::DevContainerConfig,
    features: &[ResolvedFeature],
) -> MergedSecurityOptions {
    // Rule 1 & 2: Privileged and Init (OR Logic)
    // Check if config or any feature has Some(true)
    let privileged = config.privileged == Some(true)
        || features.iter().any(|f| f.metadata.privileged == Some(true));

    let init = config.init == Some(true) || features.iter().any(|f| f.metadata.init == Some(true));

    // Rule 3: Capabilities (Union + Deduplicate + Uppercase)
    // Collect all capabilities from config and features
    let all_caps = std::iter::once(config.cap_add())
        .chain(features.iter().map(|f| f.metadata.cap_add.as_slice()))
        .flatten()
        .map(|s| s.as_str());

    let cap_add = deduplicate_uppercase(all_caps);

    // Rule 4: Security Options (Union + Deduplicate, preserve case)
    let mut seen = HashSet::new();
    let mut security_opt = Vec::new();

    // First add from config
    for opt in config.security_opt() {
        if seen.insert(opt.clone()) {
            security_opt.push(opt.clone());
        }
    }

    // Then add from features in order
    for feature in features {
        for opt in &feature.metadata.security_opt {
            if seen.insert(opt.clone()) {
                security_opt.push(opt.clone());
            }
        }
    }

    MergedSecurityOptions {
        privileged,
        init,
        cap_add,
        security_opt,
    }
}

/// Represents a feature with its resolved configuration
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFeature {
    /// Feature identifier
    pub id: String,
    /// Source path or reference (e.g., OCI registry reference)
    pub source: String,
    /// The options this instance was REQUESTED with, exactly as authored in the
    /// `features` object or in the `dependsOn` entry that pulled it in.
    ///
    /// This map is half of the Feature's identity (see [`ResolvedFeature::option_set`])
    /// and MUST NOT be pre-filled with the Feature's declared defaults —
    /// `feature-dependencies.md` §Definition: Feature Equality compares the options a
    /// Feature "is executed with" as authored, and the reference CLI orders and dedups
    /// on exactly that map. Defaults are applied where options are *consumed*
    /// (`DockerfileGenerator::build_environment_variables`), not here.
    pub options: HashMap<String, OptionValue>,
    /// The JSON TYPE the options were authored as: an object (whose entries are
    /// [`ResolvedFeature::options`]), or a bare `true`/`false`, string or number,
    /// which the reference keeps as written rather than normalizing to `{}` (#1006).
    /// Part of the Feature's identity (see [`OptionSetKey`]) and of the install
    /// environment (see [`OptionsForm::main_value`]).
    pub options_form: OptionsForm,
    /// Feature metadata
    pub metadata: FeatureMetadata,
}

impl ResolvedFeature {
    /// The option-set half of this Feature's identity — see [`OptionSetKey`].
    pub fn option_set(&self) -> OptionSetKey {
        OptionSetKey::of_authored(&self.options_form, &self.options)
    }

    /// A human-readable instance identity (`<id>` plus its option set), used in
    /// diagnostics where two instances of one Feature would otherwise be
    /// indistinguishable.
    pub fn install_key(&self) -> String {
        let options = self.option_set();
        if options.is_empty() {
            self.id.clone()
        } else {
            format!("{} {}", self.id, options)
        }
    }
}

/// A Feature's option set, as both an EQUALITY and an ORDERING key.
///
/// `feature-dependencies.md` §Definition: Feature Equality makes the options part of a
/// Feature's identity — "two Features [are] equal if both Features point to the same
/// exact contents **and are executed with the same options**" — and §Definition: Round
/// Stable Sort then orders same-resource Features "by their options". The reference CLI
/// implements both from one comparator (its `equals` is `compareTo() === 0`), so this
/// type does too: `Ord` IS the equality rule.
///
/// The comparison, measured against oracle 0.87.0 rather than read off the prose:
/// number of authored keys first (FEWER first — the spec text says "greatest number"
/// but the reference returns `a.length - b.length` and an empty option set demonstrably
/// sorts first), then the sorted keys, then their values.
///
/// Values are rendered as canonical JSON so EVERY `OptionValue` variant participates in
/// the total order. That is deliberately wider than the reference, whose comparator has
/// branches for strings and booleans only and therefore reports `{"port": 3000}` and
/// `{"port": 8080}` as the same Feature. The spec is not silent here — §Feature Equality
/// requires the options to be "compared value by value" — so the wider comparison is the
/// conformant side, and narrowing it to match the reference would reintroduce exactly the
/// silent substitution #489 was about.
///
/// The JSON TYPE of the authored value comes first (#1006). The reference keeps a
/// `features` / `dependsOn` value as written — `false`, `true`, a string or an object —
/// and its `optionsCompareTo` compares two values of different types by the NAME of
/// their JavaScript type (`(typeof a).localeCompare(typeof b)`), so `false` and `{}` are
/// two instances, and so are `"1.2"` and `{"version": "1.2"}`. [`OptionsForm`]'s variant
/// order is that `typeof` order. Within one type: `false` before `true`, strings by
/// their text, objects as described above.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct OptionSetKey {
    /// The authored JSON type. Leads the ordering, so it must stay first.
    form: OptionsForm,
    /// Number of authored options. Leads the ordering among objects.
    count: usize,
    /// `(key, rendered value)` sorted by key.
    entries: Vec<(String, String)>,
}

impl OptionSetKey {
    /// Derive the key from an option map authored as an OBJECT.
    pub fn of(options: &HashMap<String, OptionValue>) -> Self {
        Self::of_authored(&OptionsForm::Object, options)
    }

    /// Derive the key from an authored value's form and its object entries (empty
    /// unless `form` is [`OptionsForm::Object`]).
    pub fn of_authored(form: &OptionsForm, options: &HashMap<String, OptionValue>) -> Self {
        let mut entries: Vec<(String, String)> = options
            .iter()
            .map(|(k, v)| (k.clone(), render_option_value(v)))
            .collect();
        entries.sort();
        Self {
            form: form.clone(),
            count: entries.len(),
            entries,
        }
    }

    /// Derive the key from a `features` / `dependsOn` map VALUE as authored.
    pub fn of_json(value: &serde_json::Value) -> Self {
        Self::of_authored(&OptionsForm::of(value), &options_from_json(value))
    }

    /// Whether no options were authored: an empty OBJECT. A bare `false` is not empty —
    /// it is a distinct instance from `{}` (#1006).
    pub fn is_empty(&self) -> bool {
        self.form == OptionsForm::Object && self.count == 0
    }
}

impl std::fmt::Display for OptionSetKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.form {
            OptionsForm::Object => {}
            OptionsForm::Boolean(b) => return write!(f, "{b}"),
            OptionsForm::Number(n) => return f.write_str(n),
            OptionsForm::String(s) => return write!(f, "{s:?}"),
        }
        f.write_str("{")?;
        for (idx, (key, value)) in self.entries.iter().enumerate() {
            if idx > 0 {
                f.write_str(",")?;
            }
            write!(f, "{}={}", key, value)?;
        }
        f.write_str("}")
    }
}

/// The JSON type a `features` / `dependsOn` map VALUE was authored as.
///
/// The reference keeps the value as written (`DevContainerFeature.options`, typed
/// `string | boolean | Record<…>`) and both keys instances on it and derives the
/// install environment from it (`getFeatureValueObject`), so deacon carries it rather
/// than normalizing a bare `true`/`false`/string into an option map (#1006).
///
/// The variants are declared in the order of the JavaScript `typeof` names the
/// reference compares two differently-typed values by (`boolean` < `number` <
/// `object` < `string`); `null` and arrays are `typeof` `object` there, so they are
/// [`OptionsForm::Object`] here, with the entries [`options_from_json`] gives them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum OptionsForm {
    /// A bare `true` or `false`.
    Boolean(bool),
    /// A bare number, as its JSON text.
    Number(String),
    /// An object (the usual form); its entries are the option map.
    #[default]
    Object,
    /// A bare string.
    String(String),
}

impl OptionsForm {
    /// Classify an authored value.
    pub fn of(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::Bool(b) => OptionsForm::Boolean(*b),
            serde_json::Value::Number(n) => OptionsForm::Number(n.to_string()),
            serde_json::Value::String(s) => OptionsForm::String(s.clone()),
            serde_json::Value::Object(_)
            | serde_json::Value::Array(_)
            | serde_json::Value::Null => OptionsForm::Object,
        }
    }

    /// The value a non-object form sets the Feature's `version` option to, when the
    /// Feature declares one: the reference's `getFeatureValueObject` overlays a bare
    /// value onto the declared defaults as `{[mainProperty]: value}`, where the main
    /// property is `version` if the Feature has that option and nothing otherwise
    /// (`getFeatureMainProperty`). So `"x": false` installs with `VERSION="false"`,
    /// `"x": "1.2"` with `VERSION="1.2"`, and on a Feature with no `version` option
    /// either installs with its defaults. `None` for an object.
    pub fn main_value(&self) -> Option<String> {
        match self {
            OptionsForm::Object => None,
            OptionsForm::Boolean(b) => Some(b.to_string()),
            OptionsForm::Number(n) => Some(n.clone()),
            OptionsForm::String(s) => Some(s.clone()),
        }
    }
}

/// Convert a `features` / `dependsOn` map VALUE into a typed option map.
///
/// An object yields its entries; anything else (`true`, `false`, a string, `null`)
/// authors no option ENTRIES — what it does author is its [`OptionsForm`], which keeps
/// `false` distinct from `{}` and carries a bare string to the `version` option where
/// the Feature declares one (#1006).
pub fn options_from_json(value: &serde_json::Value) -> HashMap<String, OptionValue> {
    match value {
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let option_value = match v {
                    serde_json::Value::Bool(b) => OptionValue::Boolean(*b),
                    serde_json::Value::String(s) => OptionValue::String(s.clone()),
                    serde_json::Value::Number(n) => OptionValue::Number(n.clone()),
                    serde_json::Value::Array(a) => OptionValue::Array(a.clone()),
                    serde_json::Value::Object(o) => OptionValue::Object(o.clone()),
                    serde_json::Value::Null => OptionValue::Null,
                };
                (k.clone(), option_value)
            })
            .collect(),
        _ => HashMap::new(),
    }
}

/// Render an option value as canonical JSON text so option sets compare as a total
/// order regardless of variant. Serialization of a plain JSON scalar cannot fail; the
/// fallback keeps the function total rather than panicking on an impossible branch.
fn render_option_value(value: &OptionValue) -> String {
    match value {
        OptionValue::Boolean(b) => b.to_string(),
        OptionValue::String(s) => s.clone(),
        OptionValue::Number(n) => n.to_string(),
        OptionValue::Array(a) => serde_json::to_string(a).unwrap_or_default(),
        OptionValue::Object(o) => serde_json::to_string(o).unwrap_or_default(),
        OptionValue::Null => "null".to_string(),
    }
}

/// Installation plan for features in dependency order
#[derive(Debug, Clone)]
pub struct InstallationPlan {
    /// Features in installation order
    pub features: Vec<ResolvedFeature>,
    /// Parallel execution levels — each level holds the INDEXES into `features` that
    /// may be installed concurrently.
    ///
    /// Indexes, not ids: one Feature may legitimately appear several times in a plan,
    /// once per option set it was requested with (#489) or once per declared version
    /// (#430), and an id can no longer name a single row.
    pub levels: Vec<Vec<usize>>,
}

impl InstallationPlan {
    /// Create a new installation plan
    pub fn new(features: Vec<ResolvedFeature>) -> Self {
        Self {
            levels: vec![(0..features.len()).collect()],
            features,
        }
    }

    /// Create a new installation plan with parallel levels
    pub fn new_with_levels(features: Vec<ResolvedFeature>, levels: Vec<Vec<usize>>) -> Self {
        Self { features, levels }
    }

    /// Get the feature at an install index (as carried in [`InstallationPlan::levels`]).
    pub fn feature_at(&self, index: usize) -> Option<&ResolvedFeature> {
        self.features.get(index)
    }

    /// Get feature IDs in installation order
    pub fn feature_ids(&self) -> Vec<String> {
        self.features.iter().map(|f| f.id.clone()).collect()
    }

    /// Get a feature by ID
    pub fn get_feature(&self, id: &str) -> Option<&ResolvedFeature> {
        self.features.iter().find(|f| f.id == id)
    }

    /// Number of features in the plan
    pub fn len(&self) -> usize {
        self.features.len()
    }

    /// Check if the plan is empty
    pub fn is_empty(&self) -> bool {
        self.features.is_empty()
    }
}

/// Strip a trailing OCI version/tag (`:tag`) from a feature reference, if present.
///
/// Used for tag-insensitive matching of `dependsOn`/`installsAfter` keys against
/// resolved feature ids/sources. Only the LAST `:`-separated segment is treated as
/// a tag, and only when it does not contain a `/` (so a registry port such as
/// `localhost:5000/owner/feat` is not mistaken for a tag). The `:tag` separator
/// also must come after the final `/` in the reference. Strings without a tag are
/// returned unchanged.
fn strip_oci_tag(reference: &str) -> &str {
    match reference.rfind(':') {
        Some(colon) => {
            let tag = &reference[colon + 1..];
            let after_last_slash = reference.rfind('/').map(|s| colon > s).unwrap_or(true);
            // A tag never contains '/'; the colon must be after the last path
            // separator to be a tag rather than a registry-port delimiter.
            if !tag.is_empty() && !tag.contains('/') && after_last_slash {
                &reference[..colon]
            } else {
                reference
            }
        }
        None => reference,
    }
}

/// Extract the OCI tag from a feature reference, or `None` when it carries none.
///
/// The inverse of [`strip_oci_tag`], sharing its "is this colon a tag separator or a
/// registry port?" rule so the two can never disagree about where a reference splits.
fn oci_tag_of(reference: &str) -> Option<&str> {
    let stripped = strip_oci_tag(reference);
    (stripped.len() < reference.len()).then(|| &reference[stripped.len() + 1..])
}

/// One dot-separated component of a version tag, ordered numerically when it is a
/// number and lexicographically otherwise. Numbers sort before words.
///
/// Comparing the components rather than the whole string is what makes `1.9.0`
/// precede `1.10.0`; a string comparison puts them the other way round.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum VersionPart {
    Numeric(u64),
    Text(String),
}

/// A tag's position on the spec's "oldest to newest" axis.
///
/// Variant order IS the ordering: an untagged reference (a local Feature, whose id is a
/// path) sorts first, then version tags oldest-to-newest, then any other named tag, and
/// finally `latest` — which `feature-dependencies.md` calls "the 'most new'".
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TagOrder {
    Untagged,
    Version(Vec<VersionPart>),
    Named(String),
    Latest,
}

impl TagOrder {
    fn of(reference: &str) -> Self {
        let Some(tag) = oci_tag_of(reference) else {
            return TagOrder::Untagged;
        };
        if tag.eq_ignore_ascii_case("latest") {
            return TagOrder::Latest;
        }
        let parts: Vec<VersionPart> = tag
            .split('.')
            .map(|p| match p.parse::<u64>() {
                Ok(n) => VersionPart::Numeric(n),
                Err(_) => VersionPart::Text(p.to_string()),
            })
            .collect();
        // A "version" tag is one that starts with a number (`1`, `1.3`, `1.3.1`); a
        // tag like `os-provided` is a name and is ordered among names instead.
        match parts.first() {
            Some(VersionPart::Numeric(_)) => TagOrder::Version(parts),
            _ => TagOrder::Named(tag.to_string()),
        }
    }
}

/// The per-Feature key that orders one round, per `feature-dependencies.md`
/// §"Definition: Round Stable Sort".
///
/// The spec sorts the Features committed in a round by:
///
/// 1. "each Feature lexiographically by their fully qualified resource name (For
///    OCI-published Features, that means the ID without version or digest.)"; if equal,
/// 2. "each Feature from oldest to newest tag (`latest` being the 'most new')"; if equal,
/// 3. their options; if equal, their digest-resolved canonical name.
///
/// Step 2 exists for exactly one situation, and it is the one #430 was about: a `features`
/// map declaring one Feature at two versions. Sorting the raw id STRING cannot implement
/// either step — `…/git:1.10.0` precedes `…/git:1.9.0` lexicographically, and
/// `…/go:1` sorts *after* `…/go-lang:1` because `-` < `:` — so the key is built
/// structurally from the two parts instead.
///
/// Step 3 is [`OptionSetKey`], which is what separates the several instances of one local
/// Feature requested with different option sets (#489). The trailing full id resolves what
/// remains, which is what the spec asks for "in instances of ambiguity (i.e. sort
/// alphanumerically by identifier)".
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RoundSortKey {
    resource: String,
    tag: TagOrder,
    options: OptionSetKey,
    id: String,
}

impl RoundSortKey {
    /// Derive the key from a resolved feature — the dependency graph's node.
    fn of(feature: &ResolvedFeature) -> Self {
        RoundSortKey {
            resource: strip_oci_tag(&feature.id).to_string(),
            tag: TagOrder::of(&feature.id),
            options: feature.option_set(),
            id: feature.id.clone(),
        }
    }
}

/// Resolves a feature reference written in *features-object* form (the same
/// syntax used for `dependsOn`/`installsAfter`/`overrideFeatureInstallOrder`)
/// to the canonical `ResolvedFeature.id`.
///
/// A reference may be spelled as the canonical id, the metadata id, or the
/// fetch-time source (a local path or full OCI ref), and OCI refs are matched
/// tag-insensitively. Building the lookup maps once lets both dependency-graph
/// construction and `overrideFeatureInstallOrder` translation share the exact
/// same matching rules (#218).
struct FeatureIdResolver {
    feature_ids: HashSet<String>,
    alias_to_canonical: HashMap<String, String>,
    source_to_canonical: HashMap<String, String>,
    source_notag_to_canonical: HashMap<String, String>,
    /// Canonical id → every INSTANCE of it, in input order. One canonical id may name
    /// several nodes: the same Feature requested with different option sets is several
    /// distinct Features (#489).
    instances_by_canonical: HashMap<String, Vec<usize>>,
}

impl FeatureIdResolver {
    fn new(features: &[ResolvedFeature]) -> Self {
        let feature_ids: HashSet<String> = features.iter().map(|f| f.id.clone()).collect();

        let mut instances_by_canonical: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, feature) in features.iter().enumerate() {
            instances_by_canonical
                .entry(feature.id.clone())
                .or_default()
                .push(idx);
        }

        // Map a feature's metadata id to its canonical id, but only when it
        // does not itself collide with a real canonical id (so OCI features
        // keyed by their short metadata id stay unambiguous).
        let mut alias_to_canonical: HashMap<String, String> = HashMap::new();
        for feature in features {
            let meta_id = &feature.metadata.id;
            if !meta_id.is_empty() && meta_id != &feature.id && !feature_ids.contains(meta_id) {
                alias_to_canonical
                    .entry(meta_id.clone())
                    .or_insert_with(|| feature.id.clone());
            }
        }

        // Map each candidate `source` (and its tag-stripped form, plus the
        // tag-stripped canonical id) to a canonical id.
        let mut source_to_canonical: HashMap<String, String> = HashMap::new();
        let mut source_notag_to_canonical: HashMap<String, String> = HashMap::new();
        for feature in features {
            source_to_canonical
                .entry(feature.source.clone())
                .or_insert_with(|| feature.id.clone());
            let src_notag = strip_oci_tag(&feature.source);
            source_notag_to_canonical
                .entry(src_notag.to_string())
                .or_insert_with(|| feature.id.clone());
            let id_notag = strip_oci_tag(&feature.id);
            source_notag_to_canonical
                .entry(id_notag.to_string())
                .or_insert_with(|| feature.id.clone());
        }

        Self {
            feature_ids,
            alias_to_canonical,
            source_to_canonical,
            source_notag_to_canonical,
            instances_by_canonical,
        }
    }

    /// Every node carrying the canonical id `dep_id` resolves to, in input order.
    fn instances(&self, dep_id: &str) -> &[usize] {
        self.resolve(dep_id)
            .and_then(|canonical| self.instances_by_canonical.get(&canonical))
            .map(|v| v.as_slice())
            .unwrap_or_default()
    }

    /// The single node a HARD (`dependsOn`) edge points at: the instance of `dep_id`
    /// requested with `dep_options`.
    ///
    /// `dependsOn` carries options, and the accumulator that fed this resolver added one
    /// instance per distinct option set, so the exact-options match is the edge's real
    /// target. The first-instance fallback covers a feature list assembled without that
    /// accumulator (unit tests, and any caller that declares the dependency itself), where
    /// the old resource-only behavior is still the right answer.
    fn hard_dependency_instance(
        &self,
        features: &[ResolvedFeature],
        dep_id: &str,
        dep_options: &OptionSetKey,
    ) -> Option<usize> {
        let candidates = self.instances(dep_id);
        candidates
            .iter()
            .find(|&&idx| features[idx].option_set() == *dep_options)
            .or_else(|| candidates.first())
            .copied()
    }

    /// Resolve `dep_id` to a canonical id, or `None` when no feature matches.
    fn resolve(&self, dep_id: &str) -> Option<String> {
        // 1. Exact canonical id.
        if self.feature_ids.contains(dep_id) {
            return Some(dep_id.to_string());
        }
        // 2. Metadata-id alias.
        if let Some(canonical) = self.alias_to_canonical.get(dep_id) {
            return Some(canonical.clone());
        }
        // 3. Exact features-object reference (source) form.
        if let Some(canonical) = self.source_to_canonical.get(dep_id) {
            return Some(canonical.clone());
        }
        // 4. Tag-insensitive OCI ref match (key and/or candidate without tag).
        let dep_notag = strip_oci_tag(dep_id);
        if let Some(canonical) = self.source_notag_to_canonical.get(dep_notag) {
            return Some(canonical.clone());
        }
        // 5. An OCI reference is case-insensitive: the reference's `getRef` downcases
        //    the whole input, and `canonicalize_user_feature_id` folds the sources the
        //    same way, so `…/dependson/C` names the Feature fetched as `…/dependson/c`.
        //    A local path is a filesystem path and stays case-sensitive.
        let is_local =
            dep_id.starts_with("./") || dep_id.starts_with("../") || dep_id.starts_with('/');
        if !is_local && dep_id.contains('/') && dep_id.chars().any(char::is_uppercase) {
            return self.resolve(&dep_id.to_lowercase());
        }
        None
    }
}

/// Feature dependency resolver that builds DAG and performs topological sort
#[derive(Debug)]
pub struct FeatureDependencyResolver {
    /// Override install order if present
    override_order: Option<Vec<String>>,
    /// How an `overrideFeatureInstallOrder` entry that names no resolved Feature
    /// is treated (#1035).
    strictness: crate::strict::Strictness,
}

impl FeatureDependencyResolver {
    /// Create a new dependency resolver. The strictness is the invocation's
    /// ([`crate::strict::Strictness::invocation`]); see [`Self::with_strictness`].
    pub fn new(override_order: Option<Vec<String>>) -> Self {
        Self {
            override_order,
            strictness: crate::strict::Strictness::invocation(),
        }
    }

    /// Use `strictness` instead of the invocation's mode.
    pub fn with_strictness(mut self, strictness: crate::strict::Strictness) -> Self {
        self.strictness = strictness;
        self
    }

    /// The `overrideFeatureInstallOrder` entries that name no Feature in
    /// `features`, in the order written. The reference raises nothing for these
    /// as long as it can process the entry (#1035), which for an OCI reference
    /// means fetching it: callers that can reach a registry check these before
    /// [`Self::resolve`].
    pub fn unmatched_override_entries(&self, features: &[ResolvedFeature]) -> Vec<String> {
        let Some(order) = self.override_order.as_ref() else {
            return Vec::new();
        };
        let id_resolver = FeatureIdResolver::new(features);
        let feature_ids: HashSet<&str> = features.iter().map(|f| f.id.as_str()).collect();
        order
            .iter()
            .filter(|entry| {
                let resolved = id_resolver.resolve(entry);
                !resolved
                    .as_deref()
                    .is_some_and(|id| feature_ids.contains(id))
                    && !feature_ids.contains(entry.as_str())
            })
            .cloned()
            .collect()
    }

    /// Resolve feature dependencies and return installation plan
    #[instrument(level = "debug")]
    pub fn resolve(
        &self,
        features: &[ResolvedFeature],
    ) -> std::result::Result<InstallationPlan, FeatureError> {
        debug!("Resolving dependencies for {} features", features.len());

        // Translate `overrideFeatureInstallOrder` entries (written in
        // features-object form, e.g. `ghcr.io/devcontainers/features/common-utils`
        // or `./local-feature`) to canonical `ResolvedFeature.id`s before
        // validating/sorting. Different resolution paths canonicalize OCI
        // features differently (the short metadata id in read-configuration vs.
        // the registry path in up/build), so an exact string match against the
        // override list is unreliable and previously crashed when local + OCI
        // features coexisted (#218). Unmatched entries are preserved so the
        // validation step still reports them with the user's spelling.
        let override_order = self.override_order.as_ref().map(|order| {
            let id_resolver = FeatureIdResolver::new(features);
            order
                .iter()
                .map(|entry| id_resolver.resolve(entry).unwrap_or_else(|| entry.clone()))
                .collect::<Vec<_>>()
        });

        // Validate all features exist in override order
        if let Some(ref override_order) = override_order {
            // An absolute entry already failed the existence check below — no
            // authored id ever equals one now that ingress rejects them — but it
            // failed with "does not exist in feature set", which sends the author
            // hunting for a missing Feature rather than fixing the spelling. The
            // reference exits 1 naming the real cause (measured), so deacon does
            // too (#495).
            for entry in override_order {
                reject_absolute_feature_reference(entry)?;
            }
            self.validate_override_order(features, override_order)?;
        }
        // Entries that matched nothing raise no Feature's priority, as in the
        // reference (`applyOverrideFeatureInstallOrder`), so they are dropped here.
        let override_order = override_order.map(|order| {
            let feature_ids: HashSet<&str> = features.iter().map(|f| f.id.as_str()).collect();
            order
                .into_iter()
                .filter(|entry| feature_ids.contains(entry.as_str()))
                .collect::<Vec<_>>()
        });

        // Build dependency graph
        let (graph, edge_kinds) = self.build_labeled_dependency_graph(features)?;

        // Compute parallel execution levels
        let levels = self.compute_parallel_levels(features, &graph)?;

        // Apply override order constraints if present. Both branches produce the plan's
        // node order as INDEXES into `features`, then renumber the levels to index the
        // plan's own (reordered) `features` vector.
        let ordered_nodes = if let Some(ref override_order) = override_order {
            // Priority topological sort: features listed in
            // `overrideFeatureInstallOrder` are preferred (in the listed order)
            // among the ready set each round; the rest tie-break lexicographically
            // — matching the reference CLI. A PARTIAL override still applies (the
            // listed features come first, unlisted ones follow); `installsAfter`
            // dependencies are always respected. Install sequentially in this
            // order.
            let order = self.topological_sort(features, &graph, Some(override_order))?;
            // After the sort, so a cycle is still reported as a cycle; before the plan
            // is returned, so strict mode fails the resolution step itself (#1028).
            self.check_override_consistency(features, &graph, &edge_kinds, override_order)?;
            vec![order]
        } else {
            levels
        };

        let mut sorted_features = Vec::new();
        let mut final_levels: Vec<Vec<usize>> = Vec::with_capacity(ordered_nodes.len());
        for level in &ordered_nodes {
            let mut plan_level = Vec::with_capacity(level.len());
            for &node in level {
                plan_level.push(sorted_features.len());
                sorted_features.push(features[node].clone());
            }
            final_levels.push(plan_level);
        }

        Ok(InstallationPlan::new_with_levels(
            sorted_features,
            final_levels,
        ))
    }

    /// An override entry that names no Feature in the set (#1035).
    ///
    /// The reference turns each entry into a temporary node and raises the
    /// priority of every worklist Feature that satisfies it, which may be none
    /// (`applyOverrideFeatureInstallOrder`,
    /// `src/spec-configuration/containerFeaturesOrder.ts:296-340`): an unmatched
    /// entry is ignored. Default mode does the same with one warning; strict mode
    /// keeps the refusal the spec allows: "If a Feature is indicated in
    /// `overrideFeatureInstallOrder` but not a member of the dependency graph (i.e.
    /// it is not queued to be installed), the orchestrating tool may fail the
    /// dependency resolution step." (`parity/spec/c95ffeed/devcontainer-features.md:353`).
    fn validate_override_order(
        &self,
        features: &[ResolvedFeature],
        override_order: &[String],
    ) -> std::result::Result<(), FeatureError> {
        let feature_ids: HashSet<String> = features.iter().map(|f| f.id.clone()).collect();

        for feature_id in override_order {
            if !feature_ids.contains(feature_id) {
                let problem = format!(
                    "Feature '{}' in overrideFeatureInstallOrder does not exist in feature set",
                    feature_id
                );
                self.strictness
                    .tolerate(format!(
                        "{problem}; ignoring the entry, as the reference CLI does"
                    ))
                    .map_err(|_| FeatureError::DependencyResolution {
                        message: crate::strict::StrictViolation { message: problem }.to_string(),
                    })?;
            }
        }

        Ok(())
    }

    /// An `overrideFeatureInstallOrder` that contradicts the dependency graph (#1028).
    ///
    /// The spec: "If the `overrideFeatureInstallOrder` property is inconsistent with
    /// the dependency graph, the implementing tool should fail the dependency
    /// resolution step." (`parity/spec/c95ffeed/devcontainer-features.md:323`), and
    /// the property "cannot 'pull forward' a Feature until all of its dependencies
    /// (both soft and hard) have been installed" (`:349`). The reference applies each
    /// entry as a round priority and lets the graph overrule it without a word
    /// (`applyOverrideFeatureInstallOrder`,
    /// `src/spec-configuration/containerFeaturesOrder.ts:296-340`); the priority sort
    /// above does the same, so the plan is already the reference's.
    ///
    /// This only REPORTS: default mode warns once, naming every contradicting pair,
    /// and leaves the plan alone; strict mode fails. `override_order` holds canonical
    /// ids that all name a Feature in `features`.
    fn check_override_consistency(
        &self,
        features: &[ResolvedFeature],
        graph: &HashMap<usize, HashSet<usize>>,
        edge_kinds: &HashMap<(usize, usize), DependencyKind>,
        override_order: &[String],
    ) -> std::result::Result<(), FeatureError> {
        let contradictions =
            override_order_contradictions(features, graph, edge_kinds, override_order);
        if contradictions.is_empty() {
            return Ok(());
        }
        let problem = format!(
            "{}; the order cannot be honoured",
            contradictions.join("; ")
        );
        self.strictness
            .tolerate(format!(
                "{problem}; installing in dependency order, as the reference CLI does"
            ))
            .map_err(|_| FeatureError::DependencyResolution {
                message: crate::strict::StrictViolation { message: problem }.to_string(),
            })
    }

    /// Build the dependency graph from features.
    ///
    /// Nodes are INDEXES into `features`, not ids: the same Feature may appear several
    /// times — once per option set it was requested with (#489), once per declared
    /// version (#430) — and each occurrence is a distinct node that installs.
    #[cfg(test)]
    fn build_dependency_graph(
        &self,
        features: &[ResolvedFeature],
    ) -> std::result::Result<HashMap<usize, HashSet<usize>>, FeatureError> {
        self.build_labeled_dependency_graph(features)
            .map(|(graph, _)| graph)
    }

    /// The dependency graph (see `build_dependency_graph`), plus the kind of every
    /// edge (`(dependent, dependency)` → hard or soft; hard wins when both are
    /// declared), which the `overrideFeatureInstallOrder` consistency check names
    /// (#1028).
    fn build_labeled_dependency_graph(
        &self,
        features: &[ResolvedFeature],
    ) -> std::result::Result<(DependencyGraph, EdgeKinds), FeatureError> {
        let mut graph: HashMap<usize, HashSet<usize>> = HashMap::new();
        let mut edge_kinds: HashMap<(usize, usize), DependencyKind> = HashMap::new();

        // Per spec (https://containers.dev/implementors/features/#dependson and
        // #installation-order), `dependsOn`/`installsAfter` keys use "the same
        // syntax as the `features` object": the canonical `id` or the fetch-time
        // `source` (local path or full/partial OCI ref, matched
        // tag-insensitively). `FeatureIdResolver` encapsulates exactly those
        // rules and is shared with `overrideFeatureInstallOrder` translation in
        // `resolve()`.
        //
        // Its metadata-`id` ALIAS is not one of those forms and is unreachable
        // from here in production: a Feature's metadata id is a bare
        // single-segment string, and `validate_feature_dependency_references`
        // rejects a bare non-deprecated id at ingress ahead of this pass, the way
        // the reference CLI does (#505). The alias survives for
        // `overrideFeatureInstallOrder`, a separate surface, and for callers that
        // assemble a Feature list themselves (the unit tests below).
        let id_resolver = FeatureIdResolver::new(features);

        // Initialize graph with every node
        for node in 0..features.len() {
            graph.insert(node, HashSet::new());
        }

        // Add dependencies from metadata
        for (node, feature) in features.iter().enumerate() {
            let dependencies =
                graph
                    .get_mut(&node)
                    .ok_or_else(|| FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: feature '{}' not found in dependency graph",
                            feature.id
                        ),
                    })?;

            // Add installsAfter dependencies. A soft dependency carries no options
            // (`feature-dependencies.md` §installsAfter: "can not provide options"), so it
            // names the RESOURCE and orders after every instance of it.
            for after_id in &feature.metadata.installs_after {
                // An absolute path is rejected BEFORE the soft-skip below. The
                // spec's "may not be referenced by absolute path" governs every
                // reference to a local Feature, not just the `features` map, and
                // the reference CLI exits 1 on an absolute `installsAfter` entry
                // (measured, oracle 0.87.0). Letting it fall into the soft skip
                // would turn an illegal document into silent non-matching (#495).
                reject_absolute_feature_reference(after_id)?;
                let instances = id_resolver.instances(after_id);
                if instances.is_empty() {
                    // `installsAfter` is a soft ordering hint, not a dependency:
                    // per spec it only orders features already in the set and never
                    // pulls in missing ones. An unresolved entry is expected, common
                    // (e.g. every feature's installsAfter on common-utils), and not
                    // actionable by the user — pure ordering bookkeeping, so debug.
                    debug!(
                        "Feature '{}' lists 'installsAfter' '{}', which is not in the feature set; ignoring for ordering",
                        feature.id, after_id
                    );
                }
                for &instance in instances {
                    dependencies.insert(instance);
                    edge_kinds
                        .entry((node, instance))
                        .or_insert(DependencyKind::InstallsAfter);
                }
            }

            // Add dependsOn dependencies. `dependsOn` is a HARD dependency: per
            // spec the referenced feature MUST be installed. An unresolvable key
            // is therefore a hard error (no silent fallback) rather than a warn.
            //
            // The edge points at the instance requested with THESE options, not merely at
            // the resource: `feature-dependencies.md` §Definition: Feature Equality makes
            // the option set part of the Feature's identity, so a dependent that asked for
            // `./b` with `{optA: a}` must be ordered behind that instance and not behind
            // whichever `./b` somebody else requested (#489).
            for (depend_id, depend_options) in &feature.metadata.depends_on {
                let requested = OptionSetKey::of_json(depend_options);
                match id_resolver.hard_dependency_instance(features, depend_id, &requested) {
                    Some(instance) => {
                        dependencies.insert(instance);
                        edge_kinds.insert((node, instance), DependencyKind::DependsOn);
                    }
                    None => {
                        return Err(FeatureError::DependencyResolution {
                            message: format!(
                                "Feature '{}' has a 'dependsOn' entry '{}' that does not \
                                 resolve to any feature in the set (checked canonical id, \
                                 metadata id, and features-object reference form)",
                                feature.id, depend_id
                            ),
                        });
                    }
                }
            }
        }

        debug!("Built dependency graph: {:?}", graph);
        Ok((graph, edge_kinds))
    }

    /// Perform a topological sort with cycle detection using Kahn's algorithm.
    ///
    /// Among the "ready" set (nodes whose `installsAfter` dependencies are all
    /// already emitted) each round, the next node is chosen by:
    /// 1. position in `priority` (`overrideFeatureInstallOrder`) when listed —
    ///    earlier wins; a partial list still applies (listed before unlisted),
    /// 2. lexicographic feature id otherwise (deterministic tie-break, matching
    ///    the reference CLI for features absent from the override).
    fn topological_sort(
        &self,
        features: &[ResolvedFeature],
        graph: &HashMap<usize, HashSet<usize>>,
        priority: Option<&[String]>,
    ) -> std::result::Result<Vec<usize>, FeatureError> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        // Map each node to its override position (lower = earlier); features absent from
        // the override sort after every listed one. `overrideFeatureInstallOrder` names a
        // Feature, not one of its option-set instances, so every instance shares the
        // position — exactly what §(B2) assigns (a `roundPriority` per matching node).
        let priority_index = |node: usize| -> usize {
            priority
                .and_then(|p| p.iter().position(|o| *o == features[node].id))
                .unwrap_or(usize::MAX)
        };
        // Sort key for the ready set: (override position, Round Stable Sort key, node).
        let sort_key = |node: usize| {
            (
                priority_index(node),
                RoundSortKey::of(&features[node]),
                node,
            )
        };

        let mut in_degree: HashMap<usize, usize> = HashMap::new();
        let mut adj_list: HashMap<usize, HashSet<usize>> = HashMap::new();

        // Initialize in-degree and adjacency list
        for &node in graph.keys() {
            in_degree.insert(node, 0);
            adj_list.insert(node, HashSet::new());
        }

        // Build adjacency list and calculate in-degrees
        for (node, dependencies) in graph {
            for dep in dependencies {
                adj_list
                    .get_mut(dep)
                    .ok_or_else(|| FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: dependency '{}' not found in adjacency list",
                            node_label(features, *dep)
                        ),
                    })?
                    .insert(*node);
                *in_degree
                    .get_mut(node)
                    .ok_or_else(|| FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: node '{}' not found in in-degree map",
                            node_label(features, *node)
                        ),
                    })? += 1;
            }
        }

        // Min-heap (via Reverse) over the ready set, keyed by (priority, round-sort key).
        let mut ready: BinaryHeap<Reverse<(usize, RoundSortKey, usize)>> = BinaryHeap::new();
        for (&node, &degree) in &in_degree {
            if degree == 0 {
                ready.push(Reverse(sort_key(node)));
            }
        }

        let mut result = Vec::new();
        let mut processed = 0;

        while let Some(Reverse((_, _, current))) = ready.pop() {
            result.push(current);
            processed += 1;

            // Decrement dependents; newly-ready nodes enter the priority heap.
            let mut neighbors: Vec<usize> = adj_list[&current].iter().copied().collect();
            neighbors.sort_unstable(); // deterministic iteration (heap re-prioritizes)
            for neighbor in neighbors {
                let degree = in_degree.get_mut(&neighbor).ok_or_else(|| {
                    FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: neighbor '{}' not found in in-degree map",
                            node_label(features, neighbor)
                        ),
                    }
                })?;
                *degree -= 1;
                if *degree == 0 {
                    ready.push(Reverse(sort_key(neighbor)));
                }
            }
        }

        // Check for cycles
        if processed != graph.len() {
            let remaining: Vec<usize> = graph
                .keys()
                .copied()
                .filter(|k| !result.contains(k))
                .collect();

            let cycle_path = self.find_cycle_path(features, graph, &remaining)?;
            return Err(FeatureError::DependencyCycle { cycle_path });
        }

        debug!("Topological sort result: {:?}", result);
        Ok(result)
    }

    /// Compute parallel execution levels using Kahn's algorithm
    /// Returns levels where features in the same level can be executed concurrently
    fn compute_parallel_levels(
        &self,
        features: &[ResolvedFeature],
        graph: &HashMap<usize, HashSet<usize>>,
    ) -> std::result::Result<Vec<Vec<usize>>, FeatureError> {
        let mut in_degree: HashMap<usize, usize> = HashMap::new();
        let mut adj_list: HashMap<usize, HashSet<usize>> = HashMap::new();

        // Initialize in-degree and adjacency list
        for &node in graph.keys() {
            in_degree.insert(node, 0);
            adj_list.insert(node, HashSet::new());
        }

        // Build adjacency list and calculate in-degrees
        for (node, dependencies) in graph {
            for dep in dependencies {
                adj_list
                    .get_mut(dep)
                    .ok_or_else(|| FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: dependency '{}' not found in adjacency list",
                            node_label(features, *dep)
                        ),
                    })?
                    .insert(*node);
                *in_degree
                    .get_mut(node)
                    .ok_or_else(|| FeatureError::DependencyResolution {
                        message: format!(
                            "Internal error: node '{}' not found in in-degree map",
                            node_label(features, *node)
                        ),
                    })? += 1;
            }
        }

        let mut levels: Vec<Vec<usize>> = Vec::new();
        let mut processed = 0;

        while processed < graph.len() {
            // Find all nodes with zero in-degree (can be processed in parallel)
            let mut current_level: Vec<usize> = in_degree
                .iter()
                .filter(|&(_, &degree)| degree == 0)
                .map(|(&node, _)| node)
                .collect();

            if current_level.is_empty() {
                // No nodes with zero in-degree means there's a cycle
                let remaining: Vec<usize> = in_degree
                    .iter()
                    .filter(|&(_, &degree)| degree > 0)
                    .map(|(&node, _)| node)
                    .collect();

                let cycle_path = self.find_cycle_path(features, graph, &remaining)?;
                return Err(FeatureError::DependencyCycle { cycle_path });
            }

            // Deterministic ordering — the spec's Round Stable Sort (resource name, then
            // oldest tag first, then option set), not a raw string sort. See `RoundSortKey`.
            current_level.sort_by(|a, b| {
                RoundSortKey::of(&features[*a])
                    .cmp(&RoundSortKey::of(&features[*b]))
                    .then(a.cmp(b))
            });
            processed += current_level.len();

            // Process all nodes in the current level
            for node in &current_level {
                // Mark as processed (remove from in_degree)
                in_degree.remove(node);

                // Update in-degrees for dependent nodes
                let mut neighbors: Vec<usize> = adj_list[node].iter().copied().collect();
                neighbors.sort_unstable(); // deterministic tie-break of neighbor processing
                for neighbor in neighbors {
                    if let Some(degree) = in_degree.get_mut(&neighbor) {
                        *degree -= 1;
                    }
                }
            }

            levels.push(current_level);
        }

        debug!("Computed parallel levels: {:?}", levels);
        Ok(levels)
    }

    /// Find and format a cycle path for error reporting
    fn find_cycle_path(
        &self,
        features: &[ResolvedFeature],
        graph: &HashMap<usize, HashSet<usize>>,
        remaining_nodes: &[usize],
    ) -> std::result::Result<String, FeatureError> {
        // Simple cycle detection using DFS
        let mut visited = HashSet::new();
        let mut rec_stack = HashSet::new();
        let mut path = Vec::new();

        // Deterministic entry order — the error message must not depend on hash order.
        let mut roots = remaining_nodes.to_vec();
        roots.sort_unstable();

        for node in roots {
            if !visited.contains(&node) {
                if let Some(cycle) =
                    Self::dfs_find_cycle(node, graph, &mut visited, &mut rec_stack, &mut path)
                {
                    let labels: Vec<String> =
                        cycle.into_iter().map(|n| node_label(features, n)).collect();
                    return Ok(labels.join(" -> "));
                }
            }
        }

        Ok("Cycle detected but path could not be determined".to_string())
    }

    /// DFS helper for cycle detection
    fn dfs_find_cycle(
        node: usize,
        graph: &HashMap<usize, HashSet<usize>>,
        visited: &mut HashSet<usize>,
        rec_stack: &mut HashSet<usize>,
        path: &mut Vec<usize>,
    ) -> Option<Vec<usize>> {
        visited.insert(node);
        rec_stack.insert(node);
        path.push(node);

        if let Some(dependencies) = graph.get(&node) {
            let mut deps: Vec<usize> = dependencies.iter().copied().collect();
            deps.sort_unstable();
            for dep in deps {
                if !visited.contains(&dep) {
                    if let Some(cycle) = Self::dfs_find_cycle(dep, graph, visited, rec_stack, path)
                    {
                        return Some(cycle);
                    }
                } else if rec_stack.contains(&dep) {
                    // Found cycle, return path from dependency to current node
                    let cycle_start = path.iter().position(|x| *x == dep).unwrap_or(0);
                    let mut cycle_path = path[cycle_start..].to_vec();
                    cycle_path.push(dep); // Close the cycle
                    return Some(cycle_path);
                }
            }
        }

        path.pop();
        rec_stack.remove(&node);
        None
    }
}

/// Dependent node → the nodes it installs after.
type DependencyGraph = HashMap<usize, HashSet<usize>>;

/// `(dependent, dependency)` → the kind of that edge.
type EdgeKinds = HashMap<(usize, usize), DependencyKind>;

/// The kind of a dependency edge: hard (`dependsOn`) or soft (`installsAfter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DependencyKind {
    DependsOn,
    InstallsAfter,
}

impl DependencyKind {
    fn property(self) -> &'static str {
        match self {
            DependencyKind::DependsOn => "dependsOn",
            DependencyKind::InstallsAfter => "installsAfter",
        }
    }
}

/// How a diagnostic names a Feature: as it was referenced (`./b`,
/// `ghcr.io/devcontainers/features/git:1`), falling back to its canonical id.
fn feature_reference_label(feature: &ResolvedFeature) -> &str {
    if feature.source.is_empty() {
        &feature.id
    } else {
        &feature.source
    }
}

/// Every pair of `overrideFeatureInstallOrder` entries `X` before `Y` where some
/// instance of `X` depends, hard or soft, directly or transitively, on some
/// instance of `Y` — an order no plan can honour (#1028). One clause per pair, in
/// the order the pairs appear in the list; empty when the override is consistent.
/// `override_order` holds canonical ids of Features in `features`.
fn override_order_contradictions(
    features: &[ResolvedFeature],
    graph: &HashMap<usize, HashSet<usize>>,
    edge_kinds: &HashMap<(usize, usize), DependencyKind>,
    override_order: &[String],
) -> Vec<String> {
    let nodes_of = |id: &str| -> Vec<usize> {
        (0..features.len())
            .filter(|&node| features[node].id == id)
            .collect()
    };
    let label = |node: usize| feature_reference_label(&features[node]).to_string();

    let mut clauses = Vec::new();
    for (i, earlier) in override_order.iter().enumerate() {
        let sources = nodes_of(earlier);
        for later in override_order.iter().skip(i + 1) {
            if later == earlier {
                continue;
            }
            let targets: HashSet<usize> = nodes_of(later).into_iter().collect();
            let Some(path) = dependency_path(graph, &sources, &targets) else {
                continue;
            };
            let (Some(&first), Some(&last)) = (path.first(), path.last()) else {
                continue;
            };
            let edge = |from: usize, to: usize| {
                edge_kinds
                    .get(&(from, to))
                    .copied()
                    .unwrap_or(DependencyKind::InstallsAfter)
                    .property()
            };
            let how = if path.len() == 2 {
                edge(first, last).to_string()
            } else {
                path.windows(2)
                    .map(|w| format!("'{}' {} '{}'", label(w[0]), edge(w[0], w[1]), label(w[1])))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            clauses.push(format!(
                "overrideFeatureInstallOrder lists '{}' before '{}', but '{}' depends on '{}' ({how})",
                label(first),
                label(last),
                label(first),
                label(last),
            ));
        }
    }
    clauses
}

/// The shortest dependency path from any of `sources` to any of `targets`
/// (inclusive of both ends), following dependent → dependency edges; `None` when
/// none of `targets` is reachable. Deterministic: sources and neighbors are
/// visited in index order.
fn dependency_path(
    graph: &HashMap<usize, HashSet<usize>>,
    sources: &[usize],
    targets: &HashSet<usize>,
) -> Option<Vec<usize>> {
    let mut parent: HashMap<usize, Option<usize>> = HashMap::new();
    let mut queue = std::collections::VecDeque::new();
    for &source in sources {
        if parent.insert(source, None).is_none() {
            queue.push_back(source);
        }
    }
    while let Some(node) = queue.pop_front() {
        if targets.contains(&node) && !sources.contains(&node) {
            let mut path = vec![node];
            let mut cursor = node;
            while let Some(Some(prev)) = parent.get(&cursor) {
                path.push(*prev);
                cursor = *prev;
            }
            path.reverse();
            return Some(path);
        }
        let mut neighbors: Vec<usize> = graph
            .get(&node)
            .map(|deps| deps.iter().copied().collect())
            .unwrap_or_default();
        neighbors.sort_unstable();
        for next in neighbors {
            if let std::collections::hash_map::Entry::Vacant(slot) = parent.entry(next) {
                slot.insert(Some(node));
                queue.push_back(next);
            }
        }
    }
    None
}

/// How a graph node is named in a diagnostic. Falls back to the raw index only if the
/// node is out of range, which the resolver's own construction rules out.
fn node_label(features: &[ResolvedFeature], node: usize) -> String {
    features
        .get(node)
        .map(|f| f.install_key())
        .unwrap_or_else(|| format!("<node {}>", node))
}

/// The Feature entrypoints a single container's keep-alive script runs, in order.
///
/// The reference CLI does not chain them through a wrapper file: it writes each one as
/// its own line of the keep-alive script, between the `trap` and `exec "$@"`
/// (`singleContainer.ts` 0.93.0, `spawnDevContainer`, :384-390; the Compose override does
/// the same, `dockerCompose.ts` :558-562). See [`crate::keepalive`].
///
/// # Examples
///
/// ```
/// use deacon_core::features::EntrypointChain;
///
/// let none = EntrypointChain::default();
/// assert!(none.is_empty());
///
/// let chain = EntrypointChain::new(vec![
///     "/feature1/init.sh".to_string(),
///     "/feature2/init.sh".to_string(),
/// ]);
/// assert_eq!(chain.entrypoints(), ["/feature1/init.sh", "/feature2/init.sh"]);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EntrypointChain {
    entrypoints: Vec<String>,
}

impl EntrypointChain {
    /// A chain running `entrypoints`, in this order.
    pub fn new(entrypoints: Vec<String>) -> Self {
        Self { entrypoints }
    }

    /// The entrypoints, in execution order.
    pub fn entrypoints(&self) -> &[String] {
        &self.entrypoints
    }

    /// Whether there is no entrypoint to run.
    pub fn is_empty(&self) -> bool {
        self.entrypoints.is_empty()
    }
}

/// Build entrypoint chain from features and config.
///
/// Collects entrypoints from resolved features (in installation order) and an
/// optional config entrypoint. Feature entrypoints come first, config entrypoint
/// comes last; features without an entrypoint are skipped.
#[instrument(level = "debug", skip(features))]
pub fn build_entrypoint_chain(
    features: &[ResolvedFeature],
    config_entrypoint: Option<&str>,
) -> EntrypointChain {
    let mut entrypoints: Vec<String> = Vec::new();

    // Collect feature entrypoints in installation order, skipping None
    for feature in features {
        if let Some(ref ep) = feature.metadata.entrypoint {
            debug!(feature_id = %feature.id, entrypoint = %ep, "Feature has entrypoint");
            entrypoints.push(ep.clone());
        }
    }

    // Config entrypoint comes last
    if let Some(ep) = config_entrypoint {
        debug!(entrypoint = %ep, "Config has entrypoint");
        entrypoints.push(ep.to_string());
    }

    debug!(count = entrypoints.len(), "Collected entrypoints");
    EntrypointChain::new(entrypoints)
}

/// Configuration for feature merging behavior
#[derive(Debug, Clone)]
pub struct FeatureMergeConfig {
    /// Additional features from CLI (JSON string)
    pub additional_features: Option<String>,
    /// Whether CLI features take precedence over config features on conflicts
    pub prefer_cli_features: bool,
    /// Override for feature installation order
    pub feature_install_order: Option<String>,
    /// Drop `additional_features` entirely, resolving only the Features the
    /// configuration declared.
    ///
    /// This is a deacon extension with NO counterpart in the reference CLI, which
    /// honors `--additional-features` unconditionally. It was reached through the
    /// misnamed `--skip-feature-auto-mapping` until #498; the flag that reaches it now
    /// is `--ignore-additional-features`, which says what it does.
    pub ignore_additional_features: bool,
}

impl FeatureMergeConfig {
    /// Create a new feature merge configuration
    pub fn new(
        additional_features: Option<String>,
        prefer_cli_features: bool,
        feature_install_order: Option<String>,
        ignore_additional_features: bool,
    ) -> Self {
        Self {
            additional_features,
            prefer_cli_features,
            feature_install_order,
            ignore_additional_features,
        }
    }
}

/// Feature merger that combines config features with CLI features
#[derive(Debug)]
pub struct FeatureMerger;

impl FeatureMerger {
    /// Parse additional features JSON string into a features map
    #[instrument(level = "debug")]
    pub fn parse_additional_features(
        json_str: &str,
    ) -> std::result::Result<serde_json::Value, FeatureError> {
        debug!("Parsing additional features JSON: {}", json_str);

        // Parse the JSON string
        let parsed: serde_json::Value =
            serde_json::from_str(json_str).map_err(|e| FeatureError::Parsing {
                message: format!("Failed to parse additional features JSON: {}", e),
            })?;

        // Validate it's an object (map)
        if !parsed.is_object() {
            return Err(FeatureError::Validation {
                message: "Additional features must be a JSON object (map of id -> value/options)"
                    .to_string(),
            });
        }

        // Validate all keys are strings and values are valid feature values
        if let serde_json::Value::Object(map) = &parsed {
            for (key, value) in map {
                if key.is_empty() {
                    return Err(FeatureError::Validation {
                        message: "Feature ID cannot be empty".to_string(),
                    });
                }

                // Validate value is a valid feature value (bool, string, or object)
                match value {
                    serde_json::Value::Bool(_)
                    | serde_json::Value::String(_)
                    | serde_json::Value::Object(_) => {}
                    _ => {
                        return Err(FeatureError::Validation {
                            message: format!(
                                "Feature '{}' has invalid value type. Must be boolean, string, or object",
                                key
                            ),
                        });
                    }
                }
            }
        }

        debug!(
            "Successfully parsed {} additional features",
            parsed.as_object().map(|o| o.len()).unwrap_or(0)
        );
        Ok(parsed)
    }

    /// Parse feature install order string into a list of feature IDs
    #[instrument(level = "debug")]
    pub fn parse_feature_install_order(
        order_str: &str,
    ) -> std::result::Result<Vec<String>, FeatureError> {
        debug!("Parsing feature install order: {}", order_str);

        let ids: Vec<String> = order_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if ids.is_empty() {
            return Err(FeatureError::Validation {
                message: "Feature install order cannot be empty".to_string(),
            });
        }

        // Check for duplicates
        let mut seen = HashSet::new();
        for id in &ids {
            if !seen.insert(id.clone()) {
                return Err(FeatureError::Validation {
                    message: format!("Duplicate feature ID '{}' in install order", id),
                });
            }
        }

        debug!("Parsed {} feature IDs in install order", ids.len());
        Ok(ids)
    }

    /// Merge config features with additional CLI features
    ///
    /// When `ignore_additional_features` is true in `merge_config`, additional CLI
    /// features are NOT added to the config features. Only features explicitly declared
    /// in devcontainer.json are used.
    #[instrument(level = "debug")]
    pub fn merge_features(
        config_features: &serde_json::Value,
        merge_config: &FeatureMergeConfig,
    ) -> std::result::Result<serde_json::Value, FeatureError> {
        debug!("Merging features with CLI configuration");

        // Start with config features
        let mut merged = config_features.clone();

        // Drop the CLI overlay entirely when the caller asked us to.
        if merge_config.ignore_additional_features {
            debug!(
                "ignore_additional_features enabled: only using explicitly declared config features"
            );
            return Ok(merged);
        }

        // Parse and merge additional features if provided
        if let Some(ref additional_json) = merge_config.additional_features {
            let additional_features = Self::parse_additional_features(additional_json)?;

            if let (
                serde_json::Value::Object(merged_map),
                serde_json::Value::Object(additional_map),
            ) = (&mut merged, &additional_features)
            {
                for (key, value) in additional_map {
                    if merged_map.contains_key(key) {
                        // Handle conflict based on precedence preference
                        if merge_config.prefer_cli_features {
                            debug!("CLI feature '{}' overriding config feature", key);
                            merged_map.insert(key.clone(), value.clone());
                        } else {
                            debug!("Config feature '{}' takes precedence over CLI feature", key);
                            // Keep existing config value, don't override
                        }
                    } else {
                        // No conflict, add CLI feature
                        debug!("Adding CLI feature '{}'", key);
                        merged_map.insert(key.clone(), value.clone());
                    }
                }
            }
        }

        debug!("Feature merging completed");
        Ok(merged)
    }

    /// Get the effective feature install order combining config and CLI overrides
    #[instrument(level = "debug")]
    pub fn get_effective_install_order(
        config_order: Option<&Vec<String>>,
        merge_config: &FeatureMergeConfig,
    ) -> std::result::Result<Option<Vec<String>>, FeatureError> {
        debug!("Determining effective feature install order");

        // CLI override takes precedence if provided
        if let Some(ref cli_order_str) = merge_config.feature_install_order {
            let cli_order = Self::parse_feature_install_order(cli_order_str)?;
            debug!("Using CLI feature install order: {:?}", cli_order);
            return Ok(Some(cli_order));
        }

        // Otherwise use config order if available
        if let Some(config_order) = config_order {
            debug!("Using config feature install order: {:?}", config_order);
            return Ok(Some(config_order.clone()));
        }

        debug!("No feature install order override specified");
        Ok(None)
    }
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    #[test]
    fn test_parse_additional_features_valid() {
        let json = r#"{"git": true, "node": "18", "docker": {"version": "latest"}}"#;
        let result = FeatureMerger::parse_additional_features(json).unwrap();

        assert!(result.is_object());
        let obj = result.as_object().unwrap();
        assert_eq!(obj.len(), 3);
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
        assert_eq!(obj["node"], serde_json::Value::String("18".to_string()));
        assert!(obj["docker"].is_object());
    }

    #[test]
    fn test_parse_additional_features_invalid_json() {
        let json = r#"{"git": true, "node": 18,}"#; // trailing comma
        let result = FeatureMerger::parse_additional_features(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_additional_features_not_object() {
        let json = r#"["git", "node"]"#;
        let result = FeatureMerger::parse_additional_features(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_additional_features_invalid_value_type() {
        let json = r#"{"git": true, "node": 123}"#; // number not allowed
        let result = FeatureMerger::parse_additional_features(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_feature_install_order_valid() {
        let order_str = "git,node,docker";
        let result = FeatureMerger::parse_feature_install_order(order_str).unwrap();
        assert_eq!(result, vec!["git", "node", "docker"]);
    }

    #[test]
    fn test_parse_feature_install_order_with_spaces() {
        let order_str = " git , node , docker ";
        let result = FeatureMerger::parse_feature_install_order(order_str).unwrap();
        assert_eq!(result, vec!["git", "node", "docker"]);
    }

    #[test]
    fn test_parse_feature_install_order_duplicates() {
        let order_str = "git,node,git";
        let result = FeatureMerger::parse_feature_install_order(order_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_feature_install_order_empty() {
        let order_str = "";
        let result = FeatureMerger::parse_feature_install_order(order_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_merge_features_no_conflicts() {
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"docker": true, "python": "3.9"}"#.to_string()),
            false,
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 4);
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
        assert_eq!(obj["docker"], serde_json::Value::Bool(true));
        assert_eq!(obj["python"], serde_json::Value::String("3.9".to_string()));
    }

    #[test]
    fn test_merge_features_config_precedence() {
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": false, "node": "18"}"#.to_string()),
            false, // config wins
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 2);
        assert_eq!(obj["git"], serde_json::Value::Bool(true)); // config wins
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string())); // config wins
    }

    #[test]
    fn test_merge_features_cli_precedence() {
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": false, "node": "18"}"#.to_string()),
            true, // CLI wins
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 2);
        assert_eq!(obj["git"], serde_json::Value::Bool(false)); // CLI wins
        assert_eq!(obj["node"], serde_json::Value::String("18".to_string())); // CLI wins
    }

    #[test]
    fn test_get_effective_install_order_cli_override() {
        let config_order = Some(vec!["git".to_string(), "node".to_string()]);
        let merge_config =
            FeatureMergeConfig::new(None, false, Some("docker,git,node".to_string()), false);

        let result =
            FeatureMerger::get_effective_install_order(config_order.as_ref(), &merge_config)
                .unwrap();
        assert_eq!(
            result,
            Some(vec![
                "docker".to_string(),
                "git".to_string(),
                "node".to_string()
            ])
        );
    }

    #[test]
    fn test_get_effective_install_order_config_fallback() {
        let config_order = Some(vec!["git".to_string(), "node".to_string()]);
        let merge_config = FeatureMergeConfig::new(None, false, None, false);

        let result =
            FeatureMerger::get_effective_install_order(config_order.as_ref(), &merge_config)
                .unwrap();
        assert_eq!(result, Some(vec!["git".to_string(), "node".to_string()]));
    }

    #[test]
    fn test_get_effective_install_order_none() {
        let config_order: Option<Vec<String>> = None;
        let merge_config = FeatureMergeConfig::new(None, false, None, false);

        let result =
            FeatureMerger::get_effective_install_order(config_order.as_ref(), &merge_config)
                .unwrap();
        assert_eq!(result, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A test-owned TempDir, not NamedTempFile::new(): `.tmpXXXXXX` names in the
    /// shared %TEMP% root can collide with a sibling test's delete-pending file
    /// on Windows, which surfaces as PermissionDenied (os error 5) that the
    /// tempfile crate does not retry (#540).
    fn write_feature_metadata(contents: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-feature.json");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn test_option_value_conversions() {
        let bool_val = OptionValue::Boolean(true);
        assert_eq!(bool_val.as_bool(), Some(true));
        assert_eq!(bool_val.as_str(), None);

        let string_val = OptionValue::String("test".to_string());
        assert_eq!(string_val.as_bool(), None);
        assert_eq!(string_val.as_str(), Some("test"));
    }

    #[test]
    fn test_parse_feature_metadata_preserves_customizations() {
        let (_dir, path) = write_feature_metadata(
            r#"{
                "id": "feature-with-customizations",
                "version": "1.0.0",
                "name": "Feature With Customizations",
                "customizations": {
                    "vscode": {
                        "extensions": ["ms-vscode.cpptools"]
                    }
                }
            }"#,
        );

        let metadata = parse_feature_metadata(&path).unwrap();

        assert_eq!(
            metadata
                .customizations
                .as_ref()
                .and_then(|value| value.pointer("/vscode/extensions/0")),
            Some(&serde_json::Value::String("ms-vscode.cpptools".to_string()))
        );
    }

    /// #487: the v1-era top-level `extensions` / `settings` on a Feature must
    /// land in `customizations.vscode`, matching the reference CLI — deacon
    /// models neither key, so before this they were dropped outright.
    #[test]
    fn test_parse_feature_metadata_migrates_legacy_vscode_properties() {
        let (_dir, path) = write_feature_metadata(
            r#"{
                "id": "localFeatureB",
                "version": "1.0.0",
                "extensions": ["ms-dotnettools.csharp"],
                "settings": { "files.watcherExclude": { "**/test/**": true } }
            }"#,
        );

        let metadata = parse_feature_metadata(&path).unwrap();
        let customizations = metadata.customizations.expect("migrated customizations");
        assert_eq!(
            customizations.pointer("/vscode/extensions"),
            Some(&serde_json::json!(["ms-dotnettools.csharp"]))
        );
        assert_eq!(
            customizations.pointer("/vscode/settings"),
            Some(&serde_json::json!({ "files.watcherExclude": { "**/test/**": true } }))
        );
    }

    /// The merge rules mirror the reference exactly: legacy `extensions` are
    /// APPENDED after already-authored ones, and legacy `settings` are merged
    /// UNDER them (the authored `customizations.vscode.settings` key wins).
    #[test]
    fn test_legacy_vscode_properties_merge_with_authored_customizations() {
        let (_dir, path) = write_feature_metadata(
            r#"{
                "id": "both",
                "extensions": ["legacy.ext"],
                "settings": { "shared": "legacy", "only.legacy": 1 },
                "customizations": {
                    "vscode": {
                        "extensions": ["authored.ext"],
                        "settings": { "shared": "authored" }
                    },
                    "codespaces": { "kept": true }
                }
            }"#,
        );

        let metadata = parse_feature_metadata(&path).unwrap();
        let customizations = metadata.customizations.expect("customizations");
        assert_eq!(
            customizations.pointer("/vscode/extensions"),
            Some(&serde_json::json!(["authored.ext", "legacy.ext"])),
            "authored extensions come first, legacy are appended"
        );
        assert_eq!(
            customizations.pointer("/vscode/settings"),
            Some(&serde_json::json!({ "shared": "authored", "only.legacy": 1 })),
            "authored settings win on conflict; legacy-only keys survive"
        );
        assert_eq!(
            customizations.pointer("/codespaces/kept"),
            Some(&serde_json::Value::Bool(true)),
            "unrelated product customizations are untouched"
        );
    }

    /// A Feature that authors NEITHER legacy key must not grow an empty
    /// `customizations` block — the migration is a rewrite, not an injection.
    #[test]
    fn test_no_legacy_properties_leaves_customizations_absent() {
        let (_dir, path) = write_feature_metadata(r#"{ "id": "plain", "version": "1.0.0" }"#);
        let metadata = parse_feature_metadata(&path).unwrap();
        assert!(metadata.customizations.is_none());
    }

    /// #488: `devcontainer-features-distribution.md` §Locally Referenced
    /// Features — the containment root is `<workspace>/.devcontainer`, anchored
    /// on the WORKSPACE, while the path itself resolves against the config's own
    /// directory. Both fixture shapes the reference CLI ships must pass.
    #[test]
    fn test_resolve_local_feature_dir_accepts_contained_paths() {
        let ws = tempfile::tempdir().unwrap();
        let feature = ws.path().join(".devcontainer/localFeatureA");
        std::fs::create_dir_all(&feature).unwrap();

        // Config at `.devcontainer/devcontainer.json` naming `./localFeatureA`.
        let from_devcontainer = resolve_local_feature_dir(
            "./localFeatureA",
            &ws.path().join(".devcontainer"),
            ws.path(),
        )
        .expect("config inside .devcontainer resolves");
        // Config at `.devcontainer.json` (workspace root) naming the same dir.
        let from_root =
            resolve_local_feature_dir("./.devcontainer/localFeatureA", ws.path(), ws.path())
                .expect("config at the workspace root resolves");
        assert_eq!(from_devcontainer, from_root);
    }

    #[test]
    fn test_resolve_local_feature_dir_rejects_paths_outside_devcontainer() {
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join(".devcontainer")).unwrap();
        let outside = ws.path().join("local-features/localFeatureA");
        std::fs::create_dir_all(&outside).unwrap();

        let err = resolve_local_feature_dir("./local-features/localFeatureA", ws.path(), ws.path())
            .expect_err("a Feature outside .devcontainer/ must be rejected");
        assert!(
            err.to_string()
                .contains("must be a child of the .devcontainer/ folder"),
            "unexpected error: {err}"
        );
    }

    /// A workspace with no `.devcontainer` FOLDER at all (config is
    /// `.devcontainer.json` at the root) contains no legal local Feature —
    /// this is the exact upstream `invalid-configs` fixture behind #488.
    #[test]
    fn test_resolve_local_feature_dir_rejects_when_no_devcontainer_folder_exists() {
        let ws = tempfile::tempdir().unwrap();
        let feature = ws.path().join("local-features/localFeatureA");
        std::fs::create_dir_all(&feature).unwrap();

        let err = resolve_local_feature_dir("./local-features/localFeatureA", ws.path(), ws.path())
            .expect_err("no .devcontainer/ folder means nothing is contained");
        assert!(
            err.to_string()
                .contains("must be a child of the .devcontainer/ folder"),
            "unexpected error: {err}"
        );
    }

    /// #495: `devcontainer-features-distribution.md` §Locally Referenced
    /// Features — "A local Feature may **not** be referenced by absolute path."
    /// The reference CLI's check is unconditional and fires BEFORE it computes
    /// the containment root, so a path squarely inside `.devcontainer/` — which
    /// passes #488's containment rule — is still rejected.
    #[test]
    fn test_resolve_local_feature_dir_rejects_absolute_path_inside_devcontainer() {
        let ws = tempfile::tempdir().unwrap();
        let feature = ws.path().join(".devcontainer/localFeatureA");
        std::fs::create_dir_all(&feature).unwrap();

        let err = resolve_local_feature_dir(
            &feature.display().to_string(),
            &ws.path().join(".devcontainer"),
            ws.path(),
        )
        .expect_err("an absolute local-Feature path must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("Absolute path to a local Feature is not allowed"),
            "unexpected error: {message}"
        );
        // The migration must be copy-pasteable, not merely described.
        assert!(
            message.contains("Use './localFeatureA' instead"),
            "error must name the relative spelling: {message}"
        );
    }

    /// The rejection precedes resolution, so a nonexistent absolute path
    /// reports the spelling mistake rather than "is not accessible".
    #[test]
    fn test_resolve_local_feature_dir_rejects_absolute_path_before_touching_disk() {
        let ws = tempfile::tempdir().unwrap();
        let err = resolve_local_feature_dir("/nope/does-not-exist", ws.path(), ws.path())
            .expect_err("absolute is rejected regardless of what it points at");
        assert!(
            err.to_string()
                .contains("Absolute path to a local Feature is not allowed"),
            "unexpected error: {err}"
        );
    }

    /// Every absolute spelling Node's `path.isAbsolute` recognizes is rejected on
    /// every platform, and nothing that merely LOOKS path-like is.
    #[test]
    fn test_absolute_feature_reference_detection() {
        for absolute in [
            "/abs/localFeatureA",
            "\\abs\\localFeatureA",
            "C:\\features\\localFeatureA",
            "c:/features/localFeatureA",
        ] {
            assert!(
                reject_absolute_feature_reference(absolute).is_err(),
                "{absolute} must be rejected as absolute"
            );
        }
        for relative in [
            "./localFeatureA",
            "../shared/localFeatureA",
            "ghcr.io/devcontainers/features/common-utils:2",
            // A registry host with a port is not a drive prefix, and neither is
            // the canonical local id deacon assigns after resolution.
            "localhost:5000/ns/feat",
            "local:/abs/localFeatureA",
        ] {
            assert!(
                reject_absolute_feature_reference(relative).is_ok(),
                "{relative} must not be treated as an absolute path"
            );
        }
    }

    #[test]
    fn test_option_value_all_types() {
        // Test Boolean
        let bool_val = OptionValue::Boolean(true);
        assert_eq!(bool_val.as_bool(), Some(true));
        assert_eq!(bool_val.as_str(), None);
        assert!(!bool_val.is_null());

        // Test String
        let string_val = OptionValue::String("test".to_string());
        assert_eq!(string_val.as_bool(), None);
        assert_eq!(string_val.as_str(), Some("test"));
        assert!(!string_val.is_null());

        // Test Number
        let number_val = OptionValue::Number(serde_json::Number::from(42));
        assert_eq!(number_val.as_bool(), None);
        assert_eq!(number_val.as_str(), None);
        assert!(number_val.as_number().is_some());
        assert_eq!(number_val.as_number().unwrap().as_i64(), Some(42));
        assert!(!number_val.is_null());

        // Test Array
        let array_val = OptionValue::Array(vec![serde_json::Value::String("item".to_string())]);
        assert_eq!(array_val.as_bool(), None);
        assert!(array_val.as_array().is_some());
        assert_eq!(array_val.as_array().unwrap().len(), 1);
        assert!(!array_val.is_null());

        // Test Object
        let mut obj = serde_json::Map::new();
        obj.insert(
            "key".to_string(),
            serde_json::Value::String("value".to_string()),
        );
        let object_val = OptionValue::Object(obj.clone());
        assert_eq!(object_val.as_bool(), None);
        assert!(object_val.as_object().is_some());
        assert_eq!(object_val.as_object().unwrap().len(), 1);
        assert!(!object_val.is_null());

        // Test Null
        let null_val = OptionValue::Null;
        assert_eq!(null_val.as_bool(), None);
        assert_eq!(null_val.as_str(), None);
        assert!(null_val.is_null());
    }

    #[test]
    fn test_option_value_display() {
        assert_eq!(OptionValue::Boolean(true).to_string(), "true");
        assert_eq!(
            OptionValue::String("hello".to_string()).to_string(),
            "hello"
        );
        assert_eq!(
            OptionValue::Number(serde_json::Number::from(42)).to_string(),
            "42"
        );
        assert_eq!(
            OptionValue::Array(vec![serde_json::Value::String("item".to_string())]).to_string(),
            "[\"item\"]"
        );
        let mut obj = serde_json::Map::new();
        obj.insert(
            "key".to_string(),
            serde_json::Value::String("value".to_string()),
        );
        assert_eq!(OptionValue::Object(obj).to_string(), "{\"key\":\"value\"}");
        assert_eq!(OptionValue::Null.to_string(), "null");
    }

    #[test]
    fn test_option_value_json_roundtrip() {
        // Test that all OptionValue variants can be serialized and deserialized
        let test_values = vec![
            OptionValue::Boolean(true),
            OptionValue::String("test".to_string()),
            OptionValue::Number(serde_json::Number::from(42)),
            OptionValue::Array(vec![
                serde_json::Value::String("item1".to_string()),
                serde_json::Value::Number(serde_json::Number::from(123)),
            ]),
            {
                let mut obj = serde_json::Map::new();
                obj.insert("nested".to_string(), serde_json::Value::Bool(true));
                OptionValue::Object(obj)
            },
            OptionValue::Null,
        ];

        for original in test_values {
            let json = serde_json::to_string(&original).expect("Failed to serialize");
            let deserialized: OptionValue =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(original, deserialized);
        }
    }

    #[test]
    fn test_option_value_from_json_value() {
        // Test converting serde_json::Value to OptionValue for all types
        let test_cases = vec![
            (serde_json::Value::Bool(true), OptionValue::Boolean(true)),
            (
                serde_json::Value::String("test".to_string()),
                OptionValue::String("test".to_string()),
            ),
            (
                serde_json::Value::Number(serde_json::Number::from(42)),
                OptionValue::Number(serde_json::Number::from(42)),
            ),
            (
                serde_json::Value::Array(vec![serde_json::Value::String("item".to_string())]),
                OptionValue::Array(vec![serde_json::Value::String("item".to_string())]),
            ),
            (
                {
                    let mut obj = serde_json::Map::new();
                    obj.insert(
                        "key".to_string(),
                        serde_json::Value::String("value".to_string()),
                    );
                    serde_json::Value::Object(obj.clone())
                },
                {
                    let mut obj = serde_json::Map::new();
                    obj.insert(
                        "key".to_string(),
                        serde_json::Value::String("value".to_string()),
                    );
                    OptionValue::Object(obj)
                },
            ),
            (serde_json::Value::Null, OptionValue::Null),
        ];

        for (json_val, expected_option_val) in test_cases {
            let option_val = match json_val {
                serde_json::Value::Bool(b) => OptionValue::Boolean(b),
                serde_json::Value::String(s) => OptionValue::String(s),
                serde_json::Value::Number(n) => OptionValue::Number(n),
                serde_json::Value::Array(a) => OptionValue::Array(a),
                serde_json::Value::Object(o) => OptionValue::Object(o),
                serde_json::Value::Null => OptionValue::Null,
            };
            assert_eq!(option_val, expected_option_val);
        }
    }

    #[test]
    fn test_feature_option_default_values() {
        let bool_option = FeatureOption::Boolean {
            default: Some(true),
            description: None,
        };
        assert_eq!(
            bool_option.default_value(),
            Some(OptionValue::Boolean(true))
        );

        let string_option = FeatureOption::String {
            default: Some("default_value".to_string()),
            description: None,
            r#enum: None,
            proposals: None,
        };
        assert_eq!(
            string_option.default_value(),
            Some(OptionValue::String("default_value".to_string()))
        );
    }

    #[test]
    fn test_feature_option_validation() {
        let bool_option = FeatureOption::Boolean {
            default: Some(true),
            description: None,
        };
        assert!(
            bool_option
                .validate_value(&OptionValue::Boolean(false))
                .is_ok()
        );
        assert!(
            bool_option
                .validate_value(&OptionValue::String("test".to_string()))
                .is_err()
        );

        let enum_option = FeatureOption::String {
            default: None,
            description: None,
            r#enum: Some(vec!["value1".to_string(), "value2".to_string()]),
            proposals: None,
        };
        assert!(
            enum_option
                .validate_value(&OptionValue::String("value1".to_string()))
                .is_ok()
        );
        assert!(
            enum_option
                .validate_value(&OptionValue::String("invalid".to_string()))
                .is_err()
        );
    }

    /// #1100: with several invalid defaults, `validate` reports the FIRST in the
    /// order `devcontainer-feature.json` declares them, on every run. The options
    /// are held in declaration order, so the report no longer depends on a
    /// `HashMap`'s per-process iteration order. Eight invalid options in a
    /// non-alphabetical order make a chance pass of an unordered map 1/8.
    #[test]
    fn validate_reports_first_invalid_default_in_declaration_order() {
        let names = [
            "zulu", "alpha", "mike", "bravo", "yankee", "charlie", "xray", "delta",
        ];
        let options: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .map(|name| {
                (
                    name.to_string(),
                    serde_json::json!({"type": "string", "enum": ["ok"], "default": "bad"}),
                )
            })
            .collect();
        let metadata: FeatureMetadata = serde_json::from_value(serde_json::json!({
            "id": "ordered",
            "options": options,
        }))
        .expect("metadata parses");

        assert_eq!(
            metadata
                .options
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            names,
            "options must keep declaration order"
        );
        let err = metadata
            .validate()
            .expect_err("every default is outside its enum");
        assert!(
            err.to_string()
                .contains("Default value for option 'zulu' is invalid"),
            "expected the first declared option to be reported, got: {err}"
        );
    }

    /// #1026: only the two types the spec defines are accepted, and each must be
    /// the option's own. A number, array, object or null used to pass for any
    /// option; it now names what it found.
    #[test]
    fn validate_value_rejects_every_type_but_the_declared_one() {
        let bool_option = FeatureOption::Boolean {
            default: Some(true),
            description: None,
        };
        let string_option = FeatureOption::String {
            default: None,
            description: None,
            r#enum: None,
            proposals: None,
        };
        let cases = [
            (
                &bool_option,
                OptionValue::String("yes".into()),
                "expected a boolean, found the string \"yes\"",
            ),
            (
                &bool_option,
                OptionValue::Number(42.into()),
                "expected a boolean, found the number 42",
            ),
            (
                &string_option,
                OptionValue::Boolean(true),
                "expected a string, found the boolean true",
            ),
            (
                &string_option,
                OptionValue::Number(3.into()),
                "expected a string, found the number 3",
            ),
            (
                &string_option,
                OptionValue::Array(vec![]),
                "expected a string, found an array",
            ),
            (
                &string_option,
                OptionValue::Object(serde_json::Map::new()),
                "expected a string, found an object",
            ),
            (
                &bool_option,
                OptionValue::Null,
                "expected a boolean, found null",
            ),
        ];
        for (option, value, expected) in cases {
            assert_eq!(option.validate_value(&value).unwrap_err(), expected);
        }
    }

    /// #1026: an `enum` is strict, `proposals` are not.
    #[test]
    fn validate_value_enforces_enum_but_not_proposals() {
        let with_enum = FeatureOption::String {
            default: None,
            description: None,
            r#enum: Some(vec!["stable".into(), "beta".into()]),
            proposals: None,
        };
        assert_eq!(
            with_enum
                .validate_value(&OptionValue::String("nightly".into()))
                .unwrap_err(),
            "\"nightly\" is not one of \"stable\", \"beta\""
        );
        assert!(
            with_enum
                .validate_value(&OptionValue::String("beta".into()))
                .is_ok()
        );
        let with_proposals = FeatureOption::String {
            default: None,
            description: None,
            r#enum: None,
            proposals: Some(vec!["latest".into()]),
        };
        assert!(
            with_proposals
                .validate_value(&OptionValue::String("3.12-free-form".into()))
                .is_ok()
        );
    }

    #[test]
    fn test_parse_minimal_feature_metadata() {
        let minimal_feature = r#"
        {
            "id": "test-feature"
        }
        "#;

        let (_dir, path) = write_feature_metadata(minimal_feature);

        let metadata = parse_feature_metadata(&path).unwrap();
        assert_eq!(metadata.id, "test-feature");
        assert_eq!(metadata.name, None);
        assert_eq!(metadata.options.len(), 0);
        assert!(!metadata.has_lifecycle_commands());
    }

    #[test]
    fn test_parse_feature_with_options() {
        let feature_with_options = r#"
        {
            "id": "test-feature",
            "name": "Test Feature",
            "description": "A test feature",
            "options": {
                "enableFeature": {
                    "type": "boolean",
                    "default": true,
                    "description": "Enable the feature"
                },
                "version": {
                    "type": "string",
                    "enum": ["latest", "stable"],
                    "default": "stable",
                    "description": "Version to install"
                }
            },
            "onCreateCommand": "echo 'Feature installed'"
        }
        "#;

        let (_dir, path) = write_feature_metadata(feature_with_options);

        let metadata = parse_feature_metadata(&path).unwrap();
        assert_eq!(metadata.id, "test-feature");
        assert_eq!(metadata.name, Some("Test Feature".to_string()));
        assert_eq!(metadata.options.len(), 2);
        assert!(metadata.has_lifecycle_commands());

        // Check boolean option
        let enable_option = metadata.options.get("enableFeature").unwrap();
        match enable_option {
            FeatureOption::Boolean { default, .. } => {
                assert_eq!(*default, Some(true));
            }
            _ => panic!("Expected boolean option"),
        }

        // Check string option with enum
        let version_option = metadata.options.get("version").unwrap();
        match version_option {
            FeatureOption::String {
                default, r#enum, ..
            } => {
                assert_eq!(*default, Some("stable".to_string()));
                assert_eq!(r#enum.as_ref().unwrap(), &vec!["latest", "stable"]);
            }
            _ => panic!("Expected string option"),
        }
    }

    #[test]
    fn test_parse_feature_mount_objects() {
        let feature_with_mounts = r#"
        {
            "id": "mounty",
            "mounts": [
                {
                    "source": "dind-var-lib-docker-${devcontainerId}",
                    "target": "/var/lib/docker",
                    "type": "volume",
                    "consistency": "cached"
                },
                "source=custom,target=/data,type=volume"
            ]
        }
        "#;

        let (_dir, path) = write_feature_metadata(feature_with_mounts);

        let metadata = parse_feature_metadata(&path).unwrap();
        assert_eq!(metadata.id, "mounty");
        assert_eq!(metadata.mounts.len(), 2);
        assert_eq!(
            metadata.mounts[0]["source"],
            "dind-var-lib-docker-${devcontainerId}"
        );
        assert_eq!(metadata.mounts[0]["target"], "/var/lib/docker");
        assert_eq!(metadata.mounts[0]["type"], "volume");
        assert_eq!(metadata.mounts[0]["consistency"], "cached");
        assert_eq!(metadata.mounts[1], "source=custom,target=/data,type=volume");
    }

    #[test]
    fn test_parse_invalid_feature_schema() {
        let invalid_feature = r#"
        {
            "id": "",
            "options": {
                "badOption": {
                    "type": "string",
                    "enum": ["value1", "value2"],
                    "default": "invalid_default"
                }
            }
        }
        "#;

        let (_dir, path) = write_feature_metadata(invalid_feature);

        let result = parse_feature_metadata(&path);
        assert!(result.is_ok()); // Parsing should succeed

        let metadata = result.unwrap();
        let validation_result = metadata.validate();
        assert!(validation_result.is_err());

        if let Err(FeatureError::Validation { message }) = validation_result {
            assert!(message.contains("Feature id is required"));
        } else {
            panic!("Expected validation error for empty id");
        }
    }

    #[test]
    fn test_parse_nonexistent_file() {
        let result = parse_feature_metadata(Path::new("/nonexistent/path/feature.json"));
        assert!(result.is_err());

        if let Err(crate::errors::DeaconError::Feature(FeatureError::NotFound { .. })) = result {
            // Expected
        } else {
            panic!("Expected NotFound error");
        }
    }

    #[test]
    fn test_parse_invalid_json() {
        let invalid_json = r#"
        {
            "id": "test-feature",
            "invalid": json
        }
        "#;

        let (_dir, path) = write_feature_metadata(invalid_json);

        let result = parse_feature_metadata(&path);
        assert!(result.is_err());

        if let Err(crate::errors::DeaconError::Feature(FeatureError::Parsing { .. })) = result {
            // Expected
        } else {
            panic!("Expected parsing error for invalid JSON");
        }
    }

    #[test]
    fn test_dependency_resolver_linear_dependencies() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec!["feature-a".to_string()], HashMap::new()),
            create_test_feature("feature-c", vec!["feature-b".to_string()], HashMap::new()),
        ];

        let resolver = FeatureDependencyResolver::new(None);
        let plan = resolver.resolve(&features).unwrap();

        assert_eq!(
            plan.feature_ids(),
            vec!["feature-a", "feature-b", "feature-c"]
        );
    }

    #[test]
    fn test_dependency_resolver_branching_graph() {
        let mut depends_on = HashMap::new();
        depends_on.insert("feature-a".to_string(), serde_json::Value::Bool(true));

        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec!["feature-a".to_string()], HashMap::new()),
            create_test_feature("feature-c", vec!["feature-a".to_string()], HashMap::new()),
            create_test_feature("feature-d", vec!["feature-b".to_string()], depends_on),
        ];

        let resolver = FeatureDependencyResolver::new(None);
        let plan = resolver.resolve(&features).unwrap();

        let ids = plan.feature_ids();

        // feature-a should come first
        assert_eq!(ids[0], "feature-a");

        // feature-b and feature-c should come before feature-d
        let b_index = ids.iter().position(|x| x == "feature-b").unwrap();
        let c_index = ids.iter().position(|x| x == "feature-c").unwrap();
        let d_index = ids.iter().position(|x| x == "feature-d").unwrap();

        assert!(b_index < d_index);
        assert!(c_index < d_index);
    }

    #[test]
    fn test_dependency_resolver_cycle_detection() {
        let mut depends_on_b = HashMap::new();
        depends_on_b.insert("feature-c".to_string(), serde_json::Value::Bool(true));

        let mut depends_on_c = HashMap::new();
        depends_on_c.insert("feature-a".to_string(), serde_json::Value::Bool(true));

        let features = vec![
            create_test_feature("feature-a", vec!["feature-b".to_string()], HashMap::new()),
            create_test_feature("feature-b", vec![], depends_on_b),
            create_test_feature("feature-c", vec![], depends_on_c),
        ];

        let resolver = FeatureDependencyResolver::new(None);
        let result = resolver.resolve(&features);

        assert!(result.is_err());
        if let Err(FeatureError::DependencyCycle { cycle_path }) = result {
            // Should contain the cycle
            assert!(cycle_path.contains("feature-a"));
            assert!(cycle_path.contains("feature-b"));
            assert!(cycle_path.contains("feature-c"));
        } else {
            panic!("Expected dependency cycle error");
        }
    }

    #[test]
    fn test_dependency_cycle_error_format_spec_compliance() {
        // Test: Verify cycle detection error message format per SPEC.md §9
        // SPEC.md §9 requirement: "Circular dependencies detected => error with details"
        // This test validates the error includes all required information and locks the format

        let mut depends_on_b = HashMap::new();
        depends_on_b.insert("feature-c".to_string(), serde_json::Value::Bool(true));

        let mut depends_on_c = HashMap::new();
        depends_on_c.insert("feature-a".to_string(), serde_json::Value::Bool(true));

        let features = vec![
            create_test_feature("feature-a", vec!["feature-b".to_string()], HashMap::new()),
            create_test_feature("feature-b", vec![], depends_on_b),
            create_test_feature("feature-c", vec![], depends_on_c),
        ];

        let resolver = FeatureDependencyResolver::new(None);
        let result = resolver.resolve(&features);

        // Verify error is returned
        assert!(
            result.is_err(),
            "Circular dependency should produce an error per SPEC.md §9"
        );

        let err = result.unwrap_err();

        // Test the error structure
        match &err {
            FeatureError::DependencyCycle { cycle_path } => {
                // SPEC.md §9: "error with details" - verify all involved features are present
                assert!(
                    cycle_path.contains("feature-a"),
                    "Cycle path should contain feature-a (required detail), got: {}",
                    cycle_path
                );
                assert!(
                    cycle_path.contains("feature-b"),
                    "Cycle path should contain feature-b (required detail), got: {}",
                    cycle_path
                );
                assert!(
                    cycle_path.contains("feature-c"),
                    "Cycle path should contain feature-c (required detail), got: {}",
                    cycle_path
                );

                // Verify the path shows directionality (part of "details")
                assert!(
                    cycle_path.contains("->"),
                    "Cycle path should show direction with arrows, got: {}",
                    cycle_path
                );

                // Verify the cycle forms a closed loop (validates correctness of cycle detection)
                let parts: Vec<&str> = cycle_path.split(" -> ").collect();
                assert!(
                    parts.len() >= 3,
                    "Cycle path should have at least 3 nodes, got: {}",
                    cycle_path
                );
                assert_eq!(
                    parts.first(),
                    parts.last(),
                    "Cycle path should form a closed loop (start == end), got: {}",
                    cycle_path
                );
            }
            _ => panic!(
                "Expected DependencyCycle error per SPEC.md §9, got: {:?}",
                err
            ),
        }

        // Verify the full error message includes proper terminology per SPEC.md §9
        let full_error_msg = format!("{}", err);

        // SPEC.md §9: "Circular dependencies detected"
        assert!(
            full_error_msg.to_lowercase().contains("cycle")
                || full_error_msg.to_lowercase().contains("circular"),
            "Error message should contain 'cycle' or 'circular' terminology per SPEC.md §9, got: {}",
            full_error_msg
        );

        assert!(
            full_error_msg.to_lowercase().contains("depend"),
            "Error message should reference 'dependencies' per SPEC.md §9, got: {}",
            full_error_msg
        );

        assert!(
            full_error_msg.contains("feature"),
            "Error message should reference 'features' context, got: {}",
            full_error_msg
        );

        // Snapshot test: Lock the exact format to prevent regressions
        // Expected format: "Dependency cycle detected in features: <cycle_path>"
        assert!(
            full_error_msg.starts_with("Dependency cycle detected in features:"),
            "Error message format should match expected pattern (snapshot), got: {}",
            full_error_msg
        );

        // Verify all feature IDs are in the full error message (the "details" requirement)
        assert!(
            full_error_msg.contains("feature-a"),
            "Full error should contain feature-a (required detail), got: {}",
            full_error_msg
        );
        assert!(
            full_error_msg.contains("feature-b"),
            "Full error should contain feature-b (required detail), got: {}",
            full_error_msg
        );
        assert!(
            full_error_msg.contains("feature-c"),
            "Full error should contain feature-c (required detail), got: {}",
            full_error_msg
        );
    }

    #[test]
    fn test_dependency_resolver_override_order() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec!["feature-a".to_string()], HashMap::new()),
            create_test_feature("feature-c", vec![], HashMap::new()),
        ];

        let override_order = vec!["feature-c".to_string(), "feature-b".to_string()];
        let resolver = FeatureDependencyResolver::new(Some(override_order));
        let plan = resolver.resolve(&features).unwrap();

        let ids = plan.feature_ids();

        // Dependencies must be respected: feature-a must come before feature-b
        let a_index = ids.iter().position(|x| x == "feature-a").unwrap();
        let b_index = ids.iter().position(|x| x == "feature-b").unwrap();
        assert!(a_index < b_index);

        // The order should respect dependencies first
        // feature-c has no dependencies and could be anywhere, but override order
        // is a hint for resolving ties, not violating dependencies
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"feature-a".to_string()));
        assert!(ids.contains(&"feature-b".to_string()));
        assert!(ids.contains(&"feature-c".to_string()));
    }

    #[test]
    fn test_override_order_partial_lists_listed_first() {
        // A PARTIAL override (only "c" listed) must still apply: the listed
        // feature installs first, then the rest in lexicographic tie-break order
        // (reference parity). Regression for the old `apply_override_order` which
        // ignored partial overrides and fell back to a pure topological sort.
        let features = vec![
            create_test_feature("a", vec![], HashMap::new()),
            create_test_feature("b", vec![], HashMap::new()),
            create_test_feature("c", vec![], HashMap::new()),
        ];
        let resolver = FeatureDependencyResolver::new(Some(vec!["c".to_string()]));
        let ids = resolver.resolve(&features).unwrap().feature_ids();
        assert_eq!(ids, vec!["c", "a", "b"]);
    }

    #[test]
    fn test_override_order_partial_respects_installs_after() {
        // x, y, z all installAfter w; override [w, y, x] (z unlisted).
        // Expect: w first (dependency), then y, x (override order), then z
        // (unlisted, lexicographic). Dependencies always win over the override.
        let features = vec![
            create_test_feature("x", vec!["w".to_string()], HashMap::new()),
            create_test_feature("y", vec!["w".to_string()], HashMap::new()),
            create_test_feature("z", vec!["w".to_string()], HashMap::new()),
            create_test_feature("w", vec![], HashMap::new()),
        ];
        let resolver = FeatureDependencyResolver::new(Some(vec![
            "w".to_string(),
            "y".to_string(),
            "x".to_string(),
        ]));
        let ids = resolver.resolve(&features).unwrap().feature_ids();
        assert_eq!(ids, vec!["w", "y", "x", "z"]);
    }

    #[test]
    fn test_dependency_resolver_override_order_validation() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec![], HashMap::new()),
        ];

        let override_order = vec!["feature-a".to_string(), "nonexistent".to_string()];
        let resolver = FeatureDependencyResolver::new(Some(override_order))
            .with_strictness(crate::strict::Strictness::Strict);
        let result = resolver.resolve(&features);

        assert!(result.is_err());
        if let Err(FeatureError::DependencyResolution { message }) = result {
            assert!(message.contains("nonexistent"));
            assert!(message.contains("overrideFeatureInstallOrder"));
            assert!(message.contains("rejected because strict mode is on"));
        } else {
            panic!("Expected dependency resolution error");
        }
    }

    /// #1035: the reference ignores an override entry that names no Feature in
    /// the set (`applyOverrideFeatureInstallOrder` raises no node's priority);
    /// the remaining entries still order the plan.
    #[test]
    fn override_entry_outside_the_set_is_ignored_by_default() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec![], HashMap::new()),
        ];
        let resolver = FeatureDependencyResolver::new(Some(vec![
            "./notthere".to_string(),
            "feature-b".to_string(),
            "ghcr.io/devcontainers/features/git:1".to_string(),
        ]))
        .with_strictness(crate::strict::Strictness::Reference);
        assert_eq!(
            resolver.unmatched_override_entries(&features),
            vec![
                "./notthere".to_string(),
                "ghcr.io/devcontainers/features/git:1".to_string()
            ]
        );
        let ids = resolver.resolve(&features).unwrap().feature_ids();
        assert_eq!(ids, vec!["feature-b", "feature-a"]);

        // An absolute entry is still refused in both modes (#495).
        let resolver = FeatureDependencyResolver::new(Some(vec!["/abs/feature".to_string()]))
            .with_strictness(crate::strict::Strictness::Reference);
        assert!(resolver.resolve(&features).is_err());
    }

    /// Run `resolver.resolve(features)` under a WARN-level subscriber and return the
    /// result with everything it logged.
    fn resolve_capturing_warnings(
        resolver: &FeatureDependencyResolver,
        features: &[ResolvedFeature],
    ) -> (std::result::Result<InstallationPlan, FeatureError>, String) {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for Buf {
            type Writer = Buf;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(buf.clone())
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || resolver.resolve(features));
        let logged = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        (result, logged)
    }

    fn hard(id: &str) -> HashMap<String, serde_json::Value> {
        HashMap::from([(id.to_string(), serde_json::json!({}))])
    }

    /// Resolve `features` with `order` in both modes. Returns the default-mode plan
    /// ids, the default-mode log, and the strict-mode result.
    fn resolve_override_both_modes(
        features: &[ResolvedFeature],
        order: &[&str],
    ) -> (
        Vec<String>,
        String,
        std::result::Result<InstallationPlan, FeatureError>,
    ) {
        let order: Vec<String> = order.iter().map(|s| s.to_string()).collect();
        let reference = FeatureDependencyResolver::new(Some(order.clone()))
            .with_strictness(crate::strict::Strictness::Reference);
        let (result, logged) = resolve_capturing_warnings(&reference, features);
        let ids = result.expect("default mode resolves").feature_ids();
        let strict = FeatureDependencyResolver::new(Some(order))
            .with_strictness(crate::strict::Strictness::Strict);
        (ids, logged, strict.resolve(features))
    }

    fn strict_message(result: std::result::Result<InstallationPlan, FeatureError>) -> String {
        match result {
            Err(FeatureError::DependencyResolution { message }) => message,
            other => panic!("expected a strict-mode dependency-resolution error, got {other:?}"),
        }
    }

    /// #1028: `b` hard-depends on `a`, and the override lists `b` first. Default mode
    /// installs `a, b` (the reference's plan, unchanged) and warns once naming the
    /// pair and the edge; strict mode fails the resolution step.
    #[test]
    fn override_contradicting_a_depends_on_edge() {
        let features = vec![
            create_test_feature("a", vec![], HashMap::new()),
            create_test_feature("b", vec![], hard("a")),
        ];
        let (ids, logged, strict) = resolve_override_both_modes(&features, &["b", "a"]);
        assert_eq!(ids, vec!["a", "b"], "the plan is the graph's, as before");
        assert_eq!(
            logged.matches("overrideFeatureInstallOrder lists").count(),
            1,
            "exactly one warning:\n{logged}"
        );
        assert!(
            logged.contains(
                "overrideFeatureInstallOrder lists 'test://features/b' before \
                 'test://features/a', but 'test://features/b' depends on \
                 'test://features/a' (dependsOn); the order cannot be honoured; \
                 installing in dependency order, as the reference CLI does"
            ),
            "{logged}"
        );
        assert_eq!(
            strict_message(strict),
            "overrideFeatureInstallOrder lists 'test://features/b' before \
             'test://features/a', but 'test://features/b' depends on 'test://features/a' \
             (dependsOn); the order cannot be honoured (rejected because strict mode is \
             on: --strict / DEACON_STRICT)"
        );
    }

    /// #1028: the contradiction runs through a Feature the override does not list —
    /// `c` installs after `b`, which hard-depends on `a` — and the message names
    /// every edge on the path.
    #[test]
    fn override_contradicting_a_transitive_edge() {
        let features = vec![
            create_test_feature("a", vec![], HashMap::new()),
            create_test_feature("b", vec![], hard("a")),
            create_test_feature("c", vec!["b".to_string()], HashMap::new()),
        ];
        let (ids, logged, strict) = resolve_override_both_modes(&features, &["c", "a"]);
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert_eq!(
            logged.matches("overrideFeatureInstallOrder lists").count(),
            1,
            "{logged}"
        );
        let message = strict_message(strict);
        assert!(
            message.contains(
                "but 'test://features/c' depends on 'test://features/a' \
                 ('test://features/c' installsAfter 'test://features/b', \
                 'test://features/b' dependsOn 'test://features/a')"
            ),
            "{message}"
        );
        assert!(
            message.contains("rejected because strict mode is on"),
            "{message}"
        );
    }

    /// #1028: a soft (`installsAfter`) edge contradicts the override just as a hard
    /// one does — the spec's "both soft and hard" (`devcontainer-features.md:349`).
    #[test]
    fn override_contradicting_an_installs_after_edge() {
        let features = vec![
            create_test_feature("a", vec![], HashMap::new()),
            create_test_feature("b", vec!["a".to_string()], HashMap::new()),
        ];
        let (ids, logged, strict) = resolve_override_both_modes(&features, &["b", "a"]);
        assert_eq!(ids, vec!["a", "b"]);
        assert!(
            logged.contains("depends on 'test://features/a' (installsAfter)"),
            "{logged}"
        );
        assert!(strict_message(strict).contains("(installsAfter); the order cannot be honoured"),);
    }

    /// #1028: an override that agrees with the graph — dependencies listed first, or
    /// Features with no path between them — warns in neither mode and orders as before.
    #[test]
    fn override_consistent_with_the_graph_is_silent_in_both_modes() {
        let features = vec![
            create_test_feature("a", vec![], HashMap::new()),
            create_test_feature("b", vec![], hard("a")),
            create_test_feature("c", vec!["b".to_string()], HashMap::new()),
            create_test_feature("d", vec![], HashMap::new()),
        ];
        for order in [
            &["a", "b", "c"][..],
            &["d", "a"][..],
            &["a", "d", "c"][..],
            &["c", "d"][..],
        ] {
            let (ids, logged, strict) = resolve_override_both_modes(&features, order);
            assert!(logged.is_empty(), "{order:?} warned:\n{logged}");
            let strict_ids = strict.expect("a consistent override passes strict mode");
            assert_eq!(strict_ids.feature_ids(), ids, "{order:?}");
        }
    }

    #[test]
    fn test_override_order_accepts_full_oci_ref_against_short_canonical_id() {
        // Regression for #218: `read-configuration` canonicalizes OCI features
        // to their short metadata id (`common-utils`), but the user writes the
        // full registry ref in `overrideFeatureInstallOrder`
        // (`ghcr.io/devcontainers/features/common-utils`). The resolver must
        // translate the override entry to the canonical id instead of crashing
        // with "does not exist in feature set" — including when a local feature
        // (canonical `local:/abs/path`) coexists.
        let common_utils = ResolvedFeature {
            options_form: Default::default(),
            id: "common-utils".to_string(),
            source: "ghcr.io/devcontainers/features/common-utils:2".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "common-utils".to_string(),
                ..create_test_feature("common-utils", vec![], HashMap::new()).metadata
            },
        };
        let node = ResolvedFeature {
            options_form: Default::default(),
            id: "node".to_string(),
            source: "ghcr.io/devcontainers/features/node:1".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "node".to_string(),
                ..create_test_feature("node", vec![], HashMap::new()).metadata
            },
        };
        let apache = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/path/apache-config".to_string(),
            source: "./local-features/apache-config".to_string(),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: "apache-config".to_string(),
                ..create_test_feature("apache-config", vec![], HashMap::new()).metadata
            },
        };
        let features = vec![common_utils, node, apache];

        let resolver = FeatureDependencyResolver::new(Some(vec![
            "ghcr.io/devcontainers/features/common-utils".to_string(),
        ]));
        let plan = resolver
            .resolve(&features)
            .expect("full OCI ref in override order must resolve to the short canonical id");
        let ids = plan.feature_ids();

        // The override-listed feature installs first; the rest follow.
        assert_eq!(ids.first().map(String::as_str), Some("common-utils"));
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn test_dependency_resolver_missing_dependencies() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec!["nonexistent".to_string()], HashMap::new()),
        ];

        let resolver = FeatureDependencyResolver::new(None);
        let plan = resolver.resolve(&features).unwrap();

        // Should succeed but warn about missing dependency (installsAfter is soft).
        let mut ids = plan.feature_ids();
        ids.sort(); // Make test deterministic
        assert_eq!(ids, vec!["feature-a", "feature-b"]);
    }

    #[test]
    fn test_depends_on_resolves_by_local_path_source() {
        // Author writes the dependsOn key using the *features-object reference
        // form* (a local relative path) rather than the canonical local: id.
        // The dependency must still resolve via `ResolvedFeature.source`. Per #155.
        let mut depends_on_app = HashMap::new();
        depends_on_app.insert("./feature-lib".to_string(), serde_json::Value::Bool(true));

        // lib: canonical id `local:/abs/feature-lib`, source `./feature-lib`.
        let lib = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-lib".to_string(),
            source: "./feature-lib".to_string(),
            metadata: FeatureMetadata {
                id: "lib".to_string(),
                ..Default::default()
            },
            options: HashMap::new(),
        };
        // app depends on lib by its local path reference.
        let app = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-app".to_string(),
            source: "./feature-app".to_string(),
            metadata: FeatureMetadata {
                id: "app".to_string(),
                depends_on: depends_on_app.into_iter().collect(),
                ..Default::default()
            },
            options: HashMap::new(),
        };

        let resolver = FeatureDependencyResolver::new(None);
        let graph = resolver
            .build_dependency_graph(&[lib.clone(), app.clone()])
            .expect("graph builds");

        // An edge from app (node 1) -> lib (node 0) must exist.
        let app_deps = graph.get(&1).expect("app node present");
        assert!(
            app_deps.contains(&0),
            "expected app to depend on lib via local-path source, got {:?}",
            app_deps
        );

        // And the full resolve must order lib before app.
        let order = resolver.resolve(&[app, lib]).unwrap().feature_ids();
        let pos_lib = order
            .iter()
            .position(|x| x == "local:/abs/feature-lib")
            .unwrap();
        let pos_app = order
            .iter()
            .position(|x| x == "local:/abs/feature-app")
            .unwrap();
        assert!(pos_app > pos_lib);
    }

    /// An OCI `dependsOn` key is matched case-insensitively, as the reference's `getRef`
    /// downcases it: `…/dependson/C` names the Feature fetched as `…/dependson/c`. A local
    /// path stays case-sensitive.
    #[test]
    fn test_oci_depends_on_matches_case_insensitively() {
        let oci = |name: &str, depends_on: HashMap<String, serde_json::Value>| {
            let source = format!("ghcr.io/codspace/dependson/{name}:latest");
            ResolvedFeature {
                options_form: Default::default(),
                id: source.clone(),
                source,
                metadata: FeatureMetadata {
                    id: name.to_uppercase(),
                    depends_on: depends_on.into_iter().collect(),
                    ..Default::default()
                },
                options: HashMap::new(),
            }
        };
        let c = oci("c", HashMap::new());
        let b = oci(
            "b",
            HashMap::from([(
                "ghcr.io/codspace/dependson/C".to_string(),
                serde_json::json!({}),
            )]),
        );
        let resolver = FeatureDependencyResolver::new(None);
        let graph = resolver
            .build_dependency_graph(&[c.clone(), b.clone()])
            .expect("an uppercase OCI dependsOn key resolves");
        assert!(graph[&1].contains(&0), "{graph:?}");

        let mut local_dep = HashMap::new();
        local_dep.insert("./Feature-Lib".to_string(), serde_json::json!({}));
        let lib = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-lib".to_string(),
            source: "./feature-lib".to_string(),
            metadata: FeatureMetadata {
                id: "lib".to_string(),
                ..Default::default()
            },
            options: HashMap::new(),
        };
        let app = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-app".to_string(),
            source: "./feature-app".to_string(),
            metadata: FeatureMetadata {
                id: "app".to_string(),
                depends_on: local_dep.into_iter().collect(),
                ..Default::default()
            },
            options: HashMap::new(),
        };
        assert!(
            resolver.build_dependency_graph(&[lib, app]).is_err(),
            "a local path is case-sensitive"
        );
    }

    #[test]
    fn test_unresolvable_depends_on_is_hard_error() {
        // A dependsOn key that matches no feature (by id, metadata id, or
        // features-object reference form) must be a HARD error. Per #155.
        let mut depends_on = HashMap::new();
        depends_on.insert(
            "./does-not-exist".to_string(),
            serde_json::Value::Bool(true),
        );
        let app = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-app".to_string(),
            source: "./feature-app".to_string(),
            metadata: FeatureMetadata {
                id: "app".to_string(),
                depends_on: depends_on.into_iter().collect(),
                ..Default::default()
            },
            options: HashMap::new(),
        };

        let resolver = FeatureDependencyResolver::new(None);
        let err = resolver
            .build_dependency_graph(&[app])
            .expect_err("unresolvable dependsOn must error");
        match err {
            FeatureError::DependencyResolution { message } => {
                assert!(
                    message.contains("dependsOn") && message.contains("./does-not-exist"),
                    "unexpected error message: {message}"
                );
            }
            other => panic!("expected DependencyResolution error, got {other:?}"),
        }
    }

    #[test]
    fn test_unresolvable_installs_after_is_soft_skip() {
        // installsAfter is a SOFT dependency: an unresolvable entry is warned and
        // skipped, not an error. Per #155.
        let app = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-app".to_string(),
            source: "./feature-app".to_string(),
            metadata: FeatureMetadata {
                id: "app".to_string(),
                installs_after: vec!["./does-not-exist".to_string()],
                ..Default::default()
            },
            options: HashMap::new(),
        };

        let resolver = FeatureDependencyResolver::new(None);
        let graph = resolver
            .build_dependency_graph(&[app])
            .expect("unresolvable installsAfter must not error");
        let deps = graph.get(&0).expect("app present");
        assert!(
            deps.is_empty(),
            "expected no edge for skipped installsAfter"
        );
    }

    /// #495: an ABSOLUTE `installsAfter` entry is rejected rather than falling
    /// into the soft skip above. The spec's "may not be referenced by absolute
    /// path" governs every reference to a local Feature, and the reference CLI
    /// exits 1 on this exact document (measured, oracle 0.87.0) — silently
    /// non-matching would let an illegal config through.
    #[test]
    fn test_absolute_installs_after_is_rejected_not_soft_skipped() {
        let app = ResolvedFeature {
            options_form: Default::default(),
            id: "local:/abs/feature-app".to_string(),
            source: "./feature-app".to_string(),
            metadata: FeatureMetadata {
                id: "app".to_string(),
                installs_after: vec!["/abs/.devcontainer/feature-dep".to_string()],
                ..Default::default()
            },
            options: HashMap::new(),
        };

        let resolver = FeatureDependencyResolver::new(None);
        let err = resolver
            .build_dependency_graph(&[app])
            .expect_err("an absolute installsAfter entry must error");
        assert!(
            err.to_string()
                .contains("Absolute path to a local Feature is not allowed"),
            "unexpected error: {err}"
        );
    }

    /// #495: an ABSOLUTE `overrideFeatureInstallOrder` entry already failed the
    /// existence check, but with a message that sent the author hunting for a
    /// missing Feature. It now names the real cause, as the reference does.
    #[test]
    fn test_absolute_override_order_entry_reports_the_absolute_path() {
        let app = create_local_feature("local:/abs/feature-app", "app", vec![], HashMap::new());
        let resolver = FeatureDependencyResolver::new(Some(vec![
            "/abs/.devcontainer/feature-app".to_string(),
        ]));
        let err = resolver
            .resolve(&[app])
            .expect_err("an absolute overrideFeatureInstallOrder entry must error");
        assert!(
            err.to_string()
                .contains("Absolute path to a local Feature is not allowed"),
            "unexpected error: {err}"
        );
    }

    /// The MATCHER still resolves a bare metadata id to its Feature (#102), and that
    /// stays true for `overrideFeatureInstallOrder` and for callers that assemble a
    /// Feature list themselves. It is no longer reachable for
    /// `dependsOn`/`installsAfter` from a real configuration: #505 measured that the
    /// reference CLI rejects such a document at ingress, and
    /// `validate_feature_dependency_references` — asserted directly by the four tests
    /// below — now runs ahead of this pass on every path that builds a Feature set from
    /// a config. This test therefore pins the matcher's rules, not deacon's answer to
    /// the document.
    #[test]
    fn test_local_feature_depends_on_resolves_by_metadata_id_in_the_matcher() {
        let mut depends_on_c = HashMap::new();
        depends_on_c.insert("feature-a".to_string(), serde_json::Value::Bool(true));
        depends_on_c.insert("feature-b".to_string(), serde_json::Value::Bool(true));
        let feature_a =
            create_local_feature("local:/tmp/feature-a", "feature-a", vec![], HashMap::new());
        let feature_b =
            create_local_feature("local:/tmp/feature-b", "feature-b", vec![], HashMap::new());
        let feature_c = create_local_feature(
            "local:/tmp/feature-c",
            "feature-c",
            vec!["feature-a".to_string()],
            depends_on_c,
        );

        // Reverse order in input — feature-c first — to prove the dep graph
        // (not input order) drives installation order.
        let features = vec![feature_c, feature_b, feature_a];
        let resolver = FeatureDependencyResolver::new(None);
        let plan = resolver.resolve(&features).unwrap();
        let ids = plan.feature_ids();

        let pos_a = ids
            .iter()
            .position(|x| x == "local:/tmp/feature-a")
            .unwrap();
        let pos_b = ids
            .iter()
            .position(|x| x == "local:/tmp/feature-b")
            .unwrap();
        let pos_c = ids
            .iter()
            .position(|x| x == "local:/tmp/feature-c")
            .unwrap();
        assert!(
            pos_a < pos_c,
            "feature-a must install before feature-c (dependsOn): {ids:?}"
        );
        assert!(
            pos_b < pos_c,
            "feature-b must install before feature-c (dependsOn): {ids:?}"
        );
    }

    /// #505, probe 2: a sibling local Feature named by its bare metadata `id` in
    /// `installsAfter`. MEASURED at oracle 0.87.0 — the reference exits 1 with
    /// `Legacy feature 'base' not supported`, deacon used to exit 0 and order by it.
    #[test]
    fn installs_after_bare_metadata_id_is_rejected_at_ingress() {
        let base = create_local_feature("local:/tmp/base", "base", vec![], HashMap::new());
        let mut app = create_local_feature("local:/tmp/app", "app", vec![], HashMap::new());
        app.source = "./app".to_string();
        app.metadata.installs_after = vec!["base".to_string()];

        let err = validate_feature_dependency_references(&[base, app])
            .expect_err("a bare metadata id in installsAfter must be rejected");
        let msg = err.to_string();
        assert!(msg.contains("./app"), "must name the referrer: {msg}");
        assert!(
            msg.contains("installsAfter"),
            "must name the property: {msg}"
        );
        assert!(
            msg.contains("Legacy feature 'base' not supported"),
            "must carry the reference CLI's own diagnostic: {msg}"
        );
        assert!(
            msg.contains("prepend your Feature name with \"./\""),
            "must carry the copy-pasteable migration: {msg}"
        );
    }

    /// #505, probe 3: the same rejection when NOTHING in the set matches — the reference
    /// canonicalizes every entry unconditionally, so an unresolvable bare id is a fatal
    /// error rather than the soft skip `installsAfter`'s ordering semantics suggest.
    #[test]
    fn installs_after_unmatched_bare_id_is_rejected_not_soft_skipped() {
        let mut app = create_local_feature("local:/tmp/app", "app", vec![], HashMap::new());
        app.metadata.installs_after = vec!["nope-not-here".to_string()];
        assert!(
            validate_feature_dependency_references(&[app]).is_err(),
            "an illegal bare id must not be mistaken for an ordinary non-match"
        );
    }

    /// #505, probe 4: a bare id that IS one of the eighteen deprecated v1 ids maps to the
    /// v2 collection instead of being rejected — the mapping is unconditional on both
    /// sides, so the rule is "canonicalize", not "reject every bare id". Path-form entries
    /// are not OCI references at all and pass through untouched.
    #[test]
    fn deprecated_v1_and_path_form_dependency_references_are_accepted() {
        let mut deps = HashMap::new();
        deps.insert("terraform".to_string(), serde_json::Value::Bool(true));
        deps.insert("./sibling".to_string(), serde_json::Value::Bool(true));
        let mut app = create_local_feature("local:/tmp/app", "app", vec![], deps);
        app.metadata.installs_after = vec![
            "golang".to_string(),
            "../elsewhere".to_string(),
            "ghcr.io/devcontainers/features/common-utils".to_string(),
        ];
        validate_feature_dependency_references(&[app])
            .expect("mapped v1 ids, path forms and OCI refs are all legal references");
    }

    /// An absolute path in either property keeps naming its real cause (#495) rather than
    /// falling through to the bare-id diagnostic, which would send the author hunting for
    /// a deprecated Feature that was never involved.
    #[test]
    fn absolute_dependency_reference_reports_the_absolute_path() {
        let mut app = create_local_feature("local:/tmp/app", "app", vec![], HashMap::new());
        app.metadata.installs_after = vec!["/abs/.devcontainer/base".to_string()];
        let err = validate_feature_dependency_references(&[app])
            .expect_err("an absolute reference must error");
        assert!(
            err.to_string()
                .contains("Absolute path to a local Feature is not allowed"),
            "unexpected error: {err}"
        );
    }

    fn create_local_feature(
        canonical_id: &str,
        metadata_id: &str,
        installs_after: Vec<String>,
        depends_on: HashMap<String, serde_json::Value>,
    ) -> ResolvedFeature {
        let metadata = FeatureMetadata {
            id: metadata_id.to_string(),
            version: None,
            name: None,
            description: None,
            documentation_url: None,
            license_url: None,
            options: Default::default(),
            container_env: Default::default(),
            customizations: None,
            mounts: vec![],
            init: None,
            privileged: None,
            cap_add: vec![],
            security_opt: vec![],
            entrypoint: None,
            installs_after,
            depends_on: depends_on.into_iter().collect(),
            on_create_command: None,
            update_content_command: None,
            post_create_command: None,
            post_start_command: None,
            post_attach_command: None,
        };
        ResolvedFeature {
            id: canonical_id.to_string(),
            source: canonical_id.to_string(),
            options: HashMap::new(),
            metadata,
            options_form: Default::default(),
        }
    }

    #[test]
    fn test_installation_plan_methods() {
        let features = vec![
            create_test_feature("feature-a", vec![], HashMap::new()),
            create_test_feature("feature-b", vec![], HashMap::new()),
        ];

        let plan = InstallationPlan::new(features);

        assert_eq!(plan.len(), 2);
        assert!(!plan.is_empty());
        assert_eq!(plan.feature_ids(), vec!["feature-a", "feature-b"]);

        assert!(plan.get_feature("feature-a").is_some());
        assert!(plan.get_feature("nonexistent").is_none());
    }

    #[test]
    fn test_installation_plan_empty() {
        let plan = InstallationPlan::new(vec![]);

        assert_eq!(plan.len(), 0);
        assert!(plan.is_empty());
        assert_eq!(plan.feature_ids(), Vec::<String>::new());
    }

    /// #430 / `feature-dependencies.md` §Definition: Round Stable Sort — "Compare and
    /// sort each Feature from oldest to newest tag (`latest` being the 'most new')",
    /// applied only when the resource names compare equal.
    #[test]
    fn round_sort_key_orders_by_resource_then_oldest_tag() {
        let key = |id: &str| {
            let mut f = create_test_feature("x", vec![], HashMap::new());
            f.id = id.to_string();
            RoundSortKey::of(&f)
        };
        let ordered = |a: &str, b: &str| key(a) < key(b);

        // Same resource, ordered by tag age — the one rule written for a `features`
        // map that names one Feature twice.
        assert!(ordered("ghcr.io/o/git:1.3.1", "ghcr.io/o/git:1.3.2"));
        // Numeric, not lexicographic: a string sort puts 1.10.0 before 1.9.0.
        assert!(ordered("ghcr.io/o/git:1.9.0", "ghcr.io/o/git:1.10.0"));
        // A shorter version prefix is the older tag.
        assert!(ordered("ghcr.io/o/git:1", "ghcr.io/o/git:1.3"));
        // `latest` is the "most new" and sorts after every version and named tag.
        assert!(ordered("ghcr.io/o/git:9.9.9", "ghcr.io/o/git:latest"));
        assert!(ordered("ghcr.io/o/git:os-provided", "ghcr.io/o/git:latest"));

        // Resource name wins over tag, and is compared on the tag-STRIPPED form: with a
        // raw string sort `go:1` lands after `go-lang:1`, because '-' < ':'.
        assert!(ordered("ghcr.io/o/go:1", "ghcr.io/o/go-lang:1"));
        assert!(ordered("ghcr.io/o/go:9.9.9", "ghcr.io/o/node:1.0.0"));

        // A registry port is not a tag, and a local Feature's path id has no tag at all.
        assert_eq!(key("localhost:5000/o/feat").tag, TagOrder::Untagged);
        assert_eq!(key("local:/ws/.devcontainer/foo").tag, TagOrder::Untagged);
        assert_eq!(
            key("localhost:5000/o/feat").resource,
            "localhost:5000/o/feat"
        );
    }

    /// The end-to-end consequence of the key: two versions of ONE Feature both appear in
    /// the plan, oldest tag first, regardless of the order the `features` map declared
    /// them in (#430).
    #[test]
    fn resolver_installs_both_versions_of_one_feature_oldest_tag_first() {
        // Declared newest-first on purpose: declaration order and tag order disagree.
        let mut newer = create_test_feature("git", vec![], HashMap::new());
        newer.id = "ghcr.io/devcontainers/features/git:1.3.2".to_string();
        newer.source = newer.id.clone();
        let mut older = create_test_feature("git", vec![], HashMap::new());
        older.id = "ghcr.io/devcontainers/features/git:1.3.1".to_string();
        older.source = older.id.clone();

        let resolver = FeatureDependencyResolver::new(None);
        let plan = resolver
            .resolve(&[newer, older])
            .expect("two versions of one Feature resolve");

        assert_eq!(
            plan.feature_ids(),
            vec![
                "ghcr.io/devcontainers/features/git:1.3.1".to_string(),
                "ghcr.io/devcontainers/features/git:1.3.2".to_string(),
            ],
            "both Features must install, oldest tag first"
        );
    }

    /// `feature-dependencies.md` §Definition: Round Stable Sort orders same-resource
    /// Features "by their options". The comparison is MEASURED against oracle 0.87.0
    /// (its `dI` comparator), not read off the prose — the prose says "greatest number of
    /// user-defined options" while the reference returns `a.length - b.length` and an
    /// empty option set demonstrably sorts first.
    #[test]
    fn option_set_key_orders_fewest_options_then_keys_then_values() {
        let key = |pairs: &[(&str, &str)]| {
            OptionSetKey::of(
                &pairs
                    .iter()
                    .map(|(k, v)| (k.to_string(), OptionValue::String(v.to_string())))
                    .collect(),
            )
        };

        // Fewer authored options first — an empty set leads.
        assert!(key(&[]) < key(&[("optA", "a")]));
        assert!(key(&[("optA", "a")]) < key(&[("optA", "a"), ("optB", "b")]));
        // Then the keys, lexicographically.
        assert!(key(&[("optA", "z")]) < key(&[("optB", "a")]));
        // Then the values, lexicographically.
        assert!(key(&[("optA", "a"), ("optB", "a")]) < key(&[("optA", "a"), ("optB", "b")]));
        assert!(key(&[("optA", "a"), ("optB", "b")]) < key(&[("optA", "b"), ("optB", "a")]));
        // Authoring order is not identity — a map has none.
        assert_eq!(
            key(&[("optA", "a"), ("optB", "b")]),
            key(&[("optB", "b"), ("optA", "a")])
        );
        // Every variant participates, so two differently-typed values never compare equal.
        let typed = |v: OptionValue| OptionSetKey::of(&HashMap::from([("x".to_string(), v)]));
        assert_ne!(
            typed(OptionValue::Boolean(true)),
            typed(OptionValue::Boolean(false))
        );
        assert_ne!(
            typed(OptionValue::Number(1.into())),
            typed(OptionValue::Number(2.into()))
        );
    }

    /// #1006 — the authored JSON TYPE leads the key, in the order of the JavaScript
    /// `typeof` names the reference's `optionsCompareTo` falls back to.
    #[test]
    fn option_set_key_distinguishes_and_orders_the_authored_type() {
        let of = |v: serde_json::Value| OptionSetKey::of_json(&v);
        assert_ne!(of(serde_json::json!(false)), of(serde_json::json!({})));
        assert_ne!(of(serde_json::json!(true)), of(serde_json::json!({})));
        assert_ne!(
            of(serde_json::json!("1.2")),
            of(serde_json::json!({ "version": "1.2" }))
        );
        assert!(of(serde_json::json!(false)) < of(serde_json::json!(true)));
        assert!(of(serde_json::json!(true)) < of(serde_json::json!(1)));
        assert!(of(serde_json::json!(1)) < of(serde_json::json!({})));
        assert!(of(serde_json::json!({ "z": "z" })) < of(serde_json::json!("a")));
        assert!(of(serde_json::json!("a")) < of(serde_json::json!("b")));
        assert_eq!(of(serde_json::json!(false)), of(serde_json::json!(false)));
        assert!(of(serde_json::json!({})).is_empty());
        assert!(!of(serde_json::json!(false)).is_empty());
        assert_eq!(of(serde_json::json!(false)).to_string(), "false");
        assert_eq!(of(serde_json::json!("1.2")).to_string(), "\"1.2\"");
    }

    /// #489 — the option set is part of a Feature's identity, so one Feature requested
    /// with five different option sets is five nodes that all install, ordered by
    /// §Round Stable Sort. Measured against oracle 0.87.0 on the reference's own
    /// `dependsOn/local-with-options` e2e fixture.
    #[test]
    fn resolver_keeps_one_instance_per_option_set_ordered_by_options() {
        let instance = |a: Option<&str>, b: Option<&str>| {
            let mut f = create_test_feature("b", vec![], HashMap::new());
            f.id = "local:/ws/.devcontainer/b".to_string();
            f.source = "./b".to_string();
            f.options = [("optA", a), ("optB", b)]
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k.to_string(), OptionValue::String(v.to_string()))))
                .collect();
            f
        };

        // Declared in an order that disagrees with the sort, so a stable pass-through
        // would be caught.
        let plan = FeatureDependencyResolver::new(None)
            .resolve(&[
                instance(Some("b"), Some("b")),
                instance(Some("a"), Some("b")),
                instance(None, None),
                instance(Some("b"), Some("a")),
                instance(Some("a"), Some("a")),
            ])
            .expect("distinct option sets resolve");

        assert_eq!(
            plan.len(),
            5,
            "one node per requested option set — collapsing them silently hands four \
             requesters somebody else's instance"
        );
        let ordered: Vec<String> = plan
            .features
            .iter()
            .map(|f| f.option_set().to_string())
            .collect();
        assert_eq!(
            ordered,
            vec![
                "{}",
                "{optA=a,optB=a}",
                "{optA=a,optB=b}",
                "{optA=b,optB=a}",
                "{optA=b,optB=b}",
            ],
            "§Round Stable Sort orders same-resource Features by their options"
        );
        // The levels index the plan's own rows, so each instance is addressable.
        assert_eq!(plan.levels, vec![vec![0, 1, 2, 3, 4]]);
    }

    /// A `dependsOn` edge points at the instance requested with THOSE options, not at
    /// whichever instance of the resource happens to come first (#489).
    #[test]
    fn depends_on_edge_targets_the_instance_with_matching_options() {
        let b = |v: &str| {
            let mut f = create_test_feature("b", vec![], HashMap::new());
            f.id = "local:/ws/.devcontainer/b".to_string();
            f.source = "./b".to_string();
            f.options = HashMap::from([("optA".to_string(), OptionValue::String(v.to_string()))]);
            f
        };
        let mut dependent = create_test_feature(
            "a",
            vec![],
            HashMap::from([("./b".to_string(), serde_json::json!({ "optA": "z" }))]),
        );
        dependent.id = "local:/ws/.devcontainer/a".to_string();
        dependent.source = "./a".to_string();

        // Node 0 is `./b {optA: a}`, node 1 is `./b {optA: z}`, node 2 the dependent.
        let features = [b("a"), b("z"), dependent];
        let graph = FeatureDependencyResolver::new(None)
            .build_dependency_graph(&features)
            .expect("graph builds");

        assert_eq!(
            graph.get(&2).expect("dependent node present"),
            &HashSet::from([1]),
            "the edge must name the `{{optA: z}}` instance, not the first `./b` in the set"
        );
    }

    // Helper function to create test features
    fn create_test_feature(
        id: &str,
        installs_after: Vec<String>,
        depends_on: HashMap<String, serde_json::Value>,
    ) -> ResolvedFeature {
        let metadata = FeatureMetadata {
            id: id.to_string(),
            version: None,
            name: Some(format!("Test Feature {}", id)),
            description: None,
            documentation_url: None,
            license_url: None,
            options: Default::default(),
            container_env: Default::default(),
            customizations: None,
            mounts: vec![],
            init: None,
            privileged: None,
            cap_add: vec![],
            security_opt: vec![],
            entrypoint: None,
            installs_after,
            depends_on: depends_on.into_iter().collect(),
            on_create_command: None,
            update_content_command: None,
            post_create_command: None,
            post_start_command: None,
            post_attach_command: None,
        };

        ResolvedFeature {
            id: id.to_string(),
            source: format!("test://features/{}", id),
            options: HashMap::new(),
            metadata,
            options_form: Default::default(),
        }
    }

    #[test]
    fn test_canonicalize_feature_id_basic() {
        assert_eq!(canonicalize_feature_id("feature"), "feature");
        assert_eq!(canonicalize_feature_id("  feature  "), "feature");
        assert_eq!(canonicalize_feature_id("\tfeature\n"), "feature");
        assert_eq!(canonicalize_feature_id(""), "");
    }

    #[test]
    fn test_canonicalize_feature_id_edge_cases() {
        // Multiple spaces
        assert_eq!(
            canonicalize_feature_id("  multiple   spaces  "),
            "multiple   spaces"
        );
        // Only whitespace
        assert_eq!(canonicalize_feature_id("   "), "");
        assert_eq!(canonicalize_feature_id("\t\n  \t"), "");
        // Mixed whitespace
        assert_eq!(canonicalize_feature_id(" \t feature \n "), "feature");
    }

    #[test]
    fn test_canonicalize_feature_id_registry_references() {
        // Should work with registry references
        assert_eq!(
            canonicalize_feature_id("ghcr.io/devcontainers/node"),
            "ghcr.io/devcontainers/node"
        );
        assert_eq!(
            canonicalize_feature_id("  ghcr.io/devcontainers/node  "),
            "ghcr.io/devcontainers/node"
        );
        assert_eq!(
            canonicalize_feature_id("myregistry.com/owner/feature:tag"),
            "myregistry.com/owner/feature:tag"
        );
    }

    #[test]
    fn test_merge_features_precedence_config_wins() {
        let config_features = serde_json::json!({"git": {"version": "2.0"}, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": {"version": "3.0"}, "docker": true}"#.to_string()),
            false, // config wins
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 3);
        // Config git should win
        assert_eq!(
            obj["git"]["version"],
            serde_json::Value::String("2.0".to_string())
        );
        // Config node should remain
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
        // CLI docker should be added
        assert_eq!(obj["docker"], serde_json::Value::Bool(true));
    }

    #[test]
    fn test_merge_features_precedence_cli_wins() {
        let config_features = serde_json::json!({"git": {"version": "2.0"}, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": {"version": "3.0"}, "docker": true}"#.to_string()),
            true, // CLI wins
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 3);
        // CLI git should win
        assert_eq!(
            obj["git"]["version"],
            serde_json::Value::String("3.0".to_string())
        );
        // Config node should remain
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
        // CLI docker should be added
        assert_eq!(obj["docker"], serde_json::Value::Bool(true));
    }

    #[test]
    fn test_merge_features_canonicalization_applied() {
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"  docker  ": true, " python ": "3.9"}"#.to_string()),
            false,
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        // Keys should NOT be canonicalized during merging - that happens later
        // The merging preserves the original key names
        assert!(obj.contains_key("git"));
        assert!(obj.contains_key("node"));
        assert!(obj.contains_key("  docker  ")); // Original key with spaces
        assert!(obj.contains_key(" python ")); // Original key with spaces
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
        assert_eq!(obj["  docker  "], serde_json::Value::Bool(true));
        assert_eq!(
            obj[" python "],
            serde_json::Value::String("3.9".to_string())
        );
    }

    #[test]
    fn test_canonicalization_applied_after_merging() {
        // Test that canonicalization is applied after merging in the actual workflow
        let mut config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"  docker  ": true, " python ": "3.9"}"#.to_string()),
            false,
            None,
            false,
        );

        // First merge
        config_features = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();

        // Then canonicalize (as done in the actual code)
        if let Some(features_obj) = config_features.as_object_mut() {
            let mut canonicalized = serde_json::Map::new();
            for (key, value) in features_obj.iter() {
                let canonical_key = canonicalize_feature_id(key);
                canonicalized.insert(canonical_key, value.clone());
            }
            config_features = serde_json::Value::Object(canonicalized);
        }

        let obj = config_features.as_object().unwrap();

        // Now keys should be canonicalized
        assert!(obj.contains_key("git"));
        assert!(obj.contains_key("node"));
        assert!(obj.contains_key("docker")); // Canonicalized
        assert!(obj.contains_key("python")); // Canonicalized
        assert!(!obj.contains_key("  docker  "));
        assert!(!obj.contains_key(" python "));
        assert_eq!(obj["docker"], serde_json::Value::Bool(true));
        assert_eq!(obj["python"], serde_json::Value::String("3.9".to_string()));
    }

    #[test]
    fn test_merge_features_empty_additional() {
        let config_features = serde_json::json!({"git": true});
        let merge_config = FeatureMergeConfig::new(None, false, None, false);

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        assert_eq!(obj.len(), 1);
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
    }

    #[test]
    fn test_merge_features_invalid_additional_json() {
        let config_features = serde_json::json!({"git": true});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": true, "invalid": json}"#.to_string()),
            false,
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config);
        assert!(result.is_err());
    }

    #[test]
    fn test_merge_features_additional_not_object() {
        let config_features = serde_json::json!({"git": true});
        let merge_config =
            FeatureMergeConfig::new(Some(r#"["git", "node"]"#.to_string()), false, None, false);

        let result = FeatureMerger::merge_features(&config_features, &merge_config);
        assert!(result.is_err());
    }

    #[test]
    fn test_merge_features_additional_invalid_value_type() {
        let config_features = serde_json::json!({"git": true});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": true, "node": 123}"#.to_string()),
            false,
            None,
            false,
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config);
        assert!(result.is_err());
    }

    #[test]
    fn test_merge_features_ignore_additional_features() {
        // Test that ignore_additional_features blocks CLI features from being added
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"docker": true, "python": "3.9"}"#.to_string()),
            false,
            None,
            true, // ignore_additional_features enabled
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        // Only config features should be present, CLI features should be blocked
        assert_eq!(obj.len(), 2);
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
        assert!(!obj.contains_key("docker")); // CLI feature blocked
        assert!(!obj.contains_key("python")); // CLI feature blocked
    }

    #[test]
    fn test_merge_features_ignore_additional_features_preserves_config_features() {
        // Test that ignore_additional_features preserves config features even when CLI features exist
        let config_features = serde_json::json!({"git": {"version": "2.0"}});
        let merge_config = FeatureMergeConfig::new(
            Some(r#"{"git": {"version": "3.0"}, "docker": true}"#.to_string()),
            true, // CLI would normally win on conflicts
            None,
            true, // ignore_additional_features enabled
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        // Only config features should be present
        assert_eq!(obj.len(), 1);
        assert_eq!(
            obj["git"]["version"],
            serde_json::Value::String("2.0".to_string())
        ); // Config value preserved
        assert!(!obj.contains_key("docker")); // CLI feature blocked
    }

    #[test]
    fn test_merge_features_ignore_additional_features_empty_cli_features() {
        // Test that ignore_additional_features works correctly when no CLI features provided
        let config_features = serde_json::json!({"git": true, "node": "16"});
        let merge_config = FeatureMergeConfig::new(
            None, // No CLI features
            false, None, true, // ignore_additional_features enabled
        );

        let result = FeatureMerger::merge_features(&config_features, &merge_config).unwrap();
        let obj = result.as_object().unwrap();

        // Config features should remain unchanged
        assert_eq!(obj.len(), 2);
        assert_eq!(obj["git"], serde_json::Value::Bool(true));
        assert_eq!(obj["node"], serde_json::Value::String("16".to_string()));
    }
}

#[cfg(test)]
mod security_merge_tests {
    use super::*;
    use crate::config::DevContainerConfig;

    /// Helper function to create a DevContainerConfig with specified security options
    fn create_config(
        privileged: Option<bool>,
        init: Option<bool>,
        cap_add: Vec<String>,
        security_opt: Vec<String>,
    ) -> DevContainerConfig {
        DevContainerConfig {
            privileged,
            init,
            cap_add: Some(cap_add),
            security_opt: Some(security_opt),
            // All other fields use defaults
            ..Default::default()
        }
    }

    /// Helper function to create a ResolvedFeature with specified security options
    fn create_feature_with_security(
        id: &str,
        privileged: Option<bool>,
        init: Option<bool>,
        cap_add: Vec<String>,
        security_opt: Vec<String>,
    ) -> ResolvedFeature {
        let metadata = FeatureMetadata {
            id: id.to_string(),
            version: None,
            name: Some(format!("Test Feature {}", id)),
            description: None,
            documentation_url: None,
            license_url: None,
            options: Default::default(),
            container_env: Default::default(),
            customizations: None,
            mounts: vec![],
            init,
            privileged,
            cap_add,
            security_opt,
            entrypoint: None,
            installs_after: vec![],
            depends_on: Default::default(),
            on_create_command: None,
            update_content_command: None,
            post_create_command: None,
            post_start_command: None,
            post_attach_command: None,
        };

        ResolvedFeature {
            id: id.to_string(),
            source: format!("test://features/{}", id),
            options: HashMap::new(),
            metadata,
            options_form: Default::default(),
        }
    }

    // ==================== Rule 1: Privileged Mode (OR Logic) ====================

    #[test]
    fn test_privileged_none_none_none() {
        // Config: None, Feature1: None, Feature2: None => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.privileged);
    }

    #[test]
    fn test_privileged_some_false_none_none() {
        // Config: Some(false), Feature1: None, Feature2: None => Result: false
        let config = create_config(Some(false), None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.privileged);
    }

    #[test]
    fn test_privileged_some_true_none_none() {
        // Config: Some(true), Feature1: None, Feature2: None => Result: true
        let config = create_config(Some(true), None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.privileged);
    }

    #[test]
    fn test_privileged_some_false_some_true_none() {
        // Config: Some(false), Feature1: Some(true), Feature2: None => Result: true
        let config = create_config(Some(false), None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", Some(true), None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.privileged);
    }

    #[test]
    fn test_privileged_some_false_some_false_some_true() {
        // Config: Some(false), Feature1: Some(false), Feature2: Some(true) => Result: true
        let config = create_config(Some(false), None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", Some(false), None, vec![], vec![]),
            create_feature_with_security("feature2", Some(true), None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.privileged);
    }

    #[test]
    fn test_privileged_none_some_false_some_false() {
        // Config: None, Feature1: Some(false), Feature2: Some(false) => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", Some(false), None, vec![], vec![]),
            create_feature_with_security("feature2", Some(false), None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.privileged);
    }

    #[test]
    fn test_privileged_multiple_true() {
        // Config: Some(true), Feature1: Some(true), Feature2: Some(true) => Result: true
        let config = create_config(Some(true), None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", Some(true), None, vec![], vec![]),
            create_feature_with_security("feature2", Some(true), None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.privileged);
    }

    #[test]
    fn test_privileged_no_features() {
        // Config: None, No features => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert!(!result.privileged);
    }

    #[test]
    fn test_privileged_config_true_no_features() {
        // Config: Some(true), No features => Result: true
        let config = create_config(Some(true), None, vec![], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert!(result.privileged);
    }

    // ==================== Rule 2: Init Mode (OR Logic) ====================

    #[test]
    fn test_init_none_none_none() {
        // Config: None, Feature1: None, Feature2: None => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.init);
    }

    #[test]
    fn test_init_some_false_none_none() {
        // Config: Some(false), Feature1: None, Feature2: None => Result: false
        let config = create_config(None, Some(false), vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.init);
    }

    #[test]
    fn test_init_some_true_none_none() {
        // Config: Some(true), Feature1: None, Feature2: None => Result: true
        let config = create_config(None, Some(true), vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.init);
    }

    #[test]
    fn test_init_some_false_some_true_none() {
        // Config: Some(false), Feature1: Some(true), Feature2: None => Result: true
        let config = create_config(None, Some(false), vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, Some(true), vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.init);
    }

    #[test]
    fn test_init_some_false_some_false_some_true() {
        // Config: Some(false), Feature1: Some(false), Feature2: Some(true) => Result: true
        let config = create_config(None, Some(false), vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, Some(false), vec![], vec![]),
            create_feature_with_security("feature2", None, Some(true), vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.init);
    }

    #[test]
    fn test_init_none_some_false_some_false() {
        // Config: None, Feature1: Some(false), Feature2: Some(false) => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, Some(false), vec![], vec![]),
            create_feature_with_security("feature2", None, Some(false), vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(!result.init);
    }

    #[test]
    fn test_init_multiple_true() {
        // Config: Some(true), Feature1: Some(true), Feature2: Some(true) => Result: true
        let config = create_config(None, Some(true), vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, Some(true), vec![], vec![]),
            create_feature_with_security("feature2", None, Some(true), vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert!(result.init);
    }

    #[test]
    fn test_init_no_features() {
        // Config: None, No features => Result: false
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert!(!result.init);
    }

    #[test]
    fn test_init_config_true_no_features() {
        // Config: Some(true), No features => Result: true
        let config = create_config(None, Some(true), vec![], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert!(result.init);
    }

    // ==================== Rule 3: Capabilities (Union + Deduplicate + Uppercase) ====================

    #[test]
    fn test_cap_add_all_empty() {
        // Config: [], Feature1: [], Feature2: [] => Result: []
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, Vec::<String>::new());
    }

    #[test]
    fn test_cap_add_config_only() {
        // Config: ["SYS_PTRACE"], Feature1: [], Feature2: [] => Result: ["SYS_PTRACE"]
        let config = create_config(None, None, vec!["SYS_PTRACE".to_string()], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_duplicate_same_case() {
        // Config: ["SYS_PTRACE"], Feature1: ["SYS_PTRACE"], Feature2: [] => Result: ["SYS_PTRACE"]
        let config = create_config(None, None, vec!["SYS_PTRACE".to_string()], vec![]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec!["SYS_PTRACE".to_string()],
            vec![],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_duplicate_different_case() {
        // Config: ["SYS_PTRACE"], Feature1: ["sys_ptrace"], Feature2: [] => Result: ["SYS_PTRACE"]
        let config = create_config(None, None, vec!["SYS_PTRACE".to_string()], vec![]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec!["sys_ptrace".to_string()],
            vec![],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_multiple_unique() {
        // Config: ["NET_ADMIN"], Feature1: ["SYS_PTRACE"], Feature2: [] => Result: ["NET_ADMIN", "SYS_PTRACE"]
        let config = create_config(None, None, vec!["NET_ADMIN".to_string()], vec![]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec!["SYS_PTRACE".to_string()],
            vec![],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["NET_ADMIN", "SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_mixed_case_with_duplicates() {
        // Config: [], Feature1: ["net_admin", "sys_ptrace"], Feature2: ["NET_ADMIN"] => Result: ["NET_ADMIN", "SYS_PTRACE"]
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec!["net_admin".to_string(), "sys_ptrace".to_string()],
                vec![],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["NET_ADMIN".to_string()],
                vec![],
            ),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["NET_ADMIN", "SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_lowercase_normalization() {
        // All lowercase capabilities should be converted to uppercase
        let config = create_config(None, None, vec!["net_admin".to_string()], vec![]);
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec!["sys_ptrace".to_string()],
                vec![],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["net_raw".to_string()],
                vec![],
            ),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["NET_ADMIN", "SYS_PTRACE", "NET_RAW"]);
    }

    #[test]
    fn test_cap_add_preserve_first_occurrence_order() {
        // Deduplication should preserve order of first occurrence
        let config = create_config(
            None,
            None,
            vec!["CAP_A".to_string(), "CAP_B".to_string()],
            vec![],
        );
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec!["CAP_C".to_string(), "cap_a".to_string()],
                vec![],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["CAP_D".to_string(), "cap_b".to_string()],
                vec![],
            ),
        ];

        let result = merge_security_options(&config, &features);
        // CAP_A and CAP_B appear first from config, then CAP_C (new), then CAP_A duplicate (ignored), then CAP_D (new), then CAP_B duplicate (ignored)
        assert_eq!(result.cap_add, vec!["CAP_A", "CAP_B", "CAP_C", "CAP_D"]);
    }

    #[test]
    fn test_cap_add_no_features() {
        // Config: ["SYS_PTRACE"], No features => Result: ["SYS_PTRACE"]
        let config = create_config(None, None, vec!["SYS_PTRACE".to_string()], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_feature_only() {
        // Config: [], Feature1: ["SYS_PTRACE"] => Result: ["SYS_PTRACE"]
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec!["SYS_PTRACE".to_string()],
            vec![],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE"]);
    }

    #[test]
    fn test_cap_add_multiple_features() {
        // Test with 3 features, each adding capabilities
        let config = create_config(None, None, vec!["CAP_CONFIG".to_string()], vec![]);
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec!["CAP_F1".to_string()],
                vec![],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["CAP_F2".to_string()],
                vec![],
            ),
            create_feature_with_security(
                "feature3",
                None,
                None,
                vec!["CAP_F3".to_string()],
                vec![],
            ),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(
            result.cap_add,
            vec!["CAP_CONFIG", "CAP_F1", "CAP_F2", "CAP_F3"]
        );
    }

    // ==================== Rule 4: Security Options (Union + Deduplicate) ====================

    #[test]
    fn test_security_opt_all_empty() {
        // Config: [], Feature1: [], Feature2: [] => Result: []
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.security_opt, Vec::<String>::new());
    }

    #[test]
    fn test_security_opt_config_only() {
        // Config: ["seccomp:unconfined"], Feature1: [], Feature2: [] => Result: ["seccomp:unconfined"]
        let config = create_config(None, None, vec![], vec!["seccomp:unconfined".to_string()]);
        let features = vec![
            create_feature_with_security("feature1", None, None, vec![], vec![]),
            create_feature_with_security("feature2", None, None, vec![], vec![]),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.security_opt, vec!["seccomp:unconfined"]);
    }

    #[test]
    fn test_security_opt_duplicate_exact() {
        // Config: ["seccomp:unconfined"], Feature1: ["seccomp:unconfined"], Feature2: [] => Result: ["seccomp:unconfined"]
        let config = create_config(None, None, vec![], vec!["seccomp:unconfined".to_string()]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec![],
            vec!["seccomp:unconfined".to_string()],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.security_opt, vec!["seccomp:unconfined"]);
    }

    #[test]
    fn test_security_opt_multiple_unique() {
        // Config: ["apparmor:unconfined"], Feature1: ["seccomp:unconfined"], Feature2: [] => Result: ["apparmor:unconfined", "seccomp:unconfined"]
        let config = create_config(None, None, vec![], vec!["apparmor:unconfined".to_string()]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec![],
            vec!["seccomp:unconfined".to_string()],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(
            result.security_opt,
            vec!["apparmor:unconfined", "seccomp:unconfined"]
        );
    }

    #[test]
    fn test_security_opt_case_sensitive() {
        // Security options are case-sensitive, so different cases should be treated as different
        let config = create_config(None, None, vec![], vec!["Seccomp:Unconfined".to_string()]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec![],
            vec!["seccomp:unconfined".to_string()],
        )];

        let result = merge_security_options(&config, &features);
        // Both should be preserved because they differ in case
        assert_eq!(
            result.security_opt,
            vec!["Seccomp:Unconfined", "seccomp:unconfined"]
        );
    }

    #[test]
    fn test_security_opt_preserve_first_occurrence_order() {
        // Deduplication should preserve order of first occurrence
        let config = create_config(
            None,
            None,
            vec![],
            vec!["opt-a".to_string(), "opt-b".to_string()],
        );
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec![],
                vec!["opt-c".to_string(), "opt-a".to_string()],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec![],
                vec!["opt-d".to_string(), "opt-b".to_string()],
            ),
        ];

        let result = merge_security_options(&config, &features);
        // opt-a and opt-b appear first from config, then opt-c (new), then opt-a duplicate (ignored), then opt-d (new), then opt-b duplicate (ignored)
        assert_eq!(
            result.security_opt,
            vec!["opt-a", "opt-b", "opt-c", "opt-d"]
        );
    }

    #[test]
    fn test_security_opt_no_features() {
        // Config: ["seccomp:unconfined"], No features => Result: ["seccomp:unconfined"]
        let config = create_config(None, None, vec![], vec!["seccomp:unconfined".to_string()]);
        let features = vec![];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.security_opt, vec!["seccomp:unconfined"]);
    }

    #[test]
    fn test_security_opt_feature_only() {
        // Config: [], Feature1: ["seccomp:unconfined"] => Result: ["seccomp:unconfined"]
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![create_feature_with_security(
            "feature1",
            None,
            None,
            vec![],
            vec!["seccomp:unconfined".to_string()],
        )];

        let result = merge_security_options(&config, &features);
        assert_eq!(result.security_opt, vec!["seccomp:unconfined"]);
    }

    #[test]
    fn test_security_opt_multiple_features() {
        // Test with 3 features, each adding security options
        let config = create_config(None, None, vec![], vec!["opt-config".to_string()]);
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec![],
                vec!["opt-f1".to_string()],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec![],
                vec!["opt-f2".to_string()],
            ),
            create_feature_with_security(
                "feature3",
                None,
                None,
                vec![],
                vec!["opt-f3".to_string()],
            ),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(
            result.security_opt,
            vec!["opt-config", "opt-f1", "opt-f2", "opt-f3"]
        );
    }

    #[test]
    fn test_security_opt_complex_values() {
        // Test with more complex security option values
        let config = create_config(
            None,
            None,
            vec![],
            vec!["seccomp=/path/to/profile.json".to_string()],
        );
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec![],
                vec!["apparmor=docker-default".to_string()],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec![],
                vec!["label=type:container_runtime_t".to_string()],
            ),
        ];

        let result = merge_security_options(&config, &features);
        assert_eq!(
            result.security_opt,
            vec![
                "seccomp=/path/to/profile.json",
                "apparmor=docker-default",
                "label=type:container_runtime_t"
            ]
        );
    }

    // ==================== Combined Tests ====================

    #[test]
    fn test_all_options_combined() {
        // Test merging all security options together
        let config = create_config(
            Some(false),
            Some(false),
            vec!["NET_ADMIN".to_string()],
            vec!["seccomp:unconfined".to_string()],
        );
        let features = vec![
            create_feature_with_security(
                "feature1",
                Some(true),
                Some(false),
                vec!["SYS_PTRACE".to_string()],
                vec!["apparmor:unconfined".to_string()],
            ),
            create_feature_with_security(
                "feature2",
                Some(false),
                Some(true),
                vec!["net_admin".to_string(), "NET_RAW".to_string()],
                vec!["label=disable".to_string()],
            ),
        ];

        let result = merge_security_options(&config, &features);

        // Privileged: OR logic - feature1 has Some(true)
        assert!(result.privileged);

        // Init: OR logic - feature2 has Some(true)
        assert!(result.init);

        // Cap_add: Union + deduplicate + uppercase
        assert_eq!(result.cap_add, vec!["NET_ADMIN", "SYS_PTRACE", "NET_RAW"]);

        // Security_opt: Union + deduplicate
        assert_eq!(
            result.security_opt,
            vec!["seccomp:unconfined", "apparmor:unconfined", "label=disable"]
        );
    }

    #[test]
    fn test_empty_config_empty_features() {
        // Test with completely empty inputs
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![];

        let result = merge_security_options(&config, &features);

        assert!(!result.privileged);
        assert!(!result.init);
        assert_eq!(result.cap_add, Vec::<String>::new());
        assert_eq!(result.security_opt, Vec::<String>::new());
    }

    #[test]
    fn test_config_only_all_options() {
        // Test with config only, no features
        let config = create_config(
            Some(true),
            Some(true),
            vec!["SYS_PTRACE".to_string(), "NET_ADMIN".to_string()],
            vec![
                "seccomp:unconfined".to_string(),
                "apparmor:unconfined".to_string(),
            ],
        );
        let features = vec![];

        let result = merge_security_options(&config, &features);

        assert!(result.privileged);
        assert!(result.init);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE", "NET_ADMIN"]);
        assert_eq!(
            result.security_opt,
            vec!["seccomp:unconfined", "apparmor:unconfined"]
        );
    }

    #[test]
    fn test_features_only_all_options() {
        // Test with features only, empty config
        let config = create_config(None, None, vec![], vec![]);
        let features = vec![
            create_feature_with_security(
                "feature1",
                Some(true),
                Some(true),
                vec!["SYS_PTRACE".to_string()],
                vec!["seccomp:unconfined".to_string()],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["NET_ADMIN".to_string()],
                vec!["apparmor:unconfined".to_string()],
            ),
        ];

        let result = merge_security_options(&config, &features);

        assert!(result.privileged);
        assert!(result.init);
        assert_eq!(result.cap_add, vec!["SYS_PTRACE", "NET_ADMIN"]);
        assert_eq!(
            result.security_opt,
            vec!["seccomp:unconfined", "apparmor:unconfined"]
        );
    }

    #[test]
    fn test_many_duplicates() {
        // Test with many duplicate capabilities and security options across multiple sources
        let config = create_config(
            None,
            None,
            vec![
                "SYS_PTRACE".to_string(),
                "NET_ADMIN".to_string(),
                "sys_ptrace".to_string(),
            ],
            vec![
                "seccomp:unconfined".to_string(),
                "apparmor:unconfined".to_string(),
                "seccomp:unconfined".to_string(),
            ],
        );
        let features = vec![
            create_feature_with_security(
                "feature1",
                None,
                None,
                vec!["net_admin".to_string(), "SYS_PTRACE".to_string()],
                vec![
                    "seccomp:unconfined".to_string(),
                    "label=disable".to_string(),
                ],
            ),
            create_feature_with_security(
                "feature2",
                None,
                None,
                vec!["NET_ADMIN".to_string(), "NET_RAW".to_string()],
                vec![
                    "apparmor:unconfined".to_string(),
                    "label=disable".to_string(),
                ],
            ),
        ];

        let result = merge_security_options(&config, &features);

        // Capabilities should be deduplicated and uppercased
        assert_eq!(result.cap_add, vec!["SYS_PTRACE", "NET_ADMIN", "NET_RAW"]);

        // Security options should be deduplicated (preserving first occurrence)
        assert_eq!(
            result.security_opt,
            vec!["seccomp:unconfined", "apparmor:unconfined", "label=disable"]
        );
    }

    #[test]
    fn test_merged_security_options_to_docker_args() {
        // Test with all options enabled
        let options = MergedSecurityOptions {
            privileged: true,
            init: true,
            cap_add: vec!["SYS_PTRACE".to_string(), "NET_ADMIN".to_string()],
            security_opt: vec!["seccomp:unconfined".to_string()],
        };

        let args = options.to_docker_args();

        // Should contain --privileged
        assert!(args.contains(&"--privileged".to_string()));

        // Should contain --init
        assert!(args.contains(&"--init".to_string()));

        // Should contain capabilities in single-arg format
        assert!(args.contains(&"--cap-add=SYS_PTRACE".to_string()));
        assert!(args.contains(&"--cap-add=NET_ADMIN".to_string()));

        // Should contain security options in single-arg format
        assert!(args.contains(&"--security-opt=seccomp:unconfined".to_string()));
    }

    #[test]
    fn test_merged_security_options_to_docker_args_init_only() {
        // Test with only init enabled
        let options = MergedSecurityOptions {
            privileged: false,
            init: true,
            cap_add: vec![],
            security_opt: vec![],
        };

        let args = options.to_docker_args();

        // Should contain --init
        assert!(args.contains(&"--init".to_string()));

        // Should NOT contain --privileged
        assert!(!args.contains(&"--privileged".to_string()));

        // Should be only --init
        assert_eq!(args, vec!["--init"]);
    }

    #[test]
    fn test_merged_security_options_to_docker_args_none() {
        // Test with no options enabled
        let options = MergedSecurityOptions::default();

        let args = options.to_docker_args();

        // Should be empty
        assert!(args.is_empty());
    }
}

#[cfg(test)]
mod entrypoint_tests {
    use super::*;

    /// Helper to create a ResolvedFeature with an optional entrypoint.
    fn make_feature(id: &str, entrypoint: Option<&str>) -> ResolvedFeature {
        ResolvedFeature {
            options_form: Default::default(),
            id: id.to_string(),
            source: format!("test://features/{}", id),
            options: HashMap::new(),
            metadata: FeatureMetadata {
                id: id.to_string(),
                entrypoint: entrypoint.map(|s| s.to_string()),
                ..Default::default()
            },
        }
    }

    // ==================== T037: build_entrypoint_chain tests ====================

    fn chain(eps: &[&str]) -> EntrypointChain {
        EntrypointChain::new(eps.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn test_build_entrypoint_chain_no_entrypoints() {
        let features: Vec<ResolvedFeature> = vec![];
        let result = build_entrypoint_chain(&features, None);
        assert_eq!(result, EntrypointChain::default());
        assert!(result.is_empty());
    }

    #[test]
    fn test_build_entrypoint_chain_single_feature_entrypoint() {
        let features = vec![make_feature("node", Some("/usr/local/share/node-init.sh"))];
        let result = build_entrypoint_chain(&features, None);
        assert_eq!(result, chain(&["/usr/local/share/node-init.sh"]));
    }

    #[test]
    fn test_build_entrypoint_chain_single_config_entrypoint() {
        let features: Vec<ResolvedFeature> = vec![];
        let result = build_entrypoint_chain(&features, Some("/docker-entrypoint.sh"));
        assert_eq!(result, chain(&["/docker-entrypoint.sh"]));
    }

    #[test]
    fn test_build_entrypoint_chain_multiple_feature_entrypoints() {
        let features = vec![
            make_feature("feature-a", Some("/f-a/init.sh")),
            make_feature("feature-b", Some("/f-b/init.sh")),
        ];
        let result = build_entrypoint_chain(&features, None);
        assert_eq!(result, chain(&["/f-a/init.sh", "/f-b/init.sh"]));
    }

    #[test]
    fn test_build_entrypoint_chain_features_and_config() {
        // Feature first, config last
        let features = vec![make_feature("git", Some("/git/init.sh"))];
        let result = build_entrypoint_chain(&features, Some("/config-entrypoint.sh"));
        assert_eq!(result, chain(&["/git/init.sh", "/config-entrypoint.sh"]));
    }

    #[test]
    fn test_build_entrypoint_chain_skips_features_without_entrypoint() {
        let features = vec![
            make_feature("first", Some("/first/init.sh")),
            make_feature("middle", None),
            make_feature("last", Some("/last/init.sh")),
        ];
        let result = build_entrypoint_chain(&features, None);
        assert_eq!(result, chain(&["/first/init.sh", "/last/init.sh"]));
    }

    #[test]
    fn test_build_entrypoint_chain_all_features_no_entrypoints_with_config() {
        let features = vec![make_feature("no-ep-1", None), make_feature("no-ep-2", None)];
        let result = build_entrypoint_chain(&features, Some("/config-ep.sh"));
        assert_eq!(result, chain(&["/config-ep.sh"]));
    }
}

/// Compute a canonical feature id with no version information.
///
/// Strips version tags (`:version`) and digest references (`@sha256:...`) from feature references.
///
/// # Examples
///
/// ```
/// use deacon_core::features::canonical_feature_id;
///
/// // Tag reference
/// let ref_with_tag = "ghcr.io/devcontainers/features/node:1.2.3";
/// assert_eq!(canonical_feature_id(ref_with_tag), "ghcr.io/devcontainers/features/node");
///
/// // Digest reference
/// let ref_with_digest = "ghcr.io/devcontainers/features/node@sha256:abcd1234";
/// assert_eq!(canonical_feature_id(ref_with_digest), "ghcr.io/devcontainers/features/node");
///
/// // No version
/// let ref_no_version = "ghcr.io/devcontainers/features/node";
/// assert_eq!(canonical_feature_id(ref_no_version), "ghcr.io/devcontainers/features/node");
/// ```
pub fn canonical_feature_id(reference: &str) -> String {
    // If contains '@', split there first
    if let Some(idx) = reference.find('@') {
        return reference[..idx].to_string();
    }

    // Otherwise, we need to strip a tag if present. Tags are separated by ':' but registry hostnames
    // may contain ':' for ports. We decide based on the position of the last '/' vs last ':'
    let last_slash = reference.rfind('/');
    let last_colon = reference.rfind(':');

    if let (Some(slash_idx), Some(colon_idx)) = (last_slash, last_colon) {
        if colon_idx > slash_idx {
            // colon after last slash -> this is a tag separator
            return reference[..colon_idx].to_string();
        }
    }

    // No digest or tag detected; return as-is
    reference.to_string()
}

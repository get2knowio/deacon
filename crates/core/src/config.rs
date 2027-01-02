//! Configuration resolution and parsing
//!
//! This module handles devcontainer.json parsing following the Development Containers Specification.
//! It supports JSON-with-comments (JSONC) parsing via the `crate::jsonc` adapter so that
//! comments and trailing commas commonly found in devcontainer configuration files are
//! accepted.
//!
//! The configuration model mirrors the subset of fields needed for early implementation,
//! with full type safety for known fields and flexibility for future extensions.
//!
//! ## Configuration Resolution Workflow
//!
//! The configuration resolution follows the workflow outlined in the CLI specification:
//! 1. Load base configuration from devcontainer.json/devcontainer.jsonc
//! 2. Parse and validate known fields
//! 3. Log unknown fields at DEBUG level for future compatibility
//! 4. Apply basic validation rules
//! 5. Return strongly typed configuration
//!
//! ## References
//!
//! This implementation aligns with the [Development Containers Specification](https://containers.dev/implementors/spec/)
//! and follows the configuration resolution workflow defined in the CLI specification.

use crate::container_env_probe::ContainerProbeMode;
use crate::errors::{ConfigError, DeaconError, Result};
use crate::features::canonical_feature_id;
use crate::strict::Strictness;
use crate::variable::{SubstitutionContext, SubstitutionReport, VariableSubstitution};
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tracing::{debug, instrument, warn};

/// Maximum allowed depth of the extends chain; deeper chains almost certainly
/// indicate a config bug (a cycle or an unbounded include graph). Note that
/// `extends` is a deacon capability *ahead of* the reference CLI — the
/// reference does not implement it (see the field docs on
/// [`DevContainerConfig::extends`]) — so this bound is deacon's own, not a
/// mirror of upstream behavior.
const MAX_EXTENDS_DEPTH: usize = 32;

/// The value the borrowing accessors hand back for an unauthored object-shaped
/// property, so a reader can treat "absent" and "empty" alike without the field
/// itself losing the distinction.
static EMPTY_OBJECT: LazyLock<serde_json::Value> =
    LazyLock::new(|| serde_json::Value::Object(serde_json::Map::new()));

/// Empty map handed back by [`DevContainerConfig::container_env`].
static EMPTY_STRING_MAP: LazyLock<IndexMap<String, String>> = LazyLock::new(IndexMap::new);

/// Empty map handed back by [`DevContainerConfig::remote_env`].
static EMPTY_OPTIONAL_STRING_MAP: LazyLock<IndexMap<String, Option<String>>> =
    LazyLock::new(IndexMap::new);

/// Empty map handed back by [`DevContainerConfig::ports_attributes`].
static EMPTY_PORT_ATTRIBUTES: LazyLock<HashMap<String, PortAttributes>> =
    LazyLock::new(HashMap::new);

/// Human-readable name for a JSON value's type, for type-mismatch diagnostics.
fn json_type_name(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// Deserialize a field that the spec defines as a `map<string, …>`, rejecting
/// any non-object value.
///
/// `features` and `customizations` are stored as raw `serde_json::Value` for
/// flexibility, but the spec shape is an object. Accepting a bare string (or
/// array/number) here would silently carry an invalid config downstream, where
/// it surfaces as a confusing late error. We instead fail fast with a precise
/// message — the same strictness `forwardPorts` (a typed `Vec`) already enforces.
/// This keeps deacon's type-checking *consistent* across modeled fields.
///
/// Only invoked when the key is *present*: an absent key takes the field's
/// `default` (`None`) without reaching here, which is what preserves the
/// authored-empty vs omitted distinction (#398). A present `null` is still a
/// type error, exactly as it was before the field became optional.
fn deserialize_optional_object_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<serde_json::Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_object() {
        Ok(Some(value))
    } else {
        Err(serde::de::Error::custom(format!(
            "expected an object (map), found {}",
            json_type_name(&value)
        )))
    }
}

/// Combine two optional collection properties, staying `None` when neither side
/// authored one.
///
/// Merging is where the authored-vs-absent distinction is easiest to lose: a
/// straight `union(base.cap_add(), overlay.cap_add())` returns an empty `Vec`
/// when neither config wrote `capAdd`, and storing that as `Some(vec![])` would
/// make `read-configuration` emit a key nobody wrote (#398). Wrapping the
/// combination in this guard keeps the merged config as silent as its inputs.
fn combine_if_authored<T, U>(
    base: &Option<T>,
    overlay: &Option<T>,
    combine: impl FnOnce() -> U,
) -> Option<U> {
    (base.is_some() || overlay.is_some()).then(combine)
}

/// Every top-level property the pinned dev container schema allows (#921).
///
/// The union of the top-level `properties` reachable from the root of
/// `parity/spec/c95ffeed/devContainer.base.schema.json` (spec commit
/// `c95ffeed`) through its `oneOf`/`allOf`/`$ref` branches: `devContainerCommon`,
/// `nonComposeBase`, `imageContainer`, `dockerfileContainer` and
/// `composeContainer`. That schema closes the top level with
/// `"unevaluatedProperties": false`. The combined `devContainer.schema.json`
/// adds the VS Code and Codespaces schemas through `allOf`, but an
/// `unevaluatedProperties` inside the referenced base schema only sees what the
/// base itself evaluates, so their top-level `codespaces`, `settings`,
/// `extensions` and `devPort` are NOT allowed by the combined schema either
/// (measured with a 2019-09 validator; the latter three are migrated into
/// `customizations.vscode` before this check anyway, #486).
///
/// `additionalProperties` is listed because the schema itself declares a
/// PROPERTY by that name in `devContainerCommon` (an object), not because it is
/// the JSON-Schema keyword. Kept in sync with the pinned file by
/// `schema_top_level_properties_match_the_pinned_schema`.
pub const SCHEMA_TOP_LEVEL_PROPERTIES: &[&str] = &[
    "$schema",
    "additionalProperties",
    "appPort",
    "build",
    "capAdd",
    "containerEnv",
    "containerUser",
    "context",
    "customizations",
    "dockerComposeFile",
    "dockerFile",
    "features",
    "forwardPorts",
    "hostRequirements",
    "image",
    "init",
    "initializeCommand",
    "mounts",
    "name",
    "onCreateCommand",
    "otherPortsAttributes",
    "overrideCommand",
    "overrideFeatureInstallOrder",
    "portsAttributes",
    "postAttachCommand",
    "postCreateCommand",
    "postStartCommand",
    "privileged",
    "remoteEnv",
    "remoteUser",
    "runArgs",
    "runServices",
    "secrets",
    "securityOpt",
    "service",
    "shutdownAction",
    "updateContentCommand",
    "updateRemoteUserUID",
    "userEnvProbe",
    "waitFor",
    "workspaceFolder",
    "workspaceMount",
];

/// Top-level properties deacon understands that the pinned schema does not
/// declare: `extends` (the configuration-inheritance extension; see
/// `ext-extends-resolution`). Never warned about or rejected as unknown.
pub const DEACON_TOP_LEVEL_EXTENSIONS: &[&str] = &["extends"];

/// [`Strictness::tolerate`], but warning at most once per process for a message.
///
/// A subcommand can read the same document more than once (`read-configuration`
/// re-reads the entry file for its `configuration` block; an extends chain can
/// reach one file twice), and the contract is ONE warning per mistake (#916).
pub(crate) fn tolerate_once(
    strictness: Strictness,
    message: String,
) -> std::result::Result<(), crate::strict::StrictViolation> {
    static WARNED: LazyLock<std::sync::Mutex<HashSet<String>>> =
        LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));
    if !strictness.is_strict() {
        let first = WARNED
            .lock()
            .map(|mut warned| warned.insert(message.clone()))
            .unwrap_or(true);
        if !first {
            return Ok(());
        }
    }
    strictness.tolerate(message)
}

/// How the reference's `mergeConfiguration` (`src/spec-node/imageMetadata.ts`, 0.93.0)
/// reads one top-level property off the `devcontainer.metadata` entries, the
/// configuration's own entry last (#1116). It never types an entry, so these rules
/// apply to a wrong-typed value as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataMergeRule {
    /// `imageMetadata.some(entry => entry.X)`: `init`, `privileged`.
    Any,
    /// `reversed.find(entry => typeof entry.X === 'boolean')`: `overrideCommand`,
    /// `updateRemoteUserUID`.
    LastBoolean,
    /// `reversed.find(entry => entry.X)`, the last truthy value: `waitFor`,
    /// `remoteUser`, `containerUser`, `userEnvProbe`, `otherPortsAttributes`,
    /// `shutdownAction`.
    LastTruthy,
    /// Combined or collected from every entry (`[].concat`, `Object.assign`, the
    /// plural lifecycle arrays, `customizations`, `mergeHostRequirements`). A
    /// configuration's set-aside value is folded in by the reporting layer
    /// (`merge_set_aside_array_properties`), which needs the other entries' values kept.
    Combined,
    /// Not read off the entries: the `{...config}` spread, so the configuration's own
    /// value stands whole.
    ConfigOnly,
}

impl MetadataMergeRule {
    /// The rule for the modelled top-level property `key`; `None` for an unmodelled key,
    /// which is passthrough data and deep-merges.
    fn of(key: &str) -> Option<Self> {
        Some(match key {
            "init" | "privileged" => Self::Any,
            "overrideCommand" | "updateRemoteUserUID" => Self::LastBoolean,
            "waitFor"
            | "remoteUser"
            | "containerUser"
            | "userEnvProbe"
            | "otherPortsAttributes"
            | "shutdownAction" => Self::LastTruthy,
            "forwardPorts"
            | "capAdd"
            | "securityOpt"
            | "mounts"
            | "containerEnv"
            | "remoteEnv"
            | "portsAttributes"
            | "customizations"
            | "hostRequirements"
            | "onCreateCommand"
            | "updateContentCommand"
            | "postCreateCommand"
            | "postStartCommand"
            | "postAttachCommand" => Self::Combined,
            _ if SCHEMA_TOP_LEVEL_PROPERTIES.contains(&key) => Self::ConfigOnly,
            _ => return None,
        })
    }
}

/// Drop a passthrough entry that a typed property of the same name now shadows.
///
/// In default mode a modelled property that does not type is kept verbatim in
/// `extra` under its own name (#916). Once a merge has also produced a TYPED
/// value for that name, both would serialize under one key; the typed value is
/// the one deacon acts on, so it is the one kept.
fn drop_shadowed_extra(config: &mut DevContainerConfig) {
    if config.extra.is_empty() {
        return;
    }
    let extra = std::mem::take(&mut config.extra);
    let typed_keys: HashSet<String> = match serde_json::to_value(&*config) {
        Ok(serde_json::Value::Object(typed)) => typed.keys().cloned().collect(),
        _ => HashSet::new(),
    };
    config.extra = extra
        .into_iter()
        .filter(|(key, _)| !typed_keys.contains(key))
        .collect();
}

/// Deep-merge two flattened "extra" maps of unmodeled fields, with the overlay
/// winning on conflicting keys. Nested objects merge recursively (mirroring how
/// `features`/`customizations` deep-merge); all other values are replaced. Used
/// to preserve forward-compatible unknown fields through the merge chain instead
/// of dropping them.
fn merge_extra_maps(
    base: &serde_json::Map<String, serde_json::Value>,
    overlay: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut result = base.clone();
    for (key, overlay_val) in overlay {
        match (result.get(key), overlay_val) {
            (Some(serde_json::Value::Object(base_obj)), serde_json::Value::Object(overlay_obj)) => {
                result.insert(
                    key.clone(),
                    serde_json::Value::Object(merge_extra_maps(base_obj, overlay_obj)),
                );
            }
            _ => {
                result.insert(key.clone(), overlay_val.clone());
            }
        }
    }
    result
}

/// Port specification that can be either a number or a string.
///
/// Supports port numbers (e.g., 3000) and port mappings (e.g., "3000:3000").
/// For now, stores the original value for future parsing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PortSpec {
    /// Port number
    Number(u16),
    /// Port string (for mappings like "3000:3000" or just "3000")
    String(String),
}

impl PortSpec {
    /// Parse a port specification string into a PortSpec.
    ///
    /// Accepts:
    /// - Simple port numbers: "8080" -> PortSpec::Number(8080)
    /// - Port mappings: "8080:3000" -> PortSpec::String("8080:3000")
    ///
    /// Returns an error for invalid formats.
    ///
    /// # Examples
    ///
    /// ```
    /// use deacon_core::config::PortSpec;
    ///
    /// // Parse a simple port number
    /// let spec = PortSpec::parse("8080").unwrap();
    /// assert!(matches!(spec, PortSpec::Number(8080)));
    ///
    /// // Parse a port mapping
    /// let spec = PortSpec::parse("8080:3000").unwrap();
    /// assert!(matches!(spec, PortSpec::String(ref s) if s == "8080:3000"));
    ///
    /// // Invalid port
    /// assert!(PortSpec::parse("invalid").is_err());
    /// ```
    pub fn parse(spec: &str) -> std::result::Result<Self, String> {
        if spec.contains(':') {
            // Port mapping format: "HOST:CONTAINER"
            let parts: Vec<&str> = spec.split(':').collect();
            if parts.len() != 2 {
                return Err(format!(
                    "Invalid port mapping format '{}': expected HOST:CONTAINER",
                    spec
                ));
            }
            // Validate both parts are valid port numbers
            parts[0].parse::<u16>().map_err(|_| {
                format!(
                    "Invalid host port '{}' in port mapping '{}'",
                    parts[0], spec
                )
            })?;
            parts[1].parse::<u16>().map_err(|_| {
                format!(
                    "Invalid container port '{}' in port mapping '{}'",
                    parts[1], spec
                )
            })?;
            Ok(PortSpec::String(spec.to_string()))
        } else {
            // Simple port number
            spec.parse::<u16>()
                .map(PortSpec::Number)
                .map_err(|_| format!("Invalid port number '{}'", spec))
        }
    }

    /// Get the primary port number from this specification.
    /// For strings like "3000:8080", returns the first port (3000).
    /// For numbers, returns the number directly.
    pub fn primary_port(&self) -> Option<u16> {
        match self {
            PortSpec::Number(port) => Some(*port),
            PortSpec::String(s) => {
                // Try to parse as number first
                if let Ok(port) = s.parse::<u16>() {
                    return Some(port);
                }
                // Try to parse as port mapping (e.g., "3000:8080")
                if let Some(first_part) = s.split(':').next() {
                    first_part.parse::<u16>().ok()
                } else {
                    None
                }
            }
        }
    }

    /// Get the string representation of this port spec for validation.
    pub fn as_string(&self) -> String {
        match self {
            PortSpec::Number(port) => port.to_string(),
            PortSpec::String(s) => s.clone(),
        }
    }
}

/// Application port(s) to publish for the container.
///
/// Per the containers.dev spec, `appPort` may be a single port (number or
/// `HOST:CONTAINER` string) or an array of ports. Both shapes are accepted and
/// normalized via [`AppPort::specs`]; serialization round-trips the original
/// shape (a single value stays a scalar, an array stays an array).
///
/// Reference: [Port Configuration - appPort](https://containers.dev/implementors/json_reference/#app-port)
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum AppPort {
    /// A single port (number or `HOST:CONTAINER` string).
    Single(PortSpec),
    /// A list of ports.
    Multiple(Vec<PortSpec>),
}

impl AppPort {
    /// View the configured port(s) as a slice, regardless of whether the source
    /// JSON was a single value or an array.
    pub fn specs(&self) -> &[PortSpec] {
        match self {
            AppPort::Single(spec) => std::slice::from_ref(spec),
            AppPort::Multiple(specs) => specs.as_slice(),
        }
    }
}

/// Action to take when a port is auto-forwarded.
///
/// A closed enum, but only the VALUE is judged, never the object around it. The
/// reference substitutes the whole document before anything reads it, so
/// `"${localEnv:X}"` is valid when `X` names a valid action; and it echoes a value
/// outside the enum as written. Any string that names no action is therefore typed as
/// [`OnAutoForward::Unresolved`] — a template at load, which substitution replaces
/// with the action it names, or a literal such as `"bogus"`. Either way the rest of
/// `portsAttributes` / `otherPortsAttributes` stays typed, and the value gets its one
/// finding once substituted ([`ConfigLoader::validate_substituted`]). A value that is
/// not a string is still a typing error. Serialized as the string it was written as.
#[derive(Debug, Clone, PartialEq)]
pub enum OnAutoForward {
    /// Do nothing when port is auto-forwarded
    Silent,
    /// Show a notification when port is auto-forwarded
    Notify,
    /// Open the port in a browser every time it is auto-forwarded
    OpenBrowser,
    /// Open the port in a browser only the first time it is auto-forwarded
    OpenBrowserOnce,
    /// Open the port in a preview panel when auto-forwarded
    OpenPreview,
    /// Ignore the port (don't auto-forward)
    Ignore,
    /// A string that names no action: a template at load, a literal outside the
    /// enum, or what a template substituted to when that is not an action. Kept as
    /// written, as the reference keeps it; no action is taken for it, and
    /// [`ConfigLoader::validate_substituted`] reports it once it holds no `${`.
    Unresolved(String),
}

impl OnAutoForward {
    /// The spec's values, in the schema's order (`devContainer.base.schema.json:102-109`).
    pub const NAMES: &'static [&'static str] = &[
        "silent",
        "notify",
        "openBrowser",
        "openBrowserOnce",
        "openPreview",
        "ignore",
    ];

    /// The action a spec value names.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "silent" => Self::Silent,
            "notify" => Self::Notify,
            "openBrowser" => Self::OpenBrowser,
            "openBrowserOnce" => Self::OpenBrowserOnce,
            "openPreview" => Self::OpenPreview,
            "ignore" => Self::Ignore,
            _ => return None,
        })
    }

    /// The value as written.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Silent => "silent",
            Self::Notify => "notify",
            Self::OpenBrowser => "openBrowser",
            Self::OpenBrowserOnce => "openBrowserOnce",
            Self::OpenPreview => "openPreview",
            Self::Ignore => "ignore",
            Self::Unresolved(text) => text,
        }
    }

    /// What a substituted value is: the action it names, or itself, unresolved.
    fn from_substituted(text: String) -> Self {
        Self::from_name(&text).unwrap_or(Self::Unresolved(text))
    }
}

impl Serialize for OnAutoForward {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for OnAutoForward {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(Self::from_substituted(text))
    }
}

/// Attributes for port configuration.
///
/// Defines how ports should be handled when forwarded, including
/// labeling, auto-forward behavior, and preview options.
///
/// Unset fields are NOT serialized. The reference echoes back exactly the keys the author
/// wrote, so emitting `"protocol": null` for a field nobody mentioned made every
/// `portsAttributes` / `otherPortsAttributes` comparison diverge on six paths at once
/// (#376). The top-level analogue — deacon serializing explicit nulls across
/// `DevContainerConfig` — is a separate, much larger change tracked at
/// specs/023-migrate-parity-to-conformance/tasks.md#T111 and absorbed meanwhile by the
/// harness's `drop_absent_optional` rule; that rule does not reach INTO a nested object,
/// which is why this one had to be fixed at the source.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortAttributes {
    /// Human-readable label for the port
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,

    /// Action to take when the port is auto-forwarded
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_auto_forward: Option<OnAutoForward>,

    /// Protocol hint for forwarded ports (`http` or `https`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,

    /// Whether to open a preview of the port automatically
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_preview: Option<bool>,

    /// Whether to require a specific local port for forwarding
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_local_port: Option<bool>,

    /// Whether tools should try to elevate privileges for low local ports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevate_if_needed: Option<bool>,

    /// Description of what this port is used for
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Custom deserializer for extends field that handles both string and array of strings
fn deserialize_extends<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;

    let value: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(vec![s])),
        Some(serde_json::Value::Array(arr)) => {
            let mut result = Vec::new();
            for item in arr {
                match item {
                    serde_json::Value::String(s) => result.push(s),
                    _ => return Err(D::Error::custom("extends array must contain only strings")),
                }
            }
            Ok(Some(result))
        }
        Some(_) => Err(D::Error::custom(
            "extends must be a string or array of strings",
        )),
    }
}

/// Custom serializer for the `extends` field.
///
/// Mirrors the reference CLI's read-configuration output, which emits a single
/// extends target as a bare string (`"./base.json"`) and multiple targets as an
/// array. Paired with `skip_serializing_if = "Option::is_none"` so `extends`
/// never appears as `null`.
fn serialize_extends<S>(
    value: &Option<Vec<String>>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match value {
        None => serializer.serialize_none(),
        Some(v) if v.len() == 1 => serializer.serialize_str(&v[0]),
        Some(v) => serializer.collect_seq(v.iter()),
    }
}

/// Configuration file location information
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLocation {
    /// Path to the configuration file
    pub path: PathBuf,
    /// Whether the file exists
    pub exists: bool,
}

impl ConfigLocation {
    /// Create a new ConfigLocation
    pub fn new(path: PathBuf) -> Self {
        let exists = path.exists();
        Self { path, exists }
    }

    /// Get the path as a reference
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Check if the configuration file exists
    pub fn exists(&self) -> bool {
        self.exists
    }
}

/// Result of devcontainer configuration discovery.
///
/// Represents the three possible outcomes when searching for
/// devcontainer.json across the three priority locations:
/// 1. `.devcontainer/devcontainer.json` or `.devcontainer/devcontainer.jsonc`
/// 2. `.devcontainer.json` or `.devcontainer.jsonc`
/// 3. Named config folders: `.devcontainer/<name>/devcontainer.json(c)`
///
/// # Invariants
///
/// - `Multiple` always contains 2+ paths, sorted alphabetically by subdirectory name
/// - `Single` path always exists on disk at time of construction
/// - `None` default path does NOT exist on disk
#[derive(Debug, Clone, PartialEq)]
pub enum DiscoveryResult {
    /// Exactly one configuration file was found.
    /// Contains the absolute path to the discovered config file.
    Single(PathBuf),

    /// Multiple configuration files were found at the named config level.
    /// Contains all discovered paths, sorted alphabetically by subdirectory name.
    /// The caller should present these to the user and require explicit selection.
    Multiple(Vec<PathBuf>),

    /// No configuration file was found at any search location.
    /// Contains the default/preferred path for error messaging
    /// (`.devcontainer/devcontainer.json`). The file does NOT exist.
    None(PathBuf),
}

/// System resource specification with support for units.
///
/// Supports numeric values with optional unit suffixes:
/// - CPU: number of cores (e.g., "2", "4")  
/// - Memory: bytes with units (e.g., "4GB", "512MB", "1024")
/// - Storage: bytes with units (e.g., "10GB", "500MB")
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ResourceSpec {
    /// Numeric value (interpreted as base unit)
    Number(f64),
    /// String with optional unit suffix
    String(String),
}

// Custom `Serialize` (rather than `#[derive]`) so that an integral numeric value
// round-trips as a JSON integer, not a float: serde_json's default `f64`
// serializer always emits a decimal point (`4` → `4.0`), which diverges from the
// reference CLI, which preserves the integer shape (issue #308). A non-integral
// value (e.g. `2.5` cores) still serializes as a float.
impl Serialize for ResourceSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            ResourceSpec::Number(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= i64::MIN as f64
                    && *n <= i64::MAX as f64 =>
            {
                serializer.serialize_i64(*n as i64)
            }
            ResourceSpec::Number(n) => serializer.serialize_f64(*n),
            ResourceSpec::String(s) => serializer.serialize_str(s),
        }
    }
}

impl ResourceSpec {
    /// Parse the resource specification to a numeric value in base units.
    ///
    /// For memory and storage, returns bytes.
    /// For CPU, returns number of cores.
    pub fn parse_bytes(&self) -> Result<u64> {
        match self {
            ResourceSpec::Number(n) => Ok(*n as u64),
            ResourceSpec::String(s) => parse_resource_string(s),
        }
    }

    /// Parse CPU cores from the resource specification.
    pub fn parse_cpu_cores(&self) -> Result<f64> {
        match self {
            ResourceSpec::Number(n) => Ok(*n),
            ResourceSpec::String(s) => s.parse::<f64>().map_err(|e| {
                ConfigError::Validation {
                    message: format!("Invalid CPU specification '{}': {}", s, e),
                }
                .into()
            }),
        }
    }
}

/// Host system requirements for the development environment.
///
/// Specifies minimum system resources required to run the development container.
/// All fields are optional - only specified requirements will be validated.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct HostRequirements {
    /// Minimum CPU cores required (e.g., "2", "4.0")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<ResourceSpec>,
    /// Minimum memory required (e.g., "4GB", "512MB")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<ResourceSpec>,
    /// Minimum storage space required (e.g., "10GB", "500MB")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<ResourceSpec>,
    /// GPU requirement. Supports boolean, string, or object forms per spec.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<serde_json::Value>,
}

impl HostRequirements {
    /// Whether any value is a template, known only once substituted.
    pub fn has_template(&self) -> bool {
        fn holds_template(value: &serde_json::Value) -> bool {
            match value {
                serde_json::Value::String(text) => text.contains("${"),
                serde_json::Value::Array(items) => items.iter().any(holds_template),
                serde_json::Value::Object(entries) => entries.values().any(holds_template),
                _ => false,
            }
        }
        [&self.cpus, &self.memory, &self.storage]
            .into_iter()
            .flatten()
            .any(|spec| matches!(spec, ResourceSpec::String(text) if text.contains("${")))
            || self.gpu.as_ref().is_some_and(holds_template)
    }
}

/// One document's `hostRequirements`, kept through an `extends` merge
/// ([`DevContainerConfig::host_requirements_layers`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HostRequirementsLayer {
    /// The document's value; substituted with the rest of the configuration.
    pub requirements: HostRequirements,
    /// Whether a value held a template at load. Only such a layer is judged against
    /// the schema after substitution; the others were judged as written.
    pub templated: bool,
}

/// Parse a resource string with unit suffix to bytes.
///
/// Unit semantics align with upstream `devcontainers/cli` `parseBytes`
/// (`src/spec-node/imageMetadata.ts`): the short suffixes `kb`/`mb`/`gb`/`tb` are
/// **binary** (powers of 1024), matching how Docker, Linux memory limits, and the
/// reference CLI interpret them. `B` (raw bytes) and the explicit-binary aliases
/// `KiB`/`MiB`/`GiB`/`TiB` are accepted as a superset for clarity. Suffixes are
/// case-insensitive.
///
/// Examples:
/// - `"4GB"` → `4 * 2^30 = 4_294_967_296`
/// - `"512MB"` → `512 * 2^20 = 536_870_912`
/// - `"1GiB"` → `1 * 2^30 = 1_073_741_824` (same as `1GB`)
/// - `"4"` → `4` (raw bytes)
fn parse_resource_string(s: &str) -> Result<u64> {
    let s = s.trim();

    // Try to parse as plain number first
    if let Ok(n) = s.parse::<f64>() {
        return Ok(n as u64);
    }

    // Extract number and unit
    static RESOURCE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(\d+(?:\.\d+)?)\s*([a-zA-Z]+)$").expect("static regex")
    });
    let captures = RESOURCE
        .captures(s)
        .ok_or_else(|| ConfigError::Validation {
            message: format!("Invalid resource format: {}", s),
        })?;

    let number: f64 = captures[1].parse().map_err(|e| ConfigError::Validation {
        message: format!("Invalid number in resource specification '{}': {}", s, e),
    })?;
    let unit = captures[2].to_lowercase();

    // Per upstream `parseBytes`: kb/mb/gb/tb are 1024-based.
    // The kib/mib/gib/tib aliases are kept for callers that prefer the explicit form.
    let multiplier: u64 = match unit.as_str() {
        "b" => 1,
        "kb" | "kib" => 1_024,
        "mb" | "mib" => 1_024 * 1_024,
        "gb" | "gib" => 1_024_u64.pow(3),
        "tb" | "tib" => 1_024_u64.pow(4),
        _ => {
            return Err(ConfigError::Validation {
                message: format!("Unknown unit: {}", unit),
            }
            .into());
        }
    };

    Ok((number * multiplier as f64) as u64)
}

/// The five container lifecycle hooks a single metadata layer can contribute.
///
/// Carried by [`DevContainerConfig::metadata_lifecycle_layers`] so that a
/// lower-precedence layer's hooks survive the merge that last-wins every other
/// property. Deliberately holds ONLY the hooks: it is not a partial
/// configuration, and nesting a `DevContainerConfig` here would invite a layer
/// stack inside a layer stack.
///
/// `initializeCommand` is absent on purpose — it is a HOST-side hook that runs
/// before the container exists, so an image label cannot contribute one, and the
/// spec's Merge Logic table does not list it among the collected properties.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LifecycleHookLayer {
    /// `onCreateCommand` contributed by this layer.
    pub on_create_command: Option<serde_json::Value>,
    /// `updateContentCommand` contributed by this layer.
    pub update_content_command: Option<serde_json::Value>,
    /// `postCreateCommand` contributed by this layer.
    pub post_create_command: Option<serde_json::Value>,
    /// `postStartCommand` contributed by this layer.
    pub post_start_command: Option<serde_json::Value>,
    /// `postAttachCommand` contributed by this layer.
    pub post_attach_command: Option<serde_json::Value>,
    /// The contributing metadata entry's `id`: a Feature's entry records the
    /// Feature's id as authored, the configuration's own entry has none. Only
    /// attribution (the `Running the <hook> from Feature '<id>'...` header); it
    /// is never compared, merged or written back.
    pub origin: Option<String>,
}

impl LifecycleHookLayer {
    /// Snapshot the lifecycle hooks a configuration declares, empty ones included.
    pub fn of(config: &DevContainerConfig) -> Self {
        Self {
            on_create_command: config.on_create_command.clone(),
            update_content_command: config.update_content_command.clone(),
            post_create_command: config.post_create_command.clone(),
            post_start_command: config.post_start_command.clone(),
            post_attach_command: config.post_attach_command.clone(),
            origin: None,
        }
    }

    /// Lift the lifecycle hooks a partial configuration declares into a layer.
    ///
    /// Returns `None` when the configuration declares no hook at all, so a
    /// metadata entry that only carries `remoteUser` (the common
    /// `mcr.microsoft.com/devcontainers/*` base-image shape) contributes no
    /// layer rather than an empty one.
    pub fn from_config(config: &DevContainerConfig) -> Option<Self> {
        let mut layer = Self::of(config);
        if layer == Self::default() {
            return None;
        }
        layer.origin = config
            .extra
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Some(layer)
    }

    /// Write these hooks back over a configuration's five singular hook fields.
    ///
    /// Used to restore a config's OWN hooks after a merge that folded
    /// lower-precedence layers in: those layers' hooks belong in
    /// [`DevContainerConfig::metadata_lifecycle_layers`], and leaving a copy in
    /// the singular fields as well would run them twice.
    pub fn apply_to(self, config: &mut DevContainerConfig) {
        config.on_create_command = self.on_create_command;
        config.update_content_command = self.update_content_command;
        config.post_create_command = self.post_create_command;
        config.post_start_command = self.post_start_command;
        config.post_attach_command = self.post_attach_command;
    }
}

/// DevContainer configuration structure following the Development Containers Specification.
///
/// This struct represents the subset of fields needed for early implementation, mirroring
/// the configuration schema defined at containers.dev.
///
/// Optional arrays default to empty vectors and maps default to empty hash maps for
/// ergonomic usage. Features and customizations are kept as raw `serde_json::Value`
/// for initial implementation flexibility.
///
/// ## References
///
/// - [DevContainer Configuration Reference](https://containers.dev/implementors/json_reference/)
/// - [Container Configuration](https://containers.dev/implementors/json_reference/#container-configuration)
/// - [Lifecycle Commands](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevContainerConfig {
    /// Paths to extend from. Can be a single path or array of paths.
    ///
    /// **Ahead-of-spec, intentional divergence from the reference CLI.**
    /// `extends` is *not* part of the finalized containers.dev configuration
    /// reference (there is no `#extends` anchor there); it is the in-flight
    /// spec proposal [devcontainers/spec#22]. deacon implements it eagerly —
    /// the full chain is resolved and merged (base-first, child-wins) for
    /// `up`, `build`, `read-configuration --include-merged-configuration`,
    /// `outdated`, `set-up`, and `upgrade`. The reference CLI does **not**
    /// resolve `extends` at all: `read-configuration` echoes the field
    /// literally, and `up`/`build` fail to find an image because they never
    /// follow it. This is therefore a deliberate deacon capability, **not** a
    /// parity guarantee — see `ext-extends-resolution` in
    /// `parity/ALLOWLIST.json` and `docs/DIFFERENTIATORS.md`. Tracked by
    /// issue #297.
    ///
    /// [devcontainers/spec#22]: https://github.com/devcontainers/spec/issues/22
    #[serde(
        default,
        deserialize_with = "deserialize_extends",
        serialize_with = "serialize_extends",
        skip_serializing_if = "Option::is_none"
    )]
    pub extends: Option<Vec<String>>,

    /// Human-readable name for the development container.
    ///
    /// Reference: [Container Configuration - name](https://containers.dev/implementors/json_reference/#name)
    ///
    /// An authored `"name": null` — schema-invalid, since the schema types this as a
    /// string — loads as `None`, exactly like an omission; the `null` itself is kept
    /// on [`Self::authored_nulls`] and echoed by `read-configuration`, as the reference
    /// does for every property (#916).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Container image to use.
    ///
    /// Reference: [Container Configuration - image](https://containers.dev/implementors/json_reference/#image)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,

    /// Path to Dockerfile relative to devcontainer.json.
    ///
    /// Reference: [Container Configuration - dockerFile](https://containers.dev/implementors/json_reference/#dockerfile)
    #[serde(rename = "dockerFile", skip_serializing_if = "Option::is_none")]
    pub dockerfile: Option<String>,

    /// Build configuration when using a Dockerfile.
    ///
    /// Reference: [Container Configuration - build](https://containers.dev/implementors/json_reference/#build)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<serde_json::Value>,

    /// Docker Compose file(s) to use for multi-container environments.
    ///
    /// Can be a single file path or an array of file paths.
    /// Reference: [Container Configuration - dockerComposeFile](https://containers.dev/implementors/json_reference/#docker-compose-file)
    #[serde(rename = "dockerComposeFile", skip_serializing_if = "Option::is_none")]
    pub docker_compose_file: Option<serde_json::Value>,

    /// Name of the Docker Compose service to connect to as the primary development container.
    ///
    /// Reference: [Container Configuration - service](https://containers.dev/implementors/json_reference/#service)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,

    /// Array of additional Docker Compose services to start alongside the primary service.
    ///
    /// Reference: [Container Configuration - runServices](https://containers.dev/implementors/json_reference/#run-services)
    ///
    /// `None` means the author wrote no `runServices`; `Some(vec![])` means they
    /// wrote an empty array. Read it through [`Self::run_services`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_services: Option<Vec<String>>,

    /// Features to install in the container.
    ///
    /// Kept as raw JSON value for initial implementation. Will be strongly typed in future iterations.
    ///
    /// Reference: [Features](https://containers.dev/implementors/json_reference/#features)
    ///
    /// `None` means the author wrote no `features`; `Some({})` means they wrote an
    /// empty object. Read it through [`Self::features`].
    ///
    /// Two keys MAY name one Feature at two versions (`…/git:1.3.1` and `…/git:1.3.2`).
    /// The spec defines those as two distinct Features — `feature-dependencies.md`
    /// §Definition: Feature Equality makes equality depend on the manifest digest, and
    /// §Feature authorship states that "a single Feature may be installed more than
    /// once" — and §Definition: Round Stable Sort supplies the tie-break that orders
    /// them (oldest tag first). deacon rejected the shape until #430; it now installs
    /// both, as the reference CLI does.
    #[serde(
        default,
        deserialize_with = "deserialize_optional_object_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub features: Option<serde_json::Value>,

    /// Override the default feature installation order.
    ///
    /// Specifies the order in which features should be installed, overriding the
    /// default topological sort order while still respecting dependencies.
    ///
    /// Reference: [Feature Configuration - overrideFeatureInstallOrder](https://containers.dev/implementors/json_reference/#override-feature-install-order)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_feature_install_order: Option<Vec<String>>,

    /// Tool-specific customizations.
    ///
    /// Kept as raw JSON value for initial implementation.
    ///
    /// Reference: [Customizations](https://containers.dev/implementors/json_reference/#customizations)
    ///
    /// `None` means the author wrote no `customizations`; `Some({})` means they
    /// wrote an empty object. Read it through [`Self::customizations`].
    #[serde(
        default,
        deserialize_with = "deserialize_optional_object_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub customizations: Option<serde_json::Value>,

    /// Path to workspace folder inside the container.
    ///
    /// Reference: [Workspace Configuration - workspaceFolder](https://containers.dev/implementors/json_reference/#workspace-folder)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_folder: Option<String>,

    /// Mount configuration for the workspace folder.
    ///
    /// Reference: [Container Configuration - workspaceMount](https://containers.dev/implementors/json_reference/#workspace-mount)
    #[serde(rename = "workspaceMount", skip_serializing_if = "Option::is_none")]
    pub workspace_mount: Option<String>,

    /// Additional mount points for the container.
    ///
    /// Reference: [Container Configuration - mounts](https://containers.dev/implementors/json_reference/#mounts)
    ///
    /// `None` means the author wrote no `mounts`; `Some(vec![])` means they wrote
    /// an empty array. Read it through [`Self::mounts`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounts: Option<Vec<serde_json::Value>>,

    /// Environment variables to set in the container.
    ///
    /// Reference: [Environment Variables - containerEnv](https://containers.dev/implementors/json_reference/#container-env)
    ///
    /// `None` means the author wrote no `containerEnv`; `Some({})` means they
    /// wrote an empty object. Read it through [`Self::container_env`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_env: Option<IndexMap<String, String>>,

    /// Environment variables to set in the remote environment.
    ///
    /// Reference: [Environment Variables - remoteEnv](https://containers.dev/implementors/json_reference/#remote-env)
    ///
    /// `None` means the author wrote no `remoteEnv`; `Some({})` means they wrote
    /// an empty object. Read it through [`Self::remote_env`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_env: Option<IndexMap<String, Option<String>>>,

    /// User to run commands as inside the container.
    ///
    /// Reference: [User Configuration - containerUser](https://containers.dev/implementors/json_reference/#container-user)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_user: Option<String>,

    /// User to run commands as in the remote environment.
    ///
    /// Reference: [User Configuration - remoteUser](https://containers.dev/implementors/json_reference/#remote-user)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_user: Option<String>,

    /// Whether to update the remote user's UID/GID to match the host user.
    ///
    /// Reference: [User Configuration - updateRemoteUserUID](https://containers.dev/implementors/json_reference/#update-remote-user-uid)
    #[serde(
        rename = "updateRemoteUserUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub update_remote_user_uid: Option<bool>,

    /// Shell probing mode used to collect user environment variables.
    ///
    /// Reference: [userEnvProbe](https://containers.dev/implementors/json_reference/#general-devcontainerjson-properties)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_env_probe: Option<ContainerProbeMode>,

    /// Ports to forward from the container.
    ///
    /// Reference: [Port Configuration - forwardPorts](https://containers.dev/implementors/json_reference/#forward-ports)
    ///
    /// `None` means the author wrote no `forwardPorts`; `Some(vec![])` means they
    /// wrote an empty array. Read it through [`Self::forward_ports`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_ports: Option<Vec<PortSpec>>,

    /// Primary application port.
    ///
    /// Reference: [Port Configuration - appPort](https://containers.dev/implementors/json_reference/#app-port)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_port: Option<AppPort>,

    /// Attributes for specific ports.
    ///
    /// Maps port specifications to their attributes. Keys are port numbers or
    /// port/protocol combinations (e.g., "3000", "3000/tcp").
    ///
    /// `None` means the author wrote no `portsAttributes`; `Some({})` means they
    /// wrote an empty object. Read it through [`Self::ports_attributes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports_attributes: Option<HashMap<String, PortAttributes>>,

    /// Default attributes for ports not explicitly configured.
    ///
    /// These attributes are applied to any forwarded ports that don't have
    /// specific entries in ports_attributes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_ports_attributes: Option<PortAttributes>,

    /// Additional arguments to pass to docker run.
    ///
    /// Reference: [Container Configuration - runArgs](https://containers.dev/implementors/json_reference/#run-args)
    ///
    /// `None` means the author wrote no `runArgs`; `Some(vec![])` means they wrote
    /// an empty array. Read it through [`Self::run_args`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_args: Option<Vec<String>>,

    /// Action to take when shutting down the container.
    ///
    /// Reference: [Container Configuration - shutdownAction](https://containers.dev/implementors/json_reference/#shutdown-action)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shutdown_action: Option<String>,

    /// Whether to override the default command.
    ///
    /// Reference: [Container Configuration - overrideCommand](https://containers.dev/implementors/json_reference/#override-command)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub override_command: Option<bool>,

    /// Lifecycle phase that supporting tools should wait for before connecting.
    ///
    /// Reference: [Lifecycle Commands - waitFor](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_for: Option<String>,

    /// Command to run once after the container is created.
    ///
    /// Reference: [Lifecycle Commands - onCreateCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_create_command: Option<serde_json::Value>,

    /// Command to run each time the container starts.
    ///
    /// Reference: [Lifecycle Commands - postStartCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_start_command: Option<serde_json::Value>,

    /// Command to run after the container is created and connected.
    ///
    /// Reference: [Lifecycle Commands - postCreateCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_create_command: Option<serde_json::Value>,

    /// Command to run each time a tool attaches to the container.
    ///
    /// Reference: [Lifecycle Commands - postAttachCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_attach_command: Option<serde_json::Value>,

    /// Command to run before other commands when the container is created.
    ///
    /// Reference: [Lifecycle Commands - initializeCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initialize_command: Option<serde_json::Value>,

    /// Command to run when updating content (e.g., git pull).
    ///
    /// Reference: [Lifecycle Commands - updateContentCommand](https://containers.dev/implementors/json_reference/#lifecycle-scripts)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_content_command: Option<serde_json::Value>,

    /// Host requirements for the development environment.
    ///
    /// Specifies minimum system requirements (CPU, memory, storage) that the host
    /// must meet to successfully run the development container.
    #[serde(rename = "hostRequirements", skip_serializing_if = "Option::is_none")]
    pub host_requirements: Option<HostRequirements>,

    /// Whether to run the container in privileged mode.
    ///
    /// Reference: [Container Configuration - privileged](https://containers.dev/implementors/json_reference/#privileged)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privileged: Option<bool>,

    /// Whether to use an init inside the container.
    ///
    /// Reference: [Container Configuration - init](https://containers.dev/implementors/json_reference/#general-properties)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<bool>,

    /// Linux capabilities to add to the container.
    ///
    /// Reference: [Container Configuration - capAdd](https://containers.dev/implementors/json_reference/#cap-add)
    ///
    /// `None` means the author wrote no `capAdd`; `Some(vec![])` means they wrote
    /// an empty array. Read it through [`Self::cap_add`].
    #[serde(default, rename = "capAdd", skip_serializing_if = "Option::is_none")]
    pub cap_add: Option<Vec<String>>,

    /// Security options for the container.
    ///
    /// Reference: [Container Configuration - securityOpt](https://containers.dev/implementors/json_reference/#security-opt)
    ///
    /// `None` means the author wrote no `securityOpt`; `Some(vec![])` means they
    /// wrote an empty array. Read it through [`Self::security_opt`].
    #[serde(
        default,
        rename = "securityOpt",
        skip_serializing_if = "Option::is_none"
    )]
    pub security_opt: Option<Vec<String>>,

    /// Declarative secrets metadata.
    ///
    /// Maps each secret name to a metadata object (description /
    /// documentationUrl). Per the upstream [declarative secrets spec](https://github.com/devcontainers/spec/blob/main/docs/specs/declarative-secrets.md)
    /// this is metadata only — it does not contain secret *values*. Tools
    /// (IDE prompts, CI dashboards) read it to know which secrets to
    /// expect, and `read-configuration` must surface it intact (#72).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<std::collections::HashMap<String, SecretMetadata>>,

    /// Lifecycle hooks contributed by metadata layers that sit BELOW this
    /// configuration in precedence — today, the image's `devcontainer.metadata`
    /// label — kept in layer order rather than collapsed away.
    ///
    /// Why this exists (#467): the spec's image-metadata Merge Logic table gives
    /// the five lifecycle hooks "Collected list of all `<phase>Command`s", with
    /// "the devcontainer.json is considered last" — every layer's hook RUNS, in
    /// layer order. Every *other* mergeable property in that table is last-wins
    /// (`remoteUser`, `containerEnv`, `waitFor`, …), which is exactly what the
    /// singular `on_create_command` / `post_create_command` / … fields on this
    /// struct model. Folding a lower-precedence layer in through [`ConfigMerger`]
    /// therefore gets every other property right and silently DROPS the layer's
    /// hook whenever the workspace config declares the same phase.
    ///
    /// So a lower layer's hooks are recorded here instead of being overwritten,
    /// and `container_lifecycle::aggregate_lifecycle_commands` replays them ahead
    /// of the Feature-contributed and configuration hooks it already aggregates —
    /// one aggregation, given one more source, rather than a second mechanism.
    ///
    /// Not serialized: this is merge provenance, not an authored property. It must
    /// never reach `read-configuration` output (which reports the collected hooks
    /// as the plural `onCreateCommands` arrays, built separately) nor a stamped
    /// `devcontainer.metadata` label (where each layer is already its own entry).
    #[serde(skip)]
    pub metadata_lifecycle_layers: Vec<LifecycleHookLayer>,

    /// Each document's `hostRequirements`, when an `extends` merge could not take
    /// the maximum because a value is a template.
    ///
    /// Two documents' `hostRequirements` merge by taking the maximum of each
    /// resource ([`ConfigMerger`]), and the chain is merged BEFORE it is substituted.
    /// A `"${localEnv:MEM}"` is no size until it is substituted, so comparing it
    /// then would count it as zero and keep the other document's smaller value, or
    /// drop the key. Instead the merge keeps every document's value here, in chain
    /// order, and substitution takes the maximum of the substituted values.
    /// `host_requirements` holds that maximum once substituted.
    ///
    /// Empty when no document's value is a template. Not serialized: this is merge
    /// provenance, not an authored property.
    #[serde(skip)]
    pub host_requirements_layers: Vec<HostRequirementsLayer>,

    /// `customizations` contributed by metadata layers that sit BELOW this
    /// configuration in precedence — today, a container's
    /// `devcontainer.metadata` label — kept as one entry per contributing
    /// fragment rather than deep-merged away.
    ///
    /// Why this exists (#532): upstream's `mergeConfiguration` does not fold
    /// `customizations` at all. It deletes the property from the base config and
    /// rebuilds it as one array SLOT PER CONTRIBUTING METADATA ENTRY, keyed by
    /// tool — `{vscode: [c_from_entry0, c_from_entry1, …]}` — leaving each
    /// consuming tool to reconcile its own slots. A deep merge answers a
    /// different question and loses the contributor boundaries the reference
    /// reports, so the boundaries have to survive the fold, exactly as the five
    /// lifecycle hooks do on [`Self::metadata_lifecycle_layers`].
    ///
    /// Each element is the fragment's whole `customizations` OBJECT (tool keys at
    /// the top level), in layer order. A fragment authoring no customizations —
    /// or an empty object — contributes no entry.
    ///
    /// Not serialized, for the same reason its lifecycle sibling is not: this is
    /// merge provenance, not an authored property. `read-configuration` reports
    /// the per-tool arrays it assembles separately, and a stamped
    /// `devcontainer.metadata` label already carries each layer as its own entry.
    ///
    /// It IS variable-substituted, because the reference substitutes it: `Tr`
    /// maps the config's own `substitute` over every label entry before
    /// `mergeConfiguration` reads them (bundle `IG`: `i.map(e)`). Measured at
    /// oracle 0.87.0 — a `${localEnv:*}` inside a label's `customizations`
    /// resolves in the reported `mergedConfiguration`, while
    /// `${localWorkspaceFolder}` stays literal under `set-up` like everything
    /// else there.
    #[serde(skip)]
    pub metadata_customizations_layers: Vec<serde_json::Value>,

    /// Every property the author wrote as `null`, as a key path from the document
    /// root through objects, in document order (#916).
    ///
    /// An authored `null` is schema-invalid for every modeled property, but the
    /// reference CLI accepts it and `read-configuration` echoes the parsed document,
    /// so `{"name": null}` is reported as `"name": null` and
    /// `{"hostRequirements": {"cpus": null}}` keeps its `cpus: null` — not as a
    /// property that was never written. deacon's typed fields cannot hold that third
    /// state (`None` means "not authored"), so the loader records each path here
    /// ([`ConfigLoader::load_from_path`]) and `read-configuration` re-inserts the
    /// `null` wherever the serialized document has no value for it
    /// ([`Self::insert_authored_nulls`]). The typed configuration is exactly as if
    /// the key were omitted, so an authored `null` changes no behavior.
    ///
    /// TOP-LEVEL `null`s are also stripped from the document before typing. That is
    /// what lets `"features": null` and `"customizations": null` load: the reference
    /// accepts both, and their object-only deserializers would otherwise reject them.
    /// A nested `null` is left for its field's own deserializer (arrays are not
    /// walked: a `null` inside one is a type question, not an authored-null one).
    ///
    /// Across an `extends` chain the paths are UNIONED (see `merge_two_configs`), and
    /// the `null` is re-inserted only where no layer supplies a value — a `null`
    /// contributes nothing, it never clears a lower layer's value.
    ///
    /// Not serialized: [`Self::insert_authored_nulls`] is the one writer.
    #[serde(skip)]
    pub authored_nulls: Vec<Vec<String>>,

    /// Unknown / unmodeled top-level properties, preserved for forward-compatibility.
    ///
    /// The reference CLI never drops a property it does not understand (new spec
    /// properties, editor-specific keys, typos): it echoes it on
    /// `read-configuration`, with variables substituted inside it like any other
    /// string in the document (#921). deacon does the same — it never drops them,
    /// and both substitution passes resolve their string leaves (object keys stay
    /// as written). A property the pinned schema does not allow
    /// ([`SCHEMA_TOP_LEVEL_PROPERTIES`]) is warned about once in default mode and
    /// rejected under `--strict` / `DEACON_STRICT` (see
    /// `ConfigLoader::check_unknown_properties`). Schema properties deacon does
    /// not model (`$schema`, the legacy `context`, `additionalProperties`) and
    /// wrong-typed properties set aside by #916 also live here, without warning.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Metadata describing a declarative secret entry.
///
/// Used as the value type for the top-level `secrets` map in
/// `devcontainer.json`. Both fields are optional per the spec.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, Default)]
pub struct SecretMetadata {
    /// Human-readable description shown when prompting for the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Optional documentation URL pointing the user at how to obtain the
    /// secret value.
    #[serde(
        default,
        rename = "documentationUrl",
        skip_serializing_if = "Option::is_none"
    )]
    pub documentation_url: Option<String>,
}

/// Borrowing accessors for the collection-shaped properties.
///
/// Each of these properties is stored as an `Option` so that the configuration
/// remembers whether the author wrote it at all — `read-configuration` must emit
/// an authored `"capAdd": []` and omit an unauthored one, and a bare `Vec` cannot
/// tell those apart (#398). Nothing that *consumes* the configuration cares about
/// the difference, though: an absent `capAdd` and an authored empty one both add
/// no capabilities. These accessors give consumers the flat view, so the
/// distinction stays confined to the field and to serialization.
///
/// Field and method share a name; `config.cap_add` is the authored-or-not `Option`,
/// `config.cap_add()` is the flat view.
impl DevContainerConfig {
    /// Re-insert each [`Self::authored_nulls`] path as `null` into a serialized
    /// document of this configuration, wherever the path's parent object exists and
    /// has no value for the key, and `skip` does not exclude the path (#916).
    ///
    /// A recorded path holding the string `"null"` gets its `null` back too: that
    /// string is what the loader typed a `containerEnv` `null` as (#932).
    ///
    /// `skip` lets a caller leave out properties it synthesizes rather than echoes:
    /// `mergedConfiguration` recomputes some properties from every metadata entry,
    /// and an authored `null` on those is not what the reference reports there.
    pub fn insert_authored_nulls(
        &self,
        document: &mut serde_json::Value,
        skip: impl Fn(&[String]) -> bool,
    ) {
        for path in &self.authored_nulls {
            let Some((key, parents)) = path.split_last() else {
                continue;
            };
            if skip(path) {
                continue;
            }
            // A JSON Pointer to the parent object, with `~` and `/` escaped (RFC 6901).
            let pointer: String = parents
                .iter()
                .map(|p| format!("/{}", p.replace('~', "~0").replace('/', "~1")))
                .collect();
            if let Some(serde_json::Value::Object(obj)) = document.pointer_mut(&pointer) {
                // The string `"null"` at an authored-`null` path is the loader's own
                // coercion of that `null` (a `containerEnv` value, #932), not a value
                // anyone wrote, so the `null` is put back in its place.
                let coerced =
                    matches!(obj.get(key), Some(serde_json::Value::String(s)) if s == "null");
                if !obj.contains_key(key) || coerced {
                    obj.insert(key.clone(), serde_json::Value::Null);
                }
            }
        }
    }

    /// [`Self::insert_authored_nulls`] for the `containerEnv` values alone (#932).
    ///
    /// The reference's merge builds `containerEnv` with `Object.assign`, so a `null`
    /// value from ANY entry — the configuration's or a `devcontainer.metadata` entry's —
    /// is reported as `null` in a merged document. Call it on the MERGED configuration,
    /// whose paths are the union of every entry's.
    pub fn insert_container_env_nulls(&self, document: &mut serde_json::Value) {
        self.insert_authored_nulls(document, |path| {
            !(path.len() == 2 && path[0] == "containerEnv")
        });
    }

    /// Whether the author wrote this top-level property as `null` (#916).
    pub fn authored_null_at_top_level(&self, key: &str) -> bool {
        self.authored_nulls
            .iter()
            .any(|path| path.len() == 1 && path[0] == key)
    }

    /// Compose services to start alongside the primary one, empty when unauthored.
    pub fn run_services(&self) -> &[String] {
        self.run_services.as_deref().unwrap_or(&[])
    }

    /// Forget this configuration's value for the top-level property `key`, typed or
    /// set aside in the passthrough (#916), with anything recorded alongside it.
    /// Returns `false`, changing nothing, when `key` names no modelled property:
    /// an unmodelled key is passthrough data, merged as such.
    fn clear_modelled_property(&mut self, key: &str) -> bool {
        match key {
            "extends" => self.extends = None,
            "name" => self.name = None,
            "image" => self.image = None,
            "dockerFile" => self.dockerfile = None,
            "build" => self.build = None,
            "dockerComposeFile" => self.docker_compose_file = None,
            "service" => self.service = None,
            "runServices" => self.run_services = None,
            "features" => self.features = None,
            "overrideFeatureInstallOrder" => self.override_feature_install_order = None,
            "customizations" => {
                self.customizations = None;
                self.metadata_customizations_layers.clear();
            }
            "workspaceFolder" => self.workspace_folder = None,
            "workspaceMount" => self.workspace_mount = None,
            "mounts" => self.mounts = None,
            "containerEnv" => {
                self.container_env = None;
                self.authored_nulls
                    .retain(|path| path.first().map(String::as_str) != Some("containerEnv"));
            }
            "remoteEnv" => self.remote_env = None,
            "containerUser" => self.container_user = None,
            "remoteUser" => self.remote_user = None,
            "updateRemoteUserUID" => self.update_remote_user_uid = None,
            "userEnvProbe" => self.user_env_probe = None,
            "forwardPorts" => self.forward_ports = None,
            "appPort" => self.app_port = None,
            "portsAttributes" => self.ports_attributes = None,
            "otherPortsAttributes" => self.other_ports_attributes = None,
            "runArgs" => self.run_args = None,
            "shutdownAction" => self.shutdown_action = None,
            "overrideCommand" => self.override_command = None,
            "waitFor" => self.wait_for = None,
            "onCreateCommand" => self.on_create_command = None,
            "postStartCommand" => self.post_start_command = None,
            "postCreateCommand" => self.post_create_command = None,
            "postAttachCommand" => self.post_attach_command = None,
            "initializeCommand" => self.initialize_command = None,
            "updateContentCommand" => self.update_content_command = None,
            "hostRequirements" => {
                self.host_requirements = None;
                self.host_requirements_layers.clear();
            }
            "privileged" => self.privileged = None,
            "init" => self.init = None,
            "capAdd" => self.cap_add = None,
            "securityOpt" => self.security_opt = None,
            "secrets" => self.secrets = None,
            _ => return false,
        }
        self.extra.remove(key);
        true
    }

    /// Forget every value of this configuration that a later document `overlay`
    /// shadows outright: each modelled property `overlay` set aside (#916), whatever
    /// this configuration holds for it, and this configuration's own set-aside value
    /// for each modelled property `overlay` authored.
    ///
    /// A value that did not type cannot be combined with another, so for these the
    /// later document wins whole, as it does for any last-wins property. Properties
    /// both documents typed are left to [`ConfigMerger`]'s per-property rules.
    fn shadow_for_overlay(&mut self, overlay: &DevContainerConfig) {
        let set_aside_by_overlay: Vec<&str> = overlay
            .extra
            .keys()
            .map(String::as_str)
            .chain(
                overlay
                    .features
                    .as_ref()
                    .filter(|features| !features.is_object())
                    .map(|_| "features"),
            )
            .collect();
        for key in set_aside_by_overlay {
            self.clear_modelled_property(key);
        }
        let authored_by_overlay: Vec<String> = match serde_json::to_value(overlay) {
            Ok(serde_json::Value::Object(document)) => document.keys().cloned().collect(),
            _ => Vec::new(),
        };
        for key in authored_by_overlay {
            let set_aside_here = if key == "features" {
                self.features.as_ref().is_some_and(|f| !f.is_object())
            } else {
                self.extra.contains_key(&key)
            };
            if set_aside_here {
                self.clear_modelled_property(&key);
            }
        }
    }

    /// Rewrite this `devcontainer.metadata` entry's set-aside values (#916) the way the
    /// reference's `mergeConfiguration` reads them, before the entry is merged
    /// ([`ConfigMerger::merge_image_metadata`], #1116).
    ///
    /// The reference never types an entry, so a wrong-typed value takes part in its
    /// merge as written (`src/spec-node/imageMetadata.ts`, `mergeConfiguration`, 0.93.0):
    /// - `init` and `privileged` are `imageMetadata.some(entry => entry.X)`, so a
    ///   set-aside value counts as its truthiness and becomes that boolean;
    /// - `overrideCommand` and `updateRemoteUserUID` are
    ///   `reversed.find(entry => typeof entry.X === 'boolean')`, so a set-aside value is
    ///   never picked and is dropped;
    /// - the last-truthy-wins properties (see [`MetadataMergeRule::LastTruthy`]) are
    ///   `reversed.find(entry => entry.X)`, so a falsy set-aside value is skipped and is
    ///   dropped here; a truthy one is kept to win in [`Self::shadow_for_metadata_entry`].
    ///   A TYPED falsy value is skipped the same way (#1124): the string properties can
    ///   type as `""`, which is dropped so an earlier entry's value wins. `userEnvProbe` types
    ///   only as a non-empty enum value and `otherPortsAttributes` only as an object
    ///   (truthy in JavaScript, even `{}`), so neither can be falsy once typed; `null`
    ///   types as absent everywhere;
    /// - `remoteEnv` is `Object.assign`ed, so a set-aside value is folded into the typed
    ///   map ([`Self::fold_set_aside_remote_env`], #1120) and the earlier entries' names
    ///   it does not set are kept.
    fn canonicalize_for_metadata_merge(&mut self) {
        // A set-aside `remoteEnv` is `Object.assign`ed over the earlier entries' (#1120).
        // Folded here, before the merge drops a set-aside value a typed one shadows.
        // An entry read off a label is `JSON.parse`d there, so an object value is
        // `"[object Object]"` rather than a failure.
        let Ok(()) = self.fold_set_aside_remote_env(|_, entry| {
            Ok::<_, std::convert::Infallible>(crate::reference_merge::to_js_string(entry))
        });
        for typed in [
            &mut self.wait_for,
            &mut self.remote_user,
            &mut self.container_user,
            &mut self.shutdown_action,
        ] {
            if typed.as_deref() == Some("") {
                *typed = None;
            }
        }
        let keys: Vec<String> = self.extra.keys().cloned().collect();
        for key in keys {
            let Some(rule) = MetadataMergeRule::of(&key) else {
                continue;
            };
            let truthy = self
                .extra
                .get(&key)
                .is_some_and(crate::reference_merge::is_truthy);
            match rule {
                MetadataMergeRule::Any => {
                    self.extra.remove(&key);
                    if key == "init" {
                        self.init = Some(truthy);
                    } else {
                        self.privileged = Some(truthy);
                    }
                }
                MetadataMergeRule::LastBoolean => {
                    self.extra.remove(&key);
                }
                MetadataMergeRule::LastTruthy if !truthy => {
                    self.extra.remove(&key);
                }
                MetadataMergeRule::LastTruthy
                | MetadataMergeRule::Combined
                | MetadataMergeRule::ConfigOnly => {}
            }
        }
    }

    /// Forget every value of this merge result that the next `devcontainer.metadata`
    /// entry `overlay` shadows outright, as the reference's `mergeConfiguration` reads
    /// the entries (#1116). `overlay` has been through
    /// [`Self::canonicalize_for_metadata_merge`], so each set-aside value it still holds
    /// wins the reference's merge.
    ///
    /// This is [`Self::shadow_for_overlay`] except for the properties the reference
    /// COMBINES across entries ([`MetadataMergeRule::Combined`]): those keep every
    /// entry's value, and `merge_set_aside_array_properties` folds the configuration's
    /// set-aside one into the merged value afterwards.
    fn shadow_for_metadata_entry(&mut self, overlay: &DevContainerConfig) {
        let shadows = |key: &str| MetadataMergeRule::of(key) != Some(MetadataMergeRule::Combined);
        let set_aside_by_overlay: Vec<String> = overlay
            .extra
            .keys()
            .filter(|key| shadows(key))
            .cloned()
            .chain(
                overlay
                    .features
                    .as_ref()
                    .filter(|features| !features.is_object())
                    .map(|_| "features".to_string()),
            )
            .collect();
        for key in set_aside_by_overlay {
            self.clear_modelled_property(&key);
        }
        let authored_by_overlay: Vec<String> = match serde_json::to_value(overlay) {
            Ok(serde_json::Value::Object(document)) => document.keys().cloned().collect(),
            _ => Vec::new(),
        };
        for key in authored_by_overlay.iter().filter(|key| shadows(key)) {
            let set_aside_here = if key == "features" {
                self.features.as_ref().is_some_and(|f| !f.is_object())
            } else {
                self.extra.contains_key(key)
            };
            if set_aside_here {
                self.clear_modelled_property(key);
            }
        }
    }

    /// Features to install, an empty object when unauthored.
    pub fn features(&self) -> &serde_json::Value {
        self.features.as_ref().unwrap_or(&EMPTY_OBJECT)
    }

    /// The `userEnvProbe` this configuration asks for, as the reference reads it.
    ///
    /// A recognized value is the typed field. A value outside the closed enum is
    /// kept verbatim in the passthrough by default (#916), and the reference
    /// probes with a plain `shell -c` for any truthy value it does not recognize
    /// (its mode comparisons all miss); a falsy one (`""`, `0`, `false`, `null`)
    /// selects the default, as if unset.
    pub fn effective_user_env_probe(&self) -> Option<ContainerProbeMode> {
        if self.user_env_probe.is_some() {
            return self.user_env_probe;
        }
        let truthy = match self.extra.get("userEnvProbe")? {
            serde_json::Value::Null | serde_json::Value::Bool(false) => false,
            serde_json::Value::String(text) => !text.is_empty(),
            serde_json::Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
            _ => true,
        };
        truthy.then_some(ContainerProbeMode::PlainShell)
    }

    /// The `remoteUser` this configuration runs commands as, as the reference reads it.
    ///
    /// A string is the typed field. A value that did not type is kept verbatim in the
    /// passthrough by default (#916), and after an image-metadata merge it can be the
    /// winner (#1116). The reference never types it: it hands `mergedConfig.remoteUser`
    /// to `createContainerProperties` (`src/spec-node/utils.ts:521`, 0.93.0), whose
    /// `remoteUser || …` skips a falsy value and whose `docker exec -u` argument
    /// (`src/spec-shutdown/dockerUtils.ts:455-456`) Node's `spawn` stringifies. So a
    /// truthy value is its JavaScript `String(v)` (`7` is `"7"`, `true` is `"true"`, a
    /// list is joined with `,`) and a falsy one is no user at all (#1120).
    pub fn effective_remote_user(&self) -> Option<String> {
        Self::user_as_reference_reads(self.remote_user.as_ref(), self.extra.get("remoteUser"))
    }

    /// The `containerUser` this configuration creates the container as, as the
    /// reference reads it: [`Self::effective_remote_user`] for `containerUser`, which
    /// the reference passes to `docker run -u` (`src/spec-node/singleContainer.ts:356`)
    /// and interpolates into the Feature build's `_CONTAINER_USER`
    /// (`src/spec-node/containerFeatures.ts:398`) without typing it (#1120).
    pub fn effective_container_user(&self) -> Option<String> {
        Self::user_as_reference_reads(
            self.container_user.as_ref(),
            self.extra.get("containerUser"),
        )
    }

    fn user_as_reference_reads(
        typed: Option<&String>,
        set_aside: Option<&serde_json::Value>,
    ) -> Option<String> {
        // A typed `""` is falsy to every reference consumer (`remoteUser || …`,
        // `containerUser ? ['-u', containerUser] : []`, the Compose `user ? … : ''`), and
        // the image-metadata merge skips it (#1124), so it is no user at all here too.
        if let Some(user) = typed {
            return (!user.is_empty()).then(|| user.clone());
        }
        set_aside
            .filter(|value| crate::reference_merge::is_truthy(value))
            .map(crate::reference_merge::to_js_string)
    }

    /// Whether this configuration's `waitFor` is a truthy value that did not type
    /// (#916): the reference compares `config.waitFor || defaultWaitFor` with each
    /// phase name by `===` (`src/spec-common/injectHeadless.ts:370-405`, 0.93.0), so
    /// such a value matches no phase and every lifecycle command runs, with
    /// `--skip-non-blocking-commands` too. A falsy one selects the default (#1120).
    pub fn wait_for_set_aside_matches_no_phase(&self) -> bool {
        self.wait_for.is_none()
            && self
                .extra
                .get("waitFor")
                .is_some_and(crate::reference_merge::is_truthy)
    }

    /// `features` the way the reference CLI iterates it, when it is not an object.
    ///
    /// The reference reads Feature ids with `Object.keys(config.features || {})`
    /// and never checks the type (#916). For a non-empty string or array that is
    /// the INDEX keys — `"ghcr.io/…"` iterates as Features `"0"`, `"1"`, … whose
    /// options are its characters, so the first id is the bare `"0"` and the run
    /// fails with "Legacy feature '0' not supported" — and for anything else (an
    /// empty string or array, a number, a boolean, `null`) it is no Features at
    /// all. A consumer that RESOLVES Features goes through this view so it fails or
    /// proceeds exactly where the reference does; `read-configuration` still
    /// reports `features` as authored.
    ///
    /// `None` when `features` is absent or already an object.
    pub fn features_as_reference_iterates(&self) -> Option<serde_json::Value> {
        let mut view = serde_json::Map::new();
        match self.features.as_ref()? {
            serde_json::Value::Object(_) => return None,
            // JavaScript indexes a string by UTF-16 code unit.
            serde_json::Value::String(text) => {
                for (index, unit) in text.encode_utf16().enumerate() {
                    view.insert(
                        index.to_string(),
                        serde_json::Value::String(String::from_utf16_lossy(&[unit])),
                    );
                }
            }
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    view.insert(index.to_string(), item.clone());
                }
            }
            _ => {}
        }
        Some(serde_json::Value::Object(view))
    }

    /// Take up the container-creation properties that were set aside because they
    /// did not type, the way the reference CLI's `docker run` uses them (#932).
    ///
    /// In default mode a `capAdd`, `securityOpt`, `runArgs` or `appPort` that does not
    /// type is kept verbatim in `extra` (#916), where no typed consumer sees it, so
    /// `up` silently created the container without it — a `"capAdd": ["SYS_PTRACE",
    /// null]` lost `SYS_PTRACE` as well. MEASURED at oracle 0.93.0, the reference:
    ///
    /// - merges `capAdd` / `securityOpt` with `[].concat` (a string is one entry) and
    ///   interpolates each entry into the argument list, so `null` reaches Docker as
    ///   `null` and the run fails there (`unknown capability: "CAP_NULL"`), while a
    ///   string `"SYS_PTRACE"` adds that capability. deacon now does the same.
    /// - fails on any `runArgs` that is not a list of strings (`Cannot read properties
    ///   of null (reading 'startsWith')`) and any `appPort` it cannot publish
    ///   (`-p null`). deacon fails too, before creating anything.
    ///
    /// - fails on a `forwardPorts` holding an object at any depth, in its merge
    ///   (`Cannot convert object to primitive value`, #955). deacon fails too, before
    ///   creating anything. Any other `forwardPorts` stays set aside: `up` publishes
    ///   nothing for it.
    /// - merges `mounts` with `hU`, so a single string or object is one mount, and
    ///   mounts it (#952). deacon adopts it the same way.
    /// - merges `containerEnv` with `Object.assign` and interpolates each value into an
    ///   `-e NAME=value` entry: a number or boolean is passed stringified (`A=1`,
    ///   `C=true`, #953), a list joined with `,`, a string spreads to index keys (`0=a`,
    ///   `1=b`, #954), and an object value fails the run (`Cannot convert object to
    ///   primitive value`). deacon does the same.
    /// - merges `remoteEnv` the same way, and interpolates each value into the
    ///   `docker exec -e NAME=value` of every command it runs (#1120). deacon folds it
    ///   into the typed map the same way ([`Self::fold_set_aside_remote_env`]).
    ///
    /// Strict mode never gets here: the loader rejects these at read. Called by `up`
    /// on its runtime configuration only, after the identity snapshot, so the label
    /// and the identity still describe the configuration as authored.
    pub fn adopt_set_aside_container_properties(&mut self) -> Result<()> {
        use crate::reference_merge as js;
        let refused = |message: String| DeaconError::Config(ConfigError::Validation { message });
        if let Some(value) = self.extra.get("forwardPorts") {
            js::merge_forward_ports([value]).map_err(|e| {
                refused(format!(
                    "`forwardPorts` holds an object, which is not a port ({value}); the \
                     reference CLI fails on it too: {e}"
                ))
            })?;
        }
        for key in ["runArgs", "appPort"] {
            if let Some(value) = self.extra.get(key) {
                return Err(DeaconError::Config(ConfigError::Validation {
                    message: format!(
                        "`{key}` cannot be passed to the container runtime as written ({value}); \
                         the reference CLI fails on it too"
                    ),
                }));
            }
        }
        for key in ["capAdd", "securityOpt"] {
            let Some(value) = self.extra.remove(key) else {
                continue;
            };
            let adopted: Vec<String> = crate::reference_merge::concat_truthy([&value])
                .iter()
                .map(crate::reference_merge::to_js_string)
                .collect();
            let field = match key {
                "capAdd" => &mut self.cap_add,
                _ => &mut self.security_opt,
            };
            let merged = ConfigMerger::union_arrays(field.as_deref().unwrap_or(&[]), &adopted);
            *field = Some(merged);
        }
        if let Some(value) = self.extra.remove("mounts") {
            if let Some(serde_json::Value::Array(adopted)) = js::merge_mounts([&value]) {
                self.mounts.get_or_insert_default().extend(adopted);
            }
        }
        if let Some(value) = self.extra.remove("containerEnv") {
            let assigned = js::merge_container_env([&value]);
            let mut adopted = IndexMap::with_capacity(assigned.len());
            for (name, entry) in &assigned {
                let text = js::try_to_js_string(entry).map_err(|e| {
                    refused(format!(
                        "`containerEnv.{name}` holds an object, which cannot be passed to the \
                         container as a string ({entry}); the reference CLI fails on it too: {e}"
                    ))
                })?;
                adopted.insert(name.clone(), text);
            }
            if !adopted.is_empty() {
                self.container_env.get_or_insert_default().extend(adopted);
            }
        }
        self.fold_set_aside_remote_env(|name, entry| {
            js::try_to_js_string(entry).map_err(|e| {
                refused(format!(
                    "`remoteEnv.{name}` holds an object, which cannot be passed to a command \
                     as a string ({entry}); the reference CLI fails on it too: {e}"
                ))
            })
        })?;
        Ok(())
    }

    /// Fold a `remoteEnv` that did not type and was set aside (#916) into the typed
    /// map, as the reference's merge does: `Object.assign({}, ...entries.map(entry =>
    /// entry.remoteEnv))` (`src/spec-node/imageMetadata.ts:189`, 0.93.0), so a string
    /// spreads to index keys (`"ab"` is `0=a`, `1=b`), a list to its elements under
    /// their index, an object contributes its entries and anything else nothing
    /// (#1120). Each value then reaches a command as `-e NAME=${value}`
    /// (`src/spec-shutdown/dockerUtils.ts:458-460`): `null` is `"null"`, as a typed
    /// `null` already is, and every other value goes through `stringify`.
    ///
    /// Materializes `remoteEnv` only when the value contributes a name.
    fn fold_set_aside_remote_env<E>(
        &mut self,
        mut stringify: impl FnMut(&str, &serde_json::Value) -> std::result::Result<String, E>,
    ) -> std::result::Result<(), E> {
        let Some(value) = self.extra.get("remoteEnv") else {
            return Ok(());
        };
        let assigned = crate::reference_merge::object_assign_source(value);
        let mut adopted = IndexMap::with_capacity(assigned.len());
        for (name, entry) in &assigned {
            let text = match entry {
                serde_json::Value::Null => None,
                other => Some(stringify(name, other)?),
            };
            adopted.insert(name.clone(), text);
        }
        self.extra.remove("remoteEnv");
        if !adopted.is_empty() {
            self.remote_env.get_or_insert_default().extend(adopted);
        }
        Ok(())
    }

    /// Substitute every string inside `forwardPorts`, `portsAttributes`,
    /// `otherPortsAttributes` and `hostRequirements` with `substitute` (#1110).
    ///
    /// The reference substitutes its whole configuration document, and these four
    /// typed properties with it. MEASURED at oracle 0.93.0 (`read-configuration`):
    /// - only string VALUES change; object keys stay as written, so a
    ///   `portsAttributes` key `"${localEnv:P}"` is reported literally;
    /// - a number stays a number and a string stays a string: `"${localEnv:P}"` with
    ///   `P=3000` is the string `"3000"`, beside an authored `8080`;
    /// - `${containerWorkspaceFolder}` is substituted in this pass and
    ///   `${containerEnv:…}` is not, as for every other property.
    ///
    /// The fields are typed, so each string is substituted in place and every type is
    /// kept exactly: a `PortSpec::String` stays a string, a `ResourceSpec::Number`
    /// is never touched, and an `onAutoForward` template ([`OnAutoForward::Unresolved`])
    /// becomes the action it substitutes to, or stays unresolved when it names none.
    fn substitute_port_and_host_strings<E>(
        &mut self,
        substitute: &mut dyn FnMut(&str) -> std::result::Result<String, E>,
    ) -> std::result::Result<(), E> {
        fn attributes<E>(
            attributes: &mut PortAttributes,
            substitute: &mut dyn FnMut(&str) -> std::result::Result<String, E>,
        ) -> std::result::Result<(), E> {
            for text in [
                &mut attributes.label,
                &mut attributes.protocol,
                &mut attributes.description,
            ]
            .into_iter()
            .flatten()
            {
                *text = substitute(text)?;
            }
            if let Some(OnAutoForward::Unresolved(text)) = attributes.on_auto_forward.as_ref() {
                attributes.on_auto_forward =
                    Some(OnAutoForward::from_substituted(substitute(text)?));
            }
            Ok(())
        }
        fn leaves<E>(
            value: &mut serde_json::Value,
            substitute: &mut dyn FnMut(&str) -> std::result::Result<String, E>,
        ) -> std::result::Result<(), E> {
            match value {
                serde_json::Value::String(text) => *text = substitute(text)?,
                serde_json::Value::Array(items) => {
                    for item in items {
                        leaves(item, substitute)?;
                    }
                }
                serde_json::Value::Object(entries) => {
                    for entry in entries.values_mut() {
                        leaves(entry, substitute)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        for port in self.forward_ports.iter_mut().flatten() {
            if let PortSpec::String(text) = port {
                *text = substitute(text)?;
            }
        }
        for entry in self
            .ports_attributes
            .iter_mut()
            .flat_map(|map| map.values_mut())
        {
            attributes(entry, substitute)?;
        }
        if let Some(other) = self.other_ports_attributes.as_mut() {
            attributes(other, substitute)?;
        }
        fn requirements<E>(
            requirements: &mut HostRequirements,
            substitute: &mut dyn FnMut(&str) -> std::result::Result<String, E>,
        ) -> std::result::Result<(), E> {
            for resource in [
                &mut requirements.cpus,
                &mut requirements.memory,
                &mut requirements.storage,
            ]
            .into_iter()
            .flatten()
            {
                if let ResourceSpec::String(text) = resource {
                    *text = substitute(text)?;
                }
            }
            if let Some(gpu) = requirements.gpu.as_mut() {
                leaves(gpu, substitute)?;
            }
            Ok(())
        }
        if let Some(merged) = self.host_requirements.as_mut() {
            requirements(merged, substitute)?;
        }
        // An extends chain whose `hostRequirements` held a template: take the maximum
        // now that every document's value is known (`host_requirements_layers`).
        if !self.host_requirements_layers.is_empty() {
            for layer in &mut self.host_requirements_layers {
                requirements(&mut layer.requirements, substitute)?;
            }
            self.host_requirements =
                self.host_requirements_layers
                    .iter()
                    .fold(None, |merged, layer| {
                        ConfigMerger::merge_host_requirements(
                            merged.as_ref(),
                            Some(&layer.requirements),
                        )
                    });
        }
        Ok(())
    }

    /// Take a substituted `userEnvProbe` that was set aside as a template (#939).
    ///
    /// The loader sets a `userEnvProbe` holding `${` aside untyped, because only the
    /// substituted value can be checked against the enum. A value that is now a
    /// known mode becomes the typed field; anything else stays in `extra`, substituted,
    /// which is what the reference reports, and is checked by
    /// [`ConfigLoader::validate_substituted`].
    fn adopt_substituted_user_env_probe(&mut self, substituted: String) {
        match serde_json::from_value::<ContainerProbeMode>(serde_json::Value::String(
            substituted.clone(),
        )) {
            Ok(mode) => {
                self.extra.remove("userEnvProbe");
                self.user_env_probe = Some(mode);
            }
            Err(_) => {
                self.extra.insert(
                    "userEnvProbe".to_string(),
                    serde_json::Value::String(substituted),
                );
            }
        }
    }

    /// Tool-specific customizations, an empty object when unauthored.
    pub fn customizations(&self) -> &serde_json::Value {
        self.customizations.as_ref().unwrap_or(&EMPTY_OBJECT)
    }

    /// Additional mounts, empty when unauthored.
    pub fn mounts(&self) -> &[serde_json::Value] {
        self.mounts.as_deref().unwrap_or(&[])
    }

    /// Container environment variables, empty when unauthored.
    pub fn container_env(&self) -> &IndexMap<String, String> {
        self.container_env.as_ref().unwrap_or(&EMPTY_STRING_MAP)
    }

    /// Remote environment variables, empty when unauthored.
    pub fn remote_env(&self) -> &IndexMap<String, Option<String>> {
        self.remote_env
            .as_ref()
            .unwrap_or(&EMPTY_OPTIONAL_STRING_MAP)
    }

    /// Ports to forward, empty when unauthored.
    pub fn forward_ports(&self) -> &[PortSpec] {
        self.forward_ports.as_deref().unwrap_or(&[])
    }

    /// Per-port attributes, empty when unauthored.
    pub fn ports_attributes(&self) -> &HashMap<String, PortAttributes> {
        self.ports_attributes
            .as_ref()
            .unwrap_or(&EMPTY_PORT_ATTRIBUTES)
    }

    /// Extra `docker run` arguments, empty when unauthored.
    pub fn run_args(&self) -> &[String] {
        self.run_args.as_deref().unwrap_or(&[])
    }

    /// Linux capabilities to add, empty when unauthored.
    pub fn cap_add(&self) -> &[String] {
        self.cap_add.as_deref().unwrap_or(&[])
    }

    /// Security options, empty when unauthored.
    pub fn security_opt(&self) -> &[String] {
        self.security_opt.as_deref().unwrap_or(&[])
    }

    /// Apply variable substitution to configuration fields
    ///
    /// This method applies variable substitution to the following fields:
    /// - `workspace_folder`
    /// - `mounts` (string forms)
    /// - Lifecycle commands (string or array entries)
    /// - `run_args`
    /// - `container_env` values
    ///
    /// ## Arguments
    ///
    /// * `context` - Substitution context with variable values
    ///
    /// ## Returns
    ///
    /// Returns a tuple of (substituted_config, substitution_report).
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::DevContainerConfig;
    /// use deacon_core::variable::SubstitutionContext;
    /// use std::path::Path;
    ///
    /// # fn example() -> anyhow::Result<()> {
    /// let mut config = DevContainerConfig::default();
    /// config.workspace_folder = Some("${localWorkspaceFolder}/src".to_string());
    ///
    /// let context = SubstitutionContext::new(Path::new("/workspace"))?;
    /// let (substituted_config, report) = config.apply_variable_substitution(&context);
    ///
    /// println!("Substituted workspace folder: {:?}", substituted_config.workspace_folder);
    /// println!("Substitutions made: {}", report.replacements.len());
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all)]
    pub fn apply_variable_substitution(
        &self,
        context: &SubstitutionContext,
    ) -> (Self, SubstitutionReport) {
        let mut report = SubstitutionReport::new();
        let mut config = self.clone();

        debug!("Applying variable substitution to DevContainer configuration");

        // Substitute name
        if let Some(ref name) = config.name {
            config.name = Some(VariableSubstitution::substitute_string(
                name,
                context,
                &mut report,
            ));
        }

        // Substitute image (per #124 — image refs may legally include
        // `${variable}` tags per the spec; deacon was emitting them
        // verbatim to docker run/create).
        if let Some(ref image) = config.image {
            config.image = Some(VariableSubstitution::substitute_string(
                image,
                context,
                &mut report,
            ));
        }

        // Substitute docker_compose_file (string or array of strings
        // carrying `${localWorkspaceFolder}/compose.yml`-style paths). #124.
        if let Some(ref compose_file) = config.docker_compose_file {
            config.docker_compose_file = Some(VariableSubstitution::substitute_json_value(
                compose_file,
                context,
                &mut report,
            ));
        }

        // Substitute build config: build.args / dockerfile / context / target /
        // cacheFrom commonly carry `${localEnv:*}` / `${localWorkspaceFolder}`
        // template strings (e.g. `"args": {"USER": "${localEnv:USER}"}`). The
        // reference CLI substitutes these; deacon was passing the literal
        // template straight to `docker build`. The whole JSON value is
        // recursively substituted (string leaves only).
        if let Some(ref build) = config.build {
            config.build = Some(VariableSubstitution::substitute_json_value(
                build,
                context,
                &mut report,
            ));
        }

        // Substitute customizations: template strings inside customizations (e.g.
        // `terminal.integrated.cwd = "${localWorkspaceFolder}/src"`) are resolved by
        // the reference CLI; deacon emitted them literally (#312). Recursively
        // substitute string leaves.
        if let Some(ref customizations) = config.customizations {
            config.customizations = Some(VariableSubstitution::substitute_json_value(
                customizations,
                context,
                &mut report,
            ));
        }

        // Substitute the unmodelled passthrough (#921). The reference CLI
        // substitutes its whole configuration document generically, so a
        // top-level property deacon does not model (an unknown key, `$schema`,
        // the legacy `context`, or a wrong-typed property set aside by #916) has
        // its string leaves resolved like any modelled object field. Object KEYS
        // stay as written, as the reference leaves them.
        config.extra = config
            .extra
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    VariableSubstitution::substitute_json_value(value, context, &mut report),
                )
            })
            .collect();

        // …and the per-layer copies the deep merge above cannot represent (#532).
        // The reference substitutes every metadata entry with the very same
        // function it applies to the configuration (`Tr` → `IG`: `i.map(e)`), so a
        // layer left literal here would report a `${localEnv:*}` the reference
        // resolved.
        config.metadata_customizations_layers = config
            .metadata_customizations_layers
            .iter()
            .map(|layer| VariableSubstitution::substitute_json_value(layer, context, &mut report))
            .collect();

        // Substitute workspace_folder
        if let Some(ref workspace_folder) = config.workspace_folder {
            config.workspace_folder = Some(VariableSubstitution::substitute_string(
                workspace_folder,
                context,
                &mut report,
            ));
        }

        // `shutdownAction`, `waitFor`, `userEnvProbe`, `service`, `runServices`, `capAdd`
        // and `securityOpt` (#939). The reference substitutes the whole document, so a template in any of
        // them resolves in `configuration` and `mergedConfiguration` (MEASURED at oracle
        // 0.93.0: `"${localEnv:SA}"` with `SA=none` reports `none`). Their enum checks
        // run on the substituted value ([`ConfigLoader::validate_substituted`]).
        for field in [
            &mut config.shutdown_action,
            &mut config.wait_for,
            &mut config.service,
        ] {
            if let Some(value) = field.as_ref() {
                *field = Some(VariableSubstitution::substitute_string(
                    value,
                    context,
                    &mut report,
                ));
            }
        }
        for services in [
            config.run_services.as_mut(),
            config.cap_add.as_mut(),
            config.security_opt.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            for service in services.iter_mut() {
                *service = VariableSubstitution::substitute_string(service, context, &mut report);
            }
        }
        if let Some(serde_json::Value::String(probe)) = config.extra.get("userEnvProbe") {
            let substituted = VariableSubstitution::substitute_string(probe, context, &mut report);
            config.adopt_substituted_user_env_probe(substituted);
        }

        // `forwardPorts`, `portsAttributes`, `otherPortsAttributes`, `hostRequirements`
        // (#1110); see `substitute_port_and_host_strings`.
        let Ok(()) =
            config.substitute_port_and_host_strings::<std::convert::Infallible>(&mut |text| {
                Ok(VariableSubstitution::substitute_string(
                    text,
                    context,
                    &mut report,
                ))
            });

        // Substitute workspace_mount
        if let Some(ref workspace_mount) = config.workspace_mount {
            config.workspace_mount = Some(VariableSubstitution::substitute_string(
                workspace_mount,
                context,
                &mut report,
            ));
        }

        // Substitute mounts (JSON values that may contain strings)
        config.mounts = config.mounts.as_ref().map(|mounts| {
            mounts
                .iter()
                .map(|mount| {
                    VariableSubstitution::substitute_json_value(mount, context, &mut report)
                })
                .collect()
        });

        // Substitute run_args
        config.run_args = config.run_args.as_ref().map(|run_args| {
            run_args
                .iter()
                .map(|arg| VariableSubstitution::substitute_string(arg, context, &mut report))
                .collect()
        });

        // Substitute container_env values
        config.container_env = config.container_env.as_ref().map(|container_env| {
            container_env
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        VariableSubstitution::substitute_string(value, context, &mut report),
                    )
                })
                .collect()
        });

        // Substitute remote_env values (per spec, variables expand inside any
        // string value; remote_env values are strings — keys are not).
        config.remote_env = config.remote_env.as_ref().map(|remote_env| {
            remote_env
                .iter()
                .map(|(key, value)| {
                    let substituted_value = value
                        .as_ref()
                        .map(|v| VariableSubstitution::substitute_string(v, context, &mut report));
                    (key.clone(), substituted_value)
                })
                .collect()
        });

        // Substitute container_user
        if let Some(ref container_user) = config.container_user {
            config.container_user = Some(VariableSubstitution::substitute_string(
                container_user,
                context,
                &mut report,
            ));
        }

        // Substitute remote_user
        if let Some(ref remote_user) = config.remote_user {
            config.remote_user = Some(VariableSubstitution::substitute_string(
                remote_user,
                context,
                &mut report,
            ));
        }

        // Substitute lifecycle commands
        if let Some(ref cmd) = config.on_create_command {
            config.on_create_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        if let Some(ref cmd) = config.post_create_command {
            config.post_create_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        if let Some(ref cmd) = config.post_start_command {
            config.post_start_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        if let Some(ref cmd) = config.post_attach_command {
            config.post_attach_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        if let Some(ref cmd) = config.initialize_command {
            config.initialize_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        if let Some(ref cmd) = config.update_content_command {
            config.update_content_command = Some(VariableSubstitution::substitute_json_value(
                cmd,
                context,
                &mut report,
            ));
        }

        debug!(
            "Variable substitution complete - {} replacements, {} unknown variables",
            report.replacements.len(),
            report.unknown_variables.len()
        );

        (config, report)
    }

    /// Apply variable substitution to the configuration with advanced options
    ///
    /// This method applies variable substitution to selected string and JSON fields in the configuration
    /// using advanced substitution features including multi-pass resolution, cycle detection,
    /// and strict mode.
    ///
    /// ## Arguments
    ///
    /// * `context` - Substitution context containing variable values
    /// * `options` - Advanced substitution options
    /// * `report` - Mutable report to track substitutions
    ///
    /// ## Returns
    ///
    /// Returns the substituted configuration.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::DevContainerConfig;
    /// use deacon_core::variable::{SubstitutionContext, SubstitutionOptions, SubstitutionReport};
    /// use std::path::Path;
    ///
    /// # fn example() -> anyhow::Result<()> {
    /// let mut config = DevContainerConfig::default();
    /// config.workspace_folder = Some("${localWorkspaceFolder}/src".to_string());
    ///
    /// let context = SubstitutionContext::new(Path::new("/workspace"))?;
    /// let options = SubstitutionOptions::default();
    /// let mut report = SubstitutionReport::new();
    ///
    /// let substituted_config = config.apply_variable_substitution_advanced(&context, &options, &mut report)?;
    ///
    /// println!("Substituted workspace folder: {:?}", substituted_config.workspace_folder);
    /// println!("Substitutions made: {}", report.replacements.len());
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all)]
    pub fn apply_variable_substitution_advanced(
        &self,
        context: &SubstitutionContext,
        options: &crate::variable::SubstitutionOptions,
        report: &mut SubstitutionReport,
    ) -> crate::errors::Result<Self> {
        let mut config = self.clone();

        debug!("Applying advanced variable substitution to DevContainer configuration");

        // Substitute name
        if let Some(ref name) = config.name {
            config.name = Some(VariableSubstitution::substitute_string_advanced(
                name, context, options, report,
            )?);
        }

        // Substitute image and docker_compose_file (parity with
        // apply_variable_substitution — both carry `${...}` templates that flow
        // into docker run/compose; the advanced path was missing them).
        if let Some(ref image) = config.image {
            config.image = Some(VariableSubstitution::substitute_string_advanced(
                image, context, options, report,
            )?);
        }
        if let Some(ref compose_file) = config.docker_compose_file {
            config.docker_compose_file =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    compose_file,
                    context,
                    options,
                    report,
                )?);
        }

        // Substitute workspace_folder
        if let Some(ref workspace_folder) = config.workspace_folder {
            config.workspace_folder = Some(VariableSubstitution::substitute_string_advanced(
                workspace_folder,
                context,
                options,
                report,
            )?);
        }

        // `shutdownAction`, `waitFor`, `userEnvProbe`, `service`, `runServices`, `capAdd`
        // and `securityOpt`, as in
        // `apply_variable_substitution` (#939).
        for field in [
            &mut config.shutdown_action,
            &mut config.wait_for,
            &mut config.service,
        ] {
            if let Some(value) = field.as_ref() {
                *field = Some(VariableSubstitution::substitute_string_advanced(
                    value, context, options, report,
                )?);
            }
        }
        for services in [
            config.run_services.as_mut(),
            config.cap_add.as_mut(),
            config.security_opt.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            for service in services.iter_mut() {
                *service = VariableSubstitution::substitute_string_advanced(
                    service, context, options, report,
                )?;
            }
        }
        if let Some(serde_json::Value::String(probe)) = config.extra.get("userEnvProbe") {
            let substituted =
                VariableSubstitution::substitute_string_advanced(probe, context, options, report)?;
            config.adopt_substituted_user_env_probe(substituted);
        }

        // `forwardPorts`, `portsAttributes`, `otherPortsAttributes`, `hostRequirements`,
        // as in `apply_variable_substitution` (#1110).
        config.substitute_port_and_host_strings(&mut |text| {
            VariableSubstitution::substitute_string_advanced(text, context, options, report)
        })?;

        // Substitute workspace_mount
        if let Some(ref workspace_mount) = config.workspace_mount {
            config.workspace_mount = Some(VariableSubstitution::substitute_string_advanced(
                workspace_mount,
                context,
                options,
                report,
            )?);
        }

        // Substitute build config (build.args / dockerfile / context / target /
        // cacheFrom) — see apply_variable_substitution for rationale.
        if let Some(ref build) = config.build {
            config.build = Some(VariableSubstitution::substitute_json_value_with_options(
                build, context, options, report,
            )?);
        }

        // Substitute customizations — see apply_variable_substitution (#312).
        if let Some(ref customizations) = config.customizations {
            config.customizations = Some(VariableSubstitution::substitute_json_value_with_options(
                customizations,
                context,
                options,
                report,
            )?);
        }

        // Substitute the unmodelled passthrough — see apply_variable_substitution (#921).
        let mut substituted_extra = serde_json::Map::with_capacity(config.extra.len());
        for (key, value) in &config.extra {
            substituted_extra.insert(
                key.clone(),
                VariableSubstitution::substitute_json_value_with_options(
                    value, context, options, report,
                )?,
            );
        }
        config.extra = substituted_extra;

        // …and the per-layer copies (#532) — see apply_variable_substitution.
        let mut substituted_layers =
            Vec::with_capacity(config.metadata_customizations_layers.len());
        for layer in &config.metadata_customizations_layers {
            substituted_layers.push(VariableSubstitution::substitute_json_value_with_options(
                layer, context, options, report,
            )?);
        }
        config.metadata_customizations_layers = substituted_layers;

        // Substitute mounts (JSON values that may contain strings). Each of these
        // rebuilds through the `Option` so an unauthored property stays absent
        // rather than becoming an authored empty collection (#398).
        if let Some(ref mounts) = config.mounts {
            let mut substituted_mounts = Vec::new();
            for mount in mounts {
                substituted_mounts.push(VariableSubstitution::substitute_json_value_with_options(
                    mount, context, options, report,
                )?);
            }
            config.mounts = Some(substituted_mounts);
        }

        // Substitute run_args
        if let Some(ref run_args) = config.run_args {
            let mut substituted_run_args = Vec::new();
            for arg in run_args {
                substituted_run_args.push(VariableSubstitution::substitute_string_advanced(
                    arg, context, options, report,
                )?);
            }
            config.run_args = Some(substituted_run_args);
        }

        // Substitute container environment variables
        if let Some(ref container_env) = config.container_env {
            let mut substituted_container_env = IndexMap::new();
            for (key, value) in container_env {
                let substituted_value = VariableSubstitution::substitute_string_advanced(
                    value, context, options, report,
                )?;
                substituted_container_env.insert(key.clone(), substituted_value);
            }
            config.container_env = Some(substituted_container_env);
        }

        // Substitute remote environment variables
        if let Some(ref remote_env) = config.remote_env {
            let mut substituted_remote_env = IndexMap::new();
            for (key, value) in remote_env {
                if let Some(val) = value {
                    let substituted_value = VariableSubstitution::substitute_string_advanced(
                        val, context, options, report,
                    )?;
                    substituted_remote_env.insert(key.clone(), Some(substituted_value));
                } else {
                    substituted_remote_env.insert(key.clone(), None);
                }
            }
            config.remote_env = Some(substituted_remote_env);
        }

        // Substitute container_user
        if let Some(ref container_user) = config.container_user {
            config.container_user = Some(VariableSubstitution::substitute_string_advanced(
                container_user,
                context,
                options,
                report,
            )?);
        }

        // Substitute remote_user
        if let Some(ref remote_user) = config.remote_user {
            config.remote_user = Some(VariableSubstitution::substitute_string_advanced(
                remote_user,
                context,
                options,
                report,
            )?);
        }

        // Substitute lifecycle commands
        if let Some(ref on_create_command) = config.on_create_command {
            config.on_create_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    on_create_command,
                    context,
                    options,
                    report,
                )?);
        }

        if let Some(ref update_content_command) = config.update_content_command {
            config.update_content_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    update_content_command,
                    context,
                    options,
                    report,
                )?);
        }

        if let Some(ref post_create_command) = config.post_create_command {
            config.post_create_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    post_create_command,
                    context,
                    options,
                    report,
                )?);
        }

        if let Some(ref post_start_command) = config.post_start_command {
            config.post_start_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    post_start_command,
                    context,
                    options,
                    report,
                )?);
        }

        if let Some(ref post_attach_command) = config.post_attach_command {
            config.post_attach_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    post_attach_command,
                    context,
                    options,
                    report,
                )?);
        }

        if let Some(ref initialize_command) = config.initialize_command {
            config.initialize_command =
                Some(VariableSubstitution::substitute_json_value_with_options(
                    initialize_command,
                    context,
                    options,
                    report,
                )?);
        }

        debug!(
            "Advanced variable substitution completed: {} substitutions, {} unknown variables",
            report.replacements.len(),
            report.unknown_variables.len()
        );

        Ok(config)
    }

    /// Get Docker Compose files as a vector of strings
    ///
    /// Parses the `docker_compose_file` field which can be either a string or an array of strings.
    ///
    /// ## Returns
    ///
    /// Returns a vector of compose file paths. Empty vector if no compose files are specified.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::DevContainerConfig;
    /// use serde_json::json;
    ///
    /// let mut config = DevContainerConfig::default();
    /// config.docker_compose_file = Some(json!("docker-compose.yml"));
    /// assert_eq!(config.get_compose_files(), vec!["docker-compose.yml"]);
    ///
    /// config.docker_compose_file = Some(json!(["docker-compose.yml", "docker-compose.override.yml"]));
    /// assert_eq!(config.get_compose_files(), vec!["docker-compose.yml", "docker-compose.override.yml"]);
    /// ```
    pub fn get_compose_files(&self) -> Vec<String> {
        match &self.docker_compose_file {
            Some(serde_json::Value::String(file)) => vec![file.clone()],
            Some(serde_json::Value::Array(files)) => files
                .iter()
                .filter_map(|f| f.as_str())
                .map(|s| s.to_string())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Check if this configuration uses Docker Compose
    ///
    /// Both `dockerComposeFile` **and** `service` must be present. That is the spec's own
    /// definition of the scenario — `devcontainer-reference.md` §"Docker Compose based"
    /// lists exactly those two as "The required parameters", and
    /// `devcontainerjson-reference.md` marks each **Required** "when using Docker Compose".
    ///
    /// The test is **presence, not truthiness**: an authored `""`, `[]` or `[""]` still
    /// selects Compose, because emptiness is a property of the path list, not of whether
    /// the author declared a Compose configuration. A JSON `null` deserializes to `None`
    /// and therefore reads as unauthored.
    ///
    /// Measured divergence (#399, oracle `@devcontainers/cli` 0.87.0): the reference keys
    /// this off `dockerComposeFile` **alone** — key presence, including an authored
    /// `null` — so a document naming a Compose file but no `service` is a Compose
    /// configuration to it and a single-container one here. That changes the reported
    /// `workspace.workspaceFolder`/`workspaceMount`. Emptiness is NOT the axis: with
    /// `service` present, `""` / `[]` / `[""]` produce byte-identical
    /// `read-configuration` output on both sides. Left as measured pending adjudication;
    /// deacon is the side that matches the spec text above.
    ///
    /// ## Returns
    ///
    /// Returns true if `docker_compose_file` is specified and `service` is specified.
    pub fn uses_compose(&self) -> bool {
        self.docker_compose_file.is_some() && self.service.is_some()
    }

    /// Whether this is a Dockerfile configuration: a top-level `dockerFile` or a
    /// `build.dockerfile` is set, whatever else the document says. The reference's
    /// `isDockerFileConfig` (`src/spec-configuration/configuration.ts:221-223`,
    /// `'dockerFile' in config || ('build' in config && 'dockerfile' in
    /// config.build)`), so a Dockerfile wins over `image` (#1033, #1034).
    pub fn is_dockerfile_config(&self) -> bool {
        self.dockerfile.is_some()
            || self
                .build
                .as_ref()
                .and_then(|build| build.as_object())
                .is_some_and(|build| build.contains_key("dockerfile"))
    }

    /// Drop `image` when the document is a Dockerfile configuration, so every
    /// site that branches on `image` builds the Dockerfile, as the reference does
    /// (#1033, #1034). Returns the dropped image reference. The loader has already
    /// warned (strict: refused) per document; `build` and `up` call this on the
    /// configuration they act on, never on what `read-configuration` echoes.
    pub fn drop_image_for_dockerfile(&mut self) -> Option<String> {
        if self.is_dockerfile_config() {
            self.image.take()
        } else {
            None
        }
    }

    /// Get all services to start (primary service + run services)
    ///
    /// ## Returns
    ///
    /// Returns a vector containing the primary service (if specified) followed by any run services.
    pub fn get_all_services(&self) -> Vec<String> {
        let mut services = Vec::new();
        if let Some(ref service) = self.service {
            services.push(service.clone());
        }
        services.extend(self.run_services().iter().cloned());
        services
    }

    /// Check if the configuration specifies stopCompose shutdown action
    ///
    /// ## Returns
    ///
    /// Returns true if shutdown_action is set to "stopCompose".
    pub fn has_stop_compose_shutdown(&self) -> bool {
        self.shutdown_action
            .as_ref()
            .map(|action| action == "stopCompose")
            .unwrap_or(false)
    }
}

/// The value a `remoteEnv` entry is exported with. An entry authored as `null` is
/// exported as the string `"null"`, which is what the reference CLI's string
/// interpolation produces for it in `exec` and in every lifecycle hook (MEASURED at
/// oracle 0.93.0, #932). deacon used to export the empty string.
pub fn remote_env_value(value: Option<&str>) -> String {
    value.unwrap_or("null").to_string()
}

/// Record every `null` in a configuration document as a key path (through objects
/// only), then remove the TOP-LEVEL ones so the document types as if they were
/// omitted (#916). See [`DevContainerConfig::authored_nulls`].
pub fn take_authored_nulls(document: &mut serde_json::Value) -> Vec<Vec<String>> {
    fn walk(value: &serde_json::Value, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        if let serde_json::Value::Object(obj) = value {
            for (key, child) in obj {
                prefix.push(key.clone());
                if child.is_null() {
                    out.push(prefix.clone());
                } else {
                    walk(child, prefix, out);
                }
                prefix.pop();
            }
        }
    }
    let mut paths = Vec::new();
    walk(document, &mut Vec::new(), &mut paths);
    if let Some(obj) = document.as_object_mut() {
        for path in paths.iter().filter(|p| p.len() == 1) {
            obj.remove(&path[0]);
        }
    }
    paths
}

/// `base` followed by every path in `overlay` that `base` does not already hold.
fn union_in_order(base: &[Vec<String>], overlay: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut out = base.to_vec();
    for path in overlay {
        if !out.contains(path) {
            out.push(path.clone());
        }
    }
    out
}

/// Type one `devcontainer.metadata` entry.
///
/// An entry records the configuration as authored, so a `containerEnv` value written
/// as `null` is recorded as `null` (#932). It is typed as the string `"null"`, which is
/// what the reference passes to the container for it, so that one such value does not
/// make the whole label unreadable.
///
/// Each such value is recorded in [`DevContainerConfig::authored_nulls`], so a document
/// built from a merge that includes this entry can print the `null` back
/// ([`DevContainerConfig::insert_container_env_nulls`]).
pub fn type_metadata_entry(
    mut entry: serde_json::Value,
) -> std::result::Result<DevContainerConfig, serde_json::Error> {
    let mut nulls = Vec::new();
    if let Some(serde_json::Value::Object(env)) = entry.get_mut("containerEnv") {
        for (name, value) in env.iter_mut().filter(|(_, v)| v.is_null()) {
            *value = serde_json::Value::String("null".to_string());
            nulls.push(vec!["containerEnv".to_string(), name.clone()]);
        }
    }
    let mut config = type_setting_aside(entry)?;
    config.authored_nulls = nulls;
    Ok(config)
}

/// Type a document, setting aside each top-level property that does not type ON ITS
/// OWN: `features` into its raw-JSON field, anything else into `extra`, verbatim.
///
/// The label is a record of a configuration the reference accepted, so a property
/// the configuration's own load set aside (#916) is recorded as written and must not
/// make the whole label unreadable when it is read back (#931).
fn type_setting_aside(
    document: serde_json::Value,
) -> std::result::Result<DevContainerConfig, serde_json::Error> {
    let whole_error = match serde_json::from_value::<DevContainerConfig>(document.clone()) {
        Ok(config) => return Ok(config),
        Err(e) => e,
    };
    let serde_json::Value::Object(mut map) = document else {
        return Err(whole_error);
    };
    let mut set_aside = Vec::new();
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let mut single = serde_json::Map::new();
        if let Some(value) = map.get(&key) {
            single.insert(key.clone(), value.clone());
        }
        if serde_json::from_value::<DevContainerConfig>(single.into()).is_err() {
            if let Some(value) = map.shift_remove(&key) {
                set_aside.push((key, value));
            }
        }
    }
    if set_aside.is_empty() {
        return Err(whole_error);
    }
    let mut config: DevContainerConfig = serde_json::from_value(serde_json::Value::Object(map))?;
    for (key, value) in set_aside {
        if key == "features" {
            config.features = Some(value);
        } else {
            config.extra.insert(key, value);
        }
    }
    Ok(config)
}

/// Parse a `devcontainer.metadata` image LABEL value into partial config entries.
///
/// Per the containers.dev image-metadata specification, the LABEL may hold either
/// a single partial `devcontainer.json` **object** or an **array** of such
/// partial entries. Both forms MUST be accepted and yield the same merge
/// behavior (see the reference CLI's `imageMetadata` handling). Returns the
/// parsed entries, or a serde error if the JSON is malformed or an entry does
/// not deserialize as a `DevContainerConfig`.
pub fn parse_image_metadata_label(
    label_json: &str,
) -> std::result::Result<Vec<DevContainerConfig>, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(label_json)?;
    match value {
        serde_json::Value::Array(values) => values.into_iter().map(type_metadata_entry).collect(),
        // A single object (or any other scalar, which will fail deserialization
        // below with a precise serde error) is treated as one entry.
        other => Ok(vec![type_metadata_entry(other)?]),
    }
}

impl Default for DevContainerConfig {
    fn default() -> Self {
        Self {
            extends: None,
            name: None,
            image: None,
            dockerfile: None,
            build: None,
            docker_compose_file: None,
            service: None,
            run_services: None,
            features: None,
            override_feature_install_order: None,
            customizations: None,
            workspace_folder: None,
            workspace_mount: None,
            mounts: None,
            container_env: None,
            remote_env: None,
            container_user: None,
            remote_user: None,
            update_remote_user_uid: None,
            user_env_probe: None,
            forward_ports: None,
            app_port: None,
            ports_attributes: None,
            other_ports_attributes: None,
            run_args: None,
            shutdown_action: None,
            override_command: None,
            wait_for: None,
            on_create_command: None,
            post_start_command: None,
            post_create_command: None,
            post_attach_command: None,
            initialize_command: None,
            update_content_command: None,
            host_requirements: None,
            privileged: None,
            init: None,
            cap_add: None,
            security_opt: None,
            secrets: None,
            metadata_lifecycle_layers: Vec::new(),
            host_requirements_layers: Vec::new(),
            metadata_customizations_layers: Vec::new(),
            authored_nulls: Vec::new(),
            extra: serde_json::Map::new(),
        }
    }
}

/// Configuration merger that implements the DevContainer specification merge rules.
///
/// The merger follows these rules:
/// - Arrays override (no concatenation) for lifecycle commands
/// - Maps deep-merge with later precedence
/// - Features map merge keyed by id
/// - containerEnv & remoteEnv last-writer-wins
/// - runArgs concatenate
pub struct ConfigMerger;

impl ConfigMerger {
    /// Merge multiple configurations in order, with later configs taking precedence.
    ///
    /// ## Arguments
    ///
    /// * `configs` - Configurations to merge in order (first = lowest precedence)
    ///
    /// ## Returns
    ///
    /// Returns the merged configuration following DevContainer merge rules.
    #[instrument(skip_all)]
    pub fn merge_configs(configs: &[DevContainerConfig]) -> DevContainerConfig {
        if configs.is_empty() {
            return DevContainerConfig::default();
        }

        if configs.len() == 1 {
            return configs[0].clone();
        }

        debug!("Merging {} configurations", configs.len());

        let mut result = DevContainerConfig::default();

        for (i, config) in configs.iter().enumerate() {
            debug!("Merging configuration {} of {}", i + 1, configs.len());
            result = Self::merge_two_configs(&result, config);
        }

        debug!("Configuration merge complete");
        result
    }

    /// Merge the documents of ONE configuration in order, the later document
    /// winning: an `extends` chain (base first), then any merge fragments.
    ///
    /// This is [`ConfigMerger::merge_configs`] plus one rule for a property a
    /// document set aside because it did not type (#916): the later document's value
    /// for it, typed or set aside, shadows the earlier one's whole (see
    /// `DevContainerConfig::shadow_for_overlay`). A set-aside value cannot be combined
    /// with another, and without this rule the earlier typed value would survive and
    /// the later set-aside one be dropped. `extends` is a deacon extension
    /// (`ext-extends-resolution`), so this follows deacon's overlay-wins semantics.
    ///
    /// Image-metadata merges use [`ConfigMerger::merge_image_metadata`], which follows
    /// the reference's `mergeConfiguration` instead.
    pub fn merge_documents(configs: &[DevContainerConfig]) -> DevContainerConfig {
        // One document is taken as it is, as `merge_configs` takes it: merging it into
        // an empty configuration would, for one, fold two versions of one Feature.
        if let [only] = configs {
            return only.clone();
        }
        let mut result = DevContainerConfig::default();
        for config in configs {
            let mut base = result;
            base.shadow_for_overlay(config);
            result = Self::merge_two_configs(&base, config);
        }
        result
    }

    /// Merge `devcontainer.metadata` entries in order, the configuration's own entry
    /// (when there is one) last, as the reference's `mergeConfiguration` reads them
    /// (`src/spec-node/imageMetadata.ts`, 0.93.0).
    ///
    /// This is [`ConfigMerger::merge_configs`] plus the reference's rules for a value an
    /// entry set aside because it did not type (#916, #1116): a truthy set-aside
    /// `remoteUser`, `shutdownAction`, … wins over an earlier entry's typed value as the
    /// reference's `reversed.find(entry => entry.X)` picks it, a falsy one is skipped, a
    /// set-aside `init`/`privileged` counts as its truthiness, and a set-aside
    /// `overrideCommand`/`updateRemoteUserUID` is never picked. Properties the
    /// reference combines across entries keep every entry's value (see
    /// `MetadataMergeRule::Combined`).
    pub fn merge_image_metadata(configs: &[DevContainerConfig]) -> DevContainerConfig {
        let canonical = |config: &DevContainerConfig| {
            let mut config = config.clone();
            config.canonicalize_for_metadata_merge();
            config
        };
        // One entry is taken as it is, as `merge_configs` takes it: merging it into an
        // empty configuration would, for one, fold two versions of one Feature.
        if let [only] = configs {
            return canonical(only);
        }
        let mut result = DevContainerConfig::default();
        for config in configs {
            let overlay = canonical(config);
            let mut base = result;
            base.shadow_for_metadata_entry(&overlay);
            result = Self::merge_two_configs(&base, &overlay);
        }
        result
    }

    /// Merge two configurations with the second taking precedence.
    fn merge_two_configs(
        base: &DevContainerConfig,
        overlay: &DevContainerConfig,
    ) -> DevContainerConfig {
        let mut merged = DevContainerConfig {
            // extends is not merged - it's resolved before merging
            extends: overlay.extends.clone().or_else(|| base.extends.clone()),

            // Simple field overrides (last writer wins)
            name: overlay.name.clone().or_else(|| base.name.clone()),
            image: overlay.image.clone().or_else(|| base.image.clone()),
            dockerfile: overlay
                .dockerfile
                .clone()
                .or_else(|| base.dockerfile.clone()),
            build: overlay.build.clone().or_else(|| base.build.clone()),
            workspace_folder: overlay
                .workspace_folder
                .clone()
                .or_else(|| base.workspace_folder.clone()),
            workspace_mount: overlay
                .workspace_mount
                .clone()
                .or_else(|| base.workspace_mount.clone()),
            app_port: overlay.app_port.clone().or_else(|| base.app_port.clone()),
            shutdown_action: overlay
                .shutdown_action
                .clone()
                .or_else(|| base.shutdown_action.clone()),
            override_command: overlay.override_command.or(base.override_command),
            wait_for: overlay.wait_for.clone().or_else(|| base.wait_for.clone()),
            // Docker Compose fields
            docker_compose_file: overlay
                .docker_compose_file
                .clone()
                .or_else(|| base.docker_compose_file.clone()),
            service: overlay.service.clone().or_else(|| base.service.clone()),
            // runServices: replace-if-non-empty (Compose-specific, not in upstream merge spec)
            run_services: combine_if_authored(&base.run_services, &overlay.run_services, || {
                if overlay.run_services().is_empty() {
                    base.run_services().to_vec()
                } else {
                    overlay.run_services().to_vec()
                }
            }),
            // Features: merged by CANONICAL Feature id, not by literal map key (#411).
            features: combine_if_authored(&base.features, &overlay.features, || {
                Self::merge_feature_maps(base.features(), overlay.features())
            }),

            // Override feature install order: last writer wins
            override_feature_install_order: overlay
                .override_feature_install_order
                .clone()
                .or_else(|| base.override_feature_install_order.clone()),

            // Customizations: deep merge as objects
            customizations: combine_if_authored(
                &base.customizations,
                &overlay.customizations,
                || Self::merge_json_objects(base.customizations(), overlay.customizations()),
            ),

            // Mounts: dedupe per container-side target, last-wins in declaration order
            // (matches upstream `mergeMounts` in devcontainers/cli's mergeConfiguration).
            // forwardPorts: dedupe with `localhost:N` ↔ Number(N) normalization, preserving
            // first-seen order (matches upstream `mergeForwardPorts`).
            mounts: combine_if_authored(&base.mounts, &overlay.mounts, || {
                crate::mount::union_mounts_by_target(base.mounts(), overlay.mounts())
            }),
            forward_ports: combine_if_authored(&base.forward_ports, &overlay.forward_ports, || {
                Self::union_forward_ports(base.forward_ports(), overlay.forward_ports())
            }),
            on_create_command: overlay
                .on_create_command
                .clone()
                .or_else(|| base.on_create_command.clone()),
            post_start_command: overlay
                .post_start_command
                .clone()
                .or_else(|| base.post_start_command.clone()),
            post_create_command: overlay
                .post_create_command
                .clone()
                .or_else(|| base.post_create_command.clone()),
            post_attach_command: overlay
                .post_attach_command
                .clone()
                .or_else(|| base.post_attach_command.clone()),
            initialize_command: overlay
                .initialize_command
                .clone()
                .or_else(|| base.initialize_command.clone()),
            update_content_command: overlay
                .update_content_command
                .clone()
                .or_else(|| base.update_content_command.clone()),

            // Maps: last writer wins for env vars
            container_env: combine_if_authored(&base.container_env, &overlay.container_env, || {
                Self::merge_string_maps(base.container_env(), overlay.container_env())
            }),
            remote_env: combine_if_authored(&base.remote_env, &overlay.remote_env, || {
                Self::merge_optional_string_maps(base.remote_env(), overlay.remote_env())
            }),

            // User configuration: last writer wins
            container_user: overlay
                .container_user
                .clone()
                .or_else(|| base.container_user.clone()),
            remote_user: overlay
                .remote_user
                .clone()
                .or_else(|| base.remote_user.clone()),
            update_remote_user_uid: overlay
                .update_remote_user_uid
                .or(base.update_remote_user_uid),
            // A `userEnvProbe` the overlay set aside in `extra` (a template, #939, or a
            // value outside the enum, #916) is the overlay's value and wins over a typed
            // base one; keeping the base's would make `drop_shadowed_extra` discard the
            // overlay's. A template then becomes the typed field on substitution.
            user_env_probe: if overlay.extra.contains_key("userEnvProbe") {
                None
            } else {
                overlay.user_env_probe.or(base.user_env_probe)
            },

            // runArgs: concatenate arrays
            run_args: combine_if_authored(&base.run_args, &overlay.run_args, || {
                Self::concat_string_arrays(base.run_args(), overlay.run_args())
            }),

            // Port attributes: deep merge maps
            ports_attributes: combine_if_authored(
                &base.ports_attributes,
                &overlay.ports_attributes,
                || {
                    Self::merge_port_attributes_maps(
                        base.ports_attributes(),
                        overlay.ports_attributes(),
                    )
                },
            ),
            other_ports_attributes: overlay
                .other_ports_attributes
                .clone()
                .or_else(|| base.other_ports_attributes.clone()),

            // Host requirements: field-wise max for cpus/memory/storage, OR-merge for gpu
            // (matches upstream `mergeHostRequirements` in devcontainers/cli's
            // mergeConfiguration). Falls back to whichever side is `Some` when only one
            // contributes.
            host_requirements: Self::merge_host_requirements(
                base.host_requirements.as_ref(),
                overlay.host_requirements.as_ref(),
            ),
            host_requirements_layers: Self::merge_host_requirements_layers(base, overlay),

            // Security options: OR semantics for privileged and init; set-union for cap_add /
            // security_opt to match upstream `unionOrUndefined` in
            // devcontainers/cli/src/spec-node/imageMetadata.ts (mergeConfiguration). Duplicates
            // are dropped while preserving first-seen order across the metadata chain.
            privileged: Self::merge_bool_or(base.privileged, overlay.privileged),
            init: Self::merge_bool_or(base.init, overlay.init),
            cap_add: combine_if_authored(&base.cap_add, &overlay.cap_add, || {
                Self::union_arrays(base.cap_add(), overlay.cap_add())
            }),
            security_opt: combine_if_authored(&base.security_opt, &overlay.security_opt, || {
                Self::union_arrays(base.security_opt(), overlay.security_opt())
            }),

            // secrets: key-level merge, leaf wins on conflict (matches
            // containerEnv semantics; #72). Parent keys not redeclared in
            // the overlay are preserved.
            secrets: Self::merge_secrets(base.secrets.as_ref(), overlay.secrets.as_ref()),

            // Lower-precedence lifecycle layers: CONCATENATED in precedence
            // order, never overwritten (#467). This is not a config property —
            // it is the carried record of hooks that layers below this merge
            // contributed, and the merge's own last-wins on the singular
            // `*_command` fields is exactly what would otherwise lose them.
            // For a config-vs-config merge (an `extends` chain) both sides are
            // empty and this is a no-op, so overlay-wins semantics there are
            // untouched.
            metadata_lifecycle_layers: base
                .metadata_lifecycle_layers
                .iter()
                .chain(overlay.metadata_lifecycle_layers.iter())
                .cloned()
                .collect(),

            // Lower-precedence `customizations` contributions: CONCATENATED in
            // precedence order for the same reason (#532). The singular
            // `customizations` field below still deep-merges — that is what every
            // non-reporting consumer reads — but the per-contributor boundaries
            // upstream's `mergeConfiguration` reports as per-tool ARRAYS only
            // survive here.
            metadata_customizations_layers: base
                .metadata_customizations_layers
                .iter()
                .chain(overlay.metadata_customizations_layers.iter())
                .cloned()
                .collect(),

            // Authored `null`s: UNIONED, base first (#916). A `null` contributes no
            // value, so it never clears a lower layer's; `insert_authored_nulls`
            // re-emits it only where the merged document has no value for the key.
            authored_nulls: union_in_order(&base.authored_nulls, &overlay.authored_nulls),

            // Unmodeled fields: deep-merge, overlay wins (preserved for
            // forward-compat rather than dropped). Mirrors customizations/features.
            extra: merge_extra_maps(&base.extra, &overlay.extra),
        };
        drop_shadowed_extra(&mut merged);
        merged
    }

    /// Merge two optional secrets maps, with the overlay (leaf) winning
    /// on duplicate keys.
    fn merge_secrets(
        base: Option<&HashMap<String, SecretMetadata>>,
        overlay: Option<&HashMap<String, SecretMetadata>>,
    ) -> Option<HashMap<String, SecretMetadata>> {
        match (base, overlay) {
            (None, None) => None,
            (Some(b), None) => Some(b.clone()),
            (None, Some(o)) => Some(o.clone()),
            (Some(b), Some(o)) => {
                let mut merged = b.clone();
                for (k, v) in o {
                    merged.insert(k.clone(), v.clone());
                }
                Some(merged)
            }
        }
    }

    /// Merge two JSON objects deeply
    pub fn merge_json_objects(
        base: &serde_json::Value,
        overlay: &serde_json::Value,
    ) -> serde_json::Value {
        match (base, overlay) {
            (serde_json::Value::Object(base_obj), serde_json::Value::Object(overlay_obj)) => {
                let mut result = base_obj.clone();
                for (key, value) in overlay_obj {
                    match result.get(key) {
                        Some(existing) => {
                            result.insert(key.clone(), Self::merge_json_objects(existing, value));
                        }
                        None => {
                            result.insert(key.clone(), value.clone());
                        }
                    }
                }
                serde_json::Value::Object(result)
            }
            (_, overlay) => overlay.clone(),
        }
    }

    /// Merge two `features` maps, keyed by CANONICAL Feature id rather than by the
    /// literal map key (#411).
    ///
    /// A Feature's map key carries its version (`ghcr.io/…/node:18`), so a child that
    /// bumps a version its base pinned writes a DIFFERENT key. Under a plain key-wise
    /// merge both keys survive, and everything downstream then treats them as two
    /// Features: `up` runs the same install script twice, whichever ran last winning the
    /// binary, and three reporting paths each named a different winner. Since bumping an
    /// inherited version is the central reason to use `extends` at all, the overlay's
    /// entry REPLACES the base's entry for the same canonical id.
    ///
    /// Two deliberate details:
    ///
    /// - The base's POSITION is kept. Declaration order drives Feature install order, and
    ///   the overlay is changing which version to install, not where in the sequence it
    ///   belongs. Moving it to the overlay's position would silently reorder installs.
    /// - The options object is deep-merged, exactly as it is for an identical key. A base
    ///   that configured the Feature keeps that configuration when a child only bumps the
    ///   version; the child can still override any individual option.
    ///
    /// Within a SINGLE document two keys sharing a canonical id is a different situation:
    /// there is no "later" layer, so nothing replaces anything and BOTH Features install
    /// (spec `feature-dependencies.md` §Feature authorship, #430). This rule only fires
    /// when one layer overlays another.
    fn merge_feature_maps(
        base: &serde_json::Value,
        overlay: &serde_json::Value,
    ) -> serde_json::Value {
        let (base_obj, overlay_obj) = match (base, overlay) {
            (serde_json::Value::Object(b), serde_json::Value::Object(o)) => (b, o),
            // Not both objects: fall back to the generic rule (overlay replaces).
            _ => return Self::merge_json_objects(base, overlay),
        };

        let mut result = base_obj.clone();
        for (overlay_key, overlay_value) in overlay_obj {
            let canonical = canonical_feature_id(overlay_key);
            // Does some base key name the same Feature at a (possibly) different version?
            let existing_key = result
                .keys()
                .find(|k| canonical_feature_id(k) == canonical)
                .cloned();

            match existing_key {
                Some(existing_key) if existing_key == *overlay_key => {
                    // Same key: the pre-existing deep-merge of the options object.
                    let merged = Self::merge_json_objects(&result[&existing_key], overlay_value);
                    result.insert(existing_key, merged);
                }
                Some(existing_key) => {
                    // Same Feature, different version: the overlay's version wins, the
                    // base's position and configured options are kept.
                    let merged = Self::merge_json_objects(&result[&existing_key], overlay_value);
                    let mut rebuilt = serde_json::Map::with_capacity(result.len());
                    for (k, v) in &result {
                        if k == &existing_key {
                            rebuilt.insert(overlay_key.clone(), merged.clone());
                        } else {
                            rebuilt.insert(k.clone(), v.clone());
                        }
                    }
                    result = rebuilt;
                }
                None => {
                    result.insert(overlay_key.clone(), overlay_value.clone());
                }
            }
        }
        serde_json::Value::Object(result)
    }

    /// Merge string maps with overlay taking precedence
    fn merge_string_maps(
        base: &IndexMap<String, String>,
        overlay: &IndexMap<String, String>,
    ) -> IndexMap<String, String> {
        let mut result = base.clone();
        result.extend(overlay.clone());
        result
    }

    /// Merge optional string maps with overlay taking precedence
    fn merge_optional_string_maps(
        base: &IndexMap<String, Option<String>>,
        overlay: &IndexMap<String, Option<String>>,
    ) -> IndexMap<String, Option<String>> {
        let mut result = base.clone();
        result.extend(overlay.clone());
        result
    }

    /// Concatenate string arrays
    fn concat_string_arrays(base: &[String], overlay: &[String]) -> Vec<String> {
        let mut result = base.to_vec();
        result.extend_from_slice(overlay);
        result
    }

    /// Merge two optional booleans with OR semantics.
    /// Returns `Some(true)` if either is `Some(true)`, `Some(false)` if both are `Some(false)`,
    /// the `Some` value if only one is `Some`, and `None` if both are `None`.
    fn merge_bool_or(base: Option<bool>, overlay: Option<bool>) -> Option<bool> {
        match (base, overlay) {
            (Some(b), Some(o)) => Some(b || o),
            (a, b) => a.or(b),
        }
    }

    /// Union two slices with deduplication, preserving base ordering.
    /// Appends overlay entries not already present using `PartialEq`.
    /// O(n*m) contains check is acceptable — mount/port arrays are typically < 20 entries.
    fn union_arrays<T: Clone + PartialEq>(base: &[T], overlay: &[T]) -> Vec<T> {
        let mut result = base.to_vec();
        for entry in overlay {
            if !result.contains(entry) {
                result.push(entry.clone());
            }
        }
        result
    }

    /// Merge two `forwardPorts` lists with `localhost:N` ↔ `Number(N)` normalization, matching
    /// upstream `mergeForwardPorts` in `devcontainers/cli/src/spec-node/imageMetadata.ts`.
    ///
    /// Semantics:
    /// - Each entry is normalized to a canonical dedup key: `Number(N)` and `String("localhost:N")`
    ///   share the key `localhost:N`; all other strings are their own keys (so `"3000"` and
    ///   `Number(3000)` remain distinct, mirroring upstream).
    /// - Entries are kept in first-seen order across base+overlay.
    /// - On output, any entry whose canonical key matches `localhost:<u16>` is emitted as
    ///   `PortSpec::Number(N)` (canonicalization); other entries are preserved verbatim.
    fn union_forward_ports(base: &[PortSpec], overlay: &[PortSpec]) -> Vec<PortSpec> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut result: Vec<PortSpec> = Vec::new();
        for entry in base.iter().chain(overlay.iter()) {
            let key = match entry {
                PortSpec::Number(n) => format!("localhost:{}", n),
                PortSpec::String(s) => s.clone(),
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            // Canonicalize `localhost:<u16>` (regardless of original variant) to Number(N).
            let canonical = key
                .strip_prefix("localhost:")
                .and_then(|rest| rest.parse::<u16>().ok())
                .map(PortSpec::Number);
            result.push(canonical.unwrap_or_else(|| entry.clone()));
        }
        result
    }

    /// Merge two optional [`HostRequirements`] following upstream `mergeHostRequirements`
    /// semantics: per-field max for `cpus`/`memory`/`storage`, OR-style merge for `gpu`.
    ///
    /// When only one side is `Some`, it is returned unchanged. When both are `Some`, each
    /// numeric field is canonicalized for comparison (cpus as cores, memory/storage as
    /// bytes), the max is taken, and the result is emitted as `ResourceSpec::Number` (cpus)
    /// or `ResourceSpec::String("<bytes>")` (memory/storage) — matching upstream's
    /// `cpus: number, memory: string, storage: string` output shape.
    fn merge_host_requirements(
        base: Option<&HostRequirements>,
        overlay: Option<&HostRequirements>,
    ) -> Option<HostRequirements> {
        match (base, overlay) {
            (None, None) => None,
            (Some(b), None) => Some(b.clone()),
            (None, Some(o)) => Some(o.clone()),
            (Some(b), Some(o)) => Some(HostRequirements {
                cpus: Self::merge_max_cpus(b.cpus.as_ref(), o.cpus.as_ref()),
                memory: Self::merge_max_bytes(b.memory.as_ref(), o.memory.as_ref()),
                storage: Self::merge_max_bytes(b.storage.as_ref(), o.storage.as_ref()),
                gpu: Self::merge_gpu_requirements(b.gpu.as_ref(), o.gpu.as_ref()),
            }),
        }
    }

    /// The per-document `hostRequirements` a merge keeps for substitution
    /// ([`DevContainerConfig::host_requirements_layers`]): every document's, in
    /// chain order, once either side holds a template or already carries layers;
    /// none otherwise.
    fn merge_host_requirements_layers(
        base: &DevContainerConfig,
        overlay: &DevContainerConfig,
    ) -> Vec<HostRequirementsLayer> {
        let layers_of = |config: &DevContainerConfig| -> Vec<HostRequirementsLayer> {
            if !config.host_requirements_layers.is_empty() {
                return config.host_requirements_layers.clone();
            }
            config
                .host_requirements
                .iter()
                .map(|requirements| HostRequirementsLayer {
                    templated: requirements.has_template(),
                    requirements: requirements.clone(),
                })
                .collect()
        };
        let (base_layers, overlay_layers) = (layers_of(base), layers_of(overlay));
        let deferred = base_layers
            .iter()
            .chain(overlay_layers.iter())
            .any(|layer| layer.templated);
        if !deferred {
            return Vec::new();
        }
        base_layers.into_iter().chain(overlay_layers).collect()
    }

    /// Take the max of two optional CPU specifications (in cores). Unparseable inputs are
    /// treated as 0; the result is emitted as `ResourceSpec::Number` when > 0, else `None`.
    fn merge_max_cpus(a: Option<&ResourceSpec>, b: Option<&ResourceSpec>) -> Option<ResourceSpec> {
        let av = a.and_then(|r| r.parse_cpu_cores().ok()).unwrap_or(0.0);
        let bv = b.and_then(|r| r.parse_cpu_cores().ok()).unwrap_or(0.0);
        let max = av.max(bv);
        if max > 0.0 {
            Some(ResourceSpec::Number(max))
        } else {
            None
        }
    }

    /// Take the max of two optional byte specifications. Unparseable inputs are treated as 0;
    /// the result is emitted as `ResourceSpec::String` of the raw byte count when > 0, else
    /// `None` (matches upstream's `memory ? ${memory} : undefined`).
    fn merge_max_bytes(a: Option<&ResourceSpec>, b: Option<&ResourceSpec>) -> Option<ResourceSpec> {
        let av = a.and_then(|r| r.parse_bytes().ok()).unwrap_or(0);
        let bv = b.and_then(|r| r.parse_bytes().ok()).unwrap_or(0);
        let max = av.max(bv);
        if max > 0 {
            Some(ResourceSpec::String(max.to_string()))
        } else {
            None
        }
    }

    /// Merge two optional GPU requirements per upstream `mergeGpuRequirements`:
    /// - `undefined`/`false` from either side → use the other side verbatim.
    /// - Both `"optional"` → `"optional"`.
    /// - Otherwise treat each as the object form (non-object → `{}`) and take max of
    ///   `cores` and `memory` (in bytes), emitting an object with whichever fields are > 0.
    fn merge_gpu_requirements(
        a: Option<&serde_json::Value>,
        b: Option<&serde_json::Value>,
    ) -> Option<serde_json::Value> {
        fn is_false_or_null(v: &serde_json::Value) -> bool {
            matches!(v, serde_json::Value::Bool(false) | serde_json::Value::Null)
        }
        fn is_optional_string(v: &serde_json::Value) -> bool {
            v.as_str() == Some("optional")
        }
        fn cores_of(v: Option<&serde_json::Value>) -> f64 {
            v.and_then(|v| v.as_object())
                .and_then(|m| m.get("cores"))
                // A string (what a `"${localEnv:CORES}"` substitutes to) counts as the
                // number it spells, as `cpus` does (`ResourceSpec::parse_cpu_cores`).
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
                .unwrap_or(0.0)
        }
        fn memory_bytes_of(v: Option<&serde_json::Value>) -> u64 {
            v.and_then(|v| v.as_object())
                .and_then(|m| m.get("memory"))
                .and_then(|mv| {
                    if let Some(s) = mv.as_str() {
                        parse_resource_string(s).ok()
                    } else if let Some(n) = mv.as_u64() {
                        Some(n)
                    } else {
                        mv.as_f64().map(|f| f as u64)
                    }
                })
                .unwrap_or(0)
        }

        match (a, b) {
            (None, None) => None,
            (Some(av), None) => {
                if is_false_or_null(av) {
                    None
                } else {
                    Some(av.clone())
                }
            }
            (None, Some(bv)) => {
                if is_false_or_null(bv) {
                    None
                } else {
                    Some(bv.clone())
                }
            }
            (Some(av), Some(bv)) => {
                if is_false_or_null(av) {
                    return if is_false_or_null(bv) {
                        None
                    } else {
                        Some(bv.clone())
                    };
                }
                if is_false_or_null(bv) {
                    return Some(av.clone());
                }
                if is_optional_string(av) && is_optional_string(bv) {
                    return Some(serde_json::Value::String("optional".to_string()));
                }
                // Object-form merge: take max of cores and memory.
                let cores = cores_of(Some(av)).max(cores_of(Some(bv)));
                let memory = memory_bytes_of(Some(av)).max(memory_bytes_of(Some(bv)));
                let mut obj = serde_json::Map::new();
                if cores > 0.0 {
                    obj.insert(
                        "cores".to_string(),
                        serde_json::Number::from_f64(cores)
                            .map(serde_json::Value::Number)
                            .unwrap_or(serde_json::Value::Null),
                    );
                }
                if memory > 0 {
                    obj.insert(
                        "memory".to_string(),
                        serde_json::Value::String(memory.to_string()),
                    );
                }
                Some(serde_json::Value::Object(obj))
            }
        }
    }

    /// Resolve an effective configuration by merging image labels and applying variable substitution.
    ///
    /// Behavior:
    /// - Image labels with the prefix `deacon.remoteEnv.` will be considered as remoteEnv entries
    ///   and applied with precedence over config.remote_env (label wins).
    /// - Variable substitution is applied to string fields using `VariableSubstitution` with a
    ///   `SubstitutionContext` constructed from `workspace`.
    ///
    /// Returns:
    /// - A tuple containing the resolved configuration and a substitution report.
    pub fn resolve_effective_config(
        config: &DevContainerConfig,
        image_labels: Option<&HashMap<String, String>>,
        workspace: &std::path::Path,
    ) -> Result<(DevContainerConfig, crate::variable::SubstitutionReport)> {
        let context = SubstitutionContext::new(workspace)?;
        Ok(Self::resolve_effective_config_with_context(
            config,
            image_labels,
            &context,
        ))
    }

    /// [`Self::resolve_effective_config`] against a caller-built context, for a caller
    /// that has no workspace to anchor one at (`run-user-commands --container-id`, #765)
    /// and so builds it with [`SubstitutionContext::without_workspace`].
    pub fn resolve_effective_config_with_context(
        config: &DevContainerConfig,
        image_labels: Option<&HashMap<String, String>>,
        context: &SubstitutionContext,
    ) -> (DevContainerConfig, crate::variable::SubstitutionReport) {
        // Start with a clone of the base config
        let mut resolved = config.clone();

        // Merge image labels into remote_env if they use the special prefix
        if let Some(labels) = image_labels {
            let mut merged_remote = resolved.remote_env().clone();
            let mut contributed = false;
            for (k, v) in labels {
                if let Some(stripped) = k.strip_prefix("deacon.remoteEnv.") {
                    // Treat as remoteEnv entry - label value always wins
                    merged_remote.insert(stripped.to_string(), Some(v.clone()));
                    contributed = true;
                }
            }
            // Only materialize `remoteEnv` if a label actually contributed one:
            // labels that carry no `deacon.remoteEnv.` prefix must not turn an
            // unauthored property into an authored empty map (#398).
            if contributed || resolved.remote_env.is_some() {
                resolved.remote_env = Some(merged_remote);
            }
        }

        // Apply variable substitution to a selection of string fields
        let mut report = SubstitutionReport::new();

        // Substitute workspace_folder if present
        if let Some(ref wf) = resolved.workspace_folder {
            let s = VariableSubstitution::substitute_string(wf, context, &mut report);
            resolved.workspace_folder = Some(s);
        }

        // Substitute workspace_mount if present
        if let Some(ref wm) = resolved.workspace_mount {
            let s = VariableSubstitution::substitute_string(wm, context, &mut report);
            resolved.workspace_mount = Some(s);
        }

        // Substitute remote_env values
        if let Some(ref remote_env) = resolved.remote_env {
            let mut substituted_remote: IndexMap<String, Option<String>> = IndexMap::new();
            for (k, v_opt) in remote_env {
                match v_opt {
                    Some(v) => {
                        let sub = VariableSubstitution::substitute_string(v, context, &mut report);
                        substituted_remote.insert(k.clone(), Some(sub));
                    }
                    None => {
                        // Preserve explicit None (means empty string at runtime)
                        substituted_remote.insert(k.clone(), None);
                    }
                }
            }
            resolved.remote_env = Some(substituted_remote);
        }

        (resolved, report)
    }

    /// Merge port attributes maps with overlay taking precedence
    fn merge_port_attributes_maps(
        base: &HashMap<String, PortAttributes>,
        overlay: &HashMap<String, PortAttributes>,
    ) -> HashMap<String, PortAttributes> {
        let mut result = base.clone();
        result.extend(overlay.clone());
        result
    }
}

/// Check a directory for devcontainer.json or devcontainer.jsonc.
///
/// Returns the path to the first found config file, preferring `.json` over `.jsonc`.
/// Returns `None` if neither file exists in `dir`.
fn check_config_file(dir: &Path) -> Option<PathBuf> {
    let json_path = dir.join("devcontainer.json");
    if json_path.exists() {
        return Some(json_path);
    }
    let jsonc_path = dir.join("devcontainer.jsonc");
    if jsonc_path.exists() {
        return Some(jsonc_path);
    }
    None
}

/// Enumerate named config folders inside `.devcontainer/`.
///
/// Reads direct child directories of `devcontainer_dir`, checks each for a
/// `devcontainer.json` or `devcontainer.jsonc` file (via `check_config_file`),
/// and returns all found paths sorted alphabetically by subdirectory name.
///
/// Only one level deep — nested subdirectories are not searched.
/// Subdirectories without a config file are silently skipped.
///
/// # Errors
///
/// Returns `ConfigError::Io` if `read_dir` or `file_type` fails.
async fn enumerate_named_configs(devcontainer_dir: &Path) -> Result<Vec<PathBuf>> {
    if !devcontainer_dir.exists() {
        return Ok(Vec::new());
    }

    let mut entries = tokio::fs::read_dir(devcontainer_dir)
        .await
        .map_err(|e| DeaconError::Config(ConfigError::Io(e)))?;

    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    loop {
        let entry = entries
            .next_entry()
            .await
            .map_err(|e| DeaconError::Config(ConfigError::Io(e)))?;
        let Some(entry) = entry else { break };
        let file_type = entry
            .file_type()
            .await
            .map_err(|e| DeaconError::Config(ConfigError::Io(e)))?;
        if !file_type.is_dir() {
            continue;
        }
        let subdir_path = entry.path();
        if let Some(config_path) = check_config_file(&subdir_path) {
            let name = entry.file_name().to_string_lossy().into_owned();
            subdirs.push((name, config_path));
        }
    }

    // Sort alphabetically by subdirectory name for deterministic behavior
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(subdirs.into_iter().map(|(_, path)| path).collect())
}

/// Configuration loader for DevContainer configurations.
///
/// Provides methods to load and parse devcontainer.json/devcontainer.jsonc files
/// with support for JSON-with-comments parsing and comprehensive error handling.
///
/// ## Example
///
/// ```rust
/// use deacon_core::config::ConfigLoader;
/// use std::path::Path;
///
/// # async fn example() -> anyhow::Result<()> {
/// let config = ConfigLoader::load_from_path(Path::new("devcontainer.jsonc"), deacon_core::strict::Strictness::default()).await?;
/// println!("Loaded configuration: {}", config.name.unwrap_or_default());
/// # Ok(())
/// # }
/// ```
pub struct ConfigLoader;

impl ConfigLoader {
    /// Discover DevContainer configuration file in workspace.
    ///
    /// Implements the three-tier config discovery algorithm per the containers.dev spec:
    ///
    /// 1. **Priority 1**: `.devcontainer/devcontainer.json` or `.devcontainer/devcontainer.jsonc`
    /// 2. **Priority 2**: `.devcontainer.json` or `.devcontainer.jsonc` (workspace root)
    /// 3. **Priority 3**: Named config folders — direct subdirectories of `.devcontainer/`
    ///    that contain a `devcontainer.json` or `devcontainer.jsonc`
    ///
    /// Priority 1 and 2 short-circuit: if found, no subdirectory enumeration occurs.
    /// At priority 3, if exactly one named config is found it is returned as `Single`;
    /// if multiple are found they are returned as `Multiple` (sorted alphabetically).
    ///
    /// ## Arguments
    ///
    /// * `workspace` - Path to the workspace folder (must exist)
    ///
    /// ## Returns
    ///
    /// - `DiscoveryResult::Single(path)` — exactly one config found; file exists
    /// - `DiscoveryResult::Multiple(paths)` — multiple named configs found; requires explicit selection
    /// - `DiscoveryResult::None(default)` — no config found; default path does not exist
    ///
    /// ## Errors
    ///
    /// - `ConfigError::NotFound`, naming `<workspace>/.devcontainer/devcontainer.json`,
    ///   if `workspace` does not exist
    /// - `ConfigError::Io` if filesystem enumeration fails
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::ConfigLoader;
    /// use std::path::Path;
    ///
    /// # async fn example() -> anyhow::Result<()> {
    /// use deacon_core::config::DiscoveryResult;
    /// match ConfigLoader::discover_config(Path::new("/workspace")).await? {
    ///     DiscoveryResult::Single(path) => println!("Found config at: {}", path.display()),
    ///     DiscoveryResult::Multiple(paths) => println!("Multiple configs found: {}", paths.len()),
    ///     DiscoveryResult::None(default) => println!("No config found, default: {}", default.display()),
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(workspace = %workspace.display()))]
    pub async fn discover_config(workspace: &Path) -> Result<DiscoveryResult> {
        debug!(
            "Discovering DevContainer configuration in workspace: {}",
            workspace.display()
        );

        // A workspace that does not exist holds no configuration, and is reported
        // the way the reference reports it: `Dev container config
        // (<workspace>/.devcontainer/devcontainer.json) not found.` (#988). The
        // reference never checks the folder separately; it simply finds no
        // document at the default location.
        if !workspace.exists() {
            return Err(DeaconError::Config(ConfigError::NotFound {
                path: workspace
                    .join(".devcontainer")
                    .join("devcontainer.json")
                    .display()
                    .to_string(),
            }));
        }

        // Priority 1: .devcontainer/devcontainer.json or .devcontainer/devcontainer.jsonc
        let devcontainer_dir = workspace.join(".devcontainer");
        debug!("Checking priority 1: {}", devcontainer_dir.display());
        if let Some(path) = check_config_file(&devcontainer_dir) {
            debug!("Found priority 1 config: {}", path.display());
            return Ok(DiscoveryResult::Single(path));
        }

        // Priority 2: .devcontainer.json or .devcontainer.jsonc in workspace root
        let root_json = workspace.join(".devcontainer.json");
        let root_jsonc = workspace.join(".devcontainer.jsonc");
        debug!("Checking priority 2: {}", root_json.display());
        if root_json.exists() {
            debug!("Found priority 2 config: {}", root_json.display());
            return Ok(DiscoveryResult::Single(root_json));
        }
        if root_jsonc.exists() {
            debug!("Found priority 2 config: {}", root_jsonc.display());
            return Ok(DiscoveryResult::Single(root_jsonc));
        }

        // Priority 3: named config folders inside .devcontainer/
        debug!(
            "Checking priority 3: named configs in {}",
            devcontainer_dir.display()
        );
        let named_configs = enumerate_named_configs(&devcontainer_dir).await?;
        match named_configs.len() {
            0 => {
                let default_path = devcontainer_dir.join("devcontainer.json");
                debug!(
                    "No configuration file found, defaulting to: {}",
                    default_path.display()
                );
                Ok(DiscoveryResult::None(default_path))
            }
            1 => {
                // The match arm gate (`named_configs.len() == 1`) makes the
                // `next()` a guaranteed `Some`, but we still pull it via a
                // pattern match rather than `.expect(...)` so a future caller
                // that builds the vec differently can't accidentally panic.
                let mut iter = named_configs.into_iter();
                let path = match iter.next() {
                    Some(p) => p,
                    None => {
                        return Err(ConfigError::Validation {
                            message: "internal: named_configs.len() was 1 but iterator was empty"
                                .to_string(),
                        }
                        .into());
                    }
                };
                debug!("Found single named config: {}", path.display());
                Ok(DiscoveryResult::Single(path))
            }
            n => {
                tracing::info!(
                    "Found {} named configurations in {}",
                    n,
                    devcontainer_dir.display()
                );
                for p in &named_configs {
                    debug!("  Named config: {}", p.display());
                }
                Ok(DiscoveryResult::Multiple(named_configs))
            }
        }
    }
    /// Load DevContainer configuration from a file path.
    ///
    /// This method:
    /// 1. Reads the file as UTF-8 text
    /// 2. Parses JSON-with-comments (JSONC) via the `crate::jsonc` adapter
    /// 3. Deserializes into strongly typed configuration
    /// 4. Logs unknown top-level keys at DEBUG level
    /// 5. Performs basic validation
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the devcontainer.json or devcontainer.jsonc file
    ///
    /// ## Returns
    ///
    /// Returns `Ok(DevContainerConfig)` on success, or various error types:
    /// - `ConfigurationNotFound` if the file doesn't exist
    /// - `ConfigurationIo` for I/O errors
    /// - `ConfigurationParse` for JSON parsing errors
    /// - `ConfigurationValidation` for validation errors
    /// - `NotImplemented` if unsupported features are encountered
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::ConfigLoader;
    /// use std::path::Path;
    ///
    /// # async fn example() -> anyhow::Result<()> {
    /// let config = ConfigLoader::load_from_path(Path::new(".devcontainer/devcontainer.json"), deacon_core::strict::Strictness::default()).await?;
    /// if let Some(name) = &config.name {
    ///     println!("Container name: {}", name);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(path = %path.display()))]
    pub async fn load_from_path(path: &Path, strictness: Strictness) -> Result<DevContainerConfig> {
        debug!("Loading DevContainer configuration from {}", path.display());

        // Check if file exists
        if !path.exists() {
            return Err(DeaconError::Config(ConfigError::NotFound {
                path: path.display().to_string(),
            }));
        }

        // Read file content
        let content = tokio::fs::read_to_string(path).await.map_err(|e| {
            debug!("Failed to read configuration file: {}", e);
            DeaconError::Config(ConfigError::Io(e))
        })?;

        // Parse JSONC (JSON with comments and trailing commas). A document that is
        // not valid JSONC is recovered the way the reference CLI recovers it
        // (#916) unless strict mode is on, in which case the parse error stands.
        // Warnings name the file by its absolute path: a subcommand can read one
        // document through two spellings of its path (`read-configuration` re-reads
        // the entry file as given on the command line), and the one-warning-per-
        // mistake contract (#916) dedupes on the message.
        let shown_path = crate::workspace::absolutize(path);
        let mut raw_value = Self::parse_document(&content, &shown_path, strictness)?;

        // Ensure root is a JSON object per spec
        if !raw_value.is_object() {
            return Err(DeaconError::Config(ConfigError::Validation {
                message: format!(
                    "Dev container config ({}) must contain a JSON object literal.",
                    path.display()
                ),
            }));
        }

        // Migrate the pre-`customizations` VS Code properties (`settings`,
        // `extensions`, `devPort`) into `customizations.vscode` BEFORE typing, so
        // every consumer — `read-configuration`'s output, the merged
        // configuration, the `devcontainer.metadata` label, each document of an
        // extends chain — sees the one shape the reference CLI produces (#486).
        // Without this they reached the output through the unmodeled `extra`
        // passthrough and were echoed where they were authored. This is the same
        // single migration a Feature's document goes through (#487); the reference
        // reads `devPort` only on a configuration.
        crate::features::migrate_legacy_vscode_properties(&mut raw_value, true);

        // Warn about (strict: reject) each top-level property the pinned schema
        // does not allow (#921). Checked after the legacy migration above, which
        // moves `settings`/`extensions`/`devPort` out of the top level, and before
        // authored nulls are set aside, so `"typo": null` is still named.
        if let serde_json::Value::Object(obj) = &raw_value {
            Self::check_unknown_properties(obj, &shown_path, strictness)?;
            // The schema's closed enums, patterns and closed nested objects that typing
            // does not check (#1019-#1025, #1030): one warning each, strict rejects.
            crate::config_schema::check_document(
                obj,
                crate::config_schema::Findings::new(&shown_path, strictness),
            )?;
        }

        // Set aside every top-level property authored as `null` before typing (#916),
        // so it loads exactly as an omission and is echoed back by
        // `read-configuration` as the reference does. See `authored_nulls`.
        let authored_nulls = take_authored_nulls(&mut raw_value);

        // Deserialize into strongly typed structure
        let mut config = Self::type_document(raw_value, &shown_path, strictness)?;

        config.authored_nulls = authored_nulls;

        // Basic validation
        Self::validate_config(&config, &shown_path, strictness)?;

        debug!(
            "Successfully loaded configuration with name: {:?}",
            config.name
        );
        Ok(config)
    }

    /// Load configuration with extends resolution applied
    ///
    /// This method loads a configuration and resolves its extends chain,
    /// returning the fully merged configuration.
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the devcontainer.json or devcontainer.jsonc file
    ///
    /// ## Returns
    ///
    /// Returns `Ok(DevContainerConfig)` with extends chain resolved and merged.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::ConfigLoader;
    /// use std::path::Path;
    ///
    /// # async fn example() -> anyhow::Result<()> {
    /// let config = ConfigLoader::load_with_extends(Path::new(".devcontainer/devcontainer.json"), deacon_core::strict::Strictness::default()).await?;
    /// println!("Loaded merged config: {:?}", config.name);
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(path = %path.display()))]
    pub async fn load_with_extends(
        path: &Path,
        strictness: Strictness,
    ) -> Result<DevContainerConfig> {
        debug!(
            "Loading configuration with extends resolution from {}",
            path.display()
        );

        let mut visited = HashSet::new();
        let configs = Self::resolve_extends_chain(path, &mut visited, strictness).await?;

        debug!(
            "Resolved extends chain with {} configurations",
            configs.len()
        );

        // Merge all configurations in order (base to overlay)
        let merged = ConfigMerger::merge_documents(&configs);

        debug!("Configuration loading with extends complete");
        Ok(merged)
    }

    /// Recursively resolve the extends chain for a configuration
    ///
    /// This method loads a configuration and recursively resolves all configurations
    /// in its extends chain, performing cycle detection.
    ///
    /// ## Arguments
    ///
    /// * `config_path` - Path to the configuration file to resolve
    /// * `visited` - Set of already visited paths for cycle detection
    ///
    /// ## Returns
    ///
    /// Returns a vector of configurations in merge order (base first, overlay last).
    #[instrument(skip_all, fields(path = %config_path.display()))]
    fn resolve_extends_chain<'a>(
        config_path: &'a Path,
        visited: &'a mut HashSet<PathBuf>,
        strictness: Strictness,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<DevContainerConfig>>> + Send + 'a>,
    > {
        Box::pin(async move {
            let canonical_path = config_path.canonicalize().map_err(|e| {
                debug!(
                    "Failed to canonicalize path {}: {}",
                    config_path.display(),
                    e
                );
                DeaconError::Config(ConfigError::NotFound {
                    path: config_path.display().to_string(),
                })
            })?;

            // Guard against pathologically deep chains (independent of cycle detection,
            // which can't catch a long but acyclic chain).
            if visited.len() >= MAX_EXTENDS_DEPTH {
                let chain = visited
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let depth_chain = format!("{} -> {}", chain, canonical_path.display());
                return Err(DeaconError::Config(ConfigError::ExtendsTooDeep {
                    max: MAX_EXTENDS_DEPTH,
                    chain: depth_chain,
                }));
            }

            // Check for cycles
            if visited.contains(&canonical_path) {
                let chain = visited
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let cycle_chain = format!("{} -> {}", chain, canonical_path.display());

                return Err(DeaconError::Config(ConfigError::ExtendsCycle {
                    chain: cycle_chain,
                }));
            }

            visited.insert(canonical_path.clone());

            // Load the current configuration
            let config = Self::load_from_path(&canonical_path, strictness).await?;

            let mut all_configs = Vec::new();

            // Recursively resolve extends
            if let Some(extends_paths) = &config.extends {
                debug!("Resolving {} extends paths", extends_paths.len());

                for extend_path in extends_paths {
                    // Check for OCI references (not yet implemented)
                    if extend_path.contains("://")
                        || extend_path.starts_with("ghcr.io/")
                        || extend_path.starts_with("mcr.microsoft.com/")
                    {
                        warn!(
                            "OCI extends reference detected but not yet implemented: {}",
                            extend_path
                        );
                        return Err(DeaconError::Config(ConfigError::NotImplemented {
                            feature: format!("OCI extends reference: {}", extend_path),
                        }));
                    }

                    // Resolve relative path
                    let base_dir = canonical_path.parent().unwrap_or(&canonical_path);
                    let resolved_path = base_dir.join(extend_path);

                    debug!(
                        "Resolving extends path: {} -> {}",
                        extend_path,
                        resolved_path.display()
                    );

                    // Recursively resolve the extended configuration
                    let mut extended_configs =
                        Self::resolve_extends_chain(&resolved_path, visited, strictness).await?;
                    all_configs.append(&mut extended_configs);
                }
            }

            // Add the current config last (highest precedence)
            let mut config_without_extends = config.clone();
            config_without_extends.extends = None; // Remove extends from final config
            all_configs.push(config_without_extends);

            visited.remove(&canonical_path);

            debug!(
                "Resolved extends chain for {}: {} total configs",
                canonical_path.display(),
                all_configs.len()
            );

            Ok(all_configs)
        })
    }

    /// Load configuration with extends resolution and metadata tracking
    ///
    /// This method enhances the standard extends resolution by tracking the source
    /// and metadata of each configuration layer for debugging purposes.
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the base configuration file
    /// * `include_metadata` - Whether to include layer metadata in the result
    ///
    /// ## Returns
    ///
    /// Returns the merged configuration with optional metadata about the layers.
    #[instrument(skip_all, fields(path = %path.display()))]
    pub async fn load_with_extends_and_metadata(
        path: &Path,
        include_metadata: bool,
        strictness: Strictness,
    ) -> Result<crate::config::merge::MergedDevContainerConfig> {
        debug!(
            "Loading configuration with extends resolution and metadata from {}",
            path.display()
        );

        let mut visited = HashSet::new();
        let configs_with_paths =
            Self::resolve_extends_chain_with_paths(path, &mut visited, strictness).await?;

        debug!(
            "Resolved extends chain with {} configurations",
            configs_with_paths.len()
        );

        // Use the layered merger with provenance tracking
        let result = crate::config::merge::LayeredConfigMerger::merge_with_provenance(
            &configs_with_paths
                .iter()
                .map(|(config, path)| (config.clone(), path.as_path()))
                .collect::<Vec<_>>(),
            include_metadata,
        );

        debug!("Configuration loading with extends and metadata complete");
        Ok(result)
    }

    /// Recursively resolve the extends chain for a configuration with path tracking
    ///
    /// This method loads a configuration and recursively resolves all configurations
    /// in its extends chain, performing cycle detection while preserving path information.
    ///
    /// ## Arguments
    ///
    /// * `config_path` - Path to the configuration file to resolve
    /// * `visited` - Set of already visited paths for cycle detection
    ///
    /// ## Returns
    ///
    /// Returns a vector of configurations with their source paths in merge order (base first, overlay last).
    #[allow(clippy::type_complexity)]
    #[instrument(skip_all, fields(path = %config_path.display()))]
    fn resolve_extends_chain_with_paths<'a>(
        config_path: &'a Path,
        visited: &'a mut HashSet<PathBuf>,
        strictness: Strictness,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<(DevContainerConfig, PathBuf)>>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let canonical_path = config_path.canonicalize().map_err(|e| {
                debug!(
                    "Failed to canonicalize path {}: {}",
                    config_path.display(),
                    e
                );
                DeaconError::Config(ConfigError::NotFound {
                    path: config_path.display().to_string(),
                })
            })?;

            // Guard against pathologically deep chains (independent of cycle detection,
            // which can't catch a long but acyclic chain).
            if visited.len() >= MAX_EXTENDS_DEPTH {
                let chain = visited
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let depth_chain = format!("{} -> {}", chain, canonical_path.display());
                return Err(DeaconError::Config(ConfigError::ExtendsTooDeep {
                    max: MAX_EXTENDS_DEPTH,
                    chain: depth_chain,
                }));
            }

            // Check for cycles
            if visited.contains(&canonical_path) {
                let chain = visited
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let cycle_chain = format!("{} -> {}", chain, canonical_path.display());

                return Err(DeaconError::Config(ConfigError::ExtendsCycle {
                    chain: cycle_chain,
                }));
            }

            visited.insert(canonical_path.clone());

            // Load the current configuration
            let config = Self::load_from_path(&canonical_path, strictness).await?;

            let mut all_configs = Vec::new();

            // Recursively resolve extends
            if let Some(extends_paths) = &config.extends {
                debug!("Resolving {} extends paths", extends_paths.len());

                for extend_path in extends_paths {
                    // Check for OCI references (not yet implemented)
                    if extend_path.contains("://")
                        || extend_path.starts_with("ghcr.io/")
                        || extend_path.starts_with("mcr.microsoft.com/")
                    {
                        warn!(
                            "OCI extends reference detected but not yet implemented: {}",
                            extend_path
                        );
                        return Err(DeaconError::Config(ConfigError::NotImplemented {
                            feature: format!("OCI extends reference: {}", extend_path),
                        }));
                    }

                    // Resolve relative path
                    let base_dir = canonical_path.parent().unwrap_or(&canonical_path);
                    let resolved_path = base_dir.join(extend_path);

                    debug!(
                        "Resolving extends path: {} -> {}",
                        extend_path,
                        resolved_path.display()
                    );

                    // Recursively resolve the extended configuration
                    let mut extended_configs =
                        Self::resolve_extends_chain_with_paths(&resolved_path, visited, strictness)
                            .await?;
                    all_configs.append(&mut extended_configs);
                }
            }

            // Add the current config last (highest precedence)
            let mut config_without_extends = config.clone();
            config_without_extends.extends = None; // Remove extends from final config
            all_configs.push((config_without_extends, canonical_path.clone()));

            visited.remove(&canonical_path);

            debug!(
                "Resolved extends chain for {}: {} total configs",
                canonical_path.display(),
                all_configs.len()
            );

            Ok(all_configs)
        })
    }

    /// Enhanced load with overrides, substitution, and metadata tracking
    ///
    /// This method combines the full layered configuration resolution with metadata tracking.
    /// It loads the base configuration, resolves extends chain, applies overrides, performs
    /// variable substitution, and optionally includes layer metadata for debugging.
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the base configuration file
    /// * `override_config_path` - Optional path to override configuration file  
    /// * `secrets` - Optional secrets collection for variable substitution
    /// * `workspace_path` - Workspace path for variable substitution context
    /// * `include_metadata` - Whether to include layer metadata in the result
    ///
    /// ## Returns
    ///
    /// Returns the merged configuration with optional metadata and substitution report.
    #[instrument(skip_all, fields(path = %path.display(), override_path = ?override_config_path.as_ref().map(|p| p.display())))]
    pub async fn load_with_full_resolution(
        path: &Path,
        override_config_path: Option<&Path>,
        secrets: Option<&crate::secrets::SecretsCollection>,
        workspace_path: &Path,
        include_metadata: bool,
        strictness: Strictness,
    ) -> Result<(
        crate::config::merge::MergedDevContainerConfig,
        crate::variable::SubstitutionReport,
    )> {
        debug!(
            "Loading configuration with full resolution from {}",
            path.display()
        );

        // Load base config with extends resolution and path tracking
        let mut configs_with_paths = {
            let mut visited = HashSet::new();
            Self::resolve_extends_chain_with_paths(path, &mut visited, strictness).await?
        };

        // Add override config if provided
        if let Some(override_path) = override_config_path {
            debug!(
                "Loading override configuration from {}",
                override_path.display()
            );
            let override_config = Self::load_from_path(override_path, strictness).await?;
            configs_with_paths.push((override_config, override_path.to_path_buf()));
        }

        debug!(
            "Resolved configuration chain with {} configs (including override)",
            configs_with_paths.len()
        );

        // Use the layered merger with provenance tracking
        let merged_result = crate::config::merge::LayeredConfigMerger::merge_with_provenance(
            &configs_with_paths
                .iter()
                .map(|(config, path)| (config.clone(), path.as_path()))
                .collect::<Vec<_>>(),
            include_metadata,
        );

        // Apply variable substitution with secrets
        let mut substitution_context = crate::variable::SubstitutionContext::new(workspace_path)?;

        // Add secrets to local environment for substitution
        if let Some(secrets) = secrets {
            for (key, value) in secrets.as_env_vars() {
                substitution_context
                    .local_env
                    .insert(key.clone(), value.clone());
            }
        }

        let (substituted_config, substitution_report) = merged_result
            .config
            .apply_variable_substitution(&substitution_context);
        substitution_report.ensure_variable_names_given(Some(path))?;
        Self::validate_substituted(&substituted_config, path, strictness)?;

        // Reconstruct the result with the substituted config
        let final_result = crate::config::merge::MergedDevContainerConfig {
            config: substituted_config,
            meta: merged_result.meta,
        };

        debug!("Configuration loading with full resolution complete");
        Ok((final_result, substitution_report))
    }

    /// Load configuration with extends resolution and an ordered list of
    /// merge fragments (deep overlay).
    ///
    /// This method loads the base configuration, resolves its extends chain,
    /// then deep-overlays each merge fragment in `merge_config_paths` order
    /// (lowest→highest precedence), with the last entry winning on conflicting
    /// keys via the existing last-writer-wins merge. It supports variable
    /// substitution with secrets integration.
    ///
    /// The `path` base is chosen by the caller: normally the discovered
    /// `devcontainer.json`, or — when `--override-config` is given — that file
    /// (replace-base, reference parity #285). The fragments are the settings/
    /// profile `mergeConfig` layers plus any CLI `--merge-config` (highest).
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the base configuration file
    /// * `merge_config_paths` - Ordered merge fragments, lowest to highest
    ///   precedence (empty ⇒ base config only)
    /// * `secrets` - Optional secrets collection for variable substitution
    /// * `workspace_path` - Workspace path for variable substitution context
    ///
    /// ## Returns
    ///
    /// Returns the merged and substituted configuration with substitution report.
    #[instrument(skip_all, fields(path = %path.display(), merges = merge_config_paths.len()))]
    pub async fn load_with_overrides_and_substitution(
        path: &Path,
        merge_config_paths: &[&Path],
        secrets: Option<&crate::secrets::SecretsCollection>,
        workspace_path: &Path,
        resolve_devcontainer_id: bool,
        strictness: Strictness,
    ) -> Result<(DevContainerConfig, crate::variable::SubstitutionReport)> {
        let (_raw, substituted, report) = Self::load_with_overrides_raw_and_substituted(
            path,
            merge_config_paths,
            secrets,
            workspace_path,
            resolve_devcontainer_id,
            // No `--id-label` on this convenience wrapper: it is used where the
            // default `{local_folder, config_file}` pair is the answer.
            &[],
            strictness,
        )
        .await?;
        Ok((substituted, report))
    }

    /// The id-labels that `${devcontainerId}` is computed from, per the
    /// reference's `findContainerAndIdLabels` (`spec-node/utils.ts:682-726`):
    /// the caller's `--id-label` pairs when given, otherwise
    /// `{devcontainer.local_folder, devcontainer.config_file}`.
    ///
    /// Both paths go through [`crate::label_path::for_path`] so they equal the labels
    /// `ContainerIdentity` stamps on the container — the id and the labels it is derived
    /// from must not disagree about the spelling of the same path (#665, #670, #682).
    /// `provided` is returned untouched, which is also what the reference does: it returns
    /// early on `providedIdLabels` and never normalizes them.
    fn id_labels_for(
        config_path: &Path,
        workspace_path: &Path,
        provided: &[(String, String)],
    ) -> Vec<(String, String)> {
        if !provided.is_empty() {
            return provided.to_vec();
        }
        vec![
            (
                crate::container::LABEL_LOCAL_FOLDER.to_string(),
                crate::label_path::for_path(workspace_path),
            ),
            (
                crate::container::LABEL_CONFIG_FILE.to_string(),
                crate::label_path::for_path(config_path),
            ),
        ]
    }

    /// As [`Self::load_with_overrides_and_substitution`], but also returns the
    /// merged configuration **before** variable substitution.
    ///
    /// The raw form is what a consumer must record when the recorded value
    /// outlives the machine that produced it: the reference CLI writes
    /// `pick(config.raw, …)` into the `devcontainer.metadata` image/container
    /// label, so a mount authored `source=${localWorkspaceFolder}/ro,…` keeps
    /// its template rather than baking the building machine's filesystem layout
    /// into a label that travels with the image (#373).
    ///
    /// Everything that drives *this* run — mounts actually created, env actually
    /// set, identity hashing — uses the substituted form, which is why that one
    /// stays the default return of the wrapper above.
    #[instrument(skip_all, fields(path = %path.display(), merges = merge_config_paths.len()))]
    pub async fn load_with_overrides_raw_and_substituted(
        path: &Path,
        merge_config_paths: &[&Path],
        secrets: Option<&crate::secrets::SecretsCollection>,
        workspace_path: &Path,
        resolve_devcontainer_id: bool,
        id_labels: &[(String, String)],
        strictness: Strictness,
    ) -> Result<(
        DevContainerConfig,
        DevContainerConfig,
        crate::variable::SubstitutionReport,
    )> {
        debug!(
            "Loading configuration with merge fragments and substitution from {}",
            path.display()
        );

        // Load base config with extends resolution
        let mut configs = {
            let mut visited = HashSet::new();
            Self::resolve_extends_chain(path, &mut visited, strictness).await?
        };

        // Deep-overlay each merge fragment in order (low→high precedence).
        // Fragments are single files (no extends resolution), matching the merge
        // chain the caller expects.
        for merge_path in merge_config_paths {
            debug!("Loading merge fragment from {}", merge_path.display());
            let merge_fragment = Self::load_from_path(merge_path, strictness).await?;
            configs.push(merge_fragment);
        }

        debug!(
            "Resolved configuration chain with {} configs (including merge fragments)",
            configs.len()
        );

        // Merge all configurations in order (base to overlay to override)
        let merged = ConfigMerger::merge_documents(&configs);

        // Apply variable substitution with secrets
        let substitution_context = Self::load_substitution_context(
            &merged,
            path,
            workspace_path,
            resolve_devcontainer_id,
            id_labels,
            secrets,
        )?;
        let (substituted_config, substitution_report) =
            merged.apply_variable_substitution(&substitution_context);
        substitution_report.ensure_variable_names_given(Some(path))?;
        Self::validate_substituted(&substituted_config, path, strictness)?;

        debug!("Configuration loading with overrides and substitution complete");
        Ok((merged, substituted_config, substitution_report))
    }

    /// The substitution context a configuration load substitutes `config`, the merged
    /// documents at `path`, with.
    fn load_substitution_context(
        config: &DevContainerConfig,
        path: &Path,
        workspace_path: &Path,
        resolve_devcontainer_id: bool,
        id_labels: &[(String, String)],
        secrets: Option<&crate::secrets::SecretsCollection>,
    ) -> Result<crate::variable::SubstitutionContext> {
        let mut substitution_context = crate::variable::SubstitutionContext::new(workspace_path)?;
        // `read-configuration` defers `${devcontainerId}` to a container-aware
        // pass (it has no container identity yet), so it asks us to leave the
        // token literal. Runtime callers (`up`/`exec`/…) keep the default.
        substitution_context.resolve_devcontainer_id = resolve_devcontainer_id;
        // `${devcontainerId}` is the spec computation over the container's
        // ID-LABELS, and this is the pass that resolves the token for every
        // runtime caller — so the labels have to arrive here rather than be
        // recovered later (#670). The reference does the same thing in the same
        // order: `findContainerAndIdLabels` runs before `beforeContainerSubstitute`
        // (`spec-node/configContainer.ts:57-58`).
        substitution_context.set_devcontainer_id_from_labels(&Self::id_labels_for(
            path,
            workspace_path,
            id_labels,
        ));

        // When the config sets an explicit `workspaceFolder`, that IS the
        // container workspace folder, so `${containerWorkspaceFolder}` can be
        // resolved now (matches the reference CLI, which resolves it to the
        // configured folder). When unset we leave it for the container-aware
        // pass during `up` (derived from the real mount target), so we don't
        // bake a wrong default here.
        if let Some(ref wf) = config.workspace_folder {
            // A templated `workspaceFolder` is RESOLVED and then seeded, not
            // skipped — the reference resolves this one value before it
            // substitutes the document (#669). See
            // `SubstitutionContext::seed_container_workspace_folder`.
            substitution_context.seed_container_workspace_folder(wf);
        }

        // Add secrets to local environment for substitution
        if let Some(secrets) = secrets {
            for (key, value) in secrets.as_env_vars() {
                substitution_context
                    .local_env
                    .insert(key.clone(), value.clone());
            }
        }

        Ok(substitution_context)
    }

    /// Run the post-substitution checks ([`Self::validate_substituted`]) for a command
    /// that loads `config`, the merged documents at `path`, without substituting it
    /// itself (`down`, `outdated`, `features resolve-dependencies`): substitute it as
    /// the shared loader does, then check the result. Every command that loads a
    /// configuration document so reports the same findings (#1116 follow-up), once
    /// each: a finding the load already reported is not repeated.
    pub fn validate_loaded(
        config: &DevContainerConfig,
        path: &Path,
        workspace_path: &Path,
        strictness: Strictness,
    ) -> Result<()> {
        let context =
            Self::load_substitution_context(config, path, workspace_path, true, &[], None)?;
        let (substituted, _) = config.apply_variable_substitution(&context);
        Self::validate_substituted(&substituted, path, strictness)
    }

    /// Load configuration with variable substitution applied
    ///
    /// This is a convenience method that combines configuration loading and
    /// variable substitution in a single call.
    ///
    /// ## Arguments
    ///
    /// * `path` - Path to the devcontainer.json or devcontainer.jsonc file
    /// * `workspace` - Workspace path for variable substitution context
    ///
    /// ## Returns
    ///
    /// Returns `Ok((DevContainerConfig, SubstitutionReport))` on success with
    /// variable substitution applied.
    ///
    /// ## Example
    ///
    /// ```rust
    /// use deacon_core::config::ConfigLoader;
    /// use std::path::Path;
    ///
    /// # async fn example() -> anyhow::Result<()> {
    /// let (config, report) = ConfigLoader::load_with_substitution(
    ///     Path::new(".devcontainer/devcontainer.json"),
    ///     Path::new("/workspace"),
    ///     deacon_core::strict::Strictness::default(),
    /// ).await?;
    ///
    /// println!("Loaded config with {} substitutions", report.replacements.len());
    /// # Ok(())
    /// # }
    /// ```
    #[instrument(skip_all, fields(path = %path.display(), workspace = %workspace.display()))]
    pub async fn load_with_substitution(
        path: &Path,
        workspace: &Path,
        strictness: Strictness,
    ) -> Result<(DevContainerConfig, SubstitutionReport)> {
        debug!(
            "Loading configuration with substitution from {}",
            path.display()
        );

        // Load base configuration
        let config = Self::load_from_path(path, strictness).await?;

        // Create substitution context
        let context = SubstitutionContext::new(workspace)?;

        // Apply variable substitution
        let (substituted_config, report) = config.apply_variable_substitution(&context);
        report.ensure_variable_names_given(Some(path))?;
        Self::validate_substituted(&substituted_config, path, strictness)?;

        debug!(
            "Configuration loaded and substituted - {} replacements",
            report.replacements.len()
        );

        Ok((substituted_config, report))
    }

    /// Warn about — or, in strict mode, reject — each top-level property the
    /// pinned dev container schema does not allow (#921).
    ///
    /// The reference CLI accepts such a property silently and echoes it, with
    /// variables substituted, so by default deacon keeps it too and prints ONE
    /// stderr warning naming it (a typo of a known property, such as
    /// `forwardsPorts`, is the usual cause). Under `--strict` / `DEACON_STRICT`
    /// it is an error, as the schema's top-level `"unevaluatedProperties": false`
    /// requires. Nested values (`customizations.*` and the inside of any
    /// property) are never checked here: they stay free-form in both modes.
    ///
    /// A wrong-typed MODELLED property is not "unknown" — it is named in the
    /// schema, and the typing step warns about it once instead (#916) — so no
    /// property is warned about twice.
    fn check_unknown_properties(
        obj: &serde_json::Map<String, serde_json::Value>,
        path: &Path,
        strictness: Strictness,
    ) -> Result<()> {
        for key in obj.keys() {
            if SCHEMA_TOP_LEVEL_PROPERTIES.contains(&key.as_str())
                || DEACON_TOP_LEVEL_EXTENSIONS.contains(&key.as_str())
            {
                continue;
            }
            let problem = format!(
                "{}: unknown property `{key}`; the dev container schema does not allow it",
                path.display()
            );
            tolerate_once(
                strictness,
                format!("{problem} (kept as written, as the reference CLI does)"),
            )
            .map_err(|_| {
                DeaconError::Config(ConfigError::Validation {
                    message: crate::strict::StrictViolation { message: problem }.to_string(),
                })
            })?;
        }
        Ok(())
    }

    /// Perform basic validation on the loaded configuration.
    ///
    /// Validates that the configuration is internally consistent and contains
    /// valid combinations of fields.
    /// Parse a configuration document's JSONC text.
    ///
    /// A document that is not valid JSONC is, by default, recovered exactly as the
    /// reference CLI recovers it (#916): its `jsonc-parser` skips what it cannot
    /// parse and keeps the rest, so `"image":` with no value yields a document
    /// with no `image`. deacon warns once and goes on with that document
    /// ([`crate::jsonc_recover`] is a port of the reference's parser). Strict mode
    /// keeps the parse error.
    fn parse_document(
        content: &str,
        path: &Path,
        strictness: Strictness,
    ) -> Result<serde_json::Value> {
        let error = match crate::jsonc::parse(content) {
            Ok(value) => {
                // Only a document that parsed cleanly: a recovered one is already
                // refused under `--strict`, and its syntax tree is not the value.
                crate::config_schema::check_duplicate_keys(
                    content,
                    crate::config_schema::CONFIG_LIFECYCLE_PROPERTIES,
                    true,
                    crate::config_schema::Findings::new(path, strictness),
                )?;
                return Ok(value);
            }
            Err(error) => error,
        };
        debug!("Failed to parse configuration file: {}", error);
        let detail = match &error {
            DeaconError::Config(ConfigError::Parsing { message }) => message.clone(),
            other => other.to_string(),
        };
        let warning = format!(
            "{}: {detail}; recovered by dropping what could not be parsed, as the reference CLI does",
            path.display()
        );
        tolerate_once(strictness, warning).map_err(|_| error)?;
        Ok(crate::jsonc_recover::parse_recovering(content)
            .value
            .unwrap_or(serde_json::Value::Null))
    }

    /// Type a parsed configuration document.
    ///
    /// The reference CLI never types its configuration: a modelled property with
    /// the wrong JSON type (`"features": "ghcr.io/…"`, `"forwardPorts": "3000"`)
    /// or a value outside a closed enum (`"userEnvProbe": "telepathy"`) is kept
    /// as written and echoed by `read-configuration` (#916). By default deacon
    /// does the same: each top-level property that does not type ON ITS OWN is
    /// set aside with one warning, the rest is typed, and the set-aside value is
    /// put back verbatim — `features` into its own (raw-JSON) field, anything
    /// else into the unmodelled passthrough, so it is reported where it was
    /// authored and no typed consumer acts on it. Strict mode keeps today's
    /// deserialization error.
    fn type_document(
        raw: serde_json::Value,
        path: &Path,
        strictness: Strictness,
    ) -> Result<DevContainerConfig> {
        let typing_error = |e: serde_json::Error| {
            debug!("Failed to deserialize configuration: {}", e);
            DeaconError::Config(ConfigError::Validation {
                message: format!("Deserialization error: {}", e),
            })
        };
        // A `userEnvProbe` that is a template can only be checked once it is
        // substituted (#939), in either mode: set it aside untyped, with no warning, and
        // let substitution type it (`adopt_substituted_user_env_probe`).
        let mut raw = raw;
        let template_probe = match raw.as_object_mut() {
            Some(map)
                if map
                    .get("userEnvProbe")
                    .and_then(|v| v.as_str())
                    .is_some_and(|v| v.contains("${")) =>
            {
                map.shift_remove("userEnvProbe")
            }
            _ => None,
        };
        if let Some(probe) = template_probe {
            let mut config = Self::type_document(raw, path, strictness)?;
            config.extra.insert("userEnvProbe".to_string(), probe);
            return Ok(config);
        }
        let whole_error = match serde_json::from_value::<DevContainerConfig>(raw.clone()) {
            Ok(config) => return Ok(config),
            Err(e) => e,
        };
        if strictness.is_strict() {
            return Err(typing_error(whole_error));
        }
        let serde_json::Value::Object(mut map) = raw else {
            return Err(typing_error(whole_error));
        };

        // A `null` value in `containerEnv` reaches the reference's `docker run` as
        // `-e NAME=null` (string interpolation), with every other entry intact (#932).
        // Pass it the same way rather than setting the whole map aside, which would
        // drop the valid entries with it. The `null` is still recorded in
        // `authored_nulls`, so the documents that echo the configuration print it.
        if let Some(serde_json::Value::Object(env)) = map.get_mut("containerEnv") {
            for (name, value) in env.iter_mut().filter(|(_, v)| v.is_null()) {
                tolerate_once(
                    strictness,
                    format!(
                        "{}: `containerEnv.{name}`: invalid type: null, expected a string; \
                         passed to the container as the string \"null\", as the reference CLI does",
                        path.display()
                    ),
                )
                .map_err(|violation| {
                    DeaconError::Config(ConfigError::Validation {
                        message: violation.message,
                    })
                })?;
                *value = serde_json::Value::String("null".to_string());
            }
        }
        if let Ok(config) =
            serde_json::from_value::<DevContainerConfig>(serde_json::Value::Object(map.clone()))
        {
            return Ok(config);
        }

        let mut set_aside = Vec::new();
        let keys: Vec<String> = map.keys().cloned().collect();
        for key in keys {
            let mut single = serde_json::Map::new();
            if let Some(value) = map.get(&key) {
                single.insert(key.clone(), value.clone());
            }
            let Err(error) = serde_json::from_value::<DevContainerConfig>(single.into()) else {
                continue;
            };
            tolerate_once(
                strictness,
                format!(
                    "{}: `{key}`: {error}; kept as written, as the reference CLI does",
                    path.display()
                ),
            )
            .map_err(|_| typing_error(error))?;
            if let Some(value) = map.shift_remove(&key) {
                set_aside.push((key, value));
            }
        }
        if set_aside.is_empty() {
            return Err(typing_error(whole_error));
        }

        let mut config: DevContainerConfig =
            serde_json::from_value(serde_json::Value::Object(map)).map_err(typing_error)?;
        for (key, value) in set_aside {
            if key == "features" {
                config.features = Some(value);
            } else {
                config.extra.insert(key, value);
            }
        }
        Ok(config)
    }

    fn validate_config(
        config: &DevContainerConfig,
        path: &Path,
        strictness: Strictness,
    ) -> Result<()> {
        // A document naming both an image and a Dockerfile (#1033, #1034). The
        // reference decides the configuration type with `isDockerFileConfig`
        // (`src/spec-configuration/configuration.ts:221-223`): a Dockerfile makes
        // it a Dockerfile configuration and `image` is ignored. Default mode does
        // the same with one warning; strict mode refuses it, because the schema's
        // root `oneOf [dockerfileContainer, imageContainer]`
        // (`parity/spec/c95ffeed/devContainer.base.schema.json:732-770`) admits no
        // document that matches both.
        if config.image.is_some() && config.is_dockerfile_config() {
            let dockerfile_key = if config.dockerfile.is_some() {
                "dockerFile"
            } else {
                "build.dockerfile"
            };
            let problem = format!(
                "{}: `image` and `{dockerfile_key}` are both set; a configuration is either \
                 an image or a Dockerfile configuration",
                path.display()
            );
            tolerate_once(
                strictness,
                format!(
                    "{problem} (the Dockerfile is built and `image` is ignored, as the \
                     reference CLI does)"
                ),
            )
            .map_err(|_| {
                DeaconError::Config(ConfigError::Validation {
                    message: crate::strict::StrictViolation { message: problem }.to_string(),
                })
            })?;
        }

        // A template is checked once it is substituted (#939).
        Self::check_shutdown_action(config, path, strictness, false)?;

        Ok(())
    }

    /// The enum checks that must see the SUBSTITUTED configuration (#939): a
    /// `shutdownAction` or `userEnvProbe` written as `${localEnv:X}` is valid or not
    /// only once `X` is known. Default mode warns once and keeps the value, as the
    /// reference does; strict mode rejects it. `waitFor` is checked where it is used
    /// (`lifecycle::wait_for_phase_with`), which is already after substitution.
    pub fn validate_substituted(
        config: &DevContainerConfig,
        path: &Path,
        strictness: Strictness,
    ) -> Result<()> {
        // Named as the loader's first pass names it, so a value both passes see is
        // warned about once (the one-warning contract dedupes on the message).
        let shown_path = crate::workspace::absolutize(path);
        let path = shown_path.as_path();
        Self::check_shutdown_action(config, path, strictness, true)?;
        if let Some(probe) = config.extra.get("userEnvProbe").and_then(|v| v.as_str()) {
            let message = format!(
                "Invalid userEnvProbe '{probe}' - must be 'none', 'loginShell', \
                 'interactiveShell', or 'loginInteractiveShell'"
            );
            tolerate_once(
                strictness,
                format!(
                    "{}: {message}; kept as written, as the reference CLI does",
                    path.display()
                ),
            )
            .map_err(|_| DeaconError::Config(ConfigError::Validation { message }))?;
        }
        crate::config_schema::check_substituted(
            config,
            crate::config_schema::Findings::new(path, strictness),
        )?;
        // On the substituted, merged configuration (#1110): a `forwardPorts` entry
        // `"${localEnv:APP_PORT}"` matches a `portsAttributes` key `"3000"` only once
        // it is substituted, and the two may come from different extends documents.
        Self::validate_port_attributes(config)?;
        Ok(())
    }

    fn check_shutdown_action(
        config: &DevContainerConfig,
        path: &Path,
        strictness: Strictness,
        substituted: bool,
    ) -> Result<()> {
        if let Some(action) = &config.shutdown_action {
            if !substituted && action.contains("${") {
                return Ok(());
            }
            match action.as_str() {
                "none" | "stopContainer" | "stopCompose" => {
                    // Valid values
                }
                _ => {
                    let message = format!(
                        "Invalid shutdownAction '{}' - must be 'none', 'stopContainer', or 'stopCompose'",
                        action
                    );
                    // The reference never reads `shutdownAction` (an editor
                    // concern): it echoes the value and carries on (#916).
                    tolerate_once(
                        strictness,
                        format!(
                            "{}: {message}; kept as written, as the reference CLI does",
                            path.display()
                        ),
                    )
                    .map_err(|_| DeaconError::Config(ConfigError::Validation { message }))?;
                }
            }
        }
        Ok(())
    }

    /// Validate that ports referenced in port attributes exist in forwardPorts or appPort.
    ///
    /// This method checks that all ports specified in `ports_attributes` have corresponding
    /// entries in `forward_ports` or match the `app_port`. Issues warnings for missing references.
    fn validate_port_attributes(config: &DevContainerConfig) -> Result<()> {
        if config.ports_attributes().is_empty() {
            return Ok(());
        }

        // Collect all valid port references
        let mut valid_ports = std::collections::HashSet::new();

        // Add ports from forward_ports
        for port_spec in config.forward_ports() {
            if let Some(port_num) = port_spec.primary_port() {
                valid_ports.insert(port_num.to_string());
                // Also add with /tcp suffix which is common
                valid_ports.insert(format!("{}/tcp", port_num));
            }
            // Also add the string representation for exact matching
            valid_ports.insert(port_spec.as_string());
        }

        // Add app_port if specified (single value or array)
        if let Some(app_port) = &config.app_port {
            for port_spec in app_port.specs() {
                if let Some(port_num) = port_spec.primary_port() {
                    valid_ports.insert(port_num.to_string());
                    valid_ports.insert(format!("{}/tcp", port_num));
                }
                valid_ports.insert(port_spec.as_string());
            }
        }

        // Check each port attribute reference
        for port_key in config.ports_attributes().keys() {
            if !valid_ports.contains(port_key) {
                // Try parsing as just a port number
                if let Ok(port_num) = port_key.parse::<u16>() {
                    if !valid_ports.contains(&port_num.to_string()) {
                        warn!(
                            "Port '{}' in portsAttributes does not match any port in forwardPorts or appPort",
                            port_key
                        );
                    }
                } else {
                    warn!(
                        "Port '{}' in portsAttributes does not match any port in forwardPorts or appPort",
                        port_key
                    );
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn authored_nulls_load_as_omissions_and_are_echoed_back() {
        // #916: the reference echoes an authored `null` on every property, modeled or
        // not, top-level or nested; `features` / `customizations` included.
        let (_dir, path) = write_devcontainer_json(
            r#"{
                "image": "alpine:3.19",
                "name": null,
                "features": null,
                "customizations": null,
                "unknownKey": null,
                "hostRequirements": {"cpus": null, "memory": "4gb"},
                "portsAttributes": {"3000": {"label": null}}
            }"#,
        );
        let config = ConfigLoader::load_from_path(&path, Strictness::Reference)
            .await
            .unwrap();
        assert!(config.name.is_none());
        assert!(config.features.is_none());
        assert!(config.customizations.is_none());
        assert!(!config.extra.contains_key("unknownKey"));

        let mut document = serde_json::to_value(&config).unwrap();
        config.insert_authored_nulls(&mut document, |_| false);
        assert_eq!(
            document,
            serde_json::json!({
                "image": "alpine:3.19",
                "name": null,
                "features": null,
                "customizations": null,
                "unknownKey": null,
                "hostRequirements": {"cpus": null, "memory": "4gb"},
                "portsAttributes": {"3000": {"label": null}}
            })
        );
    }

    /// #932: one `null` in `containerEnv` used to set the whole map aside, so `up`
    /// gave the container none of it. The reference passes every entry, the `null` one
    /// as the string `null`; strict mode still rejects it.
    #[tokio::test]
    async fn a_container_env_null_is_typed_as_the_string_null_and_echoed_as_null() {
        let text = r#"{"image": "alpine:3.20", "containerEnv": {"CA": "1", "CB": null}}"#;
        let (_dir, path) = write_devcontainer_json(text);
        let config = ConfigLoader::load_from_path(&path, Strictness::Reference)
            .await
            .unwrap();
        assert_eq!(
            config.container_env().iter().collect::<Vec<_>>(),
            [
                (&"CA".to_string(), &"1".to_string()),
                (&"CB".to_string(), &"null".to_string())
            ]
        );
        assert!(!config.extra.contains_key("containerEnv"));

        let mut document = serde_json::to_value(&config).unwrap();
        config.insert_authored_nulls(&mut document, |_| false);
        assert_eq!(
            document["containerEnv"],
            serde_json::json!({"CA": "1", "CB": null})
        );

        let (_dir, path) = write_devcontainer_json(text);
        let err = ConfigLoader::load_from_path(&path, Strictness::Strict)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid type: null"), "{err}");
    }

    /// A label records the configuration as authored, so its `containerEnv` `null`s
    /// and set-aside properties must not make it unreadable (#931, #932).
    #[test]
    fn a_metadata_entry_types_around_nulls_and_wrong_types() {
        let entry = type_metadata_entry(serde_json::json!({
            "containerEnv": {"CB": null},
            "forwardPorts": "3000",
            "remoteUser": "node"
        }))
        .unwrap();
        assert_eq!(
            entry.container_env().get("CB").map(String::as_str),
            Some("null")
        );
        assert_eq!(
            entry.authored_nulls,
            vec![vec!["containerEnv".to_string(), "CB".to_string()]]
        );
        assert_eq!(
            entry.extra.get("forwardPorts"),
            Some(&serde_json::json!("3000"))
        );
        assert_eq!(entry.remote_user.as_deref(), Some("node"));

        let mut document = serde_json::to_value(&entry).unwrap();
        entry.insert_container_env_nulls(&mut document);
        assert_eq!(document["containerEnv"], serde_json::json!({"CB": null}));
    }

    /// #932: what the reference's `docker run` does with a set-aside `capAdd`,
    /// `securityOpt`, `runArgs` or `appPort`, MEASURED at oracle 0.93.0.
    #[test]
    fn set_aside_container_properties_are_used_as_the_reference_uses_them() {
        let mut config = DevContainerConfig::default();
        config.extra.insert(
            "capAdd".to_string(),
            serde_json::json!(["SYS_PTRACE", null]),
        );
        config.extra.insert(
            "securityOpt".to_string(),
            serde_json::json!("seccomp=unconfined"),
        );
        config.adopt_set_aside_container_properties().unwrap();
        // `null` reaches Docker as `null`, which Docker then refuses, as it does there.
        assert_eq!(config.cap_add(), ["SYS_PTRACE", "null"]);
        assert_eq!(config.security_opt(), ["seccomp=unconfined"]);
        assert!(config.extra.is_empty());

        for (key, value) in [
            ("runArgs", serde_json::json!(["--init", null])),
            ("runArgs", serde_json::json!("--init")),
            ("appPort", serde_json::json!([null])),
        ] {
            let mut config = DevContainerConfig::default();
            config.extra.insert(key.to_string(), value);
            let err = config.adopt_set_aside_container_properties().unwrap_err();
            assert!(err.to_string().contains(key), "{err}");
        }
    }

    /// Load `text` in default mode, then adopt what `up` adopts.
    async fn adopted(text: &str) -> Result<DevContainerConfig> {
        let (_dir, path) = write_devcontainer_json(text);
        let mut config = ConfigLoader::load_from_path(&path, Strictness::Reference)
            .await
            .unwrap();
        config.adopt_set_aside_container_properties()?;
        Ok(config)
    }

    /// #952: a `mounts` written as one string (or one object) is one mount on the
    /// reference's `up` (`hU` is `[].concat`), MEASURED at oracle 0.93.0. Strict mode
    /// still rejects it at load: the schema types `mounts` as an array.
    #[tokio::test]
    async fn a_single_mount_is_adopted_as_a_one_entry_list() {
        let config =
            adopted(r#"{"image": "alpine:3.20", "mounts": "type=tmpfs,target=/bdiffdata"}"#)
                .await
                .unwrap();
        assert_eq!(
            config.mounts(),
            [serde_json::json!("type=tmpfs,target=/bdiffdata")]
        );
        assert!(!config.extra.contains_key("mounts"));

        let object = r#"{"image": "alpine:3.20", "mounts": {"type": "tmpfs", "target": "/m"}}"#;
        let config = adopted(object).await.unwrap();
        assert_eq!(
            config.mounts(),
            [serde_json::json!({"type": "tmpfs", "target": "/m"})]
        );

        let (_dir, path) = write_devcontainer_json(
            r#"{"image": "alpine:3.20", "mounts": "type=tmpfs,target=/bdiffdata"}"#,
        );
        assert!(
            ConfigLoader::load_from_path(&path, Strictness::Strict)
                .await
                .is_err()
        );
    }

    /// #953 / #954: the `-e` entries the reference's `up` creates the container with,
    /// MEASURED at oracle 0.93.0. Strict mode still rejects each at load: the schema
    /// types `containerEnv` as an object of strings.
    #[tokio::test]
    async fn a_set_aside_container_env_is_passed_as_the_reference_passes_it() {
        let env = |config: &DevContainerConfig| {
            config
                .container_env()
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
        };
        for (value, expected) in [
            (
                r#"{"A": 1, "B": "x", "C": true, "D": 1.50}"#,
                &["A=1", "B=x", "C=true", "D=1.5"][..],
            ),
            (r#"{"A": [1, 2], "B": "x"}"#, &["A=1,2", "B=x"][..]),
            (r#"{"A": null, "B": 1}"#, &["A=null", "B=1"][..]),
            (r#""ab""#, &["0=a", "1=b"][..]),
            (r#"["a", "bc"]"#, &["0=a", "1=bc"][..]),
            ("7", &[][..]),
        ] {
            let text = format!(r#"{{"image": "alpine:3.20", "containerEnv": {value}}}"#);
            let config = adopted(&text).await.unwrap();
            assert_eq!(env(&config), expected, "{value}");
            assert!(!config.extra.contains_key("containerEnv"), "{value}");

            let (_dir, path) = write_devcontainer_json(&text);
            assert!(
                ConfigLoader::load_from_path(&path, Strictness::Strict)
                    .await
                    .is_err(),
                "{value}"
            );
        }

        // An object value cannot be stringified there: the run fails, creating nothing.
        let err = adopted(r#"{"image": "alpine:3.20", "containerEnv": {"A": {"x": 1}}}"#)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("containerEnv.A"), "{err}");
    }

    /// #955: an object anywhere in `forwardPorts` fails the reference's `up` in its
    /// merge, MEASURED at oracle 0.93.0; a nested list of numbers does not.
    #[tokio::test]
    async fn an_object_in_forward_ports_fails_up() {
        for value in [r#"{"a": 3000}"#, r#"[{"a": 1}]"#, r#"[[3000, {"a": 1}]]"#] {
            let text = format!(r#"{{"image": "alpine:3.20", "forwardPorts": {value}}}"#);
            let err = adopted(&text).await.unwrap_err();
            assert!(err.to_string().contains("forwardPorts"), "{value}: {err}");
        }
        let config = adopted(r#"{"image": "alpine:3.20", "forwardPorts": [[3000]]}"#)
            .await
            .unwrap();
        assert_eq!(
            config.extra.get("forwardPorts"),
            Some(&serde_json::json!([[3000]]))
        );
    }

    #[test]
    fn a_remote_env_null_is_exported_as_the_string_null() {
        assert_eq!(remote_env_value(None), "null");
        assert_eq!(remote_env_value(Some("")), "");
        assert_eq!(remote_env_value(Some("x")), "x");
    }

    #[test]
    fn authored_nulls_are_inserted_only_where_nothing_else_answers() {
        let config = DevContainerConfig {
            name: Some("kept".into()),
            authored_nulls: vec![
                vec!["name".to_string()],
                vec!["remoteUser".to_string()],
                vec!["missing".to_string(), "child".to_string()],
            ],
            ..Default::default()
        };
        let mut document = serde_json::to_value(&config).unwrap();
        config.insert_authored_nulls(&mut document, |p| p[0] == "remoteUser");
        // A value wins over a null; a skipped path stays out; an absent parent is not
        // invented.
        assert_eq!(document, serde_json::json!({"name": "kept"}));
    }

    #[test]
    fn authored_nulls_union_across_an_extends_merge_and_never_clear_a_value() {
        let base = DevContainerConfig {
            remote_user: Some("vscode".into()),
            authored_nulls: vec![vec!["workspaceFolder".to_string()]],
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            authored_nulls: vec![
                vec!["remoteUser".to_string()],
                vec!["workspaceFolder".to_string()],
            ],
            ..Default::default()
        };
        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        assert_eq!(merged.remote_user.as_deref(), Some("vscode"));
        assert_eq!(
            merged.authored_nulls,
            vec![
                vec!["workspaceFolder".to_string()],
                vec!["remoteUser".to_string()],
            ]
        );
        let mut document = serde_json::to_value(&merged).unwrap();
        merged.insert_authored_nulls(&mut document, |_| false);
        assert_eq!(document["remoteUser"], "vscode");
        assert!(document["workspaceFolder"].is_null());
    }

    /// A test-owned TempDir, not `NamedTempFile::new()`: `.tmpXXXXXX` names in
    /// the shared %TEMP% root can collide with a sibling test's delete-pending
    /// file on Windows, which surfaces as PermissionDenied (os error 5) that the
    /// tempfile crate does not retry (#540). The returned `TempDir` must be bound
    /// for as long as the path is used — dropping it deletes the directory.
    fn write_devcontainer_json(contents: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("devcontainer.json");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn test_config_default() {
        let config = DevContainerConfig::default();
        assert_eq!(config.name, None);
        assert_eq!(config.image, None);
        assert_eq!(config.dockerfile, None);
        assert_eq!(config.mounts().len(), 0);
        assert_eq!(config.container_env().len(), 0);
        assert_eq!(config.remote_env().len(), 0);
        assert_eq!(config.forward_ports().len(), 0);
        assert_eq!(config.run_args().len(), 0);
        assert!(config.features().is_object());
        assert!(config.customizations().is_object());
        assert!(config.extra.is_empty());
    }

    /// Unknown / unmodeled top-level fields must survive a parse → serialize
    /// round-trip instead of being silently dropped. The spec's extensibility
    /// model assumes tools pass unknown fields through (the reference CLI does);
    /// dropping them is a fidelity loss on `read-configuration`.
    #[test]
    fn test_unknown_top_level_fields_preserved() {
        let raw = serde_json::json!({
            "name": "x",
            "image": "alpine:3.18",
            "someFutureSpecField": { "enabled": true },
            "x-tool-specific": "hello"
        });
        let config: DevContainerConfig = serde_json::from_value(raw).expect("parse");

        // Captured into `extra`, not dropped.
        assert_eq!(
            config.extra.get("someFutureSpecField"),
            Some(&serde_json::json!({ "enabled": true }))
        );
        assert_eq!(
            config.extra.get("x-tool-specific"),
            Some(&serde_json::Value::String("hello".to_string()))
        );
        // Modeled fields did NOT leak into `extra`.
        assert!(!config.extra.contains_key("name"));
        assert!(!config.extra.contains_key("image"));

        // And they round-trip back out on serialize.
        let out = serde_json::to_value(&config).expect("serialize");
        assert_eq!(
            out["someFutureSpecField"],
            serde_json::json!({ "enabled": true })
        );
        assert_eq!(out["x-tool-specific"], serde_json::json!("hello"));
    }

    /// Unknown fields are variable-substituted, as the reference substitutes them
    /// (#921) — string leaves only, in both passes; object keys stay as written.
    #[test]
    fn test_unknown_fields_are_substituted_in_both_passes() {
        let raw = serde_json::json!({
            "image": "alpine:3.18",
            "x-custom": "${localWorkspaceFolderBasename}/sub",
            "x-nested": {
                "${localWorkspaceFolderBasename}": ["${localWorkspaceFolderBasename}", 1, null]
            }
        });
        let config: DevContainerConfig = serde_json::from_value(raw).expect("parse");
        let workspace = TempDir::new().expect("tempdir");
        let base = workspace
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("basename")
            .to_string();
        let ctx = SubstitutionContext::new(workspace.path()).expect("ctx");
        let expected_custom = serde_json::Value::String(format!("{base}/sub"));
        let expected_nested = serde_json::json!({
            "${localWorkspaceFolderBasename}": [base, 1, null]
        });

        let (substituted, _report) = config.apply_variable_substitution(&ctx);
        assert_eq!(substituted.extra.get("x-custom"), Some(&expected_custom));
        assert_eq!(substituted.extra.get("x-nested"), Some(&expected_nested));

        let mut report = SubstitutionReport::new();
        let advanced = config
            .apply_variable_substitution_advanced(
                &ctx,
                &crate::variable::SubstitutionOptions::default(),
                &mut report,
            )
            .expect("advanced pass");
        assert_eq!(advanced.extra.get("x-custom"), Some(&expected_custom));
        assert_eq!(advanced.extra.get("x-nested"), Some(&expected_nested));
    }

    /// `features` is spec-shaped as `map<string, …>`. A non-object value is a
    /// clear authoring mistake and must fail fast with a precise message —
    /// matching the typed strictness `forwardPorts` already enforces, so
    /// deacon's type-checking is *consistent* across modeled fields.
    #[test]
    fn test_features_must_be_an_object() {
        let err = serde_json::from_value::<DevContainerConfig>(serde_json::json!({
            "image": "alpine:3.18",
            "features": "ghcr.io/devcontainers/features/node:1"
        }))
        .expect_err("features as a bare string must be rejected");
        assert!(
            err.to_string().contains("expected an object"),
            "message should name the type mismatch, got: {err}"
        );
    }

    #[test]
    fn test_customizations_must_be_an_object() {
        let err = serde_json::from_value::<DevContainerConfig>(serde_json::json!({
            "image": "alpine:3.18",
            "customizations": "vscode"
        }))
        .expect_err("customizations as a bare string must be rejected");
        assert!(err.to_string().contains("expected an object"));
    }

    #[test]
    fn test_features_object_still_accepted() {
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "image": "alpine:3.18",
            "features": { "ghcr.io/devcontainers/features/node:1": { "version": "20" } }
        }))
        .expect("a proper features map must still parse");
        assert!(config.features().is_object());
    }

    /// Merging deep-merges `extra`: overlay wins on conflicts, base-only keys
    /// survive, and nested objects merge recursively (mirroring features).
    #[test]
    fn test_merge_preserves_and_overrides_extra() {
        let base = DevContainerConfig {
            extra: serde_json::json!({
                "baseOnly": 1,
                "shared": { "a": 1, "b": 1 }
            })
            .as_object()
            .unwrap()
            .clone(),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            extra: serde_json::json!({
                "overlayOnly": 2,
                "shared": { "b": 2, "c": 2 }
            })
            .as_object()
            .unwrap()
            .clone(),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        assert_eq!(merged.extra.get("baseOnly"), Some(&serde_json::json!(1)));
        assert_eq!(merged.extra.get("overlayOnly"), Some(&serde_json::json!(2)));
        // nested deep-merge: a from base, b overridden by overlay, c from overlay
        assert_eq!(
            merged.extra.get("shared"),
            Some(&serde_json::json!({ "a": 1, "b": 2, "c": 2 }))
        );
    }

    /// `MergedDevContainerConfig` flattens both `config` and (transitively)
    /// `config.extra`, while keeping its own `__meta` field. Guard the
    /// nested-flatten boundary: on round-trip, `__meta` must route to `meta`
    /// and an unknown field must route to `config.extra` — no cross-contamination.
    #[test]
    fn test_merged_config_flatten_keeps_meta_separate_from_extra() {
        use merge::{ConfigLayer, ConfigMeta, MergedDevContainerConfig};
        let merged = MergedDevContainerConfig {
            config: DevContainerConfig {
                image: Some("alpine:3.18".to_string()),
                extra: serde_json::json!({ "someFutureSpecField": true })
                    .as_object()
                    .unwrap()
                    .clone(),
                ..Default::default()
            },
            meta: Some(ConfigMeta {
                layers: vec![ConfigLayer {
                    source: "test".to_string(),
                    hash: "abc".to_string(),
                    precedence: 0,
                }],
            }),
        };
        let json = serde_json::to_value(&merged).expect("serialize");
        // Both surface at the top level on serialize.
        assert_eq!(json["someFutureSpecField"], serde_json::json!(true));
        assert!(json.get("__meta").is_some());

        let round: MergedDevContainerConfig = serde_json::from_value(json).expect("deserialize");
        assert!(round.meta.is_some(), "__meta must route back to meta");
        assert_eq!(
            round.config.extra.get("someFutureSpecField"),
            Some(&serde_json::json!(true)),
            "unknown field must route to config.extra"
        );
        assert!(
            !round.config.extra.contains_key("__meta"),
            "__meta must NOT leak into config.extra"
        );
    }

    #[tokio::test]
    async fn test_load_valid_config_with_comments() -> anyhow::Result<()> {
        let config_content = r#"{
            // This is a comment
            "name": "Test Container",
            "image": "ubuntu:20.04",
            "features": {
                "ghcr.io/devcontainers/features/common-utils:1": {}
            },
            "customizations": {
                "vscode": {
                    "extensions": ["rust-lang.rust-analyzer"]
                }
            },
            "forwardPorts": [3000, 8080],
            "containerEnv": {
                "ENVIRONMENT": "development"
            },
            "runArgs": ["--init"], // trailing comma
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;

        assert_eq!(config.name, Some("Test Container".to_string()));
        assert_eq!(config.image, Some("ubuntu:20.04".to_string()));
        assert_eq!(config.dockerfile, None);
        assert_eq!(config.forward_ports().len(), 2);
        assert_eq!(
            config.container_env().get("ENVIRONMENT"),
            Some(&"development".to_string())
        );
        assert_eq!(config.run_args(), ["--init"]);

        Ok(())
    }

    #[tokio::test]
    async fn test_load_file_not_found() {
        let result =
            ConfigLoader::load_from_path(Path::new("nonexistent.json"), Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::NotFound { path }) => {
                assert!(path.contains("nonexistent.json"));
            }
            _ => panic!("Expected Config(NotFound) error"),
        }
    }

    #[tokio::test]
    async fn test_load_invalid_json() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test",
            "invalid": json syntax
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Parsing { message }) => {
                assert!(
                    message.contains("JSONC parsing error"),
                    "unexpected error message: {}",
                    message
                );
            }
            _ => panic!("Expected Config(Parsing) error"),
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_validation_both_image_and_dockerfile() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test",
            "image": "ubuntu:20.04",
            "dockerFile": "Dockerfile"
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert!(
                    message.contains("`image` and `dockerFile` are both set"),
                    "{message}"
                );
                assert!(message.contains("rejected because strict mode is on"));
            }
            _ => panic!("Expected Config(Validation) error"),
        }

        Ok(())
    }

    /// #1033/#1034: the reference picks the Dockerfile (`isDockerFileConfig`) and
    /// ignores `image`; default mode loads the document, keeping both properties
    /// for `read-configuration` to echo, and `drop_image_for_dockerfile` is what
    /// `build`/`up` act on.
    #[tokio::test]
    async fn image_beside_a_dockerfile_loads_by_default_and_the_dockerfile_wins() {
        for (content, key) in [
            (
                r#"{"image": "alpine:3.19", "dockerFile": "Dockerfile"}"#,
                "dockerFile",
            ),
            (
                r#"{"image": "alpine:3.19", "build": {"dockerfile": "Dockerfile"}}"#,
                "build.dockerfile",
            ),
        ] {
            let (_temp_dir, config_path) = write_devcontainer_json(content);
            let mut config = ConfigLoader::load_from_path(&config_path, Strictness::Reference)
                .await
                .unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!(config.image.as_deref(), Some("alpine:3.19"), "{key}");
            assert!(config.is_dockerfile_config(), "{key}");
            assert_eq!(
                config.drop_image_for_dockerfile().as_deref(),
                Some("alpine:3.19"),
                "{key}"
            );
            assert!(config.image.is_none(), "{key}");

            let err = ConfigLoader::load_from_path(&config_path, Strictness::Strict)
                .await
                .expect_err(key);
            assert!(
                err.to_string()
                    .contains(&format!("`image` and `{key}` are both set")),
                "{key}: {err}"
            );
        }

        // An image configuration keeps its image.
        let (_temp_dir, config_path) = write_devcontainer_json(r#"{"image": "alpine:3.19"}"#);
        let mut config = ConfigLoader::load_from_path(&config_path, Strictness::Strict)
            .await
            .unwrap();
        assert!(!config.is_dockerfile_config());
        assert!(config.drop_image_for_dockerfile().is_none());
        assert_eq!(config.image.as_deref(), Some("alpine:3.19"));
    }

    #[tokio::test]
    async fn test_validation_invalid_shutdown_action() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test",
            "image": "ubuntu:20.04",
            "shutdownAction": "invalid"
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert!(message.contains("Invalid shutdownAction"));
            }
            _ => panic!("Expected Config(Validation) error"),
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_extends_field_parsing() -> anyhow::Result<()> {
        // Test string extends
        let config_content = r#"{
            "name": "Test",
            "extends": "../base/devcontainer.json"
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(
            config.extends,
            Some(vec!["../base/devcontainer.json".to_string()])
        );

        // Test array extends
        let config_content = r#"{
            "name": "Test",
            "extends": ["../base1/devcontainer.json", "../base2/devcontainer.json"]
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(
            config.extends,
            Some(vec![
                "../base1/devcontainer.json".to_string(),
                "../base2/devcontainer.json".to_string()
            ])
        );

        Ok(())
    }

    #[test]
    fn test_extends_serializes_string_array_and_skips_none() {
        // Single target → bare string (reference parity).
        let mut config = DevContainerConfig {
            extends: Some(vec!["./base.json".to_string()]),
            ..Default::default()
        };
        let v = serde_json::to_value(&config).unwrap();
        assert_eq!(v["extends"], serde_json::json!("./base.json"));

        // Multiple targets → array.
        config.extends = Some(vec!["./a.json".to_string(), "./b.json".to_string()]);
        let v = serde_json::to_value(&config).unwrap();
        assert_eq!(v["extends"], serde_json::json!(["./a.json", "./b.json"]));

        // None → field omitted entirely (never `extends: null`).
        config.extends = None;
        let v = serde_json::to_value(&config).unwrap();
        assert!(
            v.get("extends").is_none(),
            "extends should be skipped when None, got: {:?}",
            v.get("extends")
        );
    }

    /// BEAD-15-T01: circular extends (A -> B -> A) returns an error including
    /// the cycle path, without hanging.
    #[tokio::test]
    async fn test_extends_chain_cycle_two_files() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let a = dir.path().join("a.json");
        let b = dir.path().join("b.json");
        std::fs::write(&a, r#"{ "name": "A", "extends": "b.json" }"#)?;
        std::fs::write(&b, r#"{ "name": "B", "extends": "a.json" }"#)?;

        let err = ConfigLoader::load_with_extends(&a, Strictness::Strict)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Cycle detected"),
            "expected cycle error, got: {}",
            msg
        );
        assert!(
            msg.contains("a.json"),
            "cycle msg should name a.json: {}",
            msg
        );
        assert!(
            msg.contains("b.json"),
            "cycle msg should name b.json: {}",
            msg
        );

        Ok(())
    }

    /// BEAD-15-T02: self-referencing extends (A -> A) returns a cycle error.
    #[tokio::test]
    async fn test_extends_chain_self_cycle() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let a = dir.path().join("a.json");
        std::fs::write(&a, r#"{ "name": "A", "extends": "a.json" }"#)?;

        let err = ConfigLoader::load_with_extends(&a, Strictness::Strict)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Cycle detected"),
            "expected cycle error, got: {}",
            msg
        );

        Ok(())
    }

    /// BEAD-15-T03: deep non-circular chain under the limit loads successfully.
    #[tokio::test]
    async fn test_extends_chain_deep_under_limit_succeeds() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let depth = 20usize;
        for i in 0..depth {
            let name = format!("c{}.json", i);
            let body = if i + 1 == depth {
                format!(r#"{{ "name": "c{}" }}"#, i)
            } else {
                format!(r#"{{ "name": "c{}", "extends": "c{}.json" }}"#, i, i + 1)
            };
            std::fs::write(dir.path().join(name), body)?;
        }

        let top = dir.path().join("c0.json");
        let config = ConfigLoader::load_with_extends(&top, Strictness::Strict).await?;
        // Innermost extends has highest precedence, so the leaf (c19) wins for "name".
        assert_eq!(config.name, Some("c0".to_string()));
        Ok(())
    }

    /// BEAD-15-T04: chain exceeding the max-depth limit returns ExtendsTooDeep.
    #[tokio::test]
    async fn test_extends_chain_too_deep_errors() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let depth = MAX_EXTENDS_DEPTH + 1;
        for i in 0..depth {
            let name = format!("c{}.json", i);
            let body = if i + 1 == depth {
                format!(r#"{{ "name": "c{}" }}"#, i)
            } else {
                format!(r#"{{ "name": "c{}", "extends": "c{}.json" }}"#, i, i + 1)
            };
            std::fs::write(dir.path().join(name), body)?;
        }

        let top = dir.path().join("c0.json");
        let err = ConfigLoader::load_with_extends(&top, Strictness::Strict)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("too deep"),
            "expected too-deep error, got: {}",
            msg
        );
        assert!(
            msg.contains(&MAX_EXTENDS_DEPTH.to_string()),
            "error should mention the limit ({}): {}",
            MAX_EXTENDS_DEPTH,
            msg
        );
        Ok(())
    }

    /// BEAD-15-T05: cycle error message includes the file that caused the cycle.
    #[tokio::test]
    async fn test_extends_chain_cycle_message_names_offender() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let a = dir.path().join("a.json");
        let b = dir.path().join("b.json");
        let c = dir.path().join("c.json");
        std::fs::write(&a, r#"{ "name": "A", "extends": "b.json" }"#)?;
        std::fs::write(&b, r#"{ "name": "B", "extends": "c.json" }"#)?;
        // c re-extends b to close the cycle
        std::fs::write(&c, r#"{ "name": "C", "extends": "b.json" }"#)?;

        let err = ConfigLoader::load_with_extends(&a, Strictness::Strict)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("b.json"),
            "cycle msg should name the offending file b.json: {}",
            msg
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_unknown_keys_logged() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test",
            "image": "ubuntu:20.04",
            "unknownField": "some value",
            "anotherUnknown": 42
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        // Default mode keeps unknown keys (with one warning each, #921)...
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Reference).await?;
        assert_eq!(config.name, Some("Test".to_string()));
        assert_eq!(config.image, Some("ubuntu:20.04".to_string()));
        assert_eq!(
            config.extra.get("anotherUnknown"),
            Some(&serde_json::json!(42))
        );

        // ...and strict mode rejects the first one.
        let err = ConfigLoader::load_from_path(&config_path, Strictness::Strict)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unknown property `unknownField`"),
            "{err}"
        );

        Ok(())
    }

    /// #486: the three pre-`customizations` VS Code properties a configuration
    /// may still carry at its top level are MIGRATED into `customizations.vscode`
    /// — measured against oracle 0.87.0 on
    /// `parity/fixtures/fx-upstream-devport-userenvprobe`, where the reference
    /// emits exactly this block and no top-level copy. They used to reach the
    /// output verbatim through the unmodeled `extra` passthrough.
    #[tokio::test]
    async fn test_load_migrates_legacy_vscode_properties() -> anyhow::Result<()> {
        let config_content = r#"{
            "image": "ubuntu:20.04",
            "settings": { "search.followSymlinks": false },
            "extensions": [ "dbaeumer.vscode-eslint" ],
            "devPort": 1234
        }"#;
        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;
        let customizations = config.customizations.expect("migrated customizations");
        assert_eq!(
            customizations.pointer("/vscode"),
            Some(&serde_json::json!({
                "extensions": ["dbaeumer.vscode-eslint"],
                "settings": { "search.followSymlinks": false },
                "devPort": 1234
            }))
        );
        // Consumed by the migration, not duplicated into the passthrough.
        for legacy in ["settings", "extensions", "devPort"] {
            assert!(
                !config.extra.contains_key(legacy),
                "legacy `{legacy}` survived at the top level"
            );
        }
        Ok(())
    }

    /// The merge rules are the reference's own, shared with the Feature-side
    /// migration (#487): legacy `extensions` are APPENDED after already-authored
    /// ones, legacy `settings` merge UNDER them, and an authored
    /// `customizations.vscode.devPort` wins — in which case the reference does
    /// NOT remove the top-level key either.
    #[tokio::test]
    async fn test_load_legacy_vscode_properties_merge_with_authored() -> anyhow::Result<()> {
        let config_content = r#"{
            "image": "ubuntu:20.04",
            "extensions": ["legacy.ext"],
            "settings": { "shared": "legacy", "only.legacy": 1 },
            "devPort": 1234,
            "customizations": {
                "vscode": {
                    "extensions": ["authored.ext"],
                    "settings": { "shared": "authored" },
                    "devPort": 4321
                },
                "codespaces": { "kept": true }
            }
        }"#;
        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        // The unmigrated top-level `devPort` left behind is a property the schema
        // does not allow, so this loads in default mode (one warning, #921).
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Reference).await?;
        let customizations = config.customizations.clone().expect("customizations");
        assert_eq!(
            customizations.pointer("/vscode/extensions"),
            Some(&serde_json::json!(["authored.ext", "legacy.ext"]))
        );
        assert_eq!(
            customizations.pointer("/vscode/settings"),
            Some(&serde_json::json!({ "shared": "authored", "only.legacy": 1 }))
        );
        assert_eq!(
            customizations.pointer("/vscode/devPort"),
            Some(&serde_json::json!(4321))
        );
        assert_eq!(
            customizations.pointer("/codespaces/kept"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(
            config.extra.get("devPort"),
            Some(&serde_json::json!(1234)),
            "an unmigrated `devPort` stays where it was authored"
        );
        Ok(())
    }

    /// A configuration authoring none of the legacy properties must not grow an
    /// empty `customizations` block — the migration is a rewrite, not an
    /// injection, and `None` vs `Some({})` is an observable distinction (#398).
    #[tokio::test]
    async fn test_load_without_legacy_properties_leaves_customizations_absent() -> anyhow::Result<()>
    {
        let (_temp_dir, config_path) = write_devcontainer_json(r#"{ "image": "ubuntu:20.04" }"#);
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;
        assert!(config.customizations.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_empty_arrays_and_objects_default() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test",
            "image": "ubuntu:20.04"
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;

        // Arrays should default to empty
        assert_eq!(config.mounts().len(), 0);
        assert_eq!(config.forward_ports().len(), 0);
        assert_eq!(config.run_args().len(), 0);

        // Maps should default to empty
        assert_eq!(config.container_env().len(), 0);
        assert_eq!(config.remote_env().len(), 0);

        // JSON objects should default to empty objects
        assert!(config.features().is_object());
        assert!(config.customizations().is_object());

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_devcontainer_dir() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir)?;

        let config_path = devcontainer_dir.join("devcontainer.json");
        std::fs::write(&config_path, r#"{"name": "Test"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_root_file() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let config_path = workspace.join(".devcontainer.json");
        std::fs::write(&config_path, r#"{"name": "Test"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_preference_order() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir)?;

        // Create both files
        let dir_config_path = devcontainer_dir.join("devcontainer.json");
        let root_config_path = workspace.join(".devcontainer.json");
        std::fs::write(&dir_config_path, r#"{"name": "Dir Config"}"#)?;
        std::fs::write(&root_config_path, r#"{"name": "Root Config"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        // Should prefer .devcontainer/devcontainer.json
        assert_eq!(result, DiscoveryResult::Single(dir_config_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_no_file_exists() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();

        let result = ConfigLoader::discover_config(workspace).await?;
        // Should return None with the preferred default path
        let expected_default = workspace.join(".devcontainer").join("devcontainer.json");
        assert_eq!(result, DiscoveryResult::None(expected_default));

        Ok(())
    }

    /// A workspace that does not exist and an existing workspace with no
    /// configuration are both "no configuration found", and both say so in the
    /// reference's sentence, naming the default document (#988).
    #[tokio::test]
    async fn missing_workspace_reports_the_default_config_document() {
        let missing_ws = Path::new("/nonexistent/workspace-988");
        let err = ConfigLoader::discover_config(missing_ws)
            .await
            .expect_err("a workspace that does not exist must not discover a config");
        match &err {
            DeaconError::Config(ConfigError::NotFound { path }) => {
                let normalized = path.replace('\\', "/");
                assert!(
                    normalized.ends_with("workspace-988/.devcontainer/devcontainer.json"),
                    "must name the default document: {path}"
                );
            }
            other => panic!("Expected Config(NotFound), got: {other}"),
        }
        let rendered = err.to_string();
        assert!(
            rendered.starts_with("Dev container config (") && rendered.ends_with(") not found."),
            "the reference's sentence, bare: {rendered}"
        );

        // The directory exists with no config: discovery does NOT error, it
        // reports the document it looked for, which the caller then reports with
        // the same sentence.
        let temp = TempDir::new().expect("temp dir");
        let discovered = ConfigLoader::discover_config(temp.path())
            .await
            .expect("an existing workspace with no config is not an error");
        assert_eq!(
            discovered,
            DiscoveryResult::None(temp.path().join(".devcontainer").join("devcontainer.json")),
            "an existing workspace must report the document it looked for"
        );
    }

    // --- T007: Single named config ---

    #[tokio::test]
    async fn test_discover_config_single_named_config() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let python_dir = workspace.join(".devcontainer").join("python");
        std::fs::create_dir_all(&python_dir)?;
        let config_path = python_dir.join("devcontainer.json");
        std::fs::write(&config_path, r#"{"name": "Python"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    // --- T008: JSONC support tests ---

    #[tokio::test]
    async fn test_discover_config_jsonc_priority1() -> anyhow::Result<()> {
        // .devcontainer/devcontainer.jsonc found at priority 1
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir)?;
        let config_path = devcontainer_dir.join("devcontainer.jsonc");
        std::fs::write(&config_path, r#"{"name": "JSONC Test"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_json_preferred_over_jsonc() -> anyhow::Result<()> {
        // When both .json and .jsonc exist in same dir, .json wins
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir)?;
        let json_path = devcontainer_dir.join("devcontainer.json");
        let jsonc_path = devcontainer_dir.join("devcontainer.jsonc");
        std::fs::write(&json_path, r#"{"name": "JSON"}"#)?;
        std::fs::write(&jsonc_path, r#"{"name": "JSONC"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        // .json should be preferred over .jsonc
        assert_eq!(result, DiscoveryResult::Single(json_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_jsonc_named() -> anyhow::Result<()> {
        // Named config with only .jsonc is discovered
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let rust_dir = workspace.join(".devcontainer").join("rust");
        std::fs::create_dir_all(&rust_dir)?;
        let config_path = rust_dir.join("devcontainer.jsonc");
        std::fs::write(&config_path, r#"{"name": "Rust JSONC"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    // --- T009: Short-circuit behavior tests ---

    #[tokio::test]
    async fn test_discover_config_priority1_overrides_named() -> anyhow::Result<()> {
        // .devcontainer/devcontainer.json exists alongside .devcontainer/python/devcontainer.json
        // → returns priority 1 path (short-circuit)
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        let python_dir = devcontainer_dir.join("python");
        std::fs::create_dir_all(&devcontainer_dir)?;
        std::fs::create_dir_all(&python_dir)?;

        let priority1_path = devcontainer_dir.join("devcontainer.json");
        let named_path = python_dir.join("devcontainer.json");
        std::fs::write(&priority1_path, r#"{"name": "Priority 1"}"#)?;
        std::fs::write(&named_path, r#"{"name": "Named"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(priority1_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_priority2_overrides_named() -> anyhow::Result<()> {
        // .devcontainer.json exists alongside named configs → returns priority 2 path
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let python_dir = workspace.join(".devcontainer").join("python");
        std::fs::create_dir_all(&python_dir)?;

        let priority2_path = workspace.join(".devcontainer.json");
        let named_path = python_dir.join("devcontainer.json");
        std::fs::write(&priority2_path, r#"{"name": "Priority 2"}"#)?;
        std::fs::write(&named_path, r#"{"name": "Named"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(priority2_path));

        Ok(())
    }

    // --- T010: Edge case tests ---

    #[tokio::test]
    async fn test_discover_config_skip_non_dir_entries() -> anyhow::Result<()> {
        // Files in .devcontainer/ alongside named subdirs are ignored
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        let python_dir = devcontainer_dir.join("python");
        std::fs::create_dir_all(&python_dir)?;

        // A file (not directory) in .devcontainer/ — should be ignored
        std::fs::write(devcontainer_dir.join("README.md"), "readme")?;
        // Named subdir with config
        let config_path = python_dir.join("devcontainer.json");
        std::fs::write(&config_path, r#"{"name": "Python"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        assert_eq!(result, DiscoveryResult::Single(config_path));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_deep_nesting_ignored() -> anyhow::Result<()> {
        // .devcontainer/a/b/devcontainer.json NOT found (one level only)
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let deep_dir = workspace.join(".devcontainer").join("a").join("b");
        std::fs::create_dir_all(&deep_dir)?;
        std::fs::write(deep_dir.join("devcontainer.json"), r#"{"name": "Deep"}"#)?;
        // Also create the parent subdir 'a' but without a config file
        // → .devcontainer/a/ exists but has no devcontainer.json directly

        let result = ConfigLoader::discover_config(workspace).await?;
        // .devcontainer/a/ has no devcontainer.json, so it's skipped
        // Nested .devcontainer/a/b/devcontainer.json is NOT found
        let expected_default = workspace.join(".devcontainer").join("devcontainer.json");
        assert_eq!(result, DiscoveryResult::None(expected_default));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_empty_devcontainer_dir() -> anyhow::Result<()> {
        // .devcontainer/ exists but has no subdirs with configs → returns None
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let devcontainer_dir = workspace.join(".devcontainer");
        std::fs::create_dir_all(&devcontainer_dir)?;
        // Empty directory — no subdirs, no files

        let result = ConfigLoader::discover_config(workspace).await?;
        let expected_default = devcontainer_dir.join("devcontainer.json");
        assert_eq!(result, DiscoveryResult::None(expected_default));

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_subdir_without_config_skipped() -> anyhow::Result<()> {
        // Subdir exists but has no devcontainer.json → skipped
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let empty_subdir = workspace.join(".devcontainer").join("empty");
        std::fs::create_dir_all(&empty_subdir)?;
        // No devcontainer.json in empty_subdir

        let result = ConfigLoader::discover_config(workspace).await?;
        let expected_default = workspace.join(".devcontainer").join("devcontainer.json");
        assert_eq!(result, DiscoveryResult::None(expected_default));

        Ok(())
    }

    // --- T015: Multiple configs tests ---

    #[tokio::test]
    async fn test_discover_config_multiple_named_configs() -> anyhow::Result<()> {
        // Two+ named subdirs with configs → returns DiscoveryResult::Multiple
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        let node_dir = workspace.join(".devcontainer").join("node");
        let python_dir = workspace.join(".devcontainer").join("python");
        std::fs::create_dir_all(&node_dir)?;
        std::fs::create_dir_all(&python_dir)?;

        let node_config = node_dir.join("devcontainer.json");
        let python_config = python_dir.join("devcontainer.json");
        std::fs::write(&node_config, r#"{"name": "Node"}"#)?;
        std::fs::write(&python_config, r#"{"name": "Python"}"#)?;

        let result = ConfigLoader::discover_config(workspace).await?;
        // Should be Multiple with both paths
        assert!(
            matches!(&result, DiscoveryResult::Multiple(paths) if paths.len() == 2),
            "Expected Multiple with 2 paths, got: {:?}",
            result
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_discover_config_multiple_sorted_alphabetically() -> anyhow::Result<()> {
        // Verify paths in Multiple are sorted by subdirectory name
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();

        for name in ["rust", "node", "python"] {
            let subdir = workspace.join(".devcontainer").join(name);
            std::fs::create_dir_all(&subdir)?;
            std::fs::write(
                subdir.join("devcontainer.json"),
                format!(r#"{{"name": "{}"}}"#, name),
            )?;
        }

        let result = ConfigLoader::discover_config(workspace).await?;
        if let DiscoveryResult::Multiple(paths) = result {
            assert_eq!(paths.len(), 3);
            // Sorted alphabetically: node, python, rust
            let names: Vec<&str> = paths
                .iter()
                .filter_map(|p| p.parent()?.file_name()?.to_str())
                .collect();
            assert_eq!(names, vec!["node", "python", "rust"]);
        } else {
            panic!("Expected DiscoveryResult::Multiple, got something else");
        }

        Ok(())
    }

    #[test]
    fn test_multiple_configs_error_display() {
        // Verify ConfigError::MultipleConfigs error message format
        use crate::errors::ConfigError;

        let error = ConfigError::MultipleConfigs {
            paths: vec![
                ".devcontainer/node/devcontainer.json".to_string(),
                ".devcontainer/python/devcontainer.json".to_string(),
                ".devcontainer/rust/devcontainer.json".to_string(),
            ],
        };
        let msg = format!("{}", error);
        assert!(msg.contains("Multiple devcontainer configurations found"));
        assert!(msg.contains("--config"));
        assert!(msg.contains("  .devcontainer/node/devcontainer.json"));
        assert!(msg.contains("  .devcontainer/python/devcontainer.json"));
        assert!(msg.contains("  .devcontainer/rust/devcontainer.json"));
        // Each path on its own line, indented with two spaces
        let lines: Vec<&str> = msg.lines().collect();
        assert!(lines.len() >= 4); // header + 3 paths
    }

    #[tokio::test]
    async fn test_load_with_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let workspace = temp_dir.path();
        // Absolutize for comparisons — since #665 substitution reports the workspace path AS
        // NAMED, so canonicalizing here would expect macOS's `/private/var/...` and Windows's
        // `\\?\` verbatim form against a value that now carries neither.
        let workspace_canonical = crate::workspace::absolutize(workspace);
        let workspace_canonical_str = workspace_canonical.to_str().unwrap();

        let config_content = r#"{
            "name": "Test Container",
            "workspaceFolder": "${localWorkspaceFolder}/src",
            "mounts": [
                "source=${localWorkspaceFolder}/.cargo,target=/cargo,type=bind"
            ],
            "containerEnv": {
                "WORKSPACE_ROOT": "${localWorkspaceFolder}",
                "CONTAINER_ID": "${devcontainerId}"
            },
            "runArgs": ["--name", "${devcontainerId}"],
            "postCreateCommand": "echo 'Workspace: ${localWorkspaceFolder}'"
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let (config, report) =
            ConfigLoader::load_with_substitution(&config_path, workspace, Strictness::Strict)
                .await?;

        // Check that substitution was applied
        assert!(report.has_substitutions());
        assert!(report.replacements.len() >= 2); // At least localWorkspaceFolder and devcontainerId

        // Check specific substitutions
        if let Some(workspace_folder) = &config.workspace_folder {
            assert!(workspace_folder.starts_with(workspace_canonical_str));
            assert!(workspace_folder.ends_with("/src"));
        }

        // Check container env substitution
        assert!(
            config
                .container_env()
                .get("WORKSPACE_ROOT")
                .unwrap()
                .starts_with(workspace_canonical_str)
        );

        // Check mounts substitution
        if !config.mounts().is_empty() {
            if let serde_json::Value::String(mount_str) = &config.mounts()[0] {
                assert!(mount_str.contains(workspace_canonical_str));
            }
        }

        Ok(())
    }

    /// `uses_compose` keys off PRESENCE of both spec-required Compose parameters, never
    /// off whether the compose path list happens to be empty (#399).
    ///
    /// The issue reduced its divergence to `{"dockerComposeFile": "", "build": {}}` and
    /// concluded deacon treats the *empty value* as "no Compose file". It does not — the
    /// shrunk document simply omits `service`. Measured against the pinned oracle, all
    /// three degenerate shapes with `service` present produce byte-identical
    /// `read-configuration` output on both sides; the divergence is entirely the
    /// `service` term, which the spec requires and the reference does not consult.
    #[test]
    fn test_uses_compose_is_presence_not_emptiness() {
        use serde_json::json;

        let with_service = |compose: serde_json::Value| DevContainerConfig {
            docker_compose_file: Some(compose),
            service: Some("app".to_string()),
            ..Default::default()
        };

        // Degenerate path lists are still authored Compose configurations.
        for shape in [json!(""), json!([]), json!([""])] {
            let config = with_service(shape.clone());
            assert!(
                config.uses_compose(),
                "an authored `dockerComposeFile` of {shape} must still select Compose"
            );
        }
        // ...and they contribute no usable path, which is a separate question.
        assert!(with_service(json!("")).get_compose_files() == vec![""]);
        assert!(with_service(json!([])).get_compose_files().is_empty());

        // `service` is the term the reference does not consult. Per
        // devcontainer-reference.md §"Docker Compose based" both are required.
        let no_service = DevContainerConfig {
            docker_compose_file: Some(json!("docker-compose.yml")),
            ..Default::default()
        };
        assert!(!no_service.uses_compose());
        let no_compose_file = DevContainerConfig {
            service: Some("app".to_string()),
            ..Default::default()
        };
        assert!(!no_compose_file.uses_compose());

        // An authored JSON `null` deserializes to `None`, so it reads as unauthored —
        // where the reference's `'dockerComposeFile' in config` test routes it to Compose.
        let parsed: DevContainerConfig =
            serde_json::from_str(r#"{"dockerComposeFile": null, "service": "app"}"#).unwrap();
        assert!(parsed.docker_compose_file.is_none());
        assert!(!parsed.uses_compose());
    }

    #[test]
    fn test_substitution_covers_image_and_compose_file() {
        // Per #124 — apply_variable_substitution must also expand variables
        // in `image` and `docker_compose_file` since both flow into
        // user-visible runtime commands.
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let mut context = SubstitutionContext::new(workspace).unwrap();
        context
            .local_env
            .insert("MY_TAG".to_string(), "v1.2.3".to_string());

        let config = DevContainerConfig {
            image: Some("ghcr.io/example:${localEnv:MY_TAG}".to_string()),
            docker_compose_file: Some(serde_json::Value::String(
                "${localWorkspaceFolder}/compose.yml".to_string(),
            )),
            ..Default::default()
        };
        let (substituted, _) = config.apply_variable_substitution(&context);
        assert_eq!(substituted.image.as_deref(), Some("ghcr.io/example:v1.2.3"));
        let compose_file = substituted
            .docker_compose_file
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap();
        assert!(compose_file.ends_with("/compose.yml"));
        assert!(!compose_file.contains("${"));
    }

    /// #1110: `forwardPorts`, `portsAttributes`, `otherPortsAttributes` and
    /// `hostRequirements` are substituted in both passes, string values only, with
    /// every type kept (MEASURED at oracle 0.93.0): a `portsAttributes` key stays as
    /// written, a number stays a number, a string that substitutes to digits stays a
    /// string, and `${containerEnv:…}` is left for the container pass.
    #[test]
    fn test_substitution_covers_ports_and_host_requirements() {
        let temp_dir = TempDir::new().unwrap();
        let mut context = SubstitutionContext::new(temp_dir.path()).unwrap();
        for (k, v) in [
            ("APP_PORT", "3000"),
            ("MEM", "4gb"),
            ("OTHER", "x"),
            ("CPUS", "2"),
        ] {
            context.local_env.insert(k.to_string(), v.to_string());
        }
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "image": "alpine:3.20",
            "forwardPorts": ["${localEnv:APP_PORT}", 8080, "db:${localEnv:APP_PORT}",
                             "${containerEnv:PORT}"],
            "portsAttributes": {
                "${localEnv:APP_PORT}": {"label": "${localEnv:OTHER}",
                                         "onAutoForward": "silent"},
                "3000": {"label": "${localWorkspaceFolderBasename}",
                         "protocol": "${localEnv:OTHER}s", "description": "d-${localEnv:OTHER}",
                         "requireLocalPort": true}
            },
            "otherPortsAttributes": {"label": "${localEnv:OTHER}"},
            "hostRequirements": {"cpus": "${localEnv:CPUS}", "memory": "${localEnv:MEM}",
                                 "storage": "${containerEnv:DISK}",
                                 "gpu": {"cores": 1, "memory": "${localEnv:MEM}"}}
        }))
        .unwrap();
        let basename = temp_dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let check = |substituted: &DevContainerConfig| {
            assert_eq!(
                substituted.forward_ports(),
                &[
                    PortSpec::String("3000".to_string()),
                    PortSpec::Number(8080),
                    PortSpec::String("db:3000".to_string()),
                    PortSpec::String("${containerEnv:PORT}".to_string()),
                ]
            );
            let attributes = substituted.ports_attributes();
            let keyed = &attributes["${localEnv:APP_PORT}"];
            assert_eq!(keyed.label.as_deref(), Some("x"));
            assert_eq!(keyed.on_auto_forward, Some(OnAutoForward::Silent));
            let port = &attributes["3000"];
            assert_eq!(port.label.as_deref(), Some(basename.as_str()));
            assert_eq!(port.protocol.as_deref(), Some("xs"));
            assert_eq!(port.description.as_deref(), Some("d-x"));
            assert_eq!(port.require_local_port, Some(true));
            assert_eq!(
                substituted
                    .other_ports_attributes
                    .as_ref()
                    .and_then(|other| other.label.as_deref()),
                Some("x")
            );
            let requirements = substituted.host_requirements.as_ref().unwrap();
            assert_eq!(
                requirements.cpus,
                Some(ResourceSpec::String("2".to_string()))
            );
            assert_eq!(
                requirements.memory,
                Some(ResourceSpec::String("4gb".to_string()))
            );
            assert_eq!(
                requirements.storage,
                Some(ResourceSpec::String("${containerEnv:DISK}".to_string()))
            );
            assert_eq!(
                requirements.gpu,
                Some(serde_json::json!({"cores": 1, "memory": "4gb"}))
            );
        };
        check(&config.apply_variable_substitution(&context).0);
        let mut report = SubstitutionReport::new();
        check(
            &config
                .apply_variable_substitution_advanced(
                    &context,
                    &crate::variable::SubstitutionOptions::default(),
                    &mut report,
                )
                .unwrap(),
        );
        // Unauthored properties stay absent.
        let (bare, _) = DevContainerConfig::default().apply_variable_substitution(&context);
        assert!(bare.forward_ports.is_none() && bare.ports_attributes.is_none());
        assert!(bare.other_ports_attributes.is_none() && bare.host_requirements.is_none());
    }

    /// #939: the reference substitutes the whole document, enum-valued strings and
    /// Compose service names included (MEASURED at oracle 0.93.0), in both passes.
    #[test]
    fn test_substitution_covers_enum_strings_and_compose_services() {
        let temp_dir = TempDir::new().unwrap();
        let mut context = SubstitutionContext::new(temp_dir.path()).unwrap();
        for (k, v) in [
            ("SA", "none"),
            ("WF", "onCreateCommand"),
            ("UP", "loginShell"),
            ("SVC", "app"),
        ] {
            context.local_env.insert(k.to_string(), v.to_string());
        }
        let mut config = DevContainerConfig {
            shutdown_action: Some("${localEnv:SA}".to_string()),
            wait_for: Some("${localEnv:WF}".to_string()),
            service: Some("${localEnv:SVC}".to_string()),
            run_services: Some(vec!["${localEnv:SVC}-db".to_string()]),
            cap_add: Some(vec!["${localEnv:SVC}_CAP".to_string()]),
            security_opt: Some(vec!["label=${localEnv:SVC}".to_string()]),
            ..Default::default()
        };
        config.extra.insert(
            "userEnvProbe".to_string(),
            serde_json::json!("${localEnv:UP}"),
        );
        let check = |substituted: &DevContainerConfig| {
            assert_eq!(substituted.shutdown_action.as_deref(), Some("none"));
            assert_eq!(substituted.wait_for.as_deref(), Some("onCreateCommand"));
            assert_eq!(substituted.service.as_deref(), Some("app"));
            assert_eq!(substituted.run_services(), ["app-db"]);
            assert_eq!(substituted.cap_add(), ["app_CAP"]);
            assert_eq!(substituted.security_opt(), ["label=app"]);
            assert_eq!(
                substituted.user_env_probe,
                Some(ContainerProbeMode::LoginShell)
            );
            assert!(!substituted.extra.contains_key("userEnvProbe"));
        };
        check(&config.apply_variable_substitution(&context).0);
        let mut report = SubstitutionReport::new();
        check(
            &config
                .apply_variable_substitution_advanced(
                    &context,
                    &crate::variable::SubstitutionOptions::default(),
                    &mut report,
                )
                .unwrap(),
        );

        // A substituted value outside the enum stays as substituted, and strict mode
        // rejects it; the template itself is never what is checked.
        context
            .local_env
            .insert("UP".to_string(), "bogus".to_string());
        context
            .local_env
            .insert("SA".to_string(), "bogus".to_string());
        let (substituted, _) = config.apply_variable_substitution(&context);
        assert_eq!(
            substituted.extra["userEnvProbe"],
            serde_json::json!("bogus")
        );
        let path = Path::new("/w/.devcontainer/devcontainer.json");
        assert!(
            ConfigLoader::validate_substituted(&substituted, path, Strictness::Strict).is_err()
        );
        assert!(
            ConfigLoader::validate_substituted(&substituted, path, Strictness::Reference).is_ok()
        );
        assert!(ConfigLoader::validate_config(&config, path, Strictness::Strict).is_ok());
    }

    /// #939: a template `userEnvProbe` loads in strict mode too; only its substituted
    /// value can be wrong.
    #[tokio::test]
    async fn a_template_user_env_probe_loads_in_strict_mode() {
        let (_dir, path) = write_devcontainer_json(
            r#"{"image": "alpine:3.20", "userEnvProbe": "${localEnv:UP}", "shutdownAction": "${localEnv:SA}"}"#,
        );
        let config = ConfigLoader::load_from_path(&path, Strictness::Strict)
            .await
            .unwrap();
        assert_eq!(
            config.extra["userEnvProbe"],
            serde_json::json!("${localEnv:UP}")
        );
        assert_eq!(config.shutdown_action.as_deref(), Some("${localEnv:SA}"));
    }

    /// Write each `(file name, text)` into one `.devcontainer` directory, load the
    /// LAST one through its extends chain, and substitute it with `env` as
    /// `${localEnv:*}`, running the post-substitution checks.
    async fn load_chain_substituted(
        documents: &[(&str, &str)],
        env: &[(&str, &str)],
        strictness: Strictness,
    ) -> Result<DevContainerConfig> {
        let dir = TempDir::new().unwrap();
        let config_dir = dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        for (name, text) in documents {
            std::fs::write(config_dir.join(name), text).unwrap();
        }
        let path = config_dir.join(documents.last().unwrap().0);
        let config = ConfigLoader::load_with_extends(&path, strictness).await?;
        let mut context = SubstitutionContext::new(dir.path()).unwrap();
        for (name, value) in env {
            context
                .local_env
                .insert((*name).to_string(), (*value).to_string());
        }
        let (substituted, _) = config.apply_variable_substitution(&context);
        ConfigLoader::validate_substituted(&substituted, &path, strictness)?;
        Ok(substituted)
    }

    /// A template `userEnvProbe` is set aside until it is substituted (#939); across
    /// an `extends` chain the later document still wins, whichever side holds the
    /// template.
    #[tokio::test]
    async fn a_template_user_env_probe_survives_extends_merging() {
        for strictness in [Strictness::Reference, Strictness::Strict] {
            for (base, overlay, expected) in [
                (
                    r#""userEnvProbe": "none""#,
                    r#""userEnvProbe": "${localEnv:UP}""#,
                    ContainerProbeMode::LoginShell,
                ),
                (
                    r#""userEnvProbe": "${localEnv:UP}""#,
                    r#""userEnvProbe": "none""#,
                    ContainerProbeMode::None,
                ),
            ] {
                let config = load_chain_substituted(
                    &[
                        ("base.json", &format!(r#"{{"image": "a", {base}}}"#)),
                        (
                            "devcontainer.json",
                            &format!(r#"{{"extends": "./base.json", {overlay}}}"#),
                        ),
                    ],
                    &[("UP", "loginShell")],
                    strictness,
                )
                .await
                .unwrap();
                assert_eq!(config.user_env_probe, Some(expected), "{base} <- {overlay}");
                assert!(!config.extra.contains_key("userEnvProbe"));
            }
        }
    }

    /// The top-level properties a document can set aside, each with a value that types
    /// and one that does not (#916). Every modelled property a document can author is
    /// listed; `set_aside_values_cover_every_modelled_property` keeps it complete.
    fn set_aside_samples() -> Vec<(&'static str, serde_json::Value, serde_json::Value)> {
        use serde_json::json;
        vec![
            ("name", json!("a"), json!(5)),
            ("image", json!("alpine:3.20"), json!(5)),
            ("dockerFile", json!("Dockerfile"), json!(5)),
            ("service", json!("app"), json!(5)),
            ("runServices", json!(["app"]), json!("app")),
            (
                "features",
                json!({"ghcr.io/devcontainers/features/git:1": {}}),
                json!("git"),
            ),
            ("overrideFeatureInstallOrder", json!(["a"]), json!("a")),
            ("customizations", json!({"vscode": {}}), json!("vscode")),
            ("workspaceFolder", json!("/w"), json!(5)),
            (
                "workspaceMount",
                json!("type=bind,source=/a,target=/w"),
                json!(5),
            ),
            (
                "mounts",
                json!(["type=volume,source=a,target=/a"]),
                json!("type=volume,source=b,target=/b"),
            ),
            ("containerEnv", json!({"A": "1"}), json!({"B": 5})),
            ("remoteEnv", json!({"A": "1"}), json!({"B": 5})),
            ("containerUser", json!("a"), json!(5)),
            ("remoteUser", json!("a"), json!(5)),
            ("updateRemoteUserUID", json!(true), json!("yes")),
            ("userEnvProbe", json!("none"), json!(5)),
            ("forwardPorts", json!([8080]), json!("3000")),
            ("appPort", json!(8080), json!({"a": 1})),
            (
                "portsAttributes",
                json!({"3000": {"label": "a"}}),
                json!({"3000": {"label": 5}}),
            ),
            (
                "otherPortsAttributes",
                json!({"label": "a"}),
                json!({"label": 5}),
            ),
            ("runArgs", json!(["--x"]), json!("--y")),
            ("shutdownAction", json!("none"), json!(5)),
            ("overrideCommand", json!(true), json!("yes")),
            ("waitFor", json!("postCreateCommand"), json!(5)),
            ("hostRequirements", json!({"cpus": 2}), json!("big")),
            ("privileged", json!(true), json!("yes")),
            ("init", json!(true), json!("yes")),
            ("capAdd", json!(["SYS_PTRACE"]), json!("SYS_PTRACE")),
            (
                "securityOpt",
                json!(["seccomp=unconfined"]),
                json!("seccomp=unconfined"),
            ),
            (
                "secrets",
                json!({"A": {"description": "a"}}),
                json!({"A": 5}),
            ),
        ]
    }

    /// Load `base <- overlay` through `extends` in default mode and return the merged
    /// document as `read-configuration` serializes it.
    async fn merged_across_extends(
        base: &serde_json::Value,
        overlay: &serde_json::Value,
        strictness: Strictness,
    ) -> Result<serde_json::Value> {
        let mut overlay = overlay.as_object().cloned().unwrap_or_default();
        overlay.insert("extends".to_string(), serde_json::json!("./base.json"));
        let config = load_chain_substituted(
            &[
                ("base.json", &base.to_string()),
                (
                    "devcontainer.json",
                    &serde_json::Value::Object(overlay).to_string(),
                ),
            ],
            &[],
            strictness,
        )
        .await?;
        Ok(serde_json::to_value(&config).unwrap())
    }

    /// The sample list names every modelled property whose value can fail to type:
    /// every schema property that does not land in the passthrough, except those
    /// typed as any JSON (`build`, `dockerComposeFile`, the lifecycle commands).
    #[test]
    fn set_aside_samples_cover_every_modelled_property() {
        use serde_json::json;
        let sampled: HashSet<&str> = set_aside_samples().iter().map(|(key, ..)| *key).collect();
        let types = |key: &str, value: serde_json::Value| {
            serde_json::from_value::<DevContainerConfig>(json!({ key: value }))
        };
        for key in SCHEMA_TOP_LEVEL_PROPERTIES {
            let unmodelled = matches!(
                types(key, json!("probe")),
                Ok(config) if config.extra.contains_key(*key)
            );
            let any_json = [json!("s"), json!(5), json!({"a": [1]}), json!([true])]
                .into_iter()
                .all(|value| matches!(types(key, value), Ok(config) if config.extra.is_empty()));
            if unmodelled || any_json {
                assert!(!sampled.contains(key), "`{key}` cannot be set aside");
            } else {
                assert!(sampled.contains(key), "no set-aside sample for `{key}`");
            }
        }
        for (key, typed, untyped) in set_aside_samples() {
            assert!(SCHEMA_TOP_LEVEL_PROPERTIES.contains(&key), "`{key}`");
            assert!(
                matches!(types(key, typed.clone()), Ok(config) if config.extra.is_empty()),
                "`{key}`: {typed} does not type"
            );
            assert!(
                types(key, untyped.clone()).is_err(),
                "`{key}`: {untyped} types"
            );
        }
    }

    /// A property the overlay sets aside (#916) shadows the base's value for it, typed
    /// or set aside, as a typed overlay value does: the later document wins. In strict
    /// mode a value that does not type is refused instead.
    #[tokio::test]
    async fn an_overlay_set_aside_property_wins_across_extends() {
        for (key, typed, untyped) in set_aside_samples() {
            let document = |value: &serde_json::Value| {
                let mut doc = serde_json::Map::new();
                if key != "image" {
                    doc.insert("image".to_string(), serde_json::json!("alpine:3.20"));
                }
                doc.insert(key.to_string(), value.clone());
                serde_json::Value::Object(doc)
            };
            // Overlay set aside, base typed or set aside: the overlay's value, as written.
            for base in [&typed, &untyped] {
                let merged = merged_across_extends(
                    &document(base),
                    &document(&untyped),
                    Strictness::Reference,
                )
                .await
                .unwrap();
                assert_eq!(merged[key], untyped, "`{key}`: {base} <- {untyped}");
            }
            // Overlay typed, base set aside: the overlay's typed value, and nothing of
            // the base's.
            let merged = merged_across_extends(
                &document(&untyped),
                &document(&typed),
                Strictness::Reference,
            )
            .await
            .unwrap();
            let alone: DevContainerConfig = serde_json::from_value(document(&typed)).unwrap();
            assert_eq!(
                merged[key],
                serde_json::to_value(&alone).unwrap()[key],
                "`{key}`: {untyped} <- {typed}"
            );
            // Strict mode refuses the value that does not type, whichever side holds it.
            // (Both documents setting a property aside is covered below.)
            for (base, overlay) in [(&typed, &untyped), (&untyped, &typed)] {
                assert!(
                    merged_across_extends(&document(base), &document(overlay), Strictness::Strict)
                        .await
                        .is_err(),
                    "`{key}`: strict mode accepted {base} <- {overlay}"
                );
            }
        }
    }

    /// `merge_image_metadata` over `[image entry, configuration entry]`, as a document.
    fn merged_image_metadata(entries: &[serde_json::Value]) -> serde_json::Value {
        let typed: Vec<DevContainerConfig> = entries
            .iter()
            .map(|entry| type_metadata_entry(entry.clone()).unwrap())
            .collect();
        serde_json::to_value(ConfigMerger::merge_image_metadata(&typed)).unwrap()
    }

    /// A configuration's truthy set-aside value for a last-truthy-wins property beats
    /// an image entry's typed one, as the reference's `reversed.find(entry => entry.X)`
    /// picks the configuration's entry, the last (#1116); a falsy one is skipped.
    #[test]
    fn a_set_aside_scalar_wins_the_image_metadata_merge_when_truthy() {
        use serde_json::json;
        for (key, typed) in [
            ("remoteUser", json!("vscode")),
            ("containerUser", json!("vscode")),
            ("shutdownAction", json!("none")),
            ("waitFor", json!("postCreateCommand")),
            ("userEnvProbe", json!("loginShell")),
            ("otherPortsAttributes", json!({"onAutoForward": "silent"})),
        ] {
            for set_aside in [json!(7), json!(true), json!(["a"])] {
                let merged =
                    merged_image_metadata(&[json!({ key: typed }), json!({ key: set_aside })]);
                assert_eq!(merged[key], set_aside, "`{key}`: {typed} <- {set_aside}");
            }
            for falsy in [json!(0), json!(false)] {
                let merged = merged_image_metadata(&[json!({ key: typed }), json!({ key: falsy })]);
                assert_eq!(merged[key], typed, "`{key}`: {typed} <- {falsy}");
                let alone = merged_image_metadata(&[json!({}), json!({ key: falsy })]);
                assert!(alone.get(key).is_none(), "`{key}`: {falsy} alone");
            }
            // The other direction is unchanged: a later typed value wins.
            let merged = merged_image_metadata(&[json!({ key: 7 }), json!({ key: typed })]);
            assert_eq!(merged[key], typed, "`{key}`: 7 <- {typed}");
        }
    }

    /// A TYPED falsy value for a last-truthy-wins property is skipped as the reference's
    /// `reversed.find(entry => entry.X)` skips it, so an earlier entry's truthy value
    /// wins: `"containerUser": ""` beside an image's `"vscode"` is `"vscode"`
    /// (`src/spec-node/imageMetadata.ts:185-195`, 0.93.0). `null` is falsy too. An empty
    /// object is truthy in JavaScript, so a typed `"otherPortsAttributes": {}` still wins.
    #[test]
    fn a_typed_falsy_value_is_skipped_by_the_image_metadata_merge() {
        use serde_json::json;
        for (key, typed) in [
            ("remoteUser", json!("vscode")),
            ("containerUser", json!("vscode")),
            ("shutdownAction", json!("none")),
            ("waitFor", json!("postCreateCommand")),
            ("userEnvProbe", json!("loginShell")),
            ("otherPortsAttributes", json!({"onAutoForward": "silent"})),
        ] {
            let mut falsy = vec![json!(null)];
            if typed.is_string() {
                falsy.push(json!(""));
            }
            for value in falsy {
                let merged = merged_image_metadata(&[json!({ key: typed }), json!({ key: value })]);
                assert_eq!(merged[key], typed, "`{key}`: {typed} <- {value}");
                // A Feature's entry between the image's and the configuration's.
                let merged = merged_image_metadata(&[
                    json!({}),
                    json!({ key: typed }),
                    json!({ key: value }),
                ]);
                assert_eq!(merged[key], typed, "`{key}`: feature {typed} <- {value}");
                let alone = merged_image_metadata(&[json!({}), json!({ key: value })]);
                assert!(alone.get(key).is_none(), "`{key}`: {value} alone: {alone}");
                let only = merged_image_metadata(&[json!({ key: value })]);
                assert!(only.get(key).is_none(), "`{key}`: {value} only: {only}");
            }
        }
        // `{}` is truthy: the configuration's empty object wins over the image's.
        let merged = merged_image_metadata(&[
            json!({"otherPortsAttributes": {"onAutoForward": "silent"}}),
            json!({"otherPortsAttributes": {}}),
        ]);
        assert_eq!(merged["otherPortsAttributes"], json!({}));
    }

    /// The effective users read the merge's result, so a typed `""` falls through to
    /// the image's user for `docker run -u`, the Compose `user:` and `docker exec -u`.
    #[test]
    fn a_typed_empty_user_leaves_the_image_user_effective() {
        use serde_json::json;
        let typed: Vec<DevContainerConfig> = [
            json!({"remoteUser": "vscode", "containerUser": "node"}),
            json!({"remoteUser": "", "containerUser": ""}),
        ]
        .into_iter()
        .map(|entry| type_metadata_entry(entry).unwrap())
        .collect();
        let merged = ConfigMerger::merge_image_metadata(&typed);
        assert_eq!(merged.effective_remote_user().as_deref(), Some("vscode"));
        assert_eq!(merged.effective_container_user().as_deref(), Some("node"));
        let alone = ConfigMerger::merge_image_metadata(&typed[1..]);
        assert_eq!(alone.effective_remote_user(), None);
        assert_eq!(alone.effective_container_user(), None);
    }

    /// The boolean rules are unchanged by a falsy value: `overrideCommand` /
    /// `updateRemoteUserUID` take the last BOOLEAN, so a typed `false` wins over an
    /// image's `true`; `init` / `privileged` are `some(...)`, so it does not.
    #[test]
    fn a_typed_false_merges_image_metadata_as_the_reference_reads_it() {
        use serde_json::json;
        for key in ["overrideCommand", "updateRemoteUserUID"] {
            let merged = merged_image_metadata(&[json!({ key: true }), json!({ key: false })]);
            assert_eq!(merged[key], json!(false), "`{key}`");
        }
        for key in ["init", "privileged"] {
            let merged = merged_image_metadata(&[json!({ key: true }), json!({ key: false })]);
            assert_eq!(merged[key], json!(true), "`{key}`");
        }
    }

    /// `init` / `privileged` are `some(entry => entry.X)`, so a set-aside value counts
    /// as its truthiness; `overrideCommand` / `updateRemoteUserUID` take the last
    /// BOOLEAN, so a set-aside value is never picked (#1116).
    #[test]
    fn set_aside_booleans_merge_image_metadata_as_the_reference_reads_them() {
        use serde_json::json;
        for key in ["init", "privileged"] {
            let merged = merged_image_metadata(&[json!({ key: false }), json!({ key: "yes" })]);
            assert_eq!(merged[key], json!(true), "`{key}`: false <- yes");
            let merged = merged_image_metadata(&[json!({ key: true }), json!({ key: 0 })]);
            assert_eq!(merged[key], json!(true), "`{key}`: true <- 0");
            let merged = merged_image_metadata(&[json!({ key: "yes" }), json!({ key: false })]);
            assert_eq!(merged[key], json!(true), "`{key}`: yes <- false");
            let merged = merged_image_metadata(&[json!({}), json!({ key: "" })]);
            assert_eq!(merged[key], json!(false), "`{key}`: \"\" alone");
        }
        for key in ["overrideCommand", "updateRemoteUserUID"] {
            let merged = merged_image_metadata(&[json!({ key: false }), json!({ key: "yes" })]);
            assert_eq!(merged[key], json!(false), "`{key}`: false <- yes");
            let merged = merged_image_metadata(&[json!({ key: "yes" }), json!({ key: true })]);
            assert_eq!(merged[key], json!(true), "`{key}`: yes <- true");
            let alone = merged_image_metadata(&[json!({}), json!({ key: "yes" })]);
            assert!(alone.get(key).is_none(), "`{key}`: yes alone");
        }
    }

    /// A property the reference combines across entries keeps the image entry's value
    /// beside the configuration's set-aside one, for the reporting layer to fold
    /// together (`merge_set_aside_array_properties`); a property it does not read off
    /// the entries is the configuration's own, whole (#1116).
    #[test]
    fn image_metadata_merge_keeps_combined_values_and_the_config_own_ones() {
        use serde_json::json;
        let merged = merged_image_metadata(&[
            json!({"capAdd": ["SYS_PTRACE"], "forwardPorts": [3000]}),
            json!({"capAdd": "NET_ADMIN", "forwardPorts": "4000"}),
        ]);
        assert_eq!(merged["capAdd"], json!(["SYS_PTRACE"]));
        assert_eq!(merged["forwardPorts"], json!([3000]));
        let merged = merged_image_metadata(&[
            json!({"workspaceFolder": "/image"}),
            json!({"workspaceFolder": 5}),
        ]);
        assert_eq!(merged["workspaceFolder"], json!(5));
    }

    /// When both documents set one property aside, the overlay's value replaces the
    /// base's whole: two values that did not type are not deep-merged either.
    #[tokio::test]
    async fn an_overlay_set_aside_object_replaces_a_base_set_aside_one() {
        use serde_json::json;
        let merged = merged_across_extends(
            &json!({"image": "a", "portsAttributes": {"3000": {"label": 5}},
                    "otherPortsAttributes": {"label": 5}}),
            &json!({"portsAttributes": {"4000": {"label": 6}},
                    "otherPortsAttributes": {"protocol": 6}}),
            Strictness::Reference,
        )
        .await
        .unwrap();
        assert_eq!(merged["portsAttributes"], json!({"4000": {"label": 6}}));
        assert_eq!(merged["otherPortsAttributes"], json!({"protocol": 6}));
        // An unmodelled property is passthrough data and still deep-merges.
        let merged = merged_across_extends(
            &json!({"image": "a", "x-tool": {"a": 1}}),
            &json!({"x-tool": {"b": 2}}),
            Strictness::Reference,
        )
        .await
        .unwrap();
        assert_eq!(merged["x-tool"], json!({"a": 1, "b": 2}));
    }

    /// Both substitution passes resolve an `onAutoForward` template to the action it
    /// names, and leave one that names none unresolved, as substituted.
    #[test]
    fn both_substitution_passes_resolve_an_on_auto_forward_template() {
        let temp_dir = TempDir::new().unwrap();
        let mut context = SubstitutionContext::new(temp_dir.path()).unwrap();
        let attributes: PortAttributes =
            serde_json::from_value(serde_json::json!({"onAutoForward": "${localEnv:OAF}"}))
                .unwrap();
        assert_eq!(
            attributes.on_auto_forward,
            Some(OnAutoForward::Unresolved("${localEnv:OAF}".to_string()))
        );
        let config = DevContainerConfig {
            ports_attributes: Some(HashMap::from([("3000".to_string(), attributes.clone())])),
            other_ports_attributes: Some(attributes),
            ..Default::default()
        };
        for (value, expected) in [
            ("ignore", OnAutoForward::Ignore),
            ("bogus", OnAutoForward::Unresolved("bogus".to_string())),
        ] {
            context
                .local_env
                .insert("OAF".to_string(), value.to_string());
            let mut report = SubstitutionReport::new();
            for substituted in [
                config.apply_variable_substitution(&context).0,
                config
                    .apply_variable_substitution_advanced(
                        &context,
                        &crate::variable::SubstitutionOptions::default(),
                        &mut report,
                    )
                    .unwrap(),
            ] {
                assert_eq!(
                    substituted.ports_attributes()["3000"].on_auto_forward,
                    Some(expected.clone())
                );
                assert_eq!(
                    substituted.other_ports_attributes.unwrap().on_auto_forward,
                    Some(expected.clone())
                );
            }
        }
        // A literal outside the enum types as unresolved, as a template that
        // substituted to it does; a value that is not a string is a typing error.
        let literal: PortAttributes =
            serde_json::from_value(serde_json::json!({"onAutoForward": "bogus"})).unwrap();
        assert_eq!(
            literal.on_auto_forward,
            Some(OnAutoForward::Unresolved("bogus".to_string()))
        );
        let error =
            serde_json::from_value::<PortAttributes>(serde_json::json!({"onAutoForward": 5}))
                .unwrap_err();
        assert!(error.to_string().contains("invalid type"), "{error}");
    }

    /// A literal `onAutoForward` outside the enum leaves only that value unrecognized:
    /// the rest of `portsAttributes` and `otherPortsAttributes` stays typed, and the
    /// value is echoed as written. Default mode warns once; strict mode refuses it.
    #[tokio::test]
    async fn a_literal_on_auto_forward_outside_the_enum_keeps_the_typed_attributes() {
        let document = r#"{"image": "a", "forwardPorts": [3000],
            "portsAttributes": {"3000": {"label": "web", "onAutoForward": "bogus"},
                                "4000": {"label": "api"}},
            "otherPortsAttributes": {"label": "other", "onAutoForward": "bogus"}}"#;
        let config = load_chain_substituted(
            &[("devcontainer.json", document)],
            &[],
            Strictness::Reference,
        )
        .await
        .unwrap();
        assert!(config.extra.is_empty(), "{:?}", config.extra);
        let web = &config.ports_attributes()["3000"];
        assert_eq!(web.label.as_deref(), Some("web"));
        assert_eq!(
            web.on_auto_forward,
            Some(OnAutoForward::Unresolved("bogus".to_string()))
        );
        assert_eq!(
            config.ports_attributes()["4000"].label.as_deref(),
            Some("api")
        );
        let other = config.other_ports_attributes.as_ref().unwrap();
        assert_eq!(other.label.as_deref(), Some("other"));
        let echoed = serde_json::to_value(&config).unwrap();
        assert_eq!(
            echoed["portsAttributes"]["3000"],
            serde_json::json!({"label": "web", "onAutoForward": "bogus"})
        );
        assert_eq!(
            echoed["otherPortsAttributes"],
            serde_json::json!({"label": "other", "onAutoForward": "bogus"})
        );

        let error =
            load_chain_substituted(&[("devcontainer.json", document)], &[], Strictness::Strict)
                .await
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("`portsAttributes.3000.onAutoForward`: \"bogus\" is not one of"),
            "{error}"
        );

        // A value that is not a string is still a typing error: the object is set
        // aside by default and refused in strict mode.
        let number =
            r#"{"image": "a", "portsAttributes": {"3000": {"label": "web", "onAutoForward": 5}}}"#;
        let config =
            load_chain_substituted(&[("devcontainer.json", number)], &[], Strictness::Reference)
                .await
                .unwrap();
        assert!(config.ports_attributes.is_none());
        assert_eq!(
            config.extra["portsAttributes"],
            serde_json::json!({"3000": {"label": "web", "onAutoForward": 5}})
        );
        assert!(
            load_chain_substituted(&[("devcontainer.json", number)], &[], Strictness::Strict)
                .await
                .is_err()
        );
    }

    /// `onAutoForward` is a closed enum, but a template is valid or not only once it is
    /// substituted. Across an `extends` chain the later document wins, whichever side
    /// holds the template, in both modes.
    #[tokio::test]
    async fn a_template_on_auto_forward_survives_extends_merging() {
        for strictness in [Strictness::Reference, Strictness::Strict] {
            for (base, overlay, expected) in [
                ("notify", "${localEnv:OAF}", OnAutoForward::Silent),
                ("${localEnv:OAF}", "notify", OnAutoForward::Notify),
            ] {
                let document = |value: &str, extends: &str| {
                    format!(
                        r#"{{{extends}"forwardPorts": [3000],
                            "portsAttributes": {{"3000": {{"onAutoForward": "{value}"}}}},
                            "otherPortsAttributes": {{"onAutoForward": "{value}"}}}}"#
                    )
                };
                let config = load_chain_substituted(
                    &[
                        ("base.json", &document(base, r#""image": "a", "#)),
                        (
                            "devcontainer.json",
                            &document(overlay, r#""extends": "./base.json", "#),
                        ),
                    ],
                    &[("OAF", "silent")],
                    strictness,
                )
                .await
                .unwrap();
                assert_eq!(
                    config.ports_attributes()["3000"].on_auto_forward,
                    Some(expected.clone())
                );
                assert_eq!(
                    config
                        .other_ports_attributes
                        .as_ref()
                        .unwrap()
                        .on_auto_forward,
                    Some(expected)
                );
            }
        }
    }

    /// `hostRequirements` merges across an `extends` chain by taking the maximum of
    /// each resource. A templated value is compared by what it substitutes to, not
    /// counted as zero before it is known.
    #[tokio::test]
    async fn templated_host_requirements_are_compared_after_substitution() {
        let env = [
            ("MEM", "8gb"),
            ("SMALL", "1gb"),
            ("STO", "10gb"),
            ("GMEM", "4gb"),
        ];
        let chain = |base: &str, overlay: &str| {
            vec![
                (
                    "base.json".to_string(),
                    format!(r#"{{"image": "a", "hostRequirements": {base}}}"#),
                ),
                (
                    "devcontainer.json".to_string(),
                    format!(r#"{{"extends": "./base.json", "hostRequirements": {overlay}}}"#),
                ),
            ]
        };
        let gib = |n: u64| ResourceSpec::String((n * 1024 * 1024 * 1024).to_string());
        for strictness in [Strictness::Reference, Strictness::Strict] {
            for (documents, memory, storage, gpu) in [
                // The templated side is the larger one.
                (
                    chain(
                        r#"{"memory": "2gb", "cpus": 2, "gpu": {"memory": "1gb"}}"#,
                        r#"{"memory": "${localEnv:MEM}", "storage": "${localEnv:STO}",
                            "gpu": {"memory": "${localEnv:GMEM}"}}"#,
                    ),
                    gib(8),
                    Some(gib(10)),
                    serde_json::json!({"memory": (4u64 << 30).to_string()}),
                ),
                // The templated side is the smaller one, in either document.
                (
                    chain(
                        r#"{"memory": "${localEnv:SMALL}", "cpus": 2, "gpu": {"memory": "${localEnv:GMEM}"}}"#,
                        r#"{"memory": "2gb", "gpu": {"memory": "1gb"}}"#,
                    ),
                    gib(2),
                    None,
                    serde_json::json!({"memory": (4u64 << 30).to_string()}),
                ),
            ] {
                let documents: Vec<(&str, &str)> = documents
                    .iter()
                    .map(|(name, text)| (name.as_str(), text.as_str()))
                    .collect();
                let config = load_chain_substituted(&documents, &env, strictness)
                    .await
                    .unwrap();
                let requirements = config.host_requirements.as_ref().unwrap();
                assert_eq!(requirements.memory.as_ref(), Some(&memory));
                assert_eq!(requirements.storage, storage);
                assert_eq!(requirements.cpus, Some(ResourceSpec::Number(2.0)));
                assert_eq!(requirements.gpu.as_ref(), Some(&gpu));
            }
        }

        // A templated value the other document does not set survives verbatim, as a
        // literal one does.
        let config = load_chain_substituted(
            &[
                ("base.json", r#"{"image": "a", "hostRequirements": {"cpus": 2}}"#),
                (
                    "devcontainer.json",
                    r#"{"extends": "./base.json", "hostRequirements": {"memory": "${localEnv:MEM}"}}"#,
                ),
            ],
            &env,
            Strictness::Strict,
        )
        .await
        .unwrap();
        let requirements = config.host_requirements.unwrap();
        assert_eq!(requirements.memory, Some(gib(8)));
        assert_eq!(requirements.cpus, Some(ResourceSpec::Number(2.0)));

        // A templated count substitutes to a string, which the schema does not allow
        // (strict rejects it); by default it still counts as the number it spells.
        let config = load_chain_substituted(
            &[
                (
                    "base.json",
                    r#"{"image": "a", "hostRequirements": {"cpus": 2, "gpu": {"cores": 2}}}"#,
                ),
                (
                    "devcontainer.json",
                    r#"{"extends": "./base.json",
                        "hostRequirements": {"cpus": "${localEnv:N}", "gpu": {"cores": "${localEnv:N}"}}}"#,
                ),
            ],
            &[("N", "8")],
            Strictness::Reference,
        )
        .await
        .unwrap();
        let requirements = config.host_requirements.unwrap();
        assert_eq!(requirements.cpus, Some(ResourceSpec::Number(8.0)));
        assert_eq!(requirements.gpu.unwrap()["cores"], serde_json::json!(8.0));

        // A templated value is still judged by what it substitutes to: `8GB` is not
        // the schema's lowercase size, even when the other document's value is larger.
        let documents = [
            (
                "base.json",
                r#"{"image": "a", "hostRequirements": {"memory": "16gb"}}"#,
            ),
            (
                "devcontainer.json",
                r#"{"extends": "./base.json", "hostRequirements": {"memory": "${localEnv:UPPER}"}}"#,
            ),
        ];
        let upper = [("UPPER", "8GB")];
        let error = load_chain_substituted(&documents, &upper, Strictness::Strict)
            .await
            .expect_err("strict mode judges the substituted value");
        assert!(
            error
                .to_string()
                .contains("`hostRequirements.memory`: \"8GB\""),
            "{error}"
        );
        let config = load_chain_substituted(&documents, &upper, Strictness::Reference)
            .await
            .unwrap();
        assert_eq!(config.host_requirements.unwrap().memory, Some(gib(16)));
    }

    #[test]
    fn test_parse_image_metadata_label_object_and_array_forms() {
        // Per #300 — the `devcontainer.metadata` image LABEL may be a single
        // object OR an array of partial entries; both must parse equivalently.
        let object_form = r#"{ "containerEnv": {"R4_PREBUILT":"object"}, "remoteEnv": {"R4_PREBUILT_REMOTE":"remote"}, "init": true }"#;
        let array_form = r#"[{ "containerEnv": {"R4_PREBUILT":"object"}, "remoteEnv": {"R4_PREBUILT_REMOTE":"remote"}, "init": true }]"#;

        let from_object = parse_image_metadata_label(object_form).expect("object form parses");
        let from_array = parse_image_metadata_label(array_form).expect("array form parses");

        assert_eq!(from_object.len(), 1);
        assert_eq!(from_array.len(), 1);
        for entries in [&from_object, &from_array] {
            let entry = &entries[0];
            assert_eq!(
                entry.container_env().get("R4_PREBUILT"),
                Some(&"object".to_string())
            );
            assert_eq!(
                entry.remote_env().get("R4_PREBUILT_REMOTE"),
                Some(&Some("remote".to_string()))
            );
            assert_eq!(entry.init, Some(true));
        }
    }

    #[test]
    fn test_parse_image_metadata_label_rejects_malformed() {
        // A scalar (neither object nor array) is not a valid metadata payload.
        assert!(parse_image_metadata_label("\"just-a-string\"").is_err());
        // Broken JSON surfaces as an error, not a silent empty result.
        assert!(parse_image_metadata_label("{ not json").is_err());
    }

    #[test]
    fn test_substitution_covers_build_args() {
        // apply_variable_substitution must expand variables inside the `build`
        // object (notably build.args), which flow straight into `docker build`.
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let mut context = SubstitutionContext::new(workspace).unwrap();
        context
            .local_env
            .insert("USER".to_string(), "alice".to_string());

        let config = DevContainerConfig {
            build: Some(serde_json::json!({
                "dockerfile": "Dockerfile",
                "args": {
                    "FROM_LOCAL_ENV": "${localEnv:USER}",
                    "WS": "${localWorkspaceFolderBasename}",
                    "LITERAL": "plain"
                }
            })),
            ..Default::default()
        };
        let (substituted, _) = config.apply_variable_substitution(&context);
        let args = substituted
            .build
            .as_ref()
            .and_then(|b| b.get("args"))
            .unwrap();
        assert_eq!(
            args.get("FROM_LOCAL_ENV").and_then(|v| v.as_str()),
            Some("alice")
        );
        assert_eq!(args.get("LITERAL").and_then(|v| v.as_str()), Some("plain"));
        // No unresolved templates remain anywhere in the build object.
        assert!(!substituted.build.unwrap().to_string().contains("${"));
    }

    #[test]
    fn test_substitution_covers_customizations() {
        // #312: the reference CLI substitutes template strings inside
        // `customizations`; deacon must too (not leave them literal).
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let mut context = SubstitutionContext::new(workspace).unwrap();
        context
            .local_env
            .insert("USER".to_string(), "alice".to_string());
        context.container_workspace_folder = Some("/workspaces/proj".to_string());

        let config = DevContainerConfig {
            customizations: Some(serde_json::json!({
                "vscode": {
                    "settings": {
                        "terminal.integrated.cwd": "${localWorkspaceFolder}/src",
                        "some.user": "${localEnv:USER}",
                        "some.container": "${containerWorkspaceFolder}/x",
                        "literal": "plain"
                    }
                }
            })),
            ..Default::default()
        };

        // Basic pass.
        let (substituted, _) = config.clone().apply_variable_substitution(&context);
        let s = &substituted.customizations()["vscode"]["settings"];
        assert_eq!(s["some.user"].as_str(), Some("alice"));
        assert_eq!(s["some.container"].as_str(), Some("/workspaces/proj/x"));
        assert_eq!(s["literal"].as_str(), Some("plain"));
        assert!(
            !s["terminal.integrated.cwd"]
                .as_str()
                .unwrap()
                .contains("${localWorkspaceFolder}")
        );
        assert!(!substituted.customizations().to_string().contains("${"));

        // Advanced pass mirrors it.
        use crate::variable::{SubstitutionOptions, SubstitutionReport};
        let options = SubstitutionOptions::default();
        let mut report = SubstitutionReport::new();
        let advanced = config
            .apply_variable_substitution_advanced(&context, &options, &mut report)
            .unwrap();
        assert!(!advanced.customizations().to_string().contains("${"));
    }

    #[test]
    fn test_advanced_substitution_covers_image_and_compose() {
        // Parity: apply_variable_substitution_advanced (used by `deacon config`)
        // must substitute `image` and `docker_compose_file` like the basic path.
        use crate::variable::{SubstitutionOptions, SubstitutionReport};
        let temp_dir = TempDir::new().unwrap();
        let mut context = SubstitutionContext::new(temp_dir.path()).unwrap();
        context
            .local_env
            .insert("TAG".to_string(), "v9".to_string());

        let config = DevContainerConfig {
            image: Some("ghcr.io/example:${localEnv:TAG}".to_string()),
            docker_compose_file: Some(serde_json::Value::String(
                "${localWorkspaceFolder}/compose.yml".to_string(),
            )),
            ..Default::default()
        };
        let options = SubstitutionOptions::default();
        let mut report = SubstitutionReport::new();
        let substituted = config
            .apply_variable_substitution_advanced(&context, &options, &mut report)
            .unwrap();
        assert_eq!(
            substituted.image.as_deref(),
            Some("ghcr.io/example:v9"),
            "advanced path must substitute image"
        );
        let compose = substituted
            .docker_compose_file
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap();
        assert!(compose.ends_with("/compose.yml") && !compose.contains("${"));
    }

    #[test]
    fn test_container_workspace_folder_seeded_from_explicit_workspace_folder() {
        // When the config sets an explicit (literal) workspaceFolder,
        // `${containerWorkspaceFolder}` must resolve to it (matches the
        // reference CLI) rather than leaking the literal template.
        use crate::config::ConfigLoader;
        let temp_dir = TempDir::new().unwrap();
        let dc_dir = temp_dir.path().join(".devcontainer");
        std::fs::create_dir_all(&dc_dir).unwrap();
        let config_path = dc_dir.join("devcontainer.json");
        std::fs::write(
            &config_path,
            r#"{
                "image": "debian:bookworm-slim",
                "workspaceFolder": "/srv/app",
                "containerEnv": { "APP_DIR": "${containerWorkspaceFolder}" }
            }"#,
        )
        .unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let (config, _report) = rt
            .block_on(ConfigLoader::load_with_overrides_and_substitution(
                &config_path,
                &[],
                None,
                temp_dir.path(),
                true,
                Strictness::Strict,
            ))
            .unwrap();
        assert_eq!(
            config.container_env().get("APP_DIR").map(String::as_str),
            Some("/srv/app")
        );
    }

    #[test]
    fn test_substitution_covers_name_remote_env_users() {
        // Per #107 — apply_variable_substitution must expand variables in
        // name, remoteEnv values, containerUser, remoteUser. Previously only
        // workspace_folder/mount/run_args/container_env/lifecycle were
        // covered, leaving these fields with literal `${...}` in
        // read-configuration output.
        let temp_dir = TempDir::new().unwrap();
        let workspace = temp_dir.path();
        let basename = workspace.file_name().unwrap().to_string_lossy().to_string();
        let mut context = SubstitutionContext::new(workspace).unwrap();
        context
            .local_env
            .insert("MY_VAR".to_string(), "hello".to_string());

        let mut config = DevContainerConfig {
            name: Some("rc-${localWorkspaceFolderBasename}".to_string()),
            container_user: Some("${localEnv:MY_VAR}".to_string()),
            remote_user: Some("${localEnv:MY_VAR:fallback}".to_string()),
            ..Default::default()
        };
        config.remote_env.get_or_insert_default().insert(
            "FROM_LOCAL".to_string(),
            Some("${localEnv:MY_VAR:default}".to_string()),
        );
        config.remote_env.get_or_insert_default().insert(
            "WS".to_string(),
            Some("${localWorkspaceFolderBasename}".to_string()),
        );
        // Literal unset → resolve via default branch
        config.remote_env.get_or_insert_default().insert(
            "UNSET".to_string(),
            Some("${localEnv:NOT_SET:fallback}".to_string()),
        );

        let (substituted, _) = config.apply_variable_substitution(&context);
        assert_eq!(
            substituted.name.as_deref(),
            Some(format!("rc-{basename}").as_str())
        );
        assert_eq!(substituted.container_user.as_deref(), Some("hello"));
        assert_eq!(substituted.remote_user.as_deref(), Some("hello"));
        assert_eq!(
            substituted
                .remote_env()
                .get("FROM_LOCAL")
                .unwrap()
                .as_deref(),
            Some("hello")
        );
        assert_eq!(
            substituted.remote_env().get("WS").unwrap().as_deref(),
            Some(basename.as_str())
        );
        assert_eq!(
            substituted.remote_env().get("UNSET").unwrap().as_deref(),
            Some("fallback")
        );
    }

    /// #394: `containerEnv`/`remoteEnv` keep the order the author wrote them in
    /// through the two passes that REBUILD the maps — variable substitution and
    /// the merge. Both were `HashMap`, so anything serializing them downstream
    /// (the `devcontainer.metadata` label, `read-configuration`, the compose
    /// override) emitted an order that changed run to run.
    #[test]
    fn test_env_maps_keep_authored_order_through_substitution_and_merge() {
        let temp_dir = TempDir::new().unwrap();
        let context = SubstitutionContext::new(temp_dir.path()).unwrap();

        // Neither alphabetical nor reverse-alphabetical, so a sort is visible too.
        let mut config: DevContainerConfig = serde_json::from_str(
            r#"{
                "containerEnv": { "ZULU": "1", "ALPHA": "2", "MIKE": "3", "BRAVO": "4" },
                "remoteEnv": { "R_ZULU": "z", "R_ALPHA": "a", "R_MIKE": "m" }
            }"#,
        )
        .unwrap();
        assert_eq!(
            config.container_env().keys().collect::<Vec<_>>(),
            ["ZULU", "ALPHA", "MIKE", "BRAVO"],
            "parsing must keep the authored order"
        );

        config = config.apply_variable_substitution(&context).0;
        assert_eq!(
            config.container_env().keys().collect::<Vec<_>>(),
            ["ZULU", "ALPHA", "MIKE", "BRAVO"],
            "substitution rebuilds the map and must keep the authored order"
        );
        assert_eq!(
            config.remote_env().keys().collect::<Vec<_>>(),
            ["R_ZULU", "R_ALPHA", "R_MIKE"]
        );

        // Merge: the base's order first, then the overlay's new keys in their own
        // authored order (an overlay value overwrites in place, as `IndexMap`
        // `extend` does).
        let overlay: DevContainerConfig =
            serde_json::from_str(r#"{ "containerEnv": { "MIKE": "overridden", "YANKEE": "5" } }"#)
                .unwrap();
        let merged = ConfigMerger::merge_two_configs(&config, &overlay);
        assert_eq!(
            merged.container_env().keys().collect::<Vec<_>>(),
            ["ZULU", "ALPHA", "MIKE", "BRAVO", "YANKEE"]
        );
        assert_eq!(
            merged.container_env().get("MIKE").map(String::as_str),
            Some("overridden")
        );
    }

    #[test]
    fn test_port_spec_number() {
        let port = PortSpec::Number(3000);
        assert_eq!(port.primary_port(), Some(3000));
        assert_eq!(port.as_string(), "3000");
    }

    #[test]
    fn test_port_spec_string_number() {
        let port = PortSpec::String("3000".to_string());
        assert_eq!(port.primary_port(), Some(3000));
        assert_eq!(port.as_string(), "3000");
    }

    #[test]
    fn test_port_spec_string_mapping() {
        let port = PortSpec::String("3000:8080".to_string());
        assert_eq!(port.primary_port(), Some(3000));
        assert_eq!(port.as_string(), "3000:8080");
    }

    #[test]
    fn test_port_spec_string_invalid() {
        let port = PortSpec::String("invalid".to_string());
        assert_eq!(port.primary_port(), None);
        assert_eq!(port.as_string(), "invalid");
    }

    #[test]
    fn test_port_spec_deserialization() -> anyhow::Result<()> {
        // Test deserializing a number
        let json_number = "3000";
        let port: PortSpec = serde_json::from_str(json_number)?;
        assert_eq!(port, PortSpec::Number(3000));

        // Test deserializing a string
        let json_string = r#""3000:8080""#;
        let port: PortSpec = serde_json::from_str(json_string)?;
        assert_eq!(port, PortSpec::String("3000:8080".to_string()));

        Ok(())
    }

    #[test]
    fn test_on_auto_forward_deserialization() -> anyhow::Result<()> {
        let test_cases = [
            ("\"silent\"", OnAutoForward::Silent),
            ("\"notify\"", OnAutoForward::Notify),
            ("\"openBrowser\"", OnAutoForward::OpenBrowser),
            ("\"openPreview\"", OnAutoForward::OpenPreview),
            ("\"ignore\"", OnAutoForward::Ignore),
        ];

        for (json, expected) in test_cases {
            let parsed: OnAutoForward = serde_json::from_str(json)?;
            assert_eq!(parsed, expected);
        }

        Ok(())
    }

    #[test]
    fn test_port_attributes_deserialization() -> anyhow::Result<()> {
        let json = r#"{
            "label": "Web Server",
            "onAutoForward": "openBrowser",
            "openPreview": true,
            "requireLocalPort": false,
            "description": "Main application port"
        }"#;

        let attrs: PortAttributes = serde_json::from_str(json)?;
        assert_eq!(attrs.label, Some("Web Server".to_string()));
        assert_eq!(attrs.on_auto_forward, Some(OnAutoForward::OpenBrowser));
        assert_eq!(attrs.open_preview, Some(true));
        assert_eq!(attrs.require_local_port, Some(false));
        assert_eq!(attrs.description, Some("Main application port".to_string()));

        Ok(())
    }

    #[test]
    fn test_port_attributes_partial() -> anyhow::Result<()> {
        let json = r#"{
            "label": "API Server"
        }"#;

        let attrs: PortAttributes = serde_json::from_str(json)?;
        assert_eq!(attrs.label, Some("API Server".to_string()));
        assert_eq!(attrs.on_auto_forward, None);
        assert_eq!(attrs.open_preview, None);
        assert_eq!(attrs.require_local_port, None);
        assert_eq!(attrs.description, None);

        Ok(())
    }

    #[test]
    fn test_app_port_deserialize_single_and_array() {
        // Single number
        let single_num: AppPort = serde_json::from_str("3000").unwrap();
        assert_eq!(single_num, AppPort::Single(PortSpec::Number(3000)));
        assert_eq!(single_num.specs(), &[PortSpec::Number(3000)]);

        // Single string mapping
        let single_str: AppPort = serde_json::from_str("\"8080:80\"").unwrap();
        assert_eq!(
            single_str,
            AppPort::Single(PortSpec::String("8080:80".to_string()))
        );

        // Array of mixed numbers and strings
        let multi: AppPort = serde_json::from_str(r#"[3000, "8080:80"]"#).unwrap();
        assert_eq!(
            multi,
            AppPort::Multiple(vec![
                PortSpec::Number(3000),
                PortSpec::String("8080:80".to_string()),
            ])
        );
        assert_eq!(
            multi.specs(),
            &[
                PortSpec::Number(3000),
                PortSpec::String("8080:80".to_string())
            ]
        );

        // Serialization round-trips the original shape (scalar stays scalar,
        // array stays array).
        assert_eq!(serde_json::to_string(&single_num).unwrap(), "3000");
        assert_eq!(
            serde_json::to_string(&multi).unwrap(),
            r#"[3000,"8080:80"]"#
        );
    }

    #[tokio::test]
    async fn test_config_with_app_port_array() -> anyhow::Result<()> {
        let config_content = r#"{
            "image": "node:18",
            "appPort": [3000, "8080:80"]
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;

        assert_eq!(
            config.app_port,
            Some(AppPort::Multiple(vec![
                PortSpec::Number(3000),
                PortSpec::String("8080:80".to_string()),
            ]))
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_config_with_ports_and_attributes() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test Container",
            "image": "node:18",
            "forwardPorts": [3000, "8080:8080"],
            "appPort": 3000,
            "portsAttributes": {
                "3000": {
                    "label": "Web Server",
                    "onAutoForward": "openBrowser",
                    "description": "Main web application"
                },
                "8080": {
                    "label": "API Server",
                    "onAutoForward": "notify"
                }
            },
            "otherPortsAttributes": {
                "label": "Other Service",
                "onAutoForward": "silent"
            }
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;

        assert_eq!(config.name, Some("Test Container".to_string()));
        assert_eq!(config.forward_ports().len(), 2);
        assert_eq!(
            config.app_port,
            Some(AppPort::Single(PortSpec::Number(3000)))
        );

        // Check port attributes
        assert_eq!(config.ports_attributes().len(), 2);

        let port_3000_attrs = config.ports_attributes().get("3000").unwrap();
        assert_eq!(port_3000_attrs.label, Some("Web Server".to_string()));
        assert_eq!(
            port_3000_attrs.on_auto_forward,
            Some(OnAutoForward::OpenBrowser)
        );
        assert_eq!(
            port_3000_attrs.description,
            Some("Main web application".to_string())
        );

        let port_8080_attrs = config.ports_attributes().get("8080").unwrap();
        assert_eq!(port_8080_attrs.label, Some("API Server".to_string()));
        assert_eq!(port_8080_attrs.on_auto_forward, Some(OnAutoForward::Notify));

        // Check other ports attributes
        let other_attrs = config.other_ports_attributes.as_ref().unwrap();
        assert_eq!(other_attrs.label, Some("Other Service".to_string()));
        assert_eq!(other_attrs.on_auto_forward, Some(OnAutoForward::Silent));

        Ok(())
    }

    /// Spec parity: `onAutoForward` accepts all six containers.dev values,
    /// including `openBrowserOnce` (which previously failed to deserialize).
    #[test]
    fn test_on_auto_forward_accepts_all_spec_values() {
        let cases = [
            ("silent", OnAutoForward::Silent),
            ("notify", OnAutoForward::Notify),
            ("openBrowser", OnAutoForward::OpenBrowser),
            ("openBrowserOnce", OnAutoForward::OpenBrowserOnce),
            ("openPreview", OnAutoForward::OpenPreview),
            ("ignore", OnAutoForward::Ignore),
        ];
        for (value, expected) in cases {
            let json = format!(r#"{{ "onAutoForward": "{value}" }}"#);
            let attrs: PortAttributes = serde_json::from_str(&json)
                .unwrap_or_else(|e| panic!("onAutoForward {value:?} must parse: {e}"));
            assert_eq!(attrs.on_auto_forward, Some(expected), "value {value:?}");
            // Round-trips back to the same camelCase token.
            let round = serde_json::to_value(&attrs).unwrap();
            assert_eq!(round["onAutoForward"], value);
        }
    }

    #[tokio::test]
    async fn test_port_validation_valid_references() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test Container",
            "image": "node:18",
            "forwardPorts": [3000, 8080],
            "appPort": 9000,
            "portsAttributes": {
                "3000": { "label": "Web" },
                "8080": { "label": "API" },
                "9000": { "label": "App" }
            }
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        // This should not fail validation
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;
        assert_eq!(config.ports_attributes().len(), 3);

        Ok(())
    }

    #[tokio::test]
    async fn test_port_validation_with_string_ports() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test Container",
            "image": "node:18",
            "forwardPorts": ["3000:3000", "8080"],
            "portsAttributes": {
                "3000:3000": { "label": "Web" },
                "8080": { "label": "API" }
            }
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        // `"8080"` is not a schema-valid `forwardPorts` string (#1019), so this loads
        // in default mode; strict mode rejects it.
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Reference).await?;
        assert_eq!(config.ports_attributes().len(), 2);
        assert!(
            ConfigLoader::load_from_path(&config_path, Strictness::Strict)
                .await
                .is_err()
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_port_validation_missing_references() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test Container",
            "image": "node:18",
            "forwardPorts": [3000],
            "portsAttributes": {
                "3000": { "label": "Web" },
                "8080": { "label": "Missing Port" }
            }
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        // This should load but log warnings about missing port 8080
        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;
        assert_eq!(config.ports_attributes().len(), 2);

        Ok(())
    }

    #[test]
    fn test_config_default_includes_new_fields() {
        let config = DevContainerConfig::default();
        assert_eq!(config.ports_attributes().len(), 0);
        assert_eq!(config.other_ports_attributes, None);
        assert_eq!(config.forward_ports().len(), 0);
        assert_eq!(config.app_port, None);
        assert_eq!(config.container_user, None);
        assert_eq!(config.remote_user, None);
        assert_eq!(config.update_remote_user_uid, None);
    }

    #[tokio::test]
    async fn test_config_with_user_mapping_fields() -> anyhow::Result<()> {
        let config_content = r#"{
            "name": "Test Container with User Mapping",
            "image": "ubuntu:20.04",
            "containerUser": "1000",
            "remoteUser": "vscode",
            "updateRemoteUserUID": true
        }"#;

        let (_temp_dir, config_path) = write_devcontainer_json(config_content);

        let config = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await?;

        assert_eq!(
            config.name,
            Some("Test Container with User Mapping".to_string())
        );
        assert_eq!(config.image, Some("ubuntu:20.04".to_string()));
        assert_eq!(config.container_user, Some("1000".to_string()));
        assert_eq!(config.remote_user, Some("vscode".to_string()));
        assert_eq!(config.update_remote_user_uid, Some(true));

        Ok(())
    }

    #[test]
    fn test_config_user_mapping_merge() {
        let base_config = DevContainerConfig {
            name: Some("Base".to_string()),
            image: Some("ubuntu:20.04".to_string()),
            container_user: Some("root".to_string()),
            remote_user: Some("user".to_string()),
            update_remote_user_uid: Some(false),
            ..DevContainerConfig::default()
        };

        let overlay_config = DevContainerConfig {
            name: Some("Overlay".to_string()),
            remote_user: Some("vscode".to_string()),
            update_remote_user_uid: Some(true),
            ..DevContainerConfig::default()
        };

        let merged = ConfigMerger::merge_configs(&[base_config, overlay_config]);

        assert_eq!(merged.name, Some("Overlay".to_string()));
        assert_eq!(merged.image, Some("ubuntu:20.04".to_string()));
        assert_eq!(merged.container_user, Some("root".to_string())); // From base
        assert_eq!(merged.remote_user, Some("vscode".to_string())); // From overlay
        assert_eq!(merged.update_remote_user_uid, Some(true)); // From overlay
    }

    #[tokio::test]
    async fn test_load_root_is_array() -> anyhow::Result<()> {
        let (_temp_dir, config_path) = write_devcontainer_json("[]");

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert_eq!(
                    message,
                    format!(
                        "Dev container config ({}) must contain a JSON object literal.",
                        config_path.display()
                    )
                );
            }
            _ => panic!("Expected Config(Validation) error"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_root_is_null() -> anyhow::Result<()> {
        let (_temp_dir, config_path) = write_devcontainer_json("null");

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert_eq!(
                    message,
                    format!(
                        "Dev container config ({}) must contain a JSON object literal.",
                        config_path.display()
                    )
                );
            }
            _ => panic!("Expected Config(Validation) error"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_root_is_number() -> anyhow::Result<()> {
        let (_temp_dir, config_path) = write_devcontainer_json("123");

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert_eq!(
                    message,
                    format!(
                        "Dev container config ({}) must contain a JSON object literal.",
                        config_path.display()
                    )
                );
            }
            _ => panic!("Expected Config(Validation) error"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_root_is_string() -> anyhow::Result<()> {
        let (_temp_dir, config_path) = write_devcontainer_json(r#""hello""#);

        let result = ConfigLoader::load_from_path(&config_path, Strictness::Strict).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            DeaconError::Config(ConfigError::Validation { message }) => {
                assert_eq!(
                    message,
                    format!(
                        "Dev container config ({}) must contain a JSON object literal.",
                        config_path.display()
                    )
                );
            }
            _ => panic!("Expected Config(Validation) error"),
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Tests for merge_bool_or helper (T005–T012)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_bool_or_both_none() {
        assert_eq!(ConfigMerger::merge_bool_or(None, None), None);
    }

    #[test]
    fn test_merge_bool_or_true_false() {
        assert_eq!(
            ConfigMerger::merge_bool_or(Some(true), Some(false)),
            Some(true)
        );
    }

    #[test]
    fn test_merge_bool_or_false_true() {
        assert_eq!(
            ConfigMerger::merge_bool_or(Some(false), Some(true)),
            Some(true)
        );
    }

    #[test]
    fn test_merge_bool_or_true_none() {
        assert_eq!(ConfigMerger::merge_bool_or(Some(true), None), Some(true));
    }

    #[test]
    fn test_merge_bool_or_none_true() {
        assert_eq!(ConfigMerger::merge_bool_or(None, Some(true)), Some(true));
    }

    #[test]
    fn test_merge_bool_or_false_false() {
        assert_eq!(
            ConfigMerger::merge_bool_or(Some(false), Some(false)),
            Some(false)
        );
    }

    #[test]
    fn test_merge_bool_or_none_false() {
        assert_eq!(ConfigMerger::merge_bool_or(None, Some(false)), Some(false));
    }

    #[test]
    fn test_merge_bool_or_false_none() {
        assert_eq!(ConfigMerger::merge_bool_or(Some(false), None), Some(false));
    }

    #[test]
    fn test_merge_bool_or_true_true() {
        assert_eq!(
            ConfigMerger::merge_bool_or(Some(true), Some(true)),
            Some(true)
        );
    }

    // -------------------------------------------------------------------------
    // Integration tests for privileged OR semantics via merge_two_configs (T013–T014)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_privileged_or_semantics() {
        let base = DevContainerConfig {
            privileged: Some(true),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            privileged: Some(false),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        assert_eq!(merged.privileged, Some(true));
    }

    // -------------------------------------------------------------------------
    // Tests for mounts union (T015–T019)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_mounts_union_disjoint() {
        use serde_json::json;
        let a = json!({"source": "/a", "target": "/mnt/a", "type": "bind"});
        let b = json!({"source": "/b", "target": "/mnt/b", "type": "bind"});
        let c = json!({"source": "/c", "target": "/mnt/c", "type": "bind"});
        let d = json!({"source": "/d", "target": "/mnt/d", "type": "bind"});
        let base = vec![a.clone(), b.clone()];
        let overlay = vec![c.clone(), d.clone()];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(result, vec![a, b, c, d]);
    }

    #[test]
    fn test_merge_mounts_union_with_duplicates() {
        use serde_json::json;
        let a = json!({"source": "/a", "target": "/mnt/a", "type": "bind"});
        let b = json!({"source": "/b", "target": "/mnt/b", "type": "bind"});
        let c = json!({"source": "/c", "target": "/mnt/c", "type": "bind"});
        let base = vec![a.clone(), b.clone()];
        let overlay = vec![b.clone(), c.clone()];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(result, vec![a, b, c]);
    }

    #[test]
    fn test_merge_mounts_union_base_empty() {
        use serde_json::json;
        let a = json!({"source": "/a", "target": "/mnt/a", "type": "bind"});
        let result = ConfigMerger::union_arrays::<serde_json::Value>(&[], std::slice::from_ref(&a));
        assert_eq!(result, vec![a]);
    }

    #[test]
    fn test_merge_mounts_union_overlay_empty() {
        use serde_json::json;
        let a = json!({"source": "/a", "target": "/mnt/a", "type": "bind"});
        let result = ConfigMerger::union_arrays(std::slice::from_ref(&a), &[]);
        assert_eq!(result, vec![a]);
    }

    #[test]
    fn test_merge_mounts_union_both_empty() {
        let result = ConfigMerger::union_arrays::<serde_json::Value>(&[], &[]);
        assert!(result.is_empty());
    }

    #[test]
    fn test_merge_mounts_union_string_vs_object_form() {
        use serde_json::json;
        // String-form and object-form of the same mount are treated as distinct entries
        // per spec edge case — they serialize differently
        let string_form = json!("source=/src,target=/dst,type=bind");
        let object_form = json!({"source": "/src", "target": "/dst", "type": "bind"});
        let base = vec![string_form.clone()];
        let overlay = vec![object_form.clone()];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(result, vec![string_form, object_form]);
    }

    // -------------------------------------------------------------------------
    // Tests for forwardPorts union (T021–T023)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_forward_ports_union_disjoint() {
        let base = vec![PortSpec::Number(3000), PortSpec::Number(8080)];
        let overlay = vec![PortSpec::Number(5432), PortSpec::Number(6379)];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(
            result,
            vec![
                PortSpec::Number(3000),
                PortSpec::Number(8080),
                PortSpec::Number(5432),
                PortSpec::Number(6379),
            ]
        );
    }

    #[test]
    fn test_merge_forward_ports_union_with_duplicates() {
        let base = vec![PortSpec::Number(3000), PortSpec::Number(8080)];
        let overlay = vec![PortSpec::Number(8080), PortSpec::Number(5432)];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(
            result,
            vec![
                PortSpec::Number(3000),
                PortSpec::Number(8080),
                PortSpec::Number(5432),
            ]
        );
    }

    #[test]
    fn test_merge_forward_ports_union_mixed_types() {
        // Number(3000) and String("3000:3000") are distinct PortSpec variants
        let base = vec![PortSpec::Number(3000)];
        let overlay = vec![PortSpec::String("3000:3000".to_string())];
        let result = ConfigMerger::union_arrays(&base, &overlay);
        assert_eq!(
            result,
            vec![
                PortSpec::Number(3000),
                PortSpec::String("3000:3000".to_string()),
            ]
        );
    }

    #[test]
    fn test_merge_forward_ports_union_overlay_empty() {
        let base = vec![PortSpec::Number(3000)];
        let result = ConfigMerger::union_arrays(&base, &[]);
        assert_eq!(result, vec![PortSpec::Number(3000)]);
    }

    // -------------------------------------------------------------------------
    // Tests for upstream-aligned forwardPorts dedup with localhost normalization.
    // Mirrors `mergeForwardPorts` in devcontainers/cli (imageMetadata.ts):
    // Number(N) and String("localhost:N") share the dedup key `localhost:N` and
    // surface as Number(N) on output. All other strings remain distinct.
    // -------------------------------------------------------------------------

    #[test]
    fn test_union_forward_ports_dedupes_number_and_localhost_string() {
        // Number(3000) and "localhost:3000" must collapse to a single Number(3000).
        let base = vec![PortSpec::Number(3000)];
        let overlay = vec![PortSpec::String("localhost:3000".to_string())];
        let result = ConfigMerger::union_forward_ports(&base, &overlay);
        assert_eq!(result, vec![PortSpec::Number(3000)]);
    }

    #[test]
    fn test_union_forward_ports_canonicalizes_localhost_string_to_number() {
        // String("localhost:3000") with no Number(3000) elsewhere must still canonicalize.
        let base = vec![PortSpec::String("localhost:3000".to_string())];
        let result = ConfigMerger::union_forward_ports(&base, &[]);
        assert_eq!(result, vec![PortSpec::Number(3000)]);
    }

    #[test]
    fn test_union_forward_ports_keeps_distinct_string_variants() {
        // Per upstream, only `localhost:N` is normalized. Plain `"3000"` and `"3000:3000"`
        // are distinct from Number(3000).
        let base = vec![PortSpec::Number(3000)];
        let overlay = vec![
            PortSpec::String("3000".to_string()),
            PortSpec::String("3000:3000".to_string()),
        ];
        let result = ConfigMerger::union_forward_ports(&base, &overlay);
        assert_eq!(
            result,
            vec![
                PortSpec::Number(3000),
                PortSpec::String("3000".to_string()),
                PortSpec::String("3000:3000".to_string()),
            ]
        );
    }

    #[test]
    fn test_union_forward_ports_preserves_first_seen_order() {
        // First-seen wins for ordering: later duplicates are dropped, surviving entries keep
        // their original declaration position.
        let base = vec![
            PortSpec::Number(8080),
            PortSpec::String("localhost:3000".to_string()),
        ];
        let overlay = vec![
            PortSpec::Number(3000), // dup of localhost:3000 in base
            PortSpec::Number(5432), // new
            PortSpec::String("localhost:8080".to_string()), // dup of base 8080
        ];
        let result = ConfigMerger::union_forward_ports(&base, &overlay);
        assert_eq!(
            result,
            vec![
                PortSpec::Number(8080),
                PortSpec::Number(3000),
                PortSpec::Number(5432),
            ]
        );
    }

    #[test]
    fn test_union_forward_ports_passes_through_unrecognized_localhost() {
        // `localhost:abc` is not a valid port; it must remain as a String entry and dedupe on
        // exact string match.
        let base = vec![PortSpec::String("localhost:abc".to_string())];
        let overlay = vec![PortSpec::String("localhost:abc".to_string())];
        let result = ConfigMerger::union_forward_ports(&base, &overlay);
        assert_eq!(result, vec![PortSpec::String("localhost:abc".to_string())]);
    }

    /// End-to-end fold through `merge_configs`: a 3-layer chain must collapse all
    /// `Number(N)` / `String("localhost:N")` pairs to a single `Number(N)` regardless of
    /// which layer contributed each form.
    /// #411: a child bumping a Feature version its base pinned OVERRIDES it rather than
    /// adding a second entry. Two tags of one Feature are two map keys but one Feature,
    /// and installing both runs the same install script twice with the last one winning.
    #[test]
    fn test_merge_features_child_version_overrides_base() {
        let base = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/git:1.3.2": {"ppa": true},
                "ghcr.io/devcontainers/features/node:1.6.1": {}
            })),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/git:1.3.8": {}
            })),
            ..Default::default()
        };

        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        let features = merged.features().as_object().unwrap();

        let keys: Vec<&String> = features.keys().collect();
        assert_eq!(
            keys,
            vec![
                "ghcr.io/devcontainers/features/git:1.3.8",
                "ghcr.io/devcontainers/features/node:1.6.1"
            ],
            "the child's version replaces the base's IN PLACE — declaration order drives \
             install order, and the overlay changed which version to install, not where"
        );
        assert_eq!(
            features["ghcr.io/devcontainers/features/git:1.3.8"],
            serde_json::json!({"ppa": true}),
            "the base's configured options survive a bare version bump"
        );
    }

    /// #411: the child can still override an individual option while bumping the version.
    #[test]
    fn test_merge_features_child_overrides_option_while_bumping_version() {
        let base = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/git:1.3.2": {"ppa": true, "version": "latest"}
            })),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/git:1.3.8": {"ppa": false}
            })),
            ..Default::default()
        };

        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        let features = merged.features().as_object().unwrap();
        assert_eq!(
            features["ghcr.io/devcontainers/features/git:1.3.8"],
            serde_json::json!({"ppa": false, "version": "latest"})
        );
    }

    /// #411: a DIFFERENT Feature is still added, not confused with an override.
    #[test]
    fn test_merge_features_distinct_features_both_survive() {
        let base = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/git:1.3.2": {}
            })),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            features: Some(serde_json::json!({
                "ghcr.io/devcontainers/features/node:1.6.1": {}
            })),
            ..Default::default()
        };

        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        let features = merged.features().as_object().unwrap();
        assert_eq!(features.len(), 2);
    }

    /// #430: within ONE document two keys naming one Feature at two versions are two
    /// distinct Features and BOTH load. `feature-dependencies.md` §Definition: Feature
    /// Equality makes OCI equality depend on the manifest digest, and §Feature authorship
    /// states that "a single Feature may be installed more than once". deacon rejected
    /// this shape until #430; the reference CLI has always accepted it.
    #[test]
    fn test_features_same_feature_twice_in_one_document_is_accepted() {
        let cfg: DevContainerConfig = serde_json::from_str(
            r#"{"features": {
                "ghcr.io/devcontainers/features/git:1.3.2": {"version": "os-provided"},
                "ghcr.io/devcontainers/features/git:1.3.1": {}
            }}"#,
        )
        .expect("two tags of one Feature in one document are two Features");
        let features = cfg.features().as_object().expect("features is an object");
        assert_eq!(features.len(), 2, "both entries must survive: {features:?}");
        // Both keys survive with their own options, and in DOCUMENT order — the
        // install-order tie-break belongs to the resolver, not to the parse.
        let keys: Vec<&String> = features.keys().collect();
        assert_eq!(
            keys,
            vec![
                "ghcr.io/devcontainers/features/git:1.3.2",
                "ghcr.io/devcontainers/features/git:1.3.1"
            ]
        );
        assert_eq!(
            features["ghcr.io/devcontainers/features/git:1.3.2"],
            serde_json::json!({"version": "os-provided"})
        );
    }

    /// A local Feature path carries no tag and must not be canonicalized into a collision
    /// with an unrelated one.
    #[test]
    fn test_features_local_paths_are_not_treated_as_versions() {
        let cfg: DevContainerConfig =
            serde_json::from_str(r#"{"features": {"./features/a": {}, "./features/b": {}}}"#)
                .expect("distinct local Feature paths must load");
        assert_eq!(cfg.features().as_object().unwrap().len(), 2);
    }

    #[test]
    fn test_merge_configs_forward_ports_dedupes_through_full_chain() {
        let layer_a = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(3000)]),
            ..Default::default()
        };
        let layer_b = DevContainerConfig {
            forward_ports: Some(vec![
                PortSpec::String("localhost:3000".to_string()),
                PortSpec::Number(8080),
            ]),
            ..Default::default()
        };
        let layer_c = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::String("localhost:8080".to_string())]),
            ..Default::default()
        };

        let merged = ConfigMerger::merge_configs(&[layer_a, layer_b, layer_c]);

        assert_eq!(
            merged.forward_ports(),
            [PortSpec::Number(3000), PortSpec::Number(8080)]
        );
    }

    // -------------------------------------------------------------------------
    // ResourceSpec serialization: an integral numeric value must round-trip as a
    // JSON integer, matching the reference CLI (issue #308), not as `4.0`.
    // -------------------------------------------------------------------------

    #[test]
    fn test_resource_spec_integral_number_serializes_as_integer() {
        // Deserialize a bare JSON integer, then re-serialize: must stay `4`.
        let spec: ResourceSpec = serde_json::from_str("4").unwrap();
        assert_eq!(spec, ResourceSpec::Number(4.0));
        assert_eq!(serde_json::to_string(&spec).unwrap(), "4");

        // Fractional values keep their float shape.
        let frac: ResourceSpec = serde_json::from_str("2.5").unwrap();
        assert_eq!(serde_json::to_string(&frac).unwrap(), "2.5");

        // String specs (e.g. memory with units) are unaffected.
        let mem = ResourceSpec::String("4GB".to_string());
        assert_eq!(serde_json::to_string(&mem).unwrap(), "\"4GB\"");
    }

    #[test]
    fn test_host_requirements_cpus_serializes_as_integer() {
        let hr = HostRequirements {
            cpus: Some(ResourceSpec::Number(4.0)),
            memory: Some(ResourceSpec::String("8589934592".to_string())),
            storage: None,
            gpu: None,
        };
        let json = serde_json::to_value(&hr).unwrap();
        assert_eq!(json["cpus"], serde_json::json!(4));
        // Serialize the whole config fragment: the regression was `4.0` in the
        // JSON text, so assert on the rendered string, not just the Value.
        assert_eq!(serde_json::to_string(&hr.cpus).unwrap(), "4");
        assert!(!serde_json::to_string(&hr).unwrap().contains("4.0"));
    }

    // -------------------------------------------------------------------------
    // Tests for upstream-aligned hostRequirements merge semantics.
    // Mirrors `mergeHostRequirements` / `mergeGpuRequirements` in devcontainers/cli
    // (imageMetadata.ts): per-field max for cpus/memory/storage, OR-style for gpu.
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_host_requirements_picks_max_cpus() {
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(2.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(8.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged
            .host_requirements
            .expect("merged should retain hostRequirements");
        assert_eq!(hr.cpus, Some(ResourceSpec::Number(8.0)));
        assert!(hr.memory.is_none());
        assert!(hr.storage.is_none());
        assert!(hr.gpu.is_none());
    }

    #[test]
    fn test_merge_host_requirements_picks_max_cpus_regardless_of_order() {
        // Verify max is taken regardless of which side has the larger value.
        let small = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(2.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let large = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(8.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let a = ConfigMerger::merge_two_configs(&small, &large);
        let b = ConfigMerger::merge_two_configs(&large, &small);
        assert_eq!(
            a.host_requirements.unwrap().cpus,
            Some(ResourceSpec::Number(8.0))
        );
        assert_eq!(
            b.host_requirements.unwrap().cpus,
            Some(ResourceSpec::Number(8.0))
        );
    }

    #[test]
    fn test_merge_host_requirements_picks_max_memory_as_bytes_string() {
        // Per upstream parseBytes, both "4GB" and "8GB" are 1024-based; 8GB wins.
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: Some(ResourceSpec::String("4GB".to_string())),
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: Some(ResourceSpec::String("8GB".to_string())),
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(
            hr.memory,
            Some(ResourceSpec::String(
                (8_u64 * 1024 * 1024 * 1024).to_string()
            ))
        );
    }

    #[test]
    fn test_merge_host_requirements_picks_max_storage_across_units() {
        // "4GB" and "8GiB" are both 1024-based per upstream parseBytes; 8GiB wins by magnitude.
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: Some(ResourceSpec::String("4GB".to_string())),
                gpu: None,
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: Some(ResourceSpec::String("8GiB".to_string())),
                gpu: None,
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(
            hr.storage,
            Some(ResourceSpec::String(
                (8_u64 * 1024 * 1024 * 1024).to_string()
            ))
        );
    }

    #[test]
    fn test_merge_host_requirements_single_side_passes_through() {
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(4.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig::default();
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(hr.cpus, Some(ResourceSpec::Number(4.0)));
    }

    #[test]
    fn test_merge_host_requirements_both_none_yields_none() {
        let base = DevContainerConfig::default();
        let overlay = DevContainerConfig::default();
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        assert!(merged.host_requirements.is_none());
    }

    #[test]
    fn test_merge_gpu_false_yields_other_side() {
        // false on one side: use the other.
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::Value::Bool(false)),
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::Value::Bool(true)),
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(hr.gpu, Some(serde_json::Value::Bool(true)));
    }

    #[test]
    fn test_merge_gpu_both_optional_stays_optional() {
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::Value::String("optional".to_string())),
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::Value::String("optional".to_string())),
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(
            hr.gpu,
            Some(serde_json::Value::String("optional".to_string()))
        );
    }

    #[test]
    fn test_merge_gpu_object_form_takes_max() {
        // Object-form merge: max cores, max memory.
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::json!({ "cores": 2, "memory": "4GB" })),
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::json!({ "cores": 8, "memory": "2GB" })),
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        let gpu_obj = hr
            .gpu
            .expect("gpu must be present")
            .as_object()
            .cloned()
            .expect("gpu must be an object after object-form merge");
        assert_eq!(gpu_obj.get("cores").and_then(|v| v.as_f64()), Some(8.0));
        let memory_str = gpu_obj
            .get("memory")
            .and_then(|v| v.as_str())
            .expect("gpu.memory must be a string");
        // "4GB" is 1024-based per upstream parseBytes alignment.
        assert_eq!(memory_str, (4_u64 * 1024 * 1024 * 1024).to_string());
    }

    #[test]
    fn test_merge_gpu_true_with_object_form_promotes_to_object_max() {
        // `true` is treated as object form `{}` per upstream `asHostGPURequirements`.
        // Merging `true` + `{cores: 4, memory: "8GB"}` keeps the explicit object's values.
        let base = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::Value::Bool(true)),
            }),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: None,
                storage: None,
                gpu: Some(serde_json::json!({ "cores": 4, "memory": "8GB" })),
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let hr = merged.host_requirements.unwrap();
        let gpu_obj = hr.gpu.unwrap().as_object().cloned().unwrap();
        assert_eq!(gpu_obj.get("cores").and_then(|v| v.as_f64()), Some(4.0));
        let memory_str = gpu_obj
            .get("memory")
            .and_then(|v| v.as_str())
            .expect("gpu.memory must be a string");
        // "8GB" is 1024-based per upstream parseBytes alignment.
        assert_eq!(memory_str, (8_u64 * 1024 * 1024 * 1024).to_string());
    }

    #[test]
    fn test_merge_host_requirements_full_chain_collapses_to_field_wise_max() {
        // 3-layer chain: each layer contributes a different field.
        let a = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(2.0)),
                memory: None,
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let b = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: Some(ResourceSpec::Number(4.0)),
                memory: Some(ResourceSpec::String("8GB".to_string())),
                storage: None,
                gpu: None,
            }),
            ..Default::default()
        };
        let c = DevContainerConfig {
            host_requirements: Some(HostRequirements {
                cpus: None,
                memory: Some(ResourceSpec::String("2GB".to_string())),
                storage: Some(ResourceSpec::String("50GB".to_string())),
                gpu: Some(serde_json::Value::Bool(true)),
            }),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_configs(&[a, b, c]);
        let hr = merged.host_requirements.unwrap();
        assert_eq!(hr.cpus, Some(ResourceSpec::Number(4.0)));
        assert_eq!(
            hr.memory,
            Some(ResourceSpec::String(
                (8_u64 * 1024 * 1024 * 1024).to_string()
            ))
        );
        assert_eq!(
            hr.storage,
            Some(ResourceSpec::String(
                (50_u64 * 1024 * 1024 * 1024).to_string()
            ))
        );
        assert_eq!(hr.gpu, Some(serde_json::Value::Bool(true)));
    }

    // -------------------------------------------------------------------------
    // Integration test for init OR semantics (T025)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_init_or_semantics() {
        let base = DevContainerConfig {
            init: Some(true),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            init: Some(false),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        assert_eq!(merged.init, Some(true));
    }

    #[test]
    fn test_merge_init_both_none() {
        let base = DevContainerConfig::default();
        let overlay = DevContainerConfig::default();
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        assert_eq!(merged.init, None);
    }

    // -------------------------------------------------------------------------
    // Chain merge tests (T027–T028)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_chain_bool_or() {
        // Three-config chain: false → true → false; result must be Some(true)
        let c1 = DevContainerConfig {
            privileged: Some(false),
            ..Default::default()
        };
        let c2 = DevContainerConfig {
            privileged: Some(true),
            ..Default::default()
        };
        let c3 = DevContainerConfig {
            privileged: Some(false),
            ..Default::default()
        };
        let step1 = ConfigMerger::merge_two_configs(&c1, &c2);
        let step2 = ConfigMerger::merge_two_configs(&step1, &c3);
        assert_eq!(step2.privileged, Some(true));
    }

    #[test]
    fn test_merge_chain_array_union() {
        use serde_json::json;
        let a = json!({"source": "/a", "target": "/mnt/a", "type": "bind"});
        let b = json!({"source": "/b", "target": "/mnt/b", "type": "bind"});
        let c = json!({"source": "/c", "target": "/mnt/c", "type": "bind"});
        let c1 = DevContainerConfig {
            mounts: Some(vec![a.clone()]),
            ..Default::default()
        };
        let c2 = DevContainerConfig {
            mounts: Some(vec![b.clone()]),
            ..Default::default()
        };
        let c3 = DevContainerConfig {
            mounts: Some(vec![c.clone()]),
            ..Default::default()
        };
        let step1 = ConfigMerger::merge_two_configs(&c1, &c2);
        let step2 = ConfigMerger::merge_two_configs(&step1, &c3);
        assert_eq!(step2.mounts(), [a, b, c]);
    }

    #[test]
    fn test_merge_chain_forward_ports_union() {
        let c1 = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(3000)]),
            ..Default::default()
        };
        let c2 = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(8080)]),
            ..Default::default()
        };
        let c3 = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(5432)]),
            ..Default::default()
        };
        let step1 = ConfigMerger::merge_two_configs(&c1, &c2);
        let step2 = ConfigMerger::merge_two_configs(&step1, &c3);
        assert_eq!(
            step2.forward_ports(),
            [
                PortSpec::Number(3000),
                PortSpec::Number(8080),
                PortSpec::Number(5432),
            ]
        );
    }

    // -------------------------------------------------------------------------
    // Regression test: unchanged merge categories (T029)
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_other_categories_unchanged() {
        // Scalars: last-wins
        let base = DevContainerConfig {
            name: Some("base-name".to_string()),
            image: Some("base-image".to_string()),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            name: Some("overlay-name".to_string()),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        assert_eq!(merged.name, Some("overlay-name".to_string()));
        assert_eq!(merged.image, Some("base-image".to_string())); // base wins when overlay is None

        // Maps: key-merge (overlay wins per key)
        let mut base_env = IndexMap::new();
        base_env.insert("A".to_string(), "1".to_string());
        base_env.insert("B".to_string(), "2".to_string());
        let mut overlay_env = IndexMap::new();
        overlay_env.insert("B".to_string(), "override".to_string());
        overlay_env.insert("C".to_string(), "3".to_string());
        let base2 = DevContainerConfig {
            container_env: Some(base_env),
            ..Default::default()
        };
        let overlay2 = DevContainerConfig {
            container_env: Some(overlay_env),
            ..Default::default()
        };
        let merged2 = ConfigMerger::merge_two_configs(&base2, &overlay2);
        assert_eq!(merged2.container_env().get("A"), Some(&"1".to_string()));
        assert_eq!(
            merged2.container_env().get("B"),
            Some(&"override".to_string())
        );
        assert_eq!(merged2.container_env().get("C"), Some(&"3".to_string()));

        // Concat arrays: run_args concatenates
        let base3 = DevContainerConfig {
            run_args: Some(vec!["--network=host".to_string()]),
            ..Default::default()
        };
        let overlay3 = DevContainerConfig {
            run_args: Some(vec!["--privileged".to_string()]),
            ..Default::default()
        };
        let merged3 = ConfigMerger::merge_two_configs(&base3, &overlay3);
        assert_eq!(
            merged3.run_args(),
            ["--network=host".to_string(), "--privileged".to_string()]
        );
    }

    #[test]
    fn test_merge_secrets_leaf_wins_with_parent_passthrough() {
        // Declarative secrets map (#72): leaf-wins on key conflict; parent
        // keys not redeclared in the overlay are preserved.
        let mut base_secrets = std::collections::HashMap::new();
        base_secrets.insert(
            "FROM_BASE".to_string(),
            SecretMetadata {
                description: Some("Only in base".to_string()),
                documentation_url: None,
            },
        );
        base_secrets.insert(
            "OVERLAPPING".to_string(),
            SecretMetadata {
                description: Some("Base description".to_string()),
                documentation_url: Some("https://example.com/base".to_string()),
            },
        );
        let mut overlay_secrets = std::collections::HashMap::new();
        overlay_secrets.insert(
            "OVERLAPPING".to_string(),
            SecretMetadata {
                description: Some("Overlay description (wins)".to_string()),
                documentation_url: Some("https://example.com/overlay".to_string()),
            },
        );
        overlay_secrets.insert(
            "FROM_OVERLAY".to_string(),
            SecretMetadata {
                description: Some("Only in overlay".to_string()),
                documentation_url: None,
            },
        );

        let base = DevContainerConfig {
            secrets: Some(base_secrets),
            ..Default::default()
        };
        let overlay = DevContainerConfig {
            secrets: Some(overlay_secrets),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_two_configs(&base, &overlay);
        let secrets = merged.secrets.expect("secrets must be preserved");
        assert_eq!(
            secrets.get("FROM_BASE").unwrap().description.as_deref(),
            Some("Only in base")
        );
        assert_eq!(
            secrets.get("FROM_OVERLAY").unwrap().description.as_deref(),
            Some("Only in overlay")
        );
        assert_eq!(
            secrets.get("OVERLAPPING").unwrap().description.as_deref(),
            Some("Overlay description (wins)")
        );

        // Base-only and overlay-only secrets pass through.
        let base_only = DevContainerConfig {
            secrets: Some(std::collections::HashMap::from([(
                "X".to_string(),
                SecretMetadata::default(),
            )])),
            ..Default::default()
        };
        let overlay_empty = DevContainerConfig::default();
        let merged_base_only = ConfigMerger::merge_two_configs(&base_only, &overlay_empty);
        assert!(merged_base_only.secrets.unwrap().contains_key("X"));

        let base_empty = DevContainerConfig::default();
        let overlay_only = DevContainerConfig {
            secrets: Some(std::collections::HashMap::from([(
                "Y".to_string(),
                SecretMetadata::default(),
            )])),
            ..Default::default()
        };
        let merged_overlay_only = ConfigMerger::merge_two_configs(&base_empty, &overlay_only);
        assert!(merged_overlay_only.secrets.unwrap().contains_key("Y"));
    }

    #[test]
    fn test_secrets_field_round_trip() {
        // #72: a devcontainer.json with `secrets` must round-trip through
        // serde without dropping the field. Captures both fields and
        // verifies the camelCase wire format for documentationUrl.
        let json = r#"{
            "image": "alpine:3.18",
            "secrets": {
                "GITHUB_TOKEN": {
                    "description": "PAT for GitHub API",
                    "documentationUrl": "https://docs.github.com/.../personal-access-tokens"
                },
                "NPM_TOKEN": {
                    "description": "npm registry token"
                }
            }
        }"#;

        let config: DevContainerConfig = serde_json::from_str(json).unwrap();
        let secrets = config.secrets.as_ref().expect("secrets must be present");
        assert_eq!(secrets.len(), 2);

        let github = secrets.get("GITHUB_TOKEN").unwrap();
        assert_eq!(github.description.as_deref(), Some("PAT for GitHub API"));
        assert_eq!(
            github.documentation_url.as_deref(),
            Some("https://docs.github.com/.../personal-access-tokens")
        );

        let npm = secrets.get("NPM_TOKEN").unwrap();
        assert_eq!(npm.description.as_deref(), Some("npm registry token"));
        assert_eq!(npm.documentation_url, None);

        // Serialize back and re-parse; the round-trip must preserve everything.
        let serialized = serde_json::to_string(&config).unwrap();
        assert!(
            serialized.contains(r#""documentationUrl":"https://docs.github.com"#),
            "documentationUrl must be emitted in camelCase: {serialized}"
        );
        let reparsed: DevContainerConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(config.secrets, reparsed.secrets);
    }

    #[test]
    fn test_secrets_omitted_when_absent_and_emitted_when_authored() {
        // A property the author did not write is OMITTED, matching the reference (#398).
        //
        // This used to assert the opposite — `secrets` serialized as `null` "so consumers
        // can branch on presence (#72)". That rationale had it backwards: a consumer
        // branching on presence is served by ABSENCE, and emitting `null` for every unset
        // optional is what made deacon's output unable to distinguish an authored empty
        // value from an omitted one. Surfacing an authored `secrets` intact, which is what
        // #72 actually asked for, is the second half of this test and still holds.
        let config: DevContainerConfig =
            serde_json::from_str(r#"{ "image": "alpine:3.18" }"#).unwrap();
        assert!(config.secrets.is_none());
        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(
            serialized.get("secrets"),
            None,
            "an unset optional must not be emitted at all: {serialized}"
        );

        let authored: DevContainerConfig = serde_json::from_str(
            r#"{ "image": "alpine:3.18", "secrets": { "TOKEN": { "description": "a token" } } }"#,
        )
        .unwrap();
        let serialized = serde_json::to_value(&authored).unwrap();
        assert!(
            serialized
                .get("secrets")
                .and_then(|s| s.get("TOKEN"))
                .is_some(),
            "an authored value must survive serialization (#72): {serialized}"
        );
    }

    /// The distinction the whole change exists to restore (#398): an EMPTY value the author
    /// wrote is not the same as a property they never wrote, and the serialized document
    /// must say which one it is.
    #[test]
    fn an_authored_empty_optional_is_distinguishable_from_an_omitted_one() {
        let omitted: DevContainerConfig =
            serde_json::from_str(r#"{ "image": "alpine:3.18" }"#).unwrap();
        let authored: DevContainerConfig =
            serde_json::from_str(r#"{ "image": "alpine:3.18", "build": {} }"#).unwrap();

        let omitted = serde_json::to_value(&omitted).unwrap();
        let authored = serde_json::to_value(&authored).unwrap();

        assert_eq!(omitted.get("build"), None);
        assert_eq!(authored.get("build"), Some(&serde_json::json!({})));
        assert_ne!(
            omitted.get("build"),
            authored.get("build"),
            "before #398 both serialized as `null` and the two documents were identical \
             here, which is exactly the fidelity loss the reference does not have"
        );
    }
}

pub mod merge {
    //! Configuration merge engine with layered provenance tracking
    //!
    //! This module implements the full layered configuration resolution as specified
    //! in the CLI specification: defaults → base → extends chain(s) → workspace overrides
    //! → runtime substitutions.
    //!
    //! The merge engine tracks the source and hash of each configuration layer to provide
    //! full debugging provenance when requested via `--include-merged-configuration`.

    use super::DevContainerConfig;
    use serde::{Deserialize, Serialize};
    use std::path::Path;
    use tracing::{debug, instrument};

    /// Metadata about a configuration layer for debugging and provenance tracking
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct ConfigLayer {
        /// Source path or identifier for this configuration layer
        pub source: String,
        /// SHA-256 hash of the configuration content for integrity checking
        pub hash: String,
        /// Order in the merge chain (0 = lowest precedence, higher = higher precedence)
        pub precedence: u32,
    }

    /// Extended configuration that includes merge metadata
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct MergedDevContainerConfig {
        /// The merged configuration data
        #[serde(flatten)]
        pub config: DevContainerConfig,
        /// Metadata about the configuration layers
        #[serde(rename = "__meta")]
        pub meta: Option<ConfigMeta>,
    }

    /// Metadata container for merged configurations
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct ConfigMeta {
        /// List of configuration layers in merge order
        pub layers: Vec<ConfigLayer>,
    }

    /// Provenance information for tracking source of metadata entries
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Provenance {
        /// Source reference (e.g., registry URL, local path)
        #[serde(skip_serializing_if = "Option::is_none")]
        pub source: Option<String>,
        /// Compose service name if applicable
        #[serde(skip_serializing_if = "Option::is_none")]
        pub service: Option<String>,
        /// Resolution order index (0-based)
        #[serde(skip_serializing_if = "Option::is_none")]
        pub order: Option<usize>,
    }

    /// Feature metadata entry for mergedConfiguration output
    ///
    /// Represents metadata for a single resolved feature with all spec-required fields.
    /// Per the contract, optional fields remain present with null/empty values when absent.
    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct FeatureMetadataEntry {
        /// Fully qualified feature identifier
        #[serde(default)]
        pub id: String,
        /// Resolved version string (may be null if absent in source metadata)
        pub version: Option<String>,
        /// Feature display name
        pub name: Option<String>,
        /// Feature description
        pub description: Option<String>,
        /// Documentation URL
        pub documentation_url: Option<String>,
        /// Map of resolved options
        pub options: Option<serde_json::Value>,
        /// Ordered array of dependency hints (features to install before)
        pub installs_after: Option<Vec<String>>,
        /// Hard dependencies
        pub depends_on: Option<Vec<String>>,
        /// Mount specifications from feature
        pub mounts: Option<Vec<serde_json::Value>>,
        /// Container environment variables from feature
        pub container_env: Option<std::collections::HashMap<String, String>>,
        /// Feature customizations
        pub customizations: Option<serde_json::Value>,
        /// Source reference and resolution order
        pub provenance: Option<Provenance>,
    }

    impl FeatureMetadataEntry {
        /// Create a FeatureMetadataEntry from resolved feature information
        ///
        /// This converts the internal feature resolution data into the spec-compliant
        /// format for mergedConfiguration output.
        pub fn from_resolved(
            id: String,
            source: String,
            options: Option<serde_json::Value>,
            metadata: &crate::features::FeatureMetadata,
            order: usize,
            service: Option<String>,
        ) -> Self {
            Self {
                id: id.clone(),
                version: metadata.version.clone(),
                name: metadata.name.clone(),
                description: metadata.description.clone(),
                documentation_url: metadata.documentation_url.clone(),
                options,
                installs_after: if metadata.installs_after.is_empty() {
                    None
                } else {
                    Some(metadata.installs_after.clone())
                },
                depends_on: if metadata.depends_on.is_empty() {
                    None
                } else {
                    Some(metadata.depends_on.keys().cloned().collect())
                },
                mounts: if metadata.mounts.is_empty() {
                    None
                } else {
                    Some(metadata.mounts.clone())
                },
                container_env: if metadata.container_env.is_empty() {
                    None
                } else {
                    Some(metadata.container_env.clone().into_iter().collect())
                },
                customizations: metadata.customizations.clone(),
                provenance: Some(Provenance {
                    source: Some(source),
                    service,
                    order: Some(order),
                }),
            }
        }

        /// Create a minimal entry from config features map (when full metadata is unavailable)
        ///
        /// This is used when we only have the features configuration but haven't resolved
        /// the full feature metadata yet.
        pub fn from_config_entry(id: String, options: serde_json::Value, order: usize) -> Self {
            Self {
                id,
                version: None,
                name: None,
                description: None,
                documentation_url: None,
                options: if options.is_null() || options.as_object().is_some_and(|m| m.is_empty()) {
                    None
                } else {
                    Some(options)
                },
                installs_after: None,
                depends_on: None,
                mounts: None,
                container_env: None,
                customizations: None,
                provenance: Some(Provenance {
                    source: None,
                    service: None,
                    order: Some(order),
                }),
            }
        }
    }

    /// Label set with provenance for image or container labels
    ///
    /// Per the contract, labels field remains present even when null/empty
    /// to satisfy schema expectations.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct LabelSet {
        /// Scope of labels (e.g., "image", "container", compose service name)
        pub source: String,
        /// Map of label key/value pairs (null/empty when none present)
        pub labels: Option<std::collections::HashMap<String, String>>,
        /// Collection source details
        pub provenance: Option<Provenance>,
    }

    impl LabelSet {
        /// Create a new LabelSet for an image
        pub fn from_image(
            labels: Option<std::collections::HashMap<String, String>>,
            image_ref: Option<String>,
        ) -> Self {
            Self {
                source: "image".to_string(),
                labels,
                provenance: image_ref.map(|r| Provenance {
                    source: Some(r),
                    service: None,
                    order: None,
                }),
            }
        }

        /// Create a new LabelSet for a container
        pub fn from_container(
            labels: Option<std::collections::HashMap<String, String>>,
            container_id: Option<String>,
        ) -> Self {
            Self {
                source: "container".to_string(),
                labels,
                provenance: container_id.map(|id| Provenance {
                    source: Some(id),
                    service: None,
                    order: None,
                }),
            }
        }

        /// Create a new LabelSet for a compose service
        pub fn from_service(
            service_name: &str,
            labels: Option<std::collections::HashMap<String, String>>,
            container_id: Option<String>,
        ) -> Self {
            Self {
                source: service_name.to_string(),
                labels,
                provenance: container_id.map(|id| Provenance {
                    source: Some(id),
                    service: Some(service_name.to_string()),
                    order: None,
                }),
            }
        }
    }

    /// Enriched merged configuration with feature metadata and label metadata
    ///
    /// This struct extends the base merged configuration with additional metadata
    /// required by the spec: feature metadata entries with provenance and ordering,
    /// and image/container labels with source annotations.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct EnrichedMergedConfiguration {
        /// The base merged configuration (flattened into this object)
        #[serde(flatten)]
        pub config: DevContainerConfig,

        /// Metadata about the configuration layers
        #[serde(rename = "__meta", skip_serializing_if = "Option::is_none")]
        pub meta: Option<ConfigMeta>,

        /// Ordered list of feature metadata entries (per spec: preserved resolution order)
        #[serde(skip_serializing_if = "Option::is_none")]
        pub feature_metadata: Option<Vec<FeatureMetadataEntry>>,

        /// Labels derived from images (keep field present even when null/empty)
        #[serde(skip_serializing_if = "Option::is_none")]
        pub image_metadata: Option<LabelSet>,

        /// Labels derived from containers/compose services (keep field present even when null/empty)
        #[serde(skip_serializing_if = "Option::is_none")]
        pub container_metadata: Option<LabelSet>,
    }

    impl EnrichedMergedConfiguration {
        /// Create from a base merged configuration
        pub fn from_merged(merged: MergedDevContainerConfig) -> Self {
            Self {
                config: merged.config,
                meta: merged.meta,
                feature_metadata: None,
                image_metadata: None,
                container_metadata: None,
            }
        }

        /// Add feature metadata entries
        pub fn with_feature_metadata(mut self, features: Vec<FeatureMetadataEntry>) -> Self {
            self.feature_metadata = if features.is_empty() {
                None
            } else {
                Some(features)
            };
            self
        }

        /// Add image metadata (label set)
        pub fn with_image_metadata(mut self, labels: LabelSet) -> Self {
            self.image_metadata = Some(labels);
            self
        }

        /// Add container metadata (label set)
        pub fn with_container_metadata(mut self, labels: LabelSet) -> Self {
            self.container_metadata = Some(labels);
            self
        }
    }

    /// Enhanced configuration merger that tracks layer provenance
    pub struct LayeredConfigMerger;

    impl LayeredConfigMerger {
        /// Merge multiple configurations with full provenance tracking
        ///
        /// ## Arguments
        ///
        /// * `configs_with_sources` - Configurations with their source information in merge order
        /// * `include_metadata` - Whether to include layer metadata in the result
        ///
        /// ## Returns
        ///
        /// Returns the merged configuration with optional metadata about the layers.
        #[instrument(skip_all)]
        pub fn merge_with_provenance(
            configs_with_sources: &[(DevContainerConfig, &Path)],
            include_metadata: bool,
        ) -> MergedDevContainerConfig {
            debug!(
                "Merging {} configurations with metadata={}",
                configs_with_sources.len(),
                include_metadata
            );

            if configs_with_sources.is_empty() {
                return MergedDevContainerConfig {
                    config: DevContainerConfig::default(),
                    meta: if include_metadata {
                        Some(ConfigMeta { layers: vec![] })
                    } else {
                        None
                    },
                };
            }

            // Extract just the configs for the existing merge logic
            let configs: Vec<&DevContainerConfig> = configs_with_sources
                .iter()
                .map(|(config, _)| config)
                .collect();

            // The documents of one configuration: the later document wins.
            let merged_config = super::ConfigMerger::merge_documents(
                &configs.into_iter().cloned().collect::<Vec<_>>(),
            );

            // Build metadata if requested
            let meta = if include_metadata {
                let layers: Vec<ConfigLayer> = configs_with_sources
                    .iter()
                    .enumerate()
                    .map(|(index, (config, source))| {
                        // Prefer hashing raw source file bytes for deterministic provenance.
                        // Fallback to hashing canonicalized JSON if reading the file fails
                        // (e.g., the file was removed between discovery and hashing).
                        let hash = Self::calculate_file_hash(source).unwrap_or_else(|_| {
                            let config_json = serde_json::to_string(config).unwrap_or_default();
                            Self::calculate_hash(&config_json)
                        });

                        ConfigLayer {
                            source: source.display().to_string(),
                            hash,
                            precedence: index as u32,
                        }
                    })
                    .collect();

                Some(ConfigMeta { layers })
            } else {
                None
            };

            MergedDevContainerConfig {
                config: merged_config,
                meta,
            }
        }

        /// Calculate SHA-256 hash of configuration content
        fn calculate_hash(content: &str) -> String {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(content.as_bytes());
            crate::hex::lower_hex(hasher.finalize())
        }

        /// Calculate SHA-256 hash of a file's raw bytes. Returns io::Error on failure.
        fn calculate_file_hash(path: &Path) -> std::io::Result<String> {
            use sha2::{Digest, Sha256};
            let bytes = std::fs::read(path)?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            Ok(crate::hex::lower_hex(hasher.finalize()))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tempfile::TempDir;

        fn create_test_config(name: &str, image: &str) -> DevContainerConfig {
            DevContainerConfig {
                name: Some(name.to_string()),
                image: Some(image.to_string()),
                ..Default::default()
            }
        }

        #[test]
        fn test_feature_metadata_entry_preserves_customizations() {
            let metadata = crate::features::FeatureMetadata {
                id: "feature-with-customizations".to_string(),
                customizations: Some(serde_json::json!({
                    "vscode": {
                        "extensions": ["ms-vscode.cpptools"]
                    }
                })),
                ..Default::default()
            };

            let entry = FeatureMetadataEntry::from_resolved(
                metadata.id.clone(),
                "oci://ghcr.io/example/features/custom:1".to_string(),
                None,
                &metadata,
                0,
                None,
            );

            assert_eq!(
                entry
                    .customizations
                    .as_ref()
                    .and_then(|value| value.pointer("/vscode/extensions/0")),
                Some(&serde_json::Value::String("ms-vscode.cpptools".to_string()))
            );
        }

        #[test]
        fn test_merge_empty_configs() {
            let result = LayeredConfigMerger::merge_with_provenance(&[], false);
            assert_eq!(result.config, DevContainerConfig::default());
            assert!(result.meta.is_none());
        }

        #[test]
        fn test_merge_empty_configs_with_metadata() {
            let result = LayeredConfigMerger::merge_with_provenance(&[], true);
            assert_eq!(result.config, DevContainerConfig::default());
            assert!(result.meta.is_some());
            assert_eq!(result.meta.unwrap().layers.len(), 0);
        }

        #[test]
        fn test_merge_single_config() {
            let temp_dir = TempDir::new().unwrap();
            let config_path = temp_dir.path().join("devcontainer.json");
            let config = create_test_config("test", "ubuntu:20.04");

            let result = LayeredConfigMerger::merge_with_provenance(
                &[(config.clone(), &config_path)],
                false,
            );
            assert_eq!(result.config, config);
            assert!(result.meta.is_none());
        }

        #[test]
        fn test_merge_single_config_with_metadata() {
            let temp_dir = TempDir::new().unwrap();
            let config_path = temp_dir.path().join("devcontainer.json");
            let config = create_test_config("test", "ubuntu:20.04");

            let result =
                LayeredConfigMerger::merge_with_provenance(&[(config.clone(), &config_path)], true);
            assert_eq!(result.config, config);
            assert!(result.meta.is_some());

            let meta = result.meta.unwrap();
            assert_eq!(meta.layers.len(), 1);
            assert_eq!(meta.layers[0].source, config_path.display().to_string());
            assert_eq!(meta.layers[0].precedence, 0);
            assert!(!meta.layers[0].hash.is_empty());
        }

        #[test]
        fn test_merge_multiple_configs_with_metadata() {
            let temp_dir = TempDir::new().unwrap();
            let base_path = temp_dir.path().join("base/devcontainer.json");
            let app_path = temp_dir.path().join("app/devcontainer.json");

            let base_config = DevContainerConfig {
                name: Some("Base".to_string()),
                image: Some("ubuntu:20.04".to_string()),
                container_env: Some(
                    [("BASE_VAR".to_string(), "base_value".to_string())]
                        .iter()
                        .cloned()
                        .collect(),
                ),
                ..Default::default()
            };

            let app_config = DevContainerConfig {
                name: Some("App".to_string()),
                container_env: Some(
                    [("APP_VAR".to_string(), "app_value".to_string())]
                        .iter()
                        .cloned()
                        .collect(),
                ),
                ..Default::default()
            };

            let configs_with_sources = vec![
                (base_config, base_path.as_path()),
                (app_config, app_path.as_path()),
            ];

            let result = LayeredConfigMerger::merge_with_provenance(&configs_with_sources, true);

            // Check merged config
            assert_eq!(result.config.name, Some("App".to_string())); // Override
            assert_eq!(result.config.image, Some("ubuntu:20.04".to_string())); // From base
            assert_eq!(
                result.config.container_env().get("BASE_VAR"),
                Some(&"base_value".to_string())
            );
            assert_eq!(
                result.config.container_env().get("APP_VAR"),
                Some(&"app_value".to_string())
            );

            // Check metadata
            assert!(result.meta.is_some());
            let meta = result.meta.unwrap();
            assert_eq!(meta.layers.len(), 2);

            // Check layer metadata
            assert_eq!(meta.layers[0].source, base_path.display().to_string());
            assert_eq!(meta.layers[0].precedence, 0);
            assert_eq!(meta.layers[1].source, app_path.display().to_string());
            assert_eq!(meta.layers[1].precedence, 1);

            // Verify hashes are different
            assert_ne!(meta.layers[0].hash, meta.layers[1].hash);
        }

        #[test]
        fn test_hash_calculation() {
            let hash1 = LayeredConfigMerger::calculate_hash("test content");
            let hash2 = LayeredConfigMerger::calculate_hash("test content");
            let hash3 = LayeredConfigMerger::calculate_hash("different content");

            // Same content should produce same hash
            assert_eq!(hash1, hash2);
            // Different content should produce different hash
            assert_ne!(hash1, hash3);
            // Hash should be 64 characters (SHA-256 in hex)
            assert_eq!(hash1.len(), 64);

            // Known answers (lowercase hex, no prefix)
            assert_eq!(
                LayeredConfigMerger::calculate_hash(""),
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
            );
            assert_eq!(
                LayeredConfigMerger::calculate_hash("abc"),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
        }

        #[test]
        fn test_merge_precedence_order() {
            let temp_dir = TempDir::new().unwrap();
            let path1 = temp_dir.path().join("config1.json");
            let path2 = temp_dir.path().join("config2.json");
            let path3 = temp_dir.path().join("config3.json");

            let config1 = DevContainerConfig {
                name: Some("Config1".to_string()),
                container_env: Some(
                    [("VAR".to_string(), "value1".to_string())]
                        .iter()
                        .cloned()
                        .collect(),
                ),
                ..Default::default()
            };

            let config2 = DevContainerConfig {
                name: Some("Config2".to_string()),
                container_env: Some(
                    [("VAR".to_string(), "value2".to_string())]
                        .iter()
                        .cloned()
                        .collect(),
                ),
                ..Default::default()
            };

            let config3 = DevContainerConfig {
                name: Some("Config3".to_string()),
                ..Default::default()
            };

            let configs_with_sources = vec![
                (config1, path1.as_path()),
                (config2, path2.as_path()),
                (config3, path3.as_path()),
            ];

            let result = LayeredConfigMerger::merge_with_provenance(&configs_with_sources, true);

            // Config3 should have highest precedence (last in chain)
            assert_eq!(result.config.name, Some("Config3".to_string()));
            // VAR should be from Config2 (Config3 doesn't override it)
            assert_eq!(
                result.config.container_env().get("VAR"),
                Some(&"value2".to_string())
            );

            // Check metadata precedence
            let meta = result.meta.unwrap();
            assert_eq!(meta.layers[0].precedence, 0);
            assert_eq!(meta.layers[1].precedence, 1);
            assert_eq!(meta.layers[2].precedence, 2);
        }
    }
}

/// #916: default mode reads a mistake the reference tolerates the way the
/// reference does; strict mode keeps today's rejection.
#[cfg(test)]
mod reference_leniency {
    use super::*;
    use tempfile::TempDir;

    fn write_devcontainer_json(contents: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("devcontainer.json");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    async fn load(text: &str, strictness: Strictness) -> Result<DevContainerConfig> {
        let (_dir, path) = write_devcontainer_json(text);
        ConfigLoader::load_from_path(&path, strictness).await
    }

    #[tokio::test]
    async fn malformed_jsonc_is_recovered_by_default_and_rejected_when_strict() {
        let text = "{\n\t\"name\": \"m\",\n\t\"image\":\n}\n";
        let config = load(text, Strictness::Reference).await.expect("recovered");
        assert_eq!(config.name.as_deref(), Some("m"));
        // The broken property is dropped, as the reference drops it.
        assert_eq!(config.image, None);
        let err = load(text, Strictness::Strict).await.unwrap_err();
        assert!(err.to_string().contains("JSONC parsing error"), "{err}");
    }

    #[tokio::test]
    async fn a_string_features_is_kept_as_written_by_default() {
        let text = r#"{"image": "alpine:3.20", "features": "ghcr.io/x/y:1"}"#;
        let config = load(text, Strictness::Reference).await.expect("tolerated");
        assert_eq!(config.features, Some(serde_json::json!("ghcr.io/x/y:1")));
        // Resolution iterates it as the reference's Object.keys does.
        let view = config.features_as_reference_iterates().expect("a view");
        assert_eq!(view.as_object().map(|m| m.len()), Some(13));
        assert_eq!(view["0"], serde_json::json!("g"));
        let err = load(text, Strictness::Strict).await.unwrap_err();
        assert!(err.to_string().contains("expected an object"), "{err}");
    }

    #[test]
    fn a_falsy_or_scalar_features_iterates_as_no_features() {
        for raw in [
            serde_json::json!(""),
            serde_json::json!(5),
            serde_json::json!(true),
            serde_json::json!(null),
            serde_json::json!([]),
        ] {
            let config = DevContainerConfig {
                features: Some(raw.clone()),
                ..Default::default()
            };
            assert_eq!(
                config.features_as_reference_iterates(),
                Some(serde_json::json!({})),
                "{raw}"
            );
        }
    }

    #[tokio::test]
    async fn a_string_forward_ports_is_echoed_and_not_applied() {
        let text = r#"{"image": "alpine:3.20", "forwardPorts": "3000"}"#;
        let config = load(text, Strictness::Reference).await.expect("tolerated");
        assert!(config.forward_ports.is_none());
        let echoed = serde_json::to_value(&config).unwrap();
        assert_eq!(echoed["forwardPorts"], serde_json::json!("3000"));
        let err = load(text, Strictness::Strict).await.unwrap_err();
        assert!(err.to_string().contains("invalid type: string"), "{err}");
    }

    #[tokio::test]
    async fn out_of_range_enums_are_echoed_by_default() {
        let text = r#"{"image": "alpine:3.20", "userEnvProbe": "telepathy",
            "shutdownAction": "detonate", "waitFor": "neverCommand"}"#;
        let config = load(text, Strictness::Reference).await.expect("tolerated");
        let echoed = serde_json::to_value(&config).unwrap();
        assert_eq!(echoed["userEnvProbe"], serde_json::json!("telepathy"));
        assert_eq!(echoed["shutdownAction"], serde_json::json!("detonate"));
        // The reference probes an unrecognized mode with a plain `shell -c`.
        assert_eq!(
            config.effective_user_env_probe(),
            Some(ContainerProbeMode::PlainShell)
        );
        let err = load(text, Strictness::Strict).await.unwrap_err();
        assert!(err.to_string().contains("unknown variant"), "{err}");
    }

    /// #1120: a set-aside `remoteUser` / `containerUser` is used as the reference uses
    /// it, `String(v)` when truthy and no user when falsy, and a truthy set-aside
    /// `waitFor` matches no phase, so every lifecycle command runs.
    #[tokio::test]
    async fn set_aside_users_and_wait_for_are_read_as_the_reference_reads_them() {
        use crate::lifecycle::{LifecyclePhase, config_wait_for_phase};
        let text = r#"{"image": "alpine:3.20", "remoteUser": 7, "containerUser": ["a", "b"],
            "waitFor": ["postCreateCommand"]}"#;
        let config = load(text, Strictness::Reference).await.expect("tolerated");
        assert_eq!(config.effective_remote_user().as_deref(), Some("7"));
        assert_eq!(config.effective_container_user().as_deref(), Some("a,b"));
        // `["postCreateCommand"] === 'postCreateCommand'` is false in the reference,
        // even though its `String` form names the phase.
        assert_eq!(
            config_wait_for_phase(&config, Strictness::Reference).unwrap(),
            LifecyclePhase::PostAttach
        );

        let falsy = r#"{"image": "alpine:3.20", "remoteUser": 0, "containerUser": false,
            "waitFor": 0}"#;
        let config = load(falsy, Strictness::Reference).await.expect("tolerated");
        assert_eq!(config.effective_remote_user(), None);
        assert_eq!(config.effective_container_user(), None);
        assert_eq!(
            config_wait_for_phase(&config, Strictness::Reference).unwrap(),
            LifecyclePhase::UpdateContent
        );

        let typed =
            r#"{"image": "alpine:3.20", "remoteUser": "node", "waitFor": "onCreateCommand"}"#;
        let config = load(typed, Strictness::Reference).await.unwrap();
        assert_eq!(config.effective_remote_user().as_deref(), Some("node"));
        assert_eq!(
            config_wait_for_phase(&config, Strictness::Reference).unwrap(),
            LifecyclePhase::OnCreate
        );
    }

    /// #1124: outside a merge too, a typed `""` user is no user and a typed `""`
    /// `waitFor` is the default phase, as the reference's `||` reads them.
    #[tokio::test]
    async fn typed_empty_users_and_wait_for_are_read_as_unset() {
        use crate::lifecycle::{LifecyclePhase, config_wait_for_phase};
        let text = r#"{"image": "alpine:3.20", "remoteUser": "", "containerUser": "",
            "waitFor": ""}"#;
        let config = load(text, Strictness::Reference).await.expect("tolerated");
        assert_eq!(config.effective_remote_user(), None);
        assert_eq!(config.effective_container_user(), None);
        assert_eq!(
            config_wait_for_phase(&config, Strictness::Reference).unwrap(),
            LifecyclePhase::UpdateContent
        );
        // Strict mode still refuses the empty `waitFor`, in the post-substitution pass
        // every command runs.
        let path = std::path::Path::new("devcontainer.json");
        assert!(ConfigLoader::validate_substituted(&config, path, Strictness::Strict).is_err());
        assert!(ConfigLoader::validate_substituted(&config, path, Strictness::Reference).is_ok());
    }

    /// #1120: the configuration's truthy set-aside `remoteUser` that wins the
    /// image-metadata merge (#1116) is the user a consumer runs as, `"7"`, where the
    /// image's typed `vscode` used to be dropped for no user at all.
    #[test]
    fn a_winning_set_aside_user_is_the_effective_user_after_the_merge() {
        use serde_json::json;
        let typed: Vec<DevContainerConfig> = [
            json!({"remoteUser": "vscode", "containerUser": "vscode"}),
            json!({"remoteUser": 7, "containerUser": true}),
        ]
        .into_iter()
        .map(|entry| type_metadata_entry(entry).unwrap())
        .collect();
        let merged = ConfigMerger::merge_image_metadata(&typed);
        assert_eq!(merged.effective_remote_user().as_deref(), Some("7"));
        assert_eq!(merged.effective_container_user().as_deref(), Some("true"));
        // The merge result still REPORTS the value as written.
        let reported = serde_json::to_value(&merged).unwrap();
        assert_eq!(reported["remoteUser"], json!(7));
    }

    /// #1120: a set-aside `remoteEnv` is `Object.assign`ed over the image's, as the
    /// reference's merge does, so a string spreads to index keys beside the image's
    /// names, and each value is what `-e NAME=${value}` interpolates.
    #[test]
    fn a_set_aside_remote_env_is_assigned_over_the_image_remote_env() {
        use serde_json::json;
        let merged = |config: serde_json::Value| {
            let typed: Vec<DevContainerConfig> =
                [json!({"remoteEnv": {"A": "1", "0": "z"}}), config]
                    .into_iter()
                    .map(|entry| type_metadata_entry(entry).unwrap())
                    .collect();
            let merged = ConfigMerger::merge_image_metadata(&typed);
            assert!(!merged.extra.contains_key("remoteEnv"));
            merged
                .remote_env()
                .iter()
                .map(|(k, v)| (k.clone(), crate::config::remote_env_value(v.as_deref())))
                .collect::<Vec<_>>()
        };
        let pairs = |items: &[(&str, &str)]| {
            items
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            merged(json!({"remoteEnv": "ab"})),
            pairs(&[("A", "1"), ("0", "a"), ("1", "b")])
        );
        assert_eq!(
            merged(json!({"remoteEnv": 7})),
            pairs(&[("A", "1"), ("0", "z")])
        );
        assert_eq!(
            merged(json!({"remoteEnv": {"B": 2, "C": null, "D": [1, 2]}})),
            pairs(&[
                ("A", "1"),
                ("0", "z"),
                ("B", "2"),
                ("C", "null"),
                ("D", "1,2")
            ])
        );
    }

    /// #1120: `up` adopts its own configuration's set-aside `remoteEnv` the same way, and
    /// fails on an object value, which the reference cannot interpolate.
    #[tokio::test]
    async fn up_adopts_a_set_aside_remote_env_and_fails_on_an_object_value() {
        let mut config = load(
            r#"{"image": "alpine:3.20", "remoteEnv": "ab"}"#,
            Strictness::Reference,
        )
        .await
        .expect("tolerated");
        config.adopt_set_aside_container_properties().unwrap();
        assert!(!config.extra.contains_key("remoteEnv"));
        assert_eq!(
            config.remote_env().get("1").cloned().flatten().as_deref(),
            Some("b")
        );
        let mut config = load(
            r#"{"image": "alpine:3.20", "remoteEnv": {"A": {"x": 1}}}"#,
            Strictness::Reference,
        )
        .await
        .expect("tolerated");
        let err = config.adopt_set_aside_container_properties().unwrap_err();
        assert!(err.to_string().contains("remoteEnv.A"), "{err}");
    }

    /// Run `load` under a tracing subscriber and return the WARN lines it logged.
    fn load_capturing_warnings(
        text: &str,
        strictness: Strictness,
    ) -> (Result<DevContainerConfig>, Vec<String>) {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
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
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .finish();
        let result = tracing::subscriber::with_default(subscriber, || {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(load(text, strictness))
        });
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let warnings = out
            .lines()
            .filter(|l| l.contains("WARN"))
            .map(str::to_string)
            .collect();
        (result, warnings)
    }

    #[test]
    fn an_unknown_property_is_kept_and_warned_about_once_by_default() {
        let text = r#"{"image": "alpine:3.20", "forwardsPorts": [3000],
            "fooNull": null, "$schema": "x", "extends": [],
            "customizations": {"anything": {"goes": 1}}}"#;
        let (config, warnings) = load_capturing_warnings(text, Strictness::Reference);
        let config = config.expect("tolerated");
        assert_eq!(
            config.extra.get("forwardsPorts"),
            Some(&serde_json::json!([3000]))
        );
        assert_eq!(warnings.len(), 2, "{warnings:#?}");
        assert!(
            warnings[0].contains("unknown property `forwardsPorts`"),
            "{warnings:#?}"
        );
        // An unknown property authored as `null` is still named.
        assert!(
            warnings[1].contains("unknown property `fooNull`"),
            "{warnings:#?}"
        );
    }

    #[test]
    fn a_wrong_typed_modelled_property_is_not_also_warned_about_as_unknown() {
        let text = r#"{"image": "alpine:3.20", "forwardPorts": "3000"}"#;
        let (config, warnings) = load_capturing_warnings(text, Strictness::Reference);
        config.expect("tolerated");
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(!warnings[0].contains("unknown property"), "{warnings:#?}");
    }

    #[tokio::test]
    async fn strict_mode_rejects_an_unknown_top_level_property() {
        let text = r#"{"image": "alpine:3.20", "forwardsPorts": [3000]}"#;
        let err = load(text, Strictness::Strict).await.unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("unknown property `forwardsPorts`"),
            "{message}"
        );
        assert!(message.contains("strict mode is on"), "{message}");
    }

    #[tokio::test]
    async fn strict_mode_accepts_every_schema_property_and_free_form_customizations() {
        let text = r#"{"$schema": "https://example.invalid/s.json", "image": "alpine:3.20",
            "extends": [], "secrets": {}, "init": true, "waitFor": "postCreateCommand",
            "settings": {}, "extensions": [], "devPort": 1,
            "customizations": {"anything": {"unknownNested": true}}}"#;
        load(text, Strictness::Strict).await.expect("accepted");
    }

    /// The list deacon checks against must be exactly the pinned schema's
    /// top-level properties (#921), so neither side drifts silently.
    #[test]
    fn schema_top_level_properties_match_the_pinned_schema() {
        fn collect(
            node: &serde_json::Value,
            root: &serde_json::Value,
            out: &mut std::collections::BTreeSet<String>,
        ) {
            let Some(obj) = node.as_object() else {
                return;
            };
            if let Some(props) = obj.get("properties").and_then(|p| p.as_object()) {
                out.extend(props.keys().cloned());
            }
            for combinator in ["allOf", "oneOf", "anyOf"] {
                for branch in obj
                    .get(combinator)
                    .and_then(|b| b.as_array())
                    .into_iter()
                    .flatten()
                {
                    collect(branch, root, out);
                }
            }
            if let Some(reference) = obj.get("$ref").and_then(|r| r.as_str()) {
                let pointer = reference
                    .strip_prefix('#')
                    .expect("the base schema only refers within itself");
                collect(root.pointer(pointer).expect("resolvable $ref"), root, out);
            }
        }

        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../parity/spec/c95ffeed/devContainer.base.schema.json");
        let text = std::fs::read_to_string(&path).expect("the pinned schema");
        let schema = crate::jsonc::parse(&text).expect("parse the pinned schema");
        assert_eq!(
            schema["unevaluatedProperties"],
            serde_json::json!(false),
            "the pinned schema closes its top level"
        );
        let mut from_schema = std::collections::BTreeSet::new();
        collect(&schema, &schema, &mut from_schema);
        let ours: std::collections::BTreeSet<String> = SCHEMA_TOP_LEVEL_PROPERTIES
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(ours, from_schema);
    }

    #[test]
    fn a_typed_value_shadows_a_set_aside_one_after_a_merge() {
        let mut base = DevContainerConfig::default();
        base.extra
            .insert("forwardPorts".into(), serde_json::json!("3000"));
        let overlay = DevContainerConfig {
            forward_ports: Some(vec![PortSpec::Number(8080)]),
            ..Default::default()
        };
        let merged = ConfigMerger::merge_configs(&[base, overlay]);
        assert!(!merged.extra.contains_key("forwardPorts"));
        let echoed = serde_json::to_string(&merged).unwrap();
        assert_eq!(echoed.matches("forwardPorts").count(), 1, "{echoed}");
    }
}

//! Schema checks the typing step cannot make (#916: "compatible by default,
//! stricter when you ask").
//!
//! [`crate::config::ConfigLoader`] types a configuration document with serde, which
//! catches a wrong JSON type on a modelled property but not a string outside a closed
//! `enum`, a string that misses a `pattern`, or a key inside an object the pinned
//! schema closes (`parity/spec/c95ffeed/devContainer.base.schema.json`). The reference
//! CLI never validates any of them, so by default deacon reads the value as it does
//! today and prints ONE warning naming it; under `--strict` / `DEACON_STRICT` the
//! warning is an error. Every finding goes through [`Findings::report`], which is
//! [`crate::config::tolerate_once`] with the configuration's path in front.
//!
//! Two passes, because a value written as a template can only be judged once it is
//! substituted (#939):
//! - [`check_document`] runs on each raw document of an extends chain, before typing
//!   and before substitution. It skips a string containing `${`.
//! - [`check_substituted`] runs on the merged, substituted configuration, for the
//!   properties deacon substitutes (`mounts`, the port properties and
//!   `hostRequirements`, #1110) and for the checks that need the whole chain. A value
//!   both passes see unchanged is warned about once: the messages are the same, and
//!   the one-warning contract dedupes on the message.

use std::path::Path;

use serde_json::{Map, Value};

use crate::config::{DevContainerConfig, OnAutoForward, PortAttributes};
use crate::errors::{ConfigError, DeaconError, Result};
use crate::strict::{StrictViolation, Strictness};

/// What default mode does with a value it warns about and keeps.
pub(crate) const KEPT: &str = "kept as written, as the reference CLI does";

/// Where a finding is reported and how it is treated.
#[derive(Clone, Copy)]
pub(crate) struct Findings<'a> {
    path: &'a Path,
    strictness: Strictness,
}

impl<'a> Findings<'a> {
    /// `path` is shown in front of every message; pass the absolutized path, so the
    /// two passes spell one document the same way and a value is warned about once.
    pub(crate) fn new(path: &'a Path, strictness: Strictness) -> Self {
        Self { path, strictness }
    }

    pub(crate) fn strictness(&self) -> Strictness {
        self.strictness
    }

    /// Default mode: warn once with `<path>: <problem> (<default_effect>)` and carry
    /// on. Strict mode: fail with `<path>: <problem> (rejected because strict mode is
    /// on: --strict / DEACON_STRICT)`.
    pub(crate) fn report(
        &self,
        problem: impl std::fmt::Display,
        default_effect: &str,
    ) -> Result<()> {
        let problem = format!("{}: {problem}", self.path.display());
        crate::config::tolerate_once(self.strictness, format!("{problem} ({default_effect})"))
            .map_err(|_| {
                DeaconError::Config(ConfigError::Validation {
                    message: StrictViolation { message: problem }.to_string(),
                })
            })
    }
}

/// A string whose value is known only once it is substituted.
fn is_template(value: &str) -> bool {
    value.contains("${")
}

/// A value as it is written in JSON, for a message: `"tcp"`, `18`, `[".","x"]`.
pub(crate) fn shown(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

/// The schema's `forwardPorts` string pattern, `^([a-z0-9-]+):(\d{1,5})$`
/// (`devContainer.base.schema.json:88-89`).
fn is_host_port(value: &str) -> bool {
    let Some((host, port)) = value.split_once(':') else {
        return false;
    };
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && (1..=5).contains(&port.len())
        && port.chars().all(|c| c.is_ascii_digit())
}

/// The pre-substitution pass over one raw configuration document.
pub(crate) fn check_document(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    check_ports(obj, findings)?;
    check_host_requirements(obj, findings)?;
    check_closed_objects(obj, findings)?;
    check_build(obj, findings)?;
    check_lifecycle_entries(obj, CONFIG_LIFECYCLE_PROPERTIES, findings)?;
    check_devcontainer_id(obj, &CONFIG_DEVCONTAINER_ID_PROPERTIES, true, findings)?;
    Ok(())
}

/// The six lifecycle properties of a configuration.
pub(crate) const CONFIG_LIFECYCLE_PROPERTIES: &[&str] = &[
    "initializeCommand",
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
];

/// The five lifecycle properties of a Feature's `devcontainer-feature.json`.
pub(crate) const FEATURE_LIFECYCLE_PROPERTIES: &[&str] = &[
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
];

/// Repeated keys where the spec requires unique ones (#1024): the `features`
/// object (`devcontainer-features.md:172`: "Each key in the Feature object must be
/// unique") and the object form of a lifecycle command (`devcontainer-reference.md:267`,
/// `parallel-lifecycle-script-execution.md:19`: "a unique name for the command").
/// `text` is the document as written, because the parsed value has already kept
/// only the last occurrence (as the reference's parser does, and as default mode
/// goes on doing). A duplicate anywhere else (the top level, `customizations`, …)
/// is not reported: the spec does not speak to it.
pub(crate) fn check_duplicate_keys(
    text: &str,
    lifecycle_properties: &[&str],
    check_features: bool,
    findings: Findings<'_>,
) -> Result<()> {
    for duplicate in crate::jsonc::duplicate_keys(text) {
        let [property] = duplicate.path.as_slice() else {
            continue;
        };
        let times = match duplicate.count {
            2 => "twice".to_string(),
            n => format!("{n} times"),
        };
        let problem = if check_features && property == "features" {
            format!(
                "`features`: the key {} appears {times}; Feature keys must be unique",
                shown(&Value::String(duplicate.key.clone()))
            )
        } else if lifecycle_properties.contains(&property.as_str()) {
            format!(
                "`{property}`: the command name {} appears {times}; parallel command names \
                 must be unique",
                shown(&Value::String(duplicate.key.clone()))
            )
        } else {
            continue;
        };
        findings.report(problem, "the last one is used, as the reference CLI does")?;
    }
    Ok(())
}

/// The checks a Feature's `devcontainer-feature.json` gets (#1024, #1025, #1030),
/// at the one place every consumer reads it (`features::parse_feature_metadata`).
/// `strictness` is the invocation's ([`Strictness::invocation`]): the Feature
/// reader is shared machinery the mode is not threaded to.
pub fn check_feature_metadata(text: &str, path: &Path, strictness: Strictness) -> Result<()> {
    let shown_path = crate::workspace::absolutize(path);
    let findings = Findings::new(&shown_path, strictness);
    check_duplicate_keys(text, FEATURE_LIFECYCLE_PROPERTIES, false, findings)?;
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) {
        check_lifecycle_entries(&obj, FEATURE_LIFECYCLE_PROPERTIES, findings)?;
        check_devcontainer_id(&obj, &FEATURE_DEVCONTAINER_ID_PROPERTIES, false, findings)?;
        check_object_mount_keys(&obj, findings)?;
    }
    Ok(())
}

/// The `devcontainer.json` properties that may use `${devcontainerId}`
/// (`devcontainer-id-variable.md:17`, `devcontainerjson-reference.md:161`).
pub const CONFIG_DEVCONTAINER_ID_PROPERTIES: [&str; 16] = [
    "name",
    "runArgs",
    "initializeCommand",
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
    "postAttachCommand",
    "workspaceFolder",
    "workspaceMount",
    "mounts",
    "containerEnv",
    "remoteEnv",
    "containerUser",
    "remoteUser",
    "customizations",
];

/// The Feature-metadata properties that may use `${devcontainerId}`
/// (`devcontainer-id-variable.md:17`, `devcontainer-features.md:115`).
pub const FEATURE_DEVCONTAINER_ID_PROPERTIES: [&str; 3] =
    ["entrypoint", "mounts", "customizations"];

const DEVCONTAINER_ID: &str = "${devcontainerId}";

/// `${devcontainerId}` in a property the spec does not list as supporting it (#1030).
///
/// "It should only be used in parts of the configuration and metadata that is not
/// used for building the image because that would otherwise prevent pre-building
/// the image at a time when the dev container's id is not known yet"
/// (`devcontainer-id-variable.md:17`, `devcontainer-features.md:115`), followed by
/// the closed lists above. The reference substitutes the variable wherever it
/// appears, and so does deacon by default, with one warning per property; strict
/// mode refuses it. Runs before substitution, on each document of the extends
/// chain and on each Feature's metadata. In a configuration only MODELLED
/// properties are scanned (`only_schema_properties`): an unknown top-level
/// property is already reported, and refused under `--strict` (#921).
fn check_devcontainer_id(
    obj: &Map<String, Value>,
    supporting: &[&str],
    only_schema_properties: bool,
    findings: Findings<'_>,
) -> Result<()> {
    fn first_use(value: &Value, at: String) -> Option<String> {
        match value {
            Value::String(text) if text.contains(DEVCONTAINER_ID) => Some(at),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .find_map(|(index, item)| first_use(item, format!("{at}[{index}]"))),
            Value::Object(map) => map
                .iter()
                .find_map(|(key, item)| first_use(item, format!("{at}.{key}"))),
            _ => None,
        }
    }
    for (property, value) in obj {
        if supporting.contains(&property.as_str())
            || (only_schema_properties
                && !crate::config::SCHEMA_TOP_LEVEL_PROPERTIES.contains(&property.as_str()))
        {
            continue;
        }
        // One finding per property: its first use names the offending value.
        if let Some(at) = first_use(value, property.clone()) {
            findings.report(
                format!(
                    "`{at}` uses {DEVCONTAINER_ID}, which the spec allows only in properties \
                     not used to build the image (devcontainer-id-variable.md)"
                ),
                "used as before; the reference CLI substitutes it wherever it appears",
            )?;
        }
    }
    Ok(())
}

/// Each entry of a lifecycle command's object (parallel) form must be a string or
/// an array of strings (#1025): `devContainer.base.schema.json:312-331` and the
/// same for every lifecycle property, `"additionalProperties": {"type": ["string",
/// "array"], "items": {"type": "string"}}`; `devcontainer-reference.md:267`,
/// `devcontainerjson-reference.md:109-112` (three forms, no nesting). Default mode
/// skips such an entry, as deacon always has
/// (`LifecycleCommandValue::from_json_value`), with this one warning; strict mode
/// refuses the configuration before any hook runs. A non-string array element is
/// already an error in both modes, and an empty string or array is schema-valid.
fn check_lifecycle_entries(
    obj: &Map<String, Value>,
    properties: &[&str],
    findings: Findings<'_>,
) -> Result<()> {
    for property in properties {
        let Some(Value::Object(commands)) = obj.get(*property) else {
            continue;
        };
        for (name, command) in commands {
            let problem = match command {
                Value::String(_) | Value::Array(_) => continue,
                Value::Object(_) => "nested command objects are not supported".to_string(),
                Value::Null => "expected a string or an array of strings, found null".to_string(),
                Value::Bool(_) => {
                    "expected a string or an array of strings, found a boolean".to_string()
                }
                Value::Number(_) => {
                    "expected a string or an array of strings, found a number".to_string()
                }
            };
            findings.report(
                format!("`{property}.{name}`: {problem}"),
                "the entry is skipped",
            )?;
        }
    }
    Ok(())
}

/// The post-substitution pass over the merged configuration.
pub(crate) fn check_substituted(config: &DevContainerConfig, findings: Findings<'_>) -> Result<()> {
    check_mount_types(config, findings)?;
    check_substituted_ports_and_host(config, findings)?;
    check_configuration_type(config, findings)?;
    check_wait_for(config, findings)?;
    Ok(())
}

/// Properties of another configuration type, and a `shutdownAction` value of
/// another type (#1023). The type is decided on the merged configuration, as `up`
/// and `build` decide it: a Compose configuration names `dockerComposeFile` and
/// `service` (`DevContainerConfig::uses_compose`); a `dockerComposeFile` without
/// `service` stays single-container. `image` beside a Dockerfile is checked per
/// document by `ConfigLoader::validate_config` (#1033, #1034).
///
/// Spec: `devcontainerjson-reference.md:36-51` (image / Dockerfile properties) and
/// `:52-60` (Compose properties); `:22` (`shutdownAction`: `stopContainer` for image
/// or Dockerfile, `stopCompose` for Compose). Schema
/// (`devContainer.base.schema.json`): `appPort`, `runArgs`, `workspaceMount` are
/// declared only in `nonComposeBase` (`:498`), so under the root's
/// `"unevaluatedProperties": false` (`:770`) a Compose document may not carry them;
/// `nonComposeBase.shutdownAction` is `enum ["none", "stopContainer"]` (`:524-529`)
/// and `composeContainer.shutdownAction` `enum ["none", "stopCompose"]` (`:688-693`).
fn check_configuration_type(config: &DevContainerConfig, findings: Findings<'_>) -> Result<()> {
    let compose = config.uses_compose();
    if compose {
        let authored = [
            ("appPort", config.app_port.is_some()),
            ("runArgs", config.run_args.is_some()),
            ("workspaceMount", config.workspace_mount.is_some()),
        ];
        for (property, _) in authored.iter().filter(|(_, set)| *set) {
            findings.report(
                format!(
                    "`{property}` applies only to image and Dockerfile configurations; this \
                     is a Docker Compose configuration"
                ),
                "ignored, as the reference CLI ignores it",
            )?;
        }
    }
    let wrong_type = match (config.shutdown_action.as_deref(), compose) {
        (Some("stopCompose"), false) => Some(("stopCompose", "a Docker Compose configuration")),
        (Some("stopContainer"), true) => {
            Some(("stopContainer", "an image or Dockerfile configuration"))
        }
        _ => None,
    };
    if let Some((action, valid_for)) = wrong_type {
        findings.report(
            format!("`shutdownAction`: \"{action}\" is only valid for {valid_for}"),
            KEPT,
        )?;
    }
    Ok(())
}

/// [`check_ports`] and [`check_host_requirements`] on the substituted values (#1110).
///
/// deacon substitutes these four properties as the reference does, so a template
/// the raw pass skipped is judged here by what it substituted to. Each property is
/// read as it would be written in JSON: the typed field, or the verbatim copy in
/// `extra` when the property did not type and was set aside (#916). A string that
/// still holds `${` after substitution (a `${containerEnv:…}` this pass does not
/// resolve) is still skipped.
fn check_substituted_ports_and_host(
    config: &DevContainerConfig,
    findings: Findings<'_>,
) -> Result<()> {
    fn written<T: serde::Serialize>(
        typed: Option<&T>,
        key: &str,
        config: &DevContainerConfig,
    ) -> Option<Value> {
        match typed {
            Some(value) => serde_json::to_value(value).ok(),
            None => config.extra.get(key).cloned(),
        }
    }
    let mut obj = Map::new();
    let properties = [
        (
            "forwardPorts",
            written(config.forward_ports.as_ref(), "forwardPorts", config),
        ),
        (
            "portsAttributes",
            written(config.ports_attributes.as_ref(), "portsAttributes", config),
        ),
        (
            "otherPortsAttributes",
            written(
                config.other_ports_attributes.as_ref(),
                "otherPortsAttributes",
                config,
            ),
        ),
        (
            "hostRequirements",
            written(
                config.host_requirements.as_ref(),
                "hostRequirements",
                config,
            ),
        ),
    ];
    for (key, value) in properties {
        if let Some(value) = value {
            obj.insert(key.to_string(), value);
        }
    }
    check_ports(&obj, findings)?;
    check_substituted_on_auto_forward(config, findings)?;
    if config.host_requirements_layers.is_empty() {
        return check_host_requirements(&obj, findings);
    }
    // An extends chain whose values held a template: the merged value is a computed
    // maximum, so judge each templated document's own substituted value instead. The
    // others were judged as written, in their own document.
    for layer in config
        .host_requirements_layers
        .iter()
        .filter(|layer| layer.templated)
    {
        let mut obj = Map::new();
        if let Ok(value) = serde_json::to_value(&layer.requirements) {
            obj.insert("hostRequirements".to_string(), value);
        }
        check_host_requirements(&obj, findings)?;
    }
    Ok(())
}

/// An `onAutoForward` template that substituted to no action (the schema's closed
/// enum, `devContainer.base.schema.json:102-109` and `:168-176`;
/// `devcontainerjson-reference.md:99`). A literal value outside the enum is a typing
/// error, reported when the document is typed; only a template reaches here as
/// [`OnAutoForward::Unresolved`], and it is judged once it holds no `${`.
fn check_substituted_on_auto_forward(
    config: &DevContainerConfig,
    findings: Findings<'_>,
) -> Result<()> {
    let expected = OnAutoForward::NAMES
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut entries: Vec<(String, &PortAttributes)> = config
        .ports_attributes
        .iter()
        .flatten()
        .map(|(port, entry)| (format!("portsAttributes.{port}"), entry))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.extend(
        config
            .other_ports_attributes
            .iter()
            .map(|entry| ("otherPortsAttributes".to_string(), entry)),
    );
    for (at, entry) in entries {
        if let Some(OnAutoForward::Unresolved(text)) = &entry.on_auto_forward {
            if !is_template(text) {
                findings.report(
                    format!(
                        "`{at}.onAutoForward`: {} is not one of {expected}",
                        shown(&Value::String(text.clone()))
                    ),
                    KEPT,
                )?;
            }
        }
    }
    Ok(())
}

/// `forwardPorts` strings, `portsAttributes.*.protocol`, `otherPortsAttributes`'
/// `protocol` and `onAutoForward` (#1019). Run on each raw document, where a
/// template is skipped rather than judged by its literal text, and again on the
/// substituted configuration (#1110), where it is judged by its value.
fn check_ports(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    // `forwardPorts` items: an integer, or a string matching `host:port`
    // (`devContainer.base.schema.json:77-92`; `devcontainerjson-reference.md:12`).
    if let Some(Value::Array(ports)) = obj.get("forwardPorts") {
        for (index, port) in ports.iter().enumerate() {
            if let Value::String(text) = port {
                if !is_template(text) && !is_host_port(text) {
                    findings.report(
                        format!(
                            "`forwardPorts[{index}]`: {} is neither a port number nor a \
                             \"host:port\" string",
                            shown(port)
                        ),
                        KEPT,
                    )?;
                }
            }
        }
    }
    // `protocol` is `enum ["http", "https"]` in both objects
    // (`devContainer.base.schema.json:137-143`, `:202-208`;
    // `devcontainerjson-reference.md:99`).
    if let Some(Value::Object(attributes)) = obj.get("portsAttributes") {
        for (port, entry) in attributes {
            if let Value::Object(entry) = entry {
                check_protocol(&format!("portsAttributes.{port}"), entry, findings)?;
            }
        }
    }
    if let Some(Value::Object(other)) = obj.get("otherPortsAttributes") {
        check_protocol("otherPortsAttributes", other, findings)?;
        // `otherPortsAttributes.onAutoForward` has no `openBrowserOnce`
        // (`devContainer.base.schema.json:168-176`), unlike `portsAttributes`'
        // (`:102-109`).
        if other.get("onAutoForward").and_then(Value::as_str) == Some("openBrowserOnce") {
            findings.report(
                "`otherPortsAttributes.onAutoForward`: \"openBrowserOnce\" is only valid in \
                 `portsAttributes`",
                KEPT,
            )?;
        }
    }
    Ok(())
}

fn check_protocol(at: &str, entry: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    if let Some(protocol @ Value::String(text)) = entry.get("protocol") {
        if !is_template(text) && text != "http" && text != "https" {
            findings.report(
                format!(
                    "`{at}.protocol`: {} is not one of \"http\", \"https\"",
                    shown(protocol)
                ),
                KEPT,
            )?;
        }
    }
    Ok(())
}

/// What default mode does with a key inside a closed object that a typed struct
/// does not model.
const IGNORED: &str = "ignored; the reference CLI does not check it either";

/// Report each key of `object` at `at` that `allowed` does not name (#1022).
fn check_keys(
    at: &str,
    object: &Map<String, Value>,
    allowed: &[&str],
    suffix: &str,
    default_effect: &str,
    findings: Findings<'_>,
) -> Result<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            findings.report(
                format!("unknown property `{at}.{key}`; {suffix}"),
                default_effect,
            )?;
        }
    }
    Ok(())
}

/// The schema's size pattern for `memory`, `storage` and `gpu.memory`,
/// `^\d+([tgmk]b)?$` (`devContainer.base.schema.json:444`, `:449`, `:476`).
fn is_size(value: &str) -> bool {
    let digits = value
        .strip_suffix("tb")
        .or_else(|| value.strip_suffix("gb"))
        .or_else(|| value.strip_suffix("mb"))
        .or_else(|| value.strip_suffix("kb"))
        .unwrap_or(value);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// An `integer` with `minimum: 1` (`cpus`, `gpu.cores`).
fn check_count(at: &str, value: &Value, findings: Findings<'_>) -> Result<()> {
    match value {
        Value::Number(n) if n.as_u64().is_some_and(|n| n >= 1) => Ok(()),
        Value::String(text) if is_template(text) => Ok(()),
        Value::Number(_) | Value::String(_) => findings.report(
            format!("`{at}`: {} is not an integer of at least 1", shown(value)),
            KEPT,
        ),
        // Any other type is a typing error, reported by the typing step.
        _ => Ok(()),
    }
}

/// A string matching the size pattern (`memory`, `storage`, `gpu.memory`).
fn check_size(at: &str, value: &Value, findings: Findings<'_>) -> Result<()> {
    match value {
        Value::String(text) if is_template(text) || is_size(text) => Ok(()),
        Value::String(_) => findings.report(
            format!(
                "`{at}`: {} does not match ^\\d+([tgmk]b)?$ (use a lowercase tb/gb/mb/kb \
                 suffix)",
                shown(value)
            ),
            KEPT,
        ),
        Value::Number(_) => findings.report(
            format!(
                "`{at}`: {} is a number; the schema wants a string matching \
                 ^\\d+([tgmk]b)?$, such as \"{}\"",
                shown(value),
                shown(value)
            ),
            KEPT,
        ),
        _ => Ok(()),
    }
}

/// `hostRequirements` values (#1020) and its closed keys (#1022):
/// `devContainer.base.schema.json:434-487` — `cpus` `integer`, `minimum: 1`;
/// `memory`/`storage` the size pattern; the `gpu` object's `cores` and `memory`
/// the same, `"additionalProperties": false` (`:481`); `hostRequirements` itself
/// `"unevaluatedProperties": false` (`:486`). Prose:
/// `devcontainerjson-reference.md:89-91`, `gpu-host-requirement.md:28`. The
/// `gpu` value's own shape (boolean, `"optional"` or object) is checked where it
/// is read (`GpuRequirement::from_config`). As for [`check_ports`], a `${…}` value
/// is skipped in the raw pass and judged after substitution (#1110).
fn check_host_requirements(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    let Some(Value::Object(requirements)) = obj.get("hostRequirements") else {
        return Ok(());
    };
    const SCHEMA: &str = "the dev container schema does not allow it";
    check_keys(
        "hostRequirements",
        requirements,
        &["cpus", "memory", "storage", "gpu"],
        SCHEMA,
        IGNORED,
        findings,
    )?;
    if let Some(cpus) = requirements.get("cpus") {
        check_count("hostRequirements.cpus", cpus, findings)?;
    }
    for key in ["memory", "storage"] {
        if let Some(size) = requirements.get(key) {
            check_size(&format!("hostRequirements.{key}"), size, findings)?;
        }
    }
    if let Some(Value::Object(gpu)) = requirements.get("gpu") {
        check_keys(
            "hostRequirements.gpu",
            gpu,
            &["cores", "memory"],
            SCHEMA,
            IGNORED,
            findings,
        )?;
        if let Some(cores) = gpu.get("cores") {
            check_count("hostRequirements.gpu.cores", cores, findings)?;
        }
        if let Some(memory) = gpu.get("memory") {
            check_size("hostRequirements.gpu.memory", memory, findings)?;
        }
    }
    Ok(())
}

/// Unknown keys inside the other objects the schema closes (#1022):
/// `otherPortsAttributes` (`devContainer.base.schema.json:219`), each `secrets`
/// entry (`:71`) and the secret names themselves (`patternProperties`
/// `^[a-zA-Z_][a-zA-Z0-9_]*$`, `:56`, `:75`; `declarative-secrets.md:29`), and the
/// object form of a `mounts` entry (`Mount`, `:705-729`). `portsAttributes`
/// entries are NOT closed by the schema (`:93-163`) and stay free-form. Key names
/// are never substituted, so this runs on the raw documents.
fn check_closed_objects(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    const SCHEMA: &str = "the dev container schema does not allow it";
    if let Some(Value::Object(other)) = obj.get("otherPortsAttributes") {
        check_keys(
            "otherPortsAttributes",
            other,
            &[
                "onAutoForward",
                "elevateIfNeeded",
                "label",
                "requireLocalPort",
                "protocol",
            ],
            SCHEMA,
            IGNORED,
            findings,
        )?;
    }
    if let Some(Value::Object(secrets)) = obj.get("secrets") {
        for (name, entry) in secrets {
            if !is_env_var_name(name) {
                findings.report(
                    format!(
                        "`secrets`: {} is not a valid environment variable name \
                         (^[a-zA-Z_][a-zA-Z0-9_]*$)",
                        shown(&Value::String(name.clone()))
                    ),
                    KEPT,
                )?;
            }
            if let Value::Object(entry) = entry {
                check_keys(
                    &format!("secrets.{name}"),
                    entry,
                    &["description", "documentationUrl"],
                    SCHEMA,
                    IGNORED,
                    findings,
                )?;
            }
        }
    }
    check_object_mount_keys(obj, findings)?;
    Ok(())
}

/// An object-form mount may carry only `type`, `source` and `target`
/// (`devContainer.base.schema.json`, `Mount`; the Feature schema uses the same
/// definition). The reference's `generateMountCommand` drops any other key, so
/// does deacon by default (`mount::convert_object_mount_to_string`) — and a
/// dropped `readonly` leaves the mount WRITABLE, which is what the default-mode
/// warning says. `--strict` refuses it. The string form keeps every option.
fn check_object_mount_keys(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    if let Some(Value::Array(mounts)) = obj.get("mounts") {
        for (index, mount) in mounts.iter().enumerate() {
            if let Value::Object(mount) = mount {
                let effect = if mount.get("readonly").and_then(Value::as_bool) == Some(true) {
                    "dropped, as the reference CLI does, so the mount is WRITABLE"
                } else {
                    "dropped, as the reference CLI does"
                };
                check_keys(
                    &format!("mounts[{index}]"),
                    mount,
                    &["type", "source", "target"],
                    "the object form allows only type, source and target; write the mount as \
                     a string (\"type=bind,source=…,target=…,readonly\") to keep other options",
                    effect,
                    findings,
                )?;
            }
        }
    }
    Ok(())
}

/// The `build` object (#1021): `devContainer.base.schema.json:549-573` (`dockerfile`
/// and `context` strings, `"unevaluatedProperties": false`) with `buildOptions`
/// (`:611-640`: `target` string, `args` an object of strings, `cacheFrom` a string
/// or an array of strings, `options` an array of strings); prose
/// `devcontainerjson-reference.md:41-46`. `build` is raw JSON, so the typing step
/// never looked inside it, and `build_resolution` silently ignores a sub-key of the
/// wrong type. `build.options` is not checked here: a wrong shape is already an
/// error in both modes (#492, #1037). Types do not change on substitution, so this
/// runs on the raw documents.
fn check_build(obj: &Map<String, Value>, findings: Findings<'_>) -> Result<()> {
    let Some(Value::Object(build)) = obj.get("build") else {
        return Ok(());
    };
    const KEYS: &[&str] = &[
        "dockerfile",
        "context",
        "target",
        "args",
        "cacheFrom",
        "options",
    ];
    for (key, value) in build {
        if !KEYS.contains(&key.as_str()) {
            let hint = KEYS
                .iter()
                .find(|known| known.eq_ignore_ascii_case(key))
                .map(|known| format!("did you mean `build.{known}`?"))
                .unwrap_or_else(|| "the dev container schema does not allow it".to_string());
            findings.report(
                format!("`build.{key}`: unknown property; {hint}"),
                "ignored, as the reference CLI ignores it",
            )?;
            continue;
        }
        match key.as_str() {
            "dockerfile" | "context" | "target" if !value.is_string() => findings.report(
                format!("`build.{key}`: expected a string, found {}", shown(value)),
                "ignored",
            )?,
            "args" => match value {
                Value::Object(args) => {
                    for (name, arg) in args {
                        if !arg.is_string() {
                            findings.report(
                                format!(
                                    "`build.args.{name}`: expected a string, found {}",
                                    shown(arg)
                                ),
                                "passed to the build as written",
                            )?;
                        }
                    }
                }
                other => findings.report(
                    format!(
                        "`build.args`: expected an object of strings, found {}",
                        shown(other)
                    ),
                    "ignored",
                )?,
            },
            "cacheFrom" => {
                let valid = match value {
                    Value::String(_) => true,
                    Value::Array(entries) => entries.iter().all(Value::is_string),
                    _ => false,
                };
                if !valid {
                    findings.report(
                        format!(
                            "`build.cacheFrom`: expected a string or an array of strings, found {}",
                            shown(value)
                        ),
                        "what is not a string is ignored",
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `^[a-zA-Z_][a-zA-Z0-9_]*$`.
fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The object form of a `mounts` entry is the schema's `Mount`, whose `type` is
/// `enum ["bind", "volume"]` (`devContainer.base.schema.json:705-729`); any other
/// type is written as a mount string (`mounts` items are `anyOf [Mount, string]`,
/// `:236-248`). Checked after substitution: deacon substitutes `mounts` (#1019).
fn check_mount_types(config: &DevContainerConfig, findings: Findings<'_>) -> Result<()> {
    for (index, mount) in config.mounts.iter().flatten().enumerate() {
        let Some(mount_type @ Value::String(text)) = mount.as_object().and_then(|m| m.get("type"))
        else {
            continue;
        };
        if text != "bind" && text != "volume" {
            findings.report(
                format!(
                    "`mounts[{index}].type`: {} is not \"bind\" or \"volume\" in the object \
                     form; write it as a mount string",
                    shown(mount_type)
                ),
                "passed to Docker as written, as the reference CLI does",
            )?;
        }
    }
    Ok(())
}

/// The schema's `waitFor` enum (`devContainer.base.schema.json:412-421`), which has
/// no `postAttachCommand`.
pub const WAIT_FOR_VALUES: &[&str] = &[
    "initializeCommand",
    "onCreateCommand",
    "updateContentCommand",
    "postCreateCommand",
    "postStartCommand",
];

/// Under `--strict`, refuse a `waitFor` outside the schema's enum at load, before
/// any container work (#1019). Default mode warns where the value is used
/// (`lifecycle::wait_for_phase_with`), once, so nothing is reported here.
fn check_wait_for(config: &DevContainerConfig, findings: Findings<'_>) -> Result<()> {
    if !findings.strictness().is_strict() {
        return Ok(());
    }
    if let Some(wait_for) = config.wait_for.as_deref() {
        if let Err(error) =
            crate::lifecycle::wait_for_phase_with(Some(wait_for), Strictness::Strict)
        {
            let detail = match &error {
                DeaconError::Config(ConfigError::Validation { message }) => message.clone(),
                other => other.to_string(),
            };
            return findings.report(detail, KEPT);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::ConfigLoader;

    /// Capture the WARN lines `f` logs.
    pub(crate) fn capturing_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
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
        let result = tracing::subscriber::with_default(subscriber, f);
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let warnings = out
            .lines()
            .filter(|l| l.contains("WARN"))
            .map(str::to_string)
            .collect();
        (result, warnings)
    }

    /// Load `text` as `.devcontainer/devcontainer.json` through both passes (the
    /// raw documents and the substituted configuration), capturing the warnings.
    pub(crate) fn load(
        text: &str,
        strictness: Strictness,
    ) -> (Result<DevContainerConfig>, Vec<String>) {
        let dir = tempfile::TempDir::new().unwrap();
        let config_dir = dir.path().join(".devcontainer");
        std::fs::create_dir_all(&config_dir).unwrap();
        let path = config_dir.join("devcontainer.json");
        std::fs::write(&path, text).unwrap();
        capturing_warnings(|| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(ConfigLoader::load_with_substitution(
                    &path,
                    dir.path(),
                    strictness,
                ))
                .map(|(config, _)| config)
        })
    }

    /// Default mode: loads, with exactly one warning, containing `needle`. Strict
    /// mode: fails, naming `needle`. Returns the default-mode configuration.
    pub(crate) fn one_warning_then_rejected(text: &str, needle: &str) -> DevContainerConfig {
        let (config, warnings) = load(text, Strictness::Reference);
        let config = config.unwrap_or_else(|e| panic!("default mode must load: {e}"));
        assert_eq!(warnings.len(), 1, "{needle}: {warnings:#?}");
        assert!(warnings[0].contains(needle), "{needle}: {warnings:#?}");
        let (strict, _) = load(text, Strictness::Strict);
        let message = strict.expect_err("strict mode must reject").to_string();
        assert!(message.contains(needle), "{message}");
        assert!(
            message.contains("rejected because strict mode is on"),
            "{message}"
        );
        config
    }

    /// Loads cleanly in both modes, with no warning.
    pub(crate) fn accepted_silently(text: &str) -> DevContainerConfig {
        let (strict, warnings) = load(text, Strictness::Strict);
        strict.unwrap_or_else(|e| panic!("strict mode must accept {text}: {e}"));
        assert!(warnings.is_empty(), "{warnings:#?}");
        let (config, warnings) = load(text, Strictness::Reference);
        assert!(warnings.is_empty(), "{warnings:#?}");
        config.unwrap()
    }

    #[test]
    fn closed_enums_and_patterns_warn_by_default_and_are_rejected_when_strict() {
        // #1019, one value at a time.
        let config = one_warning_then_rejected(
            r#"{"image": "a", "forwardPorts": [3000], "portsAttributes": {"3000": {"protocol": "tcp"}}}"#,
            "`portsAttributes.3000.protocol`: \"tcp\" is not one of \"http\", \"https\"",
        );
        // Kept as written.
        assert_eq!(
            config.ports_attributes()["3000"].protocol.as_deref(),
            Some("tcp")
        );
        one_warning_then_rejected(
            r#"{"image": "a", "otherPortsAttributes": {"protocol": "udp"}}"#,
            "`otherPortsAttributes.protocol`: \"udp\"",
        );
        let config = one_warning_then_rejected(
            r#"{"image": "a", "otherPortsAttributes": {"onAutoForward": "openBrowserOnce"}}"#,
            "`otherPortsAttributes.onAutoForward`: \"openBrowserOnce\" is only valid in `portsAttributes`",
        );
        assert!(config.other_ports_attributes.is_some());
        for (port, index) in [
            ("\"3000\"", 0),
            ("\"Localhost:3000\"", 0),
            ("\"db:abc\"", 0),
        ] {
            let config = one_warning_then_rejected(
                &format!(r#"{{"image": "a", "forwardPorts": [{port}, 3001]}}"#),
                &format!(
                    "`forwardPorts[{index}]`: {port} is neither a port number nor a \"host:port\" string"
                ),
            );
            assert_eq!(config.forward_ports().len(), 2);
        }
        let config = one_warning_then_rejected(
            r#"{"image": "a", "mounts": ["type=tmpfs,target=/x", {"type": "tmpfs", "target": "/t"}]}"#,
            "`mounts[1].type`: \"tmpfs\" is not \"bind\" or \"volume\" in the object form; write it as a mount string",
        );
        assert_eq!(config.mounts.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn wait_for_post_attach_is_rejected_at_load_only_when_strict() {
        // Default mode says nothing at load: the one warning is given where the value
        // is used (`lifecycle::wait_for_phase_with`).
        let (config, warnings) = load(
            r#"{"image": "a", "waitFor": "postAttachCommand"}"#,
            Strictness::Reference,
        );
        assert_eq!(
            config.unwrap().wait_for.as_deref(),
            Some("postAttachCommand")
        );
        assert!(warnings.is_empty(), "{warnings:#?}");
        let (strict, _) = load(
            r#"{"image": "a", "waitFor": "postAttachCommand"}"#,
            Strictness::Strict,
        );
        let message = strict.unwrap_err().to_string();
        assert!(
            message.contains("`waitFor`: \"postAttachCommand\" is not one of initializeCommand"),
            "{message}"
        );
        // An unknown value is refused at load too, with the error the use site gives.
        let (strict, _) = load(
            r#"{"image": "a", "waitFor": "neverCommand"}"#,
            Strictness::Strict,
        );
        assert!(
            strict
                .unwrap_err()
                .to_string()
                .contains("Invalid waitFor value 'neverCommand'")
        );
        // The use site: one warning by default, an error when strict.
        let (phase, warnings) = capturing_warnings(|| {
            crate::lifecycle::wait_for_phase_with(Some("postAttachCommand"), Strictness::Reference)
        });
        assert_eq!(phase.unwrap(), crate::lifecycle::LifecyclePhase::PostAttach);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            crate::lifecycle::wait_for_phase_with(Some("postAttachCommand"), Strictness::Strict)
                .is_err()
        );
    }

    #[test]
    fn schema_valid_port_and_mount_values_are_accepted_in_both_modes() {
        accepted_silently(
            r#"{"image": "a", "forwardPorts": [3000, "db:5432", "my-host:1"],
                "waitFor": "postStartCommand",
                "portsAttributes": {"3000": {"protocol": "https", "onAutoForward": "openBrowserOnce"},
                                    "db:5432": {"protocol": "http"}},
                "otherPortsAttributes": {"onAutoForward": "silent", "protocol": "http"},
                "mounts": [{"type": "bind", "source": "/a", "target": "/b"},
                           {"type": "volume", "source": "v", "target": "/v"},
                           "type=tmpfs,target=/x"]}"#,
        );
    }

    #[test]
    fn a_template_is_judged_after_substitution() {
        let var = "DEACON_TEST_1019_MOUNT_TYPE";
        // A mount type is substituted by deacon, so `${localEnv:...}` is checked on
        // what it becomes.
        let text = format!(
            r#"{{"image": "a", "mounts": [{{"type": "${{localEnv:{var}}}", "target": "/t"}}],
                "portsAttributes": {{"3000": {{"protocol": "${{localEnv:{var}}}"}}}},
                "forwardPorts": [3000]}}"#
        );
        // Unset: substitutes to "", which is not a mount type. The `protocol` template
        // is substituted too (#1110), to "", which is not a protocol.
        let (config, warnings) = load(&text, Strictness::Reference);
        config.unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:#?}");
        assert!(
            warnings[0].contains("`mounts[0].type`: \"\""),
            "{warnings:#?}"
        );
        assert!(
            warnings[1].contains("`portsAttributes.3000.protocol`: \"\" is not one of"),
            "{warnings:#?}"
        );
    }

    /// #1110: deacon substitutes `forwardPorts`, `portsAttributes`,
    /// `otherPortsAttributes` and `hostRequirements`, so a template in them is judged
    /// by what it substitutes to. `DEACON_TEST_1110_UNSET` is never set, so
    /// `${localEnv:DEACON_TEST_1110_UNSET}` substitutes to "".
    #[test]
    fn port_and_host_requirement_templates_are_judged_after_substitution() {
        const UNSET: &str = "${localEnv:DEACON_TEST_1110_UNSET}";
        for (text, needle) in [
            (
                format!(r#"{{"image": "a", "forwardPorts": ["{UNSET}"]}}"#),
                "`forwardPorts[0]`: \"\" is neither a port number nor a \"host:port\" string",
            ),
            (
                format!(
                    r#"{{"image": "a", "forwardPorts": [3000],
                        "portsAttributes": {{"3000": {{"protocol": "{UNSET}ftp"}}}}}}"#
                ),
                "`portsAttributes.3000.protocol`: \"ftp\" is not one of",
            ),
            (
                format!(r#"{{"image": "a", "otherPortsAttributes": {{"protocol": "{UNSET}"}}}}"#),
                "`otherPortsAttributes.protocol`: \"\" is not one of",
            ),
            (
                format!(r#"{{"image": "a", "hostRequirements": {{"memory": "{UNSET}4GB"}}}}"#),
                "`hostRequirements.memory`: \"4GB\" does not match",
            ),
            (
                format!(r#"{{"image": "a", "hostRequirements": {{"cpus": "{UNSET}2"}}}}"#),
                "`hostRequirements.cpus`: \"2\" is not an integer of at least 1",
            ),
            (
                format!(
                    r#"{{"image": "a", "hostRequirements": {{"gpu": {{"memory": "{UNSET}"}}}}}}"#
                ),
                "`hostRequirements.gpu.memory`: \"\" does not match",
            ),
        ] {
            one_warning_then_rejected(&text, needle);
        }
        // A template that substitutes to a schema-valid value passes in both modes.
        let config = accepted_silently(&format!(
            r#"{{"image": "a", "forwardPorts": ["db{UNSET}:3000"],
                "portsAttributes": {{"db:3000": {{"protocol": "{UNSET}https"}}}},
                "otherPortsAttributes": {{"protocol": "http{UNSET}"}},
                "hostRequirements": {{"memory": "{UNSET}4gb", "gpu": {{"memory": "8gb{UNSET}"}}}}}}"#
        ));
        assert_eq!(
            config.forward_ports(),
            &[crate::config::PortSpec::String("db:3000".to_string())]
        );
        // What this pass does not resolve (`${containerEnv:…}`) is still not judged.
        accepted_silently(
            r#"{"image": "a", "forwardPorts": ["${containerEnv:PORT}"],
                "hostRequirements": {"memory": "${containerEnv:MEM}"}}"#,
        );
    }

    /// `onAutoForward` is a closed enum, typed at load; a template in it is valid or
    /// not only once substituted, as the reference substitutes the whole document
    /// before anything reads it. `DEACON_TEST_OAF_UNSET` is never set.
    #[test]
    fn an_on_auto_forward_template_is_judged_after_substitution() {
        use crate::config::OnAutoForward;
        const UNSET: &str = "${localEnv:DEACON_TEST_OAF_UNSET}";
        let document = |ports: &str, other: &str| {
            format!(
                r#"{{"image": "a", "forwardPorts": [3000],
                    "portsAttributes": {{"3000": {{"onAutoForward": "{ports}", "label": "web"}}}},
                    "otherPortsAttributes": {{"onAutoForward": "{other}"}}}}"#
            )
        };
        // A valid result: no warning in default mode, accepted when strict, typed.
        let config = accepted_silently(&document(
            &format!("{UNSET}openBrowserOnce"),
            &format!("silent{UNSET}"),
        ));
        let port = &config.ports_attributes()["3000"];
        assert_eq!(port.on_auto_forward, Some(OnAutoForward::OpenBrowserOnce));
        assert_eq!(port.label.as_deref(), Some("web"));
        assert_eq!(
            config
                .other_ports_attributes
                .as_ref()
                .unwrap()
                .on_auto_forward,
            Some(OnAutoForward::Silent)
        );

        // An invalid result: one finding, the substituted value kept as written.
        let config = one_warning_then_rejected(
            &document(&format!("{UNSET}bogus"), "silent"),
            "`portsAttributes.3000.onAutoForward`: \"bogus\" is not one of",
        );
        let written = serde_json::to_value(&config.ports_attributes()["3000"]).unwrap();
        assert_eq!(written["onAutoForward"], "bogus");
        assert_eq!(written["label"], "web");
        one_warning_then_rejected(
            &document("notify", &format!("{UNSET}bogus")),
            "`otherPortsAttributes.onAutoForward`: \"bogus\" is not one of",
        );
        one_warning_then_rejected(
            &document("notify", &format!("{UNSET}openBrowserOnce")),
            "`otherPortsAttributes.onAutoForward`: \"openBrowserOnce\" is only valid in",
        );

        // What this pass does not resolve (`${containerEnv:…}`) is not judged.
        accepted_silently(&document("${containerEnv:OAF}", "${containerEnv:OAF}"));
    }

    #[test]
    fn host_requirements_values_are_checked_against_the_schema() {
        // #1020: a table of values. Schema-invalid ones warn once by default and are
        // rejected when strict; the value is kept as written.
        for (property, value, needle) in [
            (
                "cpus",
                "\"2\"",
                "`hostRequirements.cpus`: \"2\" is not an integer of at least 1",
            ),
            (
                "cpus",
                "\"two\"",
                "`hostRequirements.cpus`: \"two\" is not an integer",
            ),
            (
                "cpus",
                "0",
                "`hostRequirements.cpus`: 0 is not an integer of at least 1",
            ),
            (
                "cpus",
                "2.5",
                "`hostRequirements.cpus`: 2.5 is not an integer",
            ),
            (
                "memory",
                "\"4GB\"",
                "`hostRequirements.memory`: \"4GB\" does not match ^\\d+([tgmk]b)?$ (use a lowercase tb/gb/mb/kb suffix)",
            ),
            (
                "memory",
                "\"4 gb\"",
                "`hostRequirements.memory`: \"4 gb\" does not match",
            ),
            (
                "memory",
                "\"1GiB\"",
                "`hostRequirements.memory`: \"1GiB\" does not match",
            ),
            (
                "storage",
                "\"32GB\"",
                "`hostRequirements.storage`: \"32GB\" does not match",
            ),
            (
                "memory",
                "4096",
                "`hostRequirements.memory`: 4096 is a number",
            ),
            (
                "gpu",
                r#"{"cores": 0}"#,
                "`hostRequirements.gpu.cores`: 0 is not an integer of at least 1",
            ),
            (
                "gpu",
                r#"{"memory": "8GB"}"#,
                "`hostRequirements.gpu.memory`: \"8GB\" does not match",
            ),
        ] {
            let text =
                format!(r#"{{"image": "a", "hostRequirements": {{"{property}": {value}}}}}"#);
            let config = one_warning_then_rejected(&text, needle);
            assert!(config.host_requirements.is_some(), "{text}");
        }
        // Schema-valid values pass in both modes.
        accepted_silently(
            r#"{"image": "a", "hostRequirements": {"cpus": 2, "memory": "4gb", "storage": "32gb",
                "gpu": {"cores": 1, "memory": "8gb"}}}"#,
        );
        accepted_silently(
            r#"{"image": "a", "hostRequirements": {"memory": "1024", "gpu": "optional"}}"#,
        );
        // A template is judged by what it substitutes to (#1110): see
        // `port_and_host_requirement_templates_are_judged_after_substitution`.
    }

    /// The default-mode warning for an object-form `readonly` says the mount is
    /// writable, because deacon drops the key exactly as the reference does; a
    /// dropped key that is not `readonly: true` does not say so.
    #[test]
    fn object_mount_readonly_warning_says_the_mount_is_writable() {
        let (config, warnings) = load(
            r#"{"image": "a", "mounts": [{"type": "bind", "source": "/a", "target": "/b", "readonly": true}]}"#,
            Strictness::Reference,
        );
        config.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains("dropped, as the reference CLI does, so the mount is WRITABLE"),
            "{warnings:#?}"
        );
        let (config, warnings) = load(
            r#"{"image": "a", "mounts": [{"type": "bind", "source": "/a", "target": "/b", "consistency": "cached"}]}"#,
            Strictness::Reference,
        );
        config.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(!warnings[0].contains("WRITABLE"), "{warnings:#?}");
    }

    /// A Feature's object-form mount is held to the same keys.
    #[test]
    fn feature_metadata_object_mount_keys_are_checked() {
        let text = r#"{"id": "f", "version": "1.0.0",
            "mounts": [{"type": "volume", "source": "c", "target": "/c", "readonly": true}]}"#;
        let path = std::path::Path::new("/tmp/f/devcontainer-feature.json");
        let ((), warnings) = capturing_warnings(|| {
            check_feature_metadata(text, path, Strictness::Reference).unwrap()
        });
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains("`mounts[0].readonly`"),
            "{warnings:#?}"
        );
        let message = check_feature_metadata(text, path, Strictness::Strict)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("rejected because strict mode is on"),
            "{message}"
        );
    }

    #[test]
    fn unknown_keys_in_closed_nested_objects_warn_by_default_and_are_rejected_when_strict() {
        // #1022, one row at a time.
        let config = one_warning_then_rejected(
            r#"{"image": "a", "hostRequirements": {"cpu": 4}}"#,
            "unknown property `hostRequirements.cpu`; the dev container schema does not allow it",
        );
        assert!(config.host_requirements.is_some());
        one_warning_then_rejected(
            r#"{"image": "a", "hostRequirements": {"gpu": {"core": 2}}}"#,
            "unknown property `hostRequirements.gpu.core`",
        );
        one_warning_then_rejected(
            r#"{"image": "a", "otherPortsAttributes": {"onAutoFoward": "silent"}}"#,
            "unknown property `otherPortsAttributes.onAutoFoward`",
        );
        one_warning_then_rejected(
            r#"{"image": "a", "secrets": {"TOKEN": {"docUrl": "https://x"}}}"#,
            "unknown property `secrets.TOKEN.docUrl`",
        );
        let config = one_warning_then_rejected(
            r#"{"image": "a", "secrets": {"my-token": {}}}"#,
            "`secrets`: \"my-token\" is not a valid environment variable name (^[a-zA-Z_][a-zA-Z0-9_]*$)",
        );
        assert!(
            config
                .secrets
                .as_ref()
                .is_some_and(|s| s.contains_key("my-token"))
        );
        let config = one_warning_then_rejected(
            r#"{"image": "a", "mounts": [{"type": "bind", "source": "/a", "target": "/b", "readonly": true}]}"#,
            "unknown property `mounts[0].readonly`; the object form allows only type, source and target; write the mount as a string (\"type=bind,source=…,target=…,readonly\") to keep other options",
        );
        // Nothing dropped or changed by default.
        assert_eq!(
            config.mounts.as_ref().unwrap()[0]["readonly"],
            serde_json::json!(true)
        );
        // Control arms: `portsAttributes` entries are not closed by the schema, and
        // the string form of a mount keeps Docker's vocabulary.
        accepted_silently(
            r#"{"image": "a", "forwardPorts": [3000],
                "portsAttributes": {"3000": {"somethingNew": 1, "label": "x"}},
                "otherPortsAttributes": {"onAutoForward": "silent", "label": "l",
                    "elevateIfNeeded": false, "requireLocalPort": true, "protocol": "https"},
                "secrets": {"_TOKEN_1": {"description": "d", "documentationUrl": "https://x"}},
                "mounts": ["type=bind,source=/a,target=/b,readonly,consistency=cached"]}"#,
        );
    }

    #[test]
    fn the_build_object_is_checked_against_the_schema() {
        // #1021.
        let config = one_warning_then_rejected(
            r#"{"build": {"dockerFile": "Dockerfile"}}"#,
            "`build.dockerFile`: unknown property; did you mean `build.dockerfile`?",
        );
        // Kept as written: still no Dockerfile, as today.
        assert!(!config.is_dockerfile_config());
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "cacheTo": "x"}}"#,
            "`build.cacheTo`: unknown property; the dev container schema does not allow it",
        );
        let config = one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "args": {"A": 1, "B": "b"}}}"#,
            "`build.args.A`: expected a string, found 1",
        );
        assert_eq!(
            config.build.as_ref().unwrap()["args"]["A"],
            serde_json::json!(1)
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "args": ["A=1"]}}"#,
            "`build.args`: expected an object of strings, found [\"A=1\"]",
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "context": ["..", "x"]}}"#,
            "`build.context`: expected a string, found [\"..\",\"x\"]",
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "context": 3}}"#,
            "`build.context`: expected a string, found 3",
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "target": true}}"#,
            "`build.target`: expected a string, found true",
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": 7}}"#,
            "`build.dockerfile`: expected a string, found 7",
        );
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D", "cacheFrom": ["a", 1]}}"#,
            "`build.cacheFrom`: expected a string or an array of strings, found [\"a\",1]",
        );
        // Schema-valid: every key, templates included.
        accepted_silently(
            r#"{"build": {"dockerfile": "D", "context": "..", "target": "dev",
                "args": {"A": "1", "W": "${localWorkspaceFolderBasename}"},
                "cacheFrom": ["a", "b"], "options": ["--network=host"]}}"#,
        );
        accepted_silently(r#"{"build": {"dockerfile": "D", "cacheFrom": "a"}}"#);
    }

    #[test]
    fn properties_of_another_configuration_type_warn_by_default_and_are_rejected_when_strict() {
        // #1023.
        const COMPOSE: &str = r#""dockerComposeFile": "compose.yml", "service": "app""#;
        for (property, value) in [
            ("runArgs", r#"["--cap-add=SYS_PTRACE"]"#),
            ("appPort", "3000"),
            ("workspaceMount", r#""type=bind,source=/a,target=/w""#),
        ] {
            let config = one_warning_then_rejected(
                &format!(r#"{{{COMPOSE}, "{property}": {value}}}"#),
                &format!(
                    "`{property}` applies only to image and Dockerfile configurations; this is \
                     a Docker Compose configuration"
                ),
            );
            assert!(config.uses_compose());
        }
        let config = one_warning_then_rejected(
            r#"{"image": "a", "shutdownAction": "stopCompose"}"#,
            "`shutdownAction`: \"stopCompose\" is only valid for a Docker Compose configuration",
        );
        assert_eq!(config.shutdown_action.as_deref(), Some("stopCompose"));
        one_warning_then_rejected(
            r#"{"build": {"dockerfile": "D"}, "shutdownAction": "stopCompose"}"#,
            "`shutdownAction`: \"stopCompose\" is only valid for a Docker Compose configuration",
        );
        one_warning_then_rejected(
            &format!(r#"{{{COMPOSE}, "shutdownAction": "stopContainer"}}"#),
            "`shutdownAction`: \"stopContainer\" is only valid for an image or Dockerfile \
             configuration",
        );
        // `image` beside `build.dockerfile`, already refused by `validate_config`.
        one_warning_then_rejected(
            r#"{"image": "a", "build": {"dockerfile": "D"}}"#,
            "`image` and `build.dockerfile` are both set",
        );
        // Control arms.
        accepted_silently(r#"{"image": "a", "shutdownAction": "none", "runArgs": ["--init"]}"#);
        accepted_silently(&format!(
            r#"{{{COMPOSE}, "shutdownAction": "none", "workspaceFolder": "/w"}}"#
        ));
        accepted_silently(&format!(
            r#"{{{COMPOSE}, "shutdownAction": "stopCompose"}}"#
        ));
        accepted_silently(r#"{"image": "a", "shutdownAction": "stopContainer"}"#);
        // A `dockerComposeFile` without `service` is single-container.
        accepted_silently(r#"{"image": "a", "dockerComposeFile": "c.yml", "runArgs": []}"#);
    }

    #[test]
    fn duplicate_feature_keys_and_command_names_warn_by_default_and_are_rejected_when_strict() {
        // #1024.
        let features = r#"{"image": "a", "features": {
            "ghcr.io/example/features/tool:1": {"version": "18"},
            "ghcr.io/example/features/tool:1": {"flag": false}}}"#;
        let config = one_warning_then_rejected(
            features,
            "`features`: the key \"ghcr.io/example/features/tool:1\" appears twice; Feature keys \
             must be unique",
        );
        // Last-wins, as today.
        assert_eq!(
            config.features.as_ref().unwrap()["ghcr.io/example/features/tool:1"],
            serde_json::json!({"flag": false})
        );
        let commands = r#"{"image": "a",
            "postCreateCommand": {"deps": "npm ci", "deps": "pip install -r requirements.txt"}}"#;
        let config = one_warning_then_rejected(
            commands,
            "`postCreateCommand`: the command name \"deps\" appears twice; parallel command names \
             must be unique",
        );
        assert_eq!(
            config.post_create_command,
            Some(serde_json::json!({"deps": "pip install -r requirements.txt"}))
        );
        one_warning_then_rejected(
            r#"{"image": "a", "initializeCommand": {"a": "x", "a": "y", "a": "z"}}"#,
            "`initializeCommand`: the command name \"a\" appears 3 times",
        );
        // Control arms: a duplicate top-level key, one inside `customizations`, and a
        // repeated key deeper in a Feature's options stay silent last-wins.
        let config = accepted_silently(
            r#"{"image": "a", "name": "one", "name": "two",
                "customizations": {"x": 1, "x": 2},
                "features": {"ghcr.io/example/features/tool:1": {"v": "1", "v": "2"}}}"#,
        );
        assert_eq!(config.name.as_deref(), Some("two"));
    }

    #[test]
    fn a_feature_metadata_file_is_checked_for_duplicate_command_names() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-feature.json");
        std::fs::write(
            &path,
            r#"{"id": "tool", "version": "1.0.0",
                "postStartCommand": {"svc": "a", "svc": "b"}, "options": {"o": {"type": "string", "default": "x"}}}"#,
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let (result, warnings) =
            capturing_warnings(|| check_feature_metadata(&text, &path, Strictness::Reference));
        result.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains("`postStartCommand`: the command name \"svc\" appears twice"),
            "{warnings:#?}"
        );
        let err = check_feature_metadata(&text, &path, Strictness::Strict).unwrap_err();
        assert!(err.to_string().contains("appears twice"), "{err}");
        // The parsed metadata is unchanged: last wins.
        let metadata = crate::features::parse_feature_metadata(&path).unwrap();
        assert_eq!(
            metadata.post_start_command,
            Some(serde_json::json!({"svc": "b"}))
        );
    }

    #[test]
    fn lifecycle_object_entries_that_are_not_commands_warn_by_default_and_are_rejected_when_strict()
    {
        // #1025.
        for (value, needle) in [
            (
                "null",
                "`postCreateCommand.x`: expected a string or an array of strings, found null",
            ),
            (
                "3",
                "`postCreateCommand.x`: expected a string or an array of strings, found a number",
            ),
            (
                "true",
                "`postCreateCommand.x`: expected a string or an array of strings, found a boolean",
            ),
            (
                "{}",
                "`postCreateCommand.x`: nested command objects are not supported",
            ),
            (
                r#"{"y": "cmd"}"#,
                "`postCreateCommand.x`: nested command objects are not supported",
            ),
        ] {
            let text =
                format!(r#"{{"image": "a", "postCreateCommand": {{"a": "true", "x": {value}}}}}"#);
            let config = one_warning_then_rejected(&text, needle);
            // Default mode skips the entry, as before, and keeps the other one.
            let parsed = crate::container_lifecycle::LifecycleCommandValue::from_json_value(
                config.post_create_command.as_ref().unwrap(),
            )
            .unwrap()
            .unwrap();
            let crate::container_lifecycle::LifecycleCommandValue::Parallel(entries) = parsed
            else {
                panic!("expected the object form");
            };
            assert_eq!(entries.keys().collect::<Vec<_>>(), ["a"]);
        }
        one_warning_then_rejected(
            r#"{"image": "a", "initializeCommand": {"h": 1}}"#,
            "`initializeCommand.h`: expected a string or an array of strings, found a number",
        );
        // Schema-valid entries, the empty ones included.
        accepted_silently(
            r#"{"image": "a", "postStartCommand": {"s": "x", "e": "", "a": ["ls", "-l"], "z": []},
                "onCreateCommand": "echo", "updateContentCommand": ["a", "b"]}"#,
        );
        // A Feature's hooks.
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-feature.json");
        let text = r#"{"id": "t", "version": "1.0.0", "onCreateCommand": {"n": null}}"#;
        let (result, warnings) =
            capturing_warnings(|| check_feature_metadata(text, &path, Strictness::Reference));
        result.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains("`onCreateCommand.n`: expected a string"),
            "{warnings:#?}"
        );
        assert!(check_feature_metadata(text, &path, Strictness::Strict).is_err());
    }

    #[test]
    fn devcontainer_id_outside_the_supporting_properties_warns_by_default_and_is_rejected_when_strict()
     {
        // #1030. Each supporting property passes in both modes.
        accepted_silently(
            r#"{"image": "a", "name": "n-${devcontainerId}", "runArgs": ["--label=${devcontainerId}"],
                "initializeCommand": "echo ${devcontainerId}",
                "onCreateCommand": {"a": "echo ${devcontainerId}"},
                "updateContentCommand": ["echo", "${devcontainerId}"],
                "postCreateCommand": "echo ${devcontainerId}", "postStartCommand": "echo ${devcontainerId}",
                "postAttachCommand": "echo ${devcontainerId}",
                "workspaceFolder": "/w/${devcontainerId}",
                "workspaceMount": "type=bind,source=/a,target=/w/${devcontainerId}",
                "mounts": ["type=volume,source=v-${devcontainerId},target=/v"],
                "containerEnv": {"ID": "${devcontainerId}"}, "remoteEnv": {"ID": "${devcontainerId}"},
                "containerUser": "u${devcontainerId}", "remoteUser": "u${devcontainerId}",
                "customizations": {"x": {"y": "${devcontainerId}"}}}"#,
        );
        for (text, needle) in [
            (
                r#"{"build": {"dockerfile": "D", "args": {"CACHE_KEY": "${devcontainerId}"}}}"#,
                "`build.args.CACHE_KEY` uses ${devcontainerId}, which the spec allows only in \
                 properties not used to build the image (devcontainer-id-variable.md)",
            ),
            (
                r#"{"image": "img-${devcontainerId}"}"#,
                "`image` uses ${devcontainerId}",
            ),
            (
                r#"{"build": {"dockerfile": "D", "target": "t${devcontainerId}"}}"#,
                "`build.target` uses ${devcontainerId}",
            ),
            (
                r#"{"image": "a", "features": {"ghcr.io/x/y/z:1": {"opt": "${devcontainerId}"}}}"#,
                "`features.ghcr.io/x/y/z:1.opt` uses ${devcontainerId}",
            ),
            (
                r#"{"dockerComposeFile": ["a.yml", "b-${devcontainerId}.yml"], "service": "s"}"#,
                "`dockerComposeFile[1]` uses ${devcontainerId}",
            ),
        ] {
            let config = one_warning_then_rejected(text, needle);
            // Substituted as today where deacon substitutes at load (Feature options
            // are resolved later, as before).
            if !text.contains("features") {
                let rendered = serde_json::to_string(&config).unwrap();
                assert!(!rendered.contains("${devcontainerId}"), "{rendered}");
            }
        }
        // Feature metadata: `entrypoint` passes, `containerEnv` is flagged.
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-feature.json");
        let ok = r#"{"id": "t", "version": "1.0.0", "entrypoint": "/e ${devcontainerId}",
            "mounts": [{"type": "volume", "source": "v-${devcontainerId}", "target": "/v"}]}"#;
        let (result, warnings) =
            capturing_warnings(|| check_feature_metadata(ok, &path, Strictness::Strict));
        result.unwrap();
        assert!(warnings.is_empty(), "{warnings:#?}");
        let flagged =
            r#"{"id": "t", "version": "1.0.0", "containerEnv": {"K": "${devcontainerId}"}}"#;
        let (result, warnings) =
            capturing_warnings(|| check_feature_metadata(flagged, &path, Strictness::Reference));
        result.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains("`containerEnv.K` uses ${devcontainerId}"),
            "{warnings:#?}"
        );
        assert!(check_feature_metadata(flagged, &path, Strictness::Strict).is_err());
    }

    #[test]
    fn host_port_pattern() {
        assert!(is_host_port("localhost:3000"));
        assert!(is_host_port("db:5432"));
        assert!(is_host_port("my-host-1:1"));
        assert!(!is_host_port("3000"));
        assert!(!is_host_port("Localhost:3000"));
        assert!(!is_host_port("db:abc"));
        assert!(!is_host_port("db:123456"));
        assert!(!is_host_port(":3000"));
        assert!(!is_host_port("a:b:3000"));
    }
}

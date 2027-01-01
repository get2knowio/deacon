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
//!   properties deacon substitutes (`mounts`) and for the checks that need the whole
//!   chain.

use std::path::Path;

use serde_json::{Map, Value};

use crate::config::DevContainerConfig;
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
    Ok(())
}

/// The post-substitution pass over the merged configuration.
pub(crate) fn check_substituted(config: &DevContainerConfig, findings: Findings<'_>) -> Result<()> {
    check_mount_types(config, findings)?;
    check_wait_for(config, findings)?;
    Ok(())
}

/// `forwardPorts` strings, `portsAttributes.*.protocol`, `otherPortsAttributes`'
/// `protocol` and `onAutoForward` (#1019). deacon does not substitute these
/// properties, so a template is skipped rather than judged by its literal text.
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
        // Unset: substitutes to "", which is not a mount type. The `protocol`
        // template is not substituted by deacon, so it is not judged.
        one_warning_then_rejected(&text, "`mounts[0].type`: \"\"");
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

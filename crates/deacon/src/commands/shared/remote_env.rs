use anyhow::Result;
use deacon_core::IndexMap;
use deacon_core::config::DevContainerConfig;
use deacon_core::errors::DeaconError;

/// The `remoteEnv` half of a lifecycle hook's environment: the CLI's `--remote-env`,
/// then the configuration's `remoteEnv` (image metadata included) over it.
///
/// The reference's own layering, `{...shellEnv, ...cliRemoteEnv, ...config.remoteEnv}`
/// (`probeRemoteEnv` in `src/spec-common/injectHeadless.ts`), minus the probed shell
/// environment, which the lifecycle runner lays underneath. So a configuration that
/// sets a name WINS over `--remote-env` for the same name — measured at oracle 0.92.0
/// on `run-user-commands` and at 0.93.0 on `set-up` (#976). A `remoteEnv` value
/// authored as `null` is the string `"null"`, as the reference's interpolation makes
/// it (#932).
///
/// `run-user-commands` and `set-up` both build their hooks' environment from this, so
/// the two cannot drift apart again: `set-up` used to hand its hooks `containerEnv`
/// with `--remote-env` over it and no `remoteEnv` at all (#957, #976).
pub(crate) fn hook_remote_env(
    config: &DevContainerConfig,
    cli_remote_env: &IndexMap<String, String>,
) -> IndexMap<String, String> {
    let mut env = cli_remote_env.clone();
    for (name, value) in config.remote_env() {
        env.insert(
            name.clone(),
            deacon_core::config::remote_env_value(value.as_deref()),
        );
    }
    env
}

/// Parsed and normalized remote environment variable from CLI input.
///
/// Validates env var entries provided via `--remote-env` / `--env`.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedRemoteEnv {
    pub name: String,
    pub value: String,
}

impl NormalizedRemoteEnv {
    /// Parse and validate a remote env string from CLI.
    ///
    /// Expected format: `NAME=value`
    ///
    /// Returns error if format is invalid (missing =).
    pub fn parse(env_str: &str) -> Result<Self> {
        let parts: Vec<&str> = env_str.splitn(2, '=').collect();

        if parts.len() != 2 {
            return Err(
                DeaconError::Config(deacon_core::errors::ConfigError::Validation {
                    message: format!(
                        "Invalid remote-env format: '{}'. Expected: NAME=value",
                        env_str
                    ),
                })
                .into(),
            );
        }

        Ok(Self {
            name: parts[0].to_string(),
            value: parts[1].to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #976: the configuration's `remoteEnv` is laid over `--remote-env`, and
    /// `containerEnv` is no part of it.
    #[test]
    fn hook_remote_env_lays_the_configuration_over_the_cli() {
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "containerEnv": { "CE": "ce" },
            "remoteEnv": { "BOTH": "config", "RE": "re", "NULLED": null }
        }))
        .unwrap();
        let cli: IndexMap<String, String> = [
            ("BOTH".to_string(), "cli".to_string()),
            ("CLIONLY".to_string(), "x".to_string()),
        ]
        .into_iter()
        .collect();
        let env = hook_remote_env(&config, &cli);
        let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                ("BOTH", "config"),
                ("CLIONLY", "x"),
                ("RE", "re"),
                ("NULLED", "null")
            ]
        );
    }

    #[test]
    fn parses_valid_remote_env() {
        let env = NormalizedRemoteEnv::parse("FOO=bar").unwrap();
        assert_eq!(env.name, "FOO");
        assert_eq!(env.value, "bar");
    }

    #[test]
    fn preserves_empty_value() {
        let env = NormalizedRemoteEnv::parse("EMPTY=").unwrap();
        assert_eq!(env.name, "EMPTY");
        assert_eq!(env.value, "");
    }

    #[test]
    fn rejects_missing_equals() {
        let err = NormalizedRemoteEnv::parse("INVALID").unwrap_err();
        assert!(
            err.downcast_ref::<DeaconError>().is_some(),
            "expected DeaconError validation failure, got {}",
            err
        );
    }
}

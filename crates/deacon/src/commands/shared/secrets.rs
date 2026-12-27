//! `--secrets-file` values for the lifecycle hooks, shared by `up` and
//! `run-user-commands`.
//!
//! The reference CLI hands a hook `{ ...remoteEnv, ...secrets }`
//! (`spec-common/injectHeadless.ts`, `runLifecycleCommand`; the dotfiles installer
//! does the same in `dotfiles.ts`), so a secret wins over EVERY other source of a
//! name: the configuration's `remoteEnv`, `--remote-env`, `containerEnv` and the
//! probed shell environment. Measured at oracle 0.93.0 with `run-user-commands`: a
//! secret named like a `remoteEnv` entry, a `--remote-env` value, a `containerEnv`
//! entry and `HOME` replaced all four in the hook's environment, and the hook's
//! echo of the value was printed as `********` (#1003).
//!
//! The values are also published to the process redaction registry, so host logs
//! and the streamed hook output mask them. `--no-redact` skips that, which is how
//! the debugging escape hatch surfaces the raw values.

use deacon_core::IndexMap;
use deacon_core::redaction::{RedactionConfig, SecretRegistry};
use deacon_core::secrets::SecretsCollection;

/// The secrets a lifecycle hook receives, in a stable (name-sorted) order.
///
/// Registers every value into `registry` first when `redaction` is enabled.
/// `None` (no `--secrets-file`) yields an empty map and registers nothing.
pub fn lifecycle_secrets(
    secrets: Option<&SecretsCollection>,
    redaction: &RedactionConfig,
    registry: &SecretRegistry,
) -> IndexMap<String, String> {
    let Some(secrets) = secrets else {
        return IndexMap::new();
    };
    if redaction.enabled {
        secrets.register_into(registry);
    }
    let mut pairs: Vec<(String, String)> = secrets
        .as_env_vars()
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs.into_iter().collect()
}

/// Lay `secrets` over `env`: a secret REPLACES any value `env` already holds for
/// its name — the reference's `{ ...remoteEnv, ...secrets }`.
pub fn overlay_secrets(env: &mut IndexMap<String, String>, secrets: &IndexMap<String, String>) {
    for (name, value) in secrets {
        env.insert(name.clone(), value.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn collection(json: &str) -> (tempfile::TempDir, SecretsCollection) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("secrets.json");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(json.as_bytes())
            .unwrap();
        let secrets = SecretsCollection::load_from_files(&[path]).unwrap();
        (dir, secrets)
    }

    #[test]
    fn a_secret_replaces_an_existing_value_and_adds_new_names() {
        let (_dir, secrets) = collection(r#"{"BOTH": "from-secret-1", "NEW": "from-secret-2"}"#);
        let registry = SecretRegistry::new();
        let lifecycle = lifecycle_secrets(Some(&secrets), &RedactionConfig::default(), &registry);

        let mut env: IndexMap<String, String> = IndexMap::new();
        env.insert("BOTH".into(), "from-remote-env".into());
        env.insert("KEEP".into(), "untouched".into());
        overlay_secrets(&mut env, &lifecycle);

        assert_eq!(env["BOTH"], "from-secret-1");
        assert_eq!(env["NEW"], "from-secret-2");
        assert_eq!(env["KEEP"], "untouched");
    }

    #[test]
    fn values_are_registered_only_when_redaction_is_enabled() {
        let (_dir, secrets) = collection(r#"{"S": "sentinel-value-0001"}"#);

        let registry = SecretRegistry::new();
        lifecycle_secrets(Some(&secrets), &RedactionConfig::default(), &registry);
        assert!(
            !registry
                .redact_text("x sentinel-value-0001 y")
                .contains("sentinel")
        );

        let registry = SecretRegistry::new();
        lifecycle_secrets(Some(&secrets), &RedactionConfig::disabled(), &registry);
        assert!(
            registry
                .redact_text("x sentinel-value-0001 y")
                .contains("sentinel")
        );
    }

    #[test]
    fn no_secrets_file_is_an_empty_overlay() {
        let registry = SecretRegistry::new();
        assert!(lifecycle_secrets(None, &RedactionConfig::default(), &registry).is_empty());
    }
}

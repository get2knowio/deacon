//! OCI registry authentication

use base64::Engine;
use std::collections::HashMap;
use tracing::debug;

use super::credentials::CredentialEnv;
use crate::redaction;

/// Authentication credentials for registry access
///
/// `Debug` is implemented by hand and prints `********` in place of every secret.
#[derive(Clone, PartialEq)]
pub enum RegistryCredentials {
    /// No authentication
    None,
    /// Basic authentication with username and password
    Basic { username: String, password: String },
    /// Bearer token authentication
    Bearer { token: String },
    /// An identity (refresh) token: `auths[<registry>].identitytoken` in Docker's
    /// `config.json`, or a credential helper answering `Username: "<token>"`.
    ///
    /// It is never sent to the registry itself. On a `Bearer` challenge it is
    /// exchanged at the token service with an OAuth2 `refresh_token` grant, as the
    /// reference CLI does.
    IdentityToken { token: String },
}

impl std::fmt::Debug for RegistryCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const REDACTED: &str = crate::redaction::REDACTION_PLACEHOLDER;
        match self {
            RegistryCredentials::None => f.write_str("None"),
            RegistryCredentials::Basic { username, .. } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &REDACTED)
                .finish(),
            RegistryCredentials::Bearer { .. } => {
                f.debug_struct("Bearer").field("token", &REDACTED).finish()
            }
            RegistryCredentials::IdentityToken { .. } => f
                .debug_struct("IdentityToken")
                .field("token", &REDACTED)
                .finish(),
        }
    }
}

impl RegistryCredentials {
    /// Create an Authorization header value
    pub fn to_auth_header(&self) -> Option<String> {
        match self {
            RegistryCredentials::None => None,
            RegistryCredentials::Basic { username, password } => {
                let credentials = format!("{}:{}", username, password);
                let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
                Some(format!("Basic {}", encoded))
            }
            RegistryCredentials::Bearer { token } => Some(format!("Bearer {}", token)),
            RegistryCredentials::IdentityToken { .. } => None,
        }
    }
}

/// Registry authentication configuration
#[derive(Debug, Clone)]
pub struct RegistryAuth {
    /// Default credentials to use for all registries
    pub default_credentials: RegistryCredentials,
    /// Registry-specific credentials
    pub registry_credentials: HashMap<String, RegistryCredentials>,
}

impl RegistryAuth {
    /// Create a new empty registry auth configuration
    pub fn new() -> Self {
        Self {
            default_credentials: RegistryCredentials::None,
            registry_credentials: HashMap::new(),
        }
    }

    /// Get credentials for a specific registry
    pub fn get_credentials(&self, registry: &str) -> &RegistryCredentials {
        self.registry_credentials
            .get(registry)
            .unwrap_or(&self.default_credentials)
    }

    /// Set credentials for a specific registry
    pub fn set_credentials(&mut self, registry: String, credentials: RegistryCredentials) {
        self.registry_credentials.insert(registry, credentials);
    }

    /// Set default credentials
    pub fn set_default_credentials(&mut self, credentials: RegistryCredentials) {
        self.default_credentials = credentials;
    }

    /// Load authentication from environment variables
    ///
    /// This function loads authentication credentials from environment variables with the following priority:
    /// 1. `DEACON_REGISTRY_TOKEN` - Bearer token authentication (highest priority)
    /// 2. `DEACON_REGISTRY_USER` + `DEACON_REGISTRY_PASS` - Basic authentication
    ///
    /// # Security Notes
    /// - All sensitive values (tokens, passwords) are automatically added to the global redaction registry
    /// - Redacted values will not appear in logs, error messages, or any output
    /// - This prevents accidental leakage of credentials in debugging or error scenarios
    pub fn load_from_env(
        &mut self,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.load_from(&CredentialEnv::Process)
    }

    /// [`Self::load_from_env`], reading `env` instead of the process environment.
    ///
    /// An empty value counts as unset, as it does for every credential variable
    /// [`CredentialEnv::var`] reads.
    pub fn load_from(
        &mut self,
        env: &CredentialEnv,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Check for token authentication first
        if let Some(token) = env.var("DEACON_REGISTRY_TOKEN") {
            debug!("Found DEACON_REGISTRY_TOKEN environment variable");
            // Add token to redaction registry
            redaction::add_global_secret(&token);
            self.set_default_credentials(RegistryCredentials::Bearer { token });
            return Ok(());
        }

        // Check for basic authentication
        if let (Some(username), Some(password)) = (
            env.var("DEACON_REGISTRY_USER"),
            env.var("DEACON_REGISTRY_PASS"),
        ) {
            debug!("Found DEACON_REGISTRY_USER and DEACON_REGISTRY_PASS environment variables");
            // Add password to redaction registry
            redaction::add_global_secret(&password);
            self.set_default_credentials(RegistryCredentials::Basic { username, password });
        }

        Ok(())
    }
}

impl Default for RegistryAuth {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redaction::global_registry;

    #[test]
    fn load_from_env_registers_token_for_redaction() {
        let token = "synthetic-registry-token-019abcdef";
        temp_env::with_vars(
            [
                ("DEACON_REGISTRY_TOKEN", Some(token)),
                ("DEACON_REGISTRY_USER", None::<&str>),
                ("DEACON_REGISTRY_PASS", None::<&str>),
            ],
            || {
                let mut auth = RegistryAuth::new();
                auth.load_from_env().expect("env auth should load");
                let redacted = global_registry().redact_text(&format!("tok={token}"));
                // Avoid interpolating the secret/redacted text into assert
                // messages — CodeQL treats that as cleartext logging.
                assert!(
                    redacted.contains("********"),
                    "redaction placeholder missing"
                );
                assert!(
                    !redacted.contains(token),
                    "token still visible after redaction"
                );
            },
        );
    }

    #[test]
    fn load_from_env_registers_password_for_redaction() {
        let password = "synthetic-registry-pass-019wxyz";
        temp_env::with_vars(
            [
                ("DEACON_REGISTRY_TOKEN", None::<&str>),
                ("DEACON_REGISTRY_USER", Some("env-user")),
                ("DEACON_REGISTRY_PASS", Some(password)),
            ],
            || {
                let mut auth = RegistryAuth::new();
                auth.load_from_env().expect("env auth should load");
                let redacted = global_registry().redact_text(&format!("pw={password}"));
                assert!(
                    redacted.contains("********"),
                    "redaction placeholder missing"
                );
                assert!(
                    !redacted.contains(password),
                    "password still visible after redaction"
                );
            },
        );
    }
}

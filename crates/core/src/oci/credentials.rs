//! Per-registry credential resolution: the sources the reference CLI reads.
//!
//! Ported from `@devcontainers/cli` 0.92.0 (`dist/spec-node/devContainersSpecCLI.js`,
//! the functions behind `getCredential`: the `DEVCONTAINERS_OCI_AUTH` lookup, the
//! docker-config reader and the credential-helper runner). The reference tries, for
//! one registry, and stops at the first that yields a credential:
//!
//! 1. `DEVCONTAINERS_OCI_AUTH` — `registry|user|token` entries separated by commas.
//! 2. `$DOCKER_CONFIG/config.json` (else `~/.docker/config.json`):
//!    `credHelpers[registry]`, else `credsStore`, and then `auths[registry]`
//!    (whose `identitytoken`, when present, is a refresh token).
//! 3. When that file is absent, or defines none of those three keys, the platform
//!    default helper: `pass` (else `secret`) on Linux, `wincred`, `osxkeychain`.
//! 4. `GITHUB_TOKEN`, for `ghcr.io` only, unless `GITHUB_HOST` names another host.
//!
//! deacon's own `DEACON_REGISTRY_*` default (see [`super::auth::RegistryAuth`]) sits
//! between 2 and 3: the per-registry sources a user configured win over it, as a
//! per-registry `auths` entry always has, and it wins over the two implicit
//! fallbacks. The split is [`CredentialResolver::resolve_configured`] and
//! [`CredentialResolver::resolve_fallback`]; the client composes them.
//!
//! Every source is best-effort, as in the reference: a malformed `config.json`, a
//! missing home directory, or a helper that is absent, fails, times out or prints
//! something other than JSON is logged and the search moves on. Nothing here fails
//! a command.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

use super::auth::RegistryCredentials;
use crate::redaction;

/// How long one `docker-credential-<helper> get` may take before it is abandoned.
///
/// The reference sets no bound. A helper that prompts (a locked keychain, a `pass`
/// store waiting for a GPG passphrase) would otherwise hang the command forever;
/// thirty seconds is long enough for a person to answer a prompt.
pub const CREDENTIAL_HELPER_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the resolver reads environment variables from.
///
/// Production reads the process environment. Tests inject a fixed map, so no test
/// has to mutate (or depend on) the real environment — including `PATH`, which the
/// resolver uses to find credential helpers.
#[derive(Clone, Default)]
pub enum CredentialEnv {
    /// `std::env::var`.
    #[default]
    Process,
    /// A fixed set of variables; anything not in it is unset.
    Fixed(HashMap<String, String>),
}

/// Names only: a fixed environment holds credential values (`GITHUB_TOKEN`,
/// `DEVCONTAINERS_OCI_AUTH`, …) that must never reach a log through `{:?}`.
impl std::fmt::Debug for CredentialEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredentialEnv::Process => f.write_str("Process"),
            CredentialEnv::Fixed(vars) => {
                let mut names: Vec<&str> = vars.keys().map(String::as_str).collect();
                names.sort_unstable();
                f.debug_tuple("Fixed").field(&names).finish()
            }
        }
    }
}

impl CredentialEnv {
    /// An environment in which nothing is set: no credential source, no `HOME`, no
    /// `PATH`. For tests that build a real client and must not read the host's
    /// credential setup.
    pub fn empty() -> Self {
        Self::Fixed(HashMap::new())
    }

    /// A fixed environment from `(name, value)` pairs.
    pub fn fixed<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Self::Fixed(
            vars.into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        )
    }

    /// The variable's value, with an empty value treated as unset (the reference
    /// tests each of these variables for truthiness, so `""` never counts).
    pub fn var(&self, name: &str) -> Option<String> {
        let value = match self {
            CredentialEnv::Process => std::env::var(name).ok(),
            CredentialEnv::Fixed(vars) => vars.get(name).cloned(),
        };
        value.filter(|v| !v.is_empty())
    }
}

/// The parts of Docker's `config.json` that carry registry credentials.
#[derive(Default, Deserialize)]
struct DockerConfig {
    auths: Option<HashMap<String, DockerConfigAuth>>,
    #[serde(rename = "credHelpers")]
    cred_helpers: Option<HashMap<String, String>>,
    #[serde(rename = "credsStore")]
    creds_store: Option<String>,
}

impl DockerConfig {
    /// Does the file configure any credential source at all? The reference only
    /// tries the platform default helper when it does not.
    fn defines_any_source(&self) -> bool {
        self.cred_helpers.as_ref().is_some_and(|h| !h.is_empty())
            || self.creds_store.as_ref().is_some_and(|s| !s.is_empty())
            || self.auths.as_ref().is_some_and(|a| !a.is_empty())
    }
}

/// One `auths` entry. Deliberately not `Debug`: every field but `username` is a
/// credential.
#[derive(Deserialize)]
struct DockerConfigAuth {
    auth: Option<String>,
    username: Option<String>,
    password: Option<String>,
    identitytoken: Option<String>,
}

/// What reading the docker config produced. Read once per resolver.
enum DockerConfigState {
    /// No file (or no directory to look in). The platform default helper applies.
    Absent,
    /// The file exists but could not be read or parsed. Logged once; the reference
    /// then skips the platform default helper too.
    Unreadable,
    /// Parsed.
    Loaded { path: PathBuf, config: DockerConfig },
}

/// Output of `docker-credential-<helper> get`. Not `Debug`: it holds the secret.
#[derive(Deserialize)]
struct HelperResponse {
    #[serde(rename = "Username")]
    username: Option<String>,
    #[serde(rename = "Secret")]
    secret: Option<String>,
}

/// Resolves credentials for one registry from the reference CLI's sources.
pub struct CredentialResolver {
    env: CredentialEnv,
    helper_timeout: Duration,
    docker_config: tokio::sync::OnceCell<DockerConfigState>,
}

/// Without the parsed docker config: its `auths` entries are credentials.
impl std::fmt::Debug for CredentialResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let docker_config = match self.docker_config.get() {
            None => "not read",
            Some(DockerConfigState::Absent) => "absent",
            Some(DockerConfigState::Unreadable) => "unreadable",
            Some(DockerConfigState::Loaded { .. }) => "loaded",
        };
        f.debug_struct("CredentialResolver")
            .field("env", &self.env)
            .field("helper_timeout", &self.helper_timeout)
            .field("docker_config", &docker_config)
            .finish()
    }
}

impl CredentialResolver {
    /// A resolver reading `env`, with the default helper timeout.
    pub fn new(env: CredentialEnv) -> Self {
        Self {
            env,
            helper_timeout: CREDENTIAL_HELPER_TIMEOUT,
            docker_config: tokio::sync::OnceCell::new(),
        }
    }

    /// A resolver reading the process environment.
    pub fn from_process_env() -> Self {
        Self::new(CredentialEnv::Process)
    }

    /// Override how long a credential helper may run.
    pub fn with_helper_timeout(mut self, timeout: Duration) -> Self {
        self.helper_timeout = timeout;
        self
    }

    /// The sources a user configured for this registry: `DEVCONTAINERS_OCI_AUTH`,
    /// then the docker config's `credHelpers`/`credsStore` helper and `auths` entry.
    ///
    /// `registry` is the registry authority (`host[:port]`, lowercased), which is the
    /// key the reference looks up (`ociRef.registry`).
    pub async fn resolve_configured(&self, registry: &str) -> Option<RegistryCredentials> {
        if let Some(credentials) = self.lookup_devcontainers_oci_auth(registry) {
            return Some(credentials);
        }
        self.lookup_docker_config(registry).await
    }

    /// The implicit fallbacks, tried only when nothing else matched: the platform
    /// default credential helper (when the docker config defines no source), then
    /// `GITHUB_TOKEN` for `ghcr.io`.
    pub async fn resolve_fallback(&self, registry: &str) -> Option<RegistryCredentials> {
        let platform_helper_applies = match self.docker_config().await {
            DockerConfigState::Absent => true,
            DockerConfigState::Unreadable => false,
            DockerConfigState::Loaded { config, .. } => !config.defines_any_source(),
        };
        if platform_helper_applies {
            if let Some(helper) = self.platform_default_helper().await {
                debug!("Invoking platform default credential helper '{}'", helper);
                if let Some(credentials) = self.run_helper(helper, registry).await {
                    debug!("Found auth from platform default credential helper");
                    return Some(credentials);
                }
            }
        }
        self.lookup_github_token(registry)
    }

    /// `DEVCONTAINERS_OCI_AUTH=registry|user|token[,registry|user|token…]`.
    ///
    /// The first entry whose registry field equals `registry` is used, as in the
    /// reference. The token is everything after the second `|` (the reference keeps
    /// only the third `|`-field, which would truncate a token containing `|`).
    fn lookup_devcontainers_oci_auth(&self, registry: &str) -> Option<RegistryCredentials> {
        let value = self.env.var("DEVCONTAINERS_OCI_AUTH")?;
        let entry = value
            .split(',')
            .find(|entry| entry.split('|').next() == Some(registry))?;
        let mut fields = entry.splitn(3, '|').skip(1);
        match (fields.next(), fields.next()) {
            (Some(username), Some(password)) if !password.is_empty() => {
                debug!(
                    "Using match from DEVCONTAINERS_OCI_AUTH for registry '{}'",
                    registry
                );
                redaction::add_global_secret(password);
                Some(RegistryCredentials::Basic {
                    username: username.to_string(),
                    password: password.to_string(),
                })
            }
            _ => {
                warn!(
                    "DEVCONTAINERS_OCI_AUTH entry for registry '{}' is not 'registry|user|token'; ignoring it",
                    registry
                );
                None
            }
        }
    }

    /// `GITHUB_TOKEN` for `ghcr.io`, unless `GITHUB_HOST` names a host other than
    /// `github.com` (a GitHub Enterprise token is not valid on ghcr.io). The
    /// reference sends it with the literal username `USERNAME`.
    fn lookup_github_token(&self, registry: &str) -> Option<RegistryCredentials> {
        if registry != "ghcr.io" {
            return None;
        }
        let token = self.env.var("GITHUB_TOKEN")?;
        if let Some(host) = self.env.var("GITHUB_HOST") {
            debug!("Environment GITHUB_HOST is set to '{}'", host);
            if host != "github.com" {
                return None;
            }
        }
        debug!("Using environment GITHUB_TOKEN for auth to ghcr.io");
        redaction::add_global_secret(&token);
        Some(RegistryCredentials::Basic {
            username: "USERNAME".to_string(),
            password: token,
        })
    }

    async fn lookup_docker_config(&self, registry: &str) -> Option<RegistryCredentials> {
        let DockerConfigState::Loaded { path, config } = self.docker_config().await else {
            return None;
        };

        let helper = match config
            .cred_helpers
            .as_ref()
            .and_then(|helpers| helpers.get(registry))
        {
            Some(helper) => {
                debug!(
                    "Found credential helper '{}' in '{}' for registry '{}'",
                    helper,
                    path.display(),
                    registry
                );
                Some(helper.as_str())
            }
            None => config
                .creds_store
                .as_deref()
                .filter(|store| !store.is_empty())
                .inspect(|store| debug!("Invoking credsStore credential helper '{}'", store)),
        };
        if let Some(helper) = helper {
            if let Some(credentials) = self.run_helper(helper, registry).await {
                return Some(credentials);
            }
        }

        let entry = config.auths.as_ref()?.get(registry)?;
        debug!(
            "Found auths entry in '{}' for registry '{}'",
            path.display(),
            registry
        );
        credentials_from_auth_entry(registry, entry)
    }

    async fn docker_config(&self) -> &DockerConfigState {
        self.docker_config
            .get_or_init(|| async { self.read_docker_config().await })
            .await
    }

    /// `$DOCKER_CONFIG/config.json`, else `<home>/.docker/config.json`.
    fn docker_config_path(&self) -> Option<PathBuf> {
        if let Some(dir) = self.env.var("DOCKER_CONFIG") {
            debug!("Environment DOCKER_CONFIG is set to '{}'", dir);
            return Some(Path::new(&dir).join("config.json"));
        }
        match self.env.var("HOME").or_else(|| self.env.var("USERPROFILE")) {
            Some(home) => Some(Path::new(&home).join(".docker").join("config.json")),
            None => {
                warn!(
                    "Neither HOME nor USERPROFILE is set and DOCKER_CONFIG is unset; not reading a docker config.json for registry credentials"
                );
                None
            }
        }
    }

    async fn read_docker_config(&self) -> DockerConfigState {
        let Some(path) = self.docker_config_path() else {
            return DockerConfigState::Absent;
        };
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!("Docker config.json not found at: {}", path.display());
                return DockerConfigState::Absent;
            }
            Err(e) => {
                warn!(
                    "Failed to read docker config.json at '{}': {}; continuing without its registry credentials",
                    path.display(),
                    e
                );
                return DockerConfigState::Unreadable;
            }
        };
        let parsed = String::from_utf8(bytes)
            .map_err(|e| e.to_string())
            .and_then(|text| crate::jsonc::parse(&text).map_err(|e| e.to_string()))
            .and_then(|value| {
                serde_json::from_value::<DockerConfig>(value).map_err(|e| e.to_string())
            });
        match parsed {
            Ok(config) => DockerConfigState::Loaded { path, config },
            Err(e) => {
                warn!(
                    "Failed to read docker config.json at '{}': {}; continuing without its registry credentials",
                    path.display(),
                    e
                );
                DockerConfigState::Unreadable
            }
        }
    }

    /// The helper the reference falls back to when the docker config defines none.
    async fn platform_default_helper(&self) -> Option<&'static str> {
        if cfg!(target_os = "linux") {
            if self.find_on_path("pass").await.is_some() {
                Some("pass")
            } else {
                Some("secret")
            }
        } else if cfg!(target_os = "windows") {
            Some("wincred")
        } else if cfg!(target_os = "macos") {
            Some("osxkeychain")
        } else {
            None
        }
    }

    /// Find `program` on this resolver's `PATH` (with `PATHEXT` on Windows).
    ///
    /// Only absolute `PATH` entries are searched: an empty or relative entry means
    /// "the current directory", and a workspace-controlled directory must never
    /// supply a credential helper. On Unix a candidate must also be executable; a
    /// non-executable file of that name does not end the search.
    async fn find_on_path(&self, program: &str) -> Option<PathBuf> {
        let path = self.env.var("PATH")?;
        let extensions: Vec<String> = if cfg!(windows) {
            let mut exts = vec![String::new()];
            let pathext = self
                .env
                .var("PATHEXT")
                .unwrap_or_else(|| ".EXE;.CMD;.BAT;.COM".to_string());
            exts.extend(
                pathext
                    .split(';')
                    .filter(|e| !e.is_empty())
                    .map(String::from),
            );
            exts
        } else {
            vec![String::new()]
        };
        for dir in std::env::split_paths(&path) {
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                continue;
            }
            for ext in &extensions {
                let candidate = dir.join(format!("{program}{ext}"));
                if tokio::fs::metadata(&candidate)
                    .await
                    .is_ok_and(|meta| is_executable_file(&meta))
                {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Run `docker-credential-<helper> get` with `registry` on stdin.
    ///
    /// Returns `None`, after logging why, when the helper is not on `PATH`, cannot be
    /// started, exits non-zero (helpers do that for "no credentials for this
    /// registry"), times out, prints nothing, or prints something that is not JSON.
    async fn run_helper(&self, helper: &str, registry: &str) -> Option<RegistryCredentials> {
        let program = format!("docker-credential-{helper}");
        let Some(executable) = self.find_on_path(&program).await else {
            debug!(
                "Credential helper '{}' not found on PATH; skipping it for registry '{}'",
                program, registry
            );
            return None;
        };

        let mut child = match tokio::process::Command::new(&executable)
            .arg("get")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                debug!(
                    "Failed to start credential helper '{}' for registry '{}': {}",
                    program, registry, e
                );
                return None;
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(registry.as_bytes()).await {
                debug!(
                    "Failed to write registry to credential helper '{}': {}",
                    program, e
                );
                return None;
            }
            // Dropping stdin closes it, which is how the helper knows the input ended.
        }

        let output = match tokio::time::timeout(self.helper_timeout, child.wait_with_output()).await
        {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => {
                debug!(
                    "Failed to query for '{}' credential from '{}': {}",
                    registry, program, e
                );
                return None;
            }
            Err(_) => {
                warn!(
                    "Credential helper '{}' did not answer for registry '{}' within {:?}; continuing without it",
                    program, registry, self.helper_timeout
                );
                return None;
            }
        };

        if !output.status.success() {
            debug!(
                "Failed to query for '{}' credential from '{}' ({}): {}",
                registry,
                program,
                output.status,
                // A helper may echo what it was handed, or part of a secret, in an
                // error: redact every secret known so far before logging it.
                redaction::global_registry()
                    .redact_text(String::from_utf8_lossy(&output.stderr).trim())
            );
            return None;
        }
        if output.stdout.is_empty() {
            return None;
        }

        let response: HelperResponse = match serde_json::from_slice(&output.stdout) {
            Ok(response) => response,
            Err(_) => {
                // Do not echo the output: a helper that printed its secret in some
                // other format would put it in the log.
                warn!(
                    "Credential helper '{}' returned a non-JSON response for registry '{}'",
                    program, registry
                );
                return None;
            }
        };
        let secret = response.secret.filter(|s| !s.is_empty())?;
        redaction::add_global_secret(&secret);
        let username = response.username.unwrap_or_default();
        if username == "<token>" {
            debug!(
                "Credential helper '{}' returned an identity token for registry '{}'",
                program, registry
            );
            Some(RegistryCredentials::IdentityToken { token: secret })
        } else {
            debug!(
                "Credential helper '{}' returned credentials for registry '{}'",
                program, registry
            );
            Some(RegistryCredentials::Basic {
                username,
                password: secret,
            })
        }
    }
}

/// A regular file this process could execute: on Unix, any execute bit set.
fn is_executable_file(meta: &std::fs::Metadata) -> bool {
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Credentials from one `auths` entry: `identitytoken` (a refresh token) wins, as in
/// the reference; then `auth` (base64 `user:password`); then deacon's long-standing
/// `username` + `password` pair, which the reference does not read.
///
/// An entry with none of these yields nothing and the search continues. (The
/// reference stops at such an entry and goes anonymous, skipping `GITHUB_TOKEN`;
/// `docker login` with a credential store writes exactly such empty entries, so
/// continuing is what keeps a missing helper from masking the fallbacks.)
fn credentials_from_auth_entry(
    registry: &str,
    entry: &DockerConfigAuth,
) -> Option<RegistryCredentials> {
    if let Some(token) = entry.identitytoken.as_deref().filter(|t| !t.is_empty()) {
        redaction::add_global_secret(token);
        return Some(RegistryCredentials::IdentityToken {
            token: token.to_string(),
        });
    }
    if let Some(auth) = entry.auth.as_deref().filter(|a| !a.is_empty()) {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(auth)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if let Some((username, password)) = decoded.as_deref().and_then(|text| text.split_once(':'))
        {
            // The raw `auth` field is the credential in base64. Redacting only the
            // decoded password leaves that encoding visible if a log quotes it.
            redaction::add_global_secret(auth);
            redaction::add_global_secret(password);
            return Some(RegistryCredentials::Basic {
                username: username.to_string(),
                password: password.to_string(),
            });
        }
        warn!(
            "The docker config.json 'auth' entry for registry '{}' is not base64 'user:password'; ignoring it",
            registry
        );
        return None;
    }
    if let (Some(username), Some(password)) = (&entry.username, &entry.password) {
        redaction::add_global_secret(password);
        return Some(RegistryCredentials::Basic {
            username: username.clone(),
            password: password.clone(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redaction::global_registry;

    fn b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    /// A temp dir holding `config.json` with `content`, and a resolver pointed at it
    /// through `DOCKER_CONFIG`, with `extra` variables and an empty `PATH` (so no
    /// real credential helper can be found).
    fn resolver_with_config(
        content: &str,
        extra: &[(&str, &str)],
    ) -> (tempfile::TempDir, CredentialResolver) {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("config.json"), content).unwrap();
        let mut vars: HashMap<String, String> = extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        vars.insert(
            "DOCKER_CONFIG".to_string(),
            dir.path().to_string_lossy().into_owned(),
        );
        vars.entry("PATH".to_string())
            .or_insert_with(|| dir.path().join("no-bin").to_string_lossy().into_owned());
        (dir, CredentialResolver::new(CredentialEnv::Fixed(vars)))
    }

    fn basic(user: &str, pass: &str) -> RegistryCredentials {
        RegistryCredentials::Basic {
            username: user.to_string(),
            password: pass.to_string(),
        }
    }

    #[tokio::test]
    async fn docker_config_env_names_the_directory_holding_config_json() {
        let content = format!(r#"{{"auths":{{"reg.test":{{"auth":"{}"}}}}}}"#, b64("u:p1"));
        let (_dir, resolver) = resolver_with_config(&content, &[("HOME", "/nonexistent")]);
        assert_eq!(
            resolver.resolve_configured("reg.test").await,
            Some(basic("u", "p1"))
        );
        assert_eq!(resolver.resolve_configured("other.test").await, None);
    }

    #[tokio::test]
    async fn home_docker_config_is_read_when_docker_config_is_unset() {
        let home = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(home.path().join(".docker")).unwrap();
        std::fs::write(
            home.path().join(".docker").join("config.json"),
            format!(r#"{{"auths":{{"reg.test":{{"auth":"{}"}}}}}}"#, b64("u:p2")),
        )
        .unwrap();
        let resolver = CredentialResolver::new(CredentialEnv::fixed([(
            "HOME",
            home.path().to_string_lossy().into_owned(),
        )]));
        assert_eq!(
            resolver.resolve_configured("reg.test").await,
            Some(basic("u", "p2"))
        );
    }

    #[tokio::test]
    async fn identitytoken_wins_over_auth_and_is_a_refresh_token() {
        let token = "synthetic-identity-token-823";
        let content = format!(
            r#"{{"auths":{{"reg.test":{{"auth":"{}","identitytoken":"{token}"}}}}}}"#,
            b64("u:p")
        );
        let (_dir, resolver) = resolver_with_config(&content, &[]);
        assert_eq!(
            resolver.resolve_configured("reg.test").await,
            Some(RegistryCredentials::IdentityToken {
                token: token.to_string()
            })
        );
        assert_eq!(global_registry().redact_text(token), "********");
    }

    /// Replaces `auth.rs`'s `load_from_docker_config_registers_password_for_redaction`:
    /// both the decoded password and the raw base64 `auth` value are secrets.
    #[tokio::test]
    async fn auths_entry_credentials_are_registered_for_redaction() {
        let password = "synthetic-docker-config-pass-019xyz";
        let encoded = b64(&format!("user:{password}"));
        let content = format!(r#"{{"auths":{{"example.test":{{"auth":"{encoded}"}}}}}}"#);
        let (_dir, resolver) = resolver_with_config(&content, &[]);
        assert_eq!(
            resolver.resolve_configured("example.test").await,
            Some(basic("user", password))
        );
        assert_eq!(global_registry().redact_text(password), "********");
        assert!(!global_registry().redact_text(&encoded).contains(&encoded));
    }

    #[test]
    fn debug_output_never_shows_credential_values() {
        let secret = "synthetic-debug-secret-value-826";
        let env = CredentialEnv::fixed([("GITHUB_TOKEN", secret)]);
        let env_debug = format!("{env:?}");
        assert!(env_debug.contains("GITHUB_TOKEN"), "{env_debug}");
        assert!(!env_debug.contains(secret));
        let resolver_debug = format!("{:?}", CredentialResolver::new(env));
        assert!(!resolver_debug.contains(secret));
        for credentials in [
            basic("someone", secret),
            RegistryCredentials::Bearer {
                token: secret.to_string(),
            },
            RegistryCredentials::IdentityToken {
                token: secret.to_string(),
            },
        ] {
            assert!(!format!("{credentials:?}").contains(secret));
        }
    }

    #[tokio::test]
    async fn username_password_entries_still_work() {
        let content = r#"{"auths":{"reg.test":{"username":"u","password":"p3"}}}"#;
        let (_dir, resolver) = resolver_with_config(content, &[]);
        assert_eq!(
            resolver.resolve_configured("reg.test").await,
            Some(basic("u", "p3"))
        );
    }

    #[tokio::test]
    async fn the_registry_key_includes_the_port() {
        let content = format!(
            r#"{{"auths":{{"localhost:5000":{{"auth":"{}"}}}}}}"#,
            b64("u:p4")
        );
        let (_dir, resolver) = resolver_with_config(&content, &[]);
        assert_eq!(
            resolver.resolve_configured("localhost:5000").await,
            Some(basic("u", "p4"))
        );
        assert_eq!(resolver.resolve_configured("localhost").await, None);
    }

    #[tokio::test]
    async fn a_malformed_config_json_is_skipped_and_does_not_block_github_token() {
        let (_dir, resolver) = resolver_with_config("{not json", &[("GITHUB_TOKEN", "gh-tok")]);
        assert_eq!(resolver.resolve_configured("ghcr.io").await, None);
        assert_eq!(
            resolver.resolve_fallback("ghcr.io").await,
            Some(basic("USERNAME", "gh-tok"))
        );
    }

    #[tokio::test]
    async fn config_json_may_carry_comments_like_the_reference_accepts() {
        let content = format!(
            "// written by hand\n{{\"auths\":{{\"reg.test\":{{\"auth\":\"{}\"}}}}}}",
            b64("u:p5")
        );
        let (_dir, resolver) = resolver_with_config(&content, &[]);
        assert_eq!(
            resolver.resolve_configured("reg.test").await,
            Some(basic("u", "p5"))
        );
    }

    #[tokio::test]
    async fn no_home_and_no_docker_config_is_not_an_error() {
        let resolver = CredentialResolver::new(CredentialEnv::fixed([("PATH", "/nonexistent")]));
        assert_eq!(resolver.resolve_configured("reg.test").await, None);
    }

    #[tokio::test]
    async fn devcontainers_oci_auth_matches_per_registry_and_wins_over_config() {
        let content = format!(
            r#"{{"auths":{{"b.test":{{"auth":"{}"}}}}}}"#,
            b64("cfg:cfgpass")
        );
        let (_dir, resolver) = resolver_with_config(
            &content,
            &[(
                "DEVCONTAINERS_OCI_AUTH",
                "a.test|alice|synthetic-oci-auth-token-a,b.test|bob|tok|with|pipes",
            )],
        );
        assert_eq!(
            resolver.resolve_configured("a.test").await,
            Some(basic("alice", "synthetic-oci-auth-token-a"))
        );
        assert_eq!(
            resolver.resolve_configured("b.test").await,
            Some(basic("bob", "tok|with|pipes"))
        );
        assert_eq!(resolver.resolve_configured("c.test").await, None);
        assert_eq!(
            global_registry().redact_text("synthetic-oci-auth-token-a"),
            "********"
        );
    }

    #[tokio::test]
    async fn a_malformed_devcontainers_oci_auth_entry_is_ignored() {
        let (_dir, resolver) =
            resolver_with_config("{}", &[("DEVCONTAINERS_OCI_AUTH", "a.test|onlyuser")]);
        assert_eq!(resolver.resolve_configured("a.test").await, None);
    }

    #[tokio::test]
    async fn github_token_is_for_ghcr_io_only_and_honors_github_host() {
        let (_dir, resolver) = resolver_with_config("{}", &[("GITHUB_TOKEN", "gh-tok-2")]);
        assert_eq!(resolver.resolve_fallback("example.test").await, None);
        assert_eq!(
            resolver.resolve_fallback("ghcr.io").await,
            Some(basic("USERNAME", "gh-tok-2"))
        );

        let (_dir, ghes) = resolver_with_config(
            "{}",
            &[
                ("GITHUB_TOKEN", "gh-tok-3"),
                ("GITHUB_HOST", "github.example.com"),
            ],
        );
        assert_eq!(ghes.resolve_fallback("ghcr.io").await, None);

        let (_dir, dotcom) = resolver_with_config(
            "{}",
            &[("GITHUB_TOKEN", "gh-tok-4"), ("GITHUB_HOST", "github.com")],
        );
        assert_eq!(
            dotcom.resolve_fallback("ghcr.io").await,
            Some(basic("USERNAME", "gh-tok-4"))
        );
    }

    #[tokio::test]
    async fn an_empty_auths_entry_does_not_end_the_search() {
        let (_dir, resolver) = resolver_with_config(
            r#"{"auths":{"ghcr.io":{}}}"#,
            &[("GITHUB_TOKEN", "gh-tok-5")],
        );
        assert_eq!(resolver.resolve_configured("ghcr.io").await, None);
        assert_eq!(
            resolver.resolve_fallback("ghcr.io").await,
            Some(basic("USERNAME", "gh-tok-5"))
        );
    }

    #[test]
    fn defines_any_source_mirrors_the_reference_test() {
        let empty: DockerConfig = serde_json::from_str("{}").unwrap();
        assert!(!empty.defines_any_source());
        let empty_maps: DockerConfig =
            serde_json::from_str(r#"{"auths":{},"credHelpers":{}}"#).unwrap();
        assert!(!empty_maps.defines_any_source());
        let store: DockerConfig = serde_json::from_str(r#"{"credsStore":"desktop"}"#).unwrap();
        assert!(store.defines_any_source());
    }

    /// Credential-helper tests: a stub `docker-credential-<name>` shell script on a
    /// temp `PATH`. Unix-only — they rely on a shebang and the executable bit.
    #[cfg(unix)]
    mod helpers {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// Write `docker-credential-<name>` into `bin`, running `body` as `sh`. The
        /// registry read from stdin is appended to `<bin>/<name>.log`.
        fn write_helper(bin: &Path, name: &str, body: &str) {
            std::fs::create_dir_all(bin).unwrap();
            let script = bin.join(format!("docker-credential-{name}"));
            let log = bin.join(format!("{name}.log"));
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\n[ \"$1\" = get ] || exit 2\nreg=$(cat)\nprintf '%s\\n' \"$reg\" >> '{}'\n{body}\n",
                    log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn write_executable(path: &Path, content: &str) {
            std::fs::write(path, content).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        #[tokio::test]
        async fn find_on_path_skips_empty_and_relative_entries() {
            let dir = tempfile::TempDir::new().unwrap();
            let abs_bin = dir.path().join("abs-bin");
            std::fs::create_dir_all(&abs_bin).unwrap();
            write_executable(&abs_bin.join("deacon-probe"), "#!/bin/sh\n");
            // A relative entry that WOULD resolve from the test's cwd if it were
            // honored: the cwd of a test binary is its crate dir, which has `src`.
            let path = format!("::src:relative/dir:{}", abs_bin.display());
            let resolver = CredentialResolver::new(CredentialEnv::fixed([("PATH", path)]));
            assert_eq!(
                resolver.find_on_path("deacon-probe").await,
                Some(abs_bin.join("deacon-probe"))
            );
            // `lib.rs` lives in `src`, reachable only through the relative entry.
            assert_eq!(resolver.find_on_path("lib.rs").await, None);

            let only_relative = CredentialResolver::new(CredentialEnv::fixed([("PATH", ":.:src")]));
            assert_eq!(only_relative.find_on_path("lib.rs").await, None);
        }

        #[tokio::test]
        async fn find_on_path_skips_a_non_executable_file_and_keeps_searching() {
            let dir = tempfile::TempDir::new().unwrap();
            let first = dir.path().join("first");
            let second = dir.path().join("second");
            std::fs::create_dir_all(&first).unwrap();
            std::fs::create_dir_all(&second).unwrap();
            let plain = first.join("docker-credential-x");
            std::fs::write(&plain, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
            write_executable(&second.join("docker-credential-x"), "#!/bin/sh\n");
            let path = format!("{}:{}", first.display(), second.display());
            let resolver = CredentialResolver::new(CredentialEnv::fixed([("PATH", path)]));
            assert_eq!(
                resolver.find_on_path("docker-credential-x").await,
                Some(second.join("docker-credential-x"))
            );

            let only_plain = CredentialResolver::new(CredentialEnv::fixed([(
                "PATH",
                first.to_string_lossy().into_owned(),
            )]));
            assert_eq!(only_plain.find_on_path("docker-credential-x").await, None);
        }

        #[tokio::test]
        async fn helper_stderr_is_redacted_before_it_is_logged() {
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

            let secret = "synthetic-helper-stderr-secret-826";
            redaction::add_global_secret(secret);
            let (_dir, bin, resolver) = setup(r#"{"credsStore":"leaky"}"#, &[]);
            write_helper(
                &bin,
                "leaky",
                &format!("echo 'bad credential {secret}' >&2\nexit 1"),
            );
            let buf = Buf::default();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .with_writer(buf.clone())
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            assert_eq!(resolver.resolve_configured("reg.test").await, None);
            let logged = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
            assert!(
                logged.contains("bad credential"),
                "the helper's stderr is logged at all"
            );
            assert!(
                !logged.contains(secret),
                "helper stderr was logged unredacted"
            );
        }

        fn invocations(bin: &Path, name: &str) -> Vec<String> {
            std::fs::read_to_string(bin.join(format!("{name}.log")))
                .map(|s| s.lines().map(String::from).collect())
                .unwrap_or_default()
        }

        fn setup(
            config: &str,
            extra: &[(&str, &str)],
        ) -> (tempfile::TempDir, PathBuf, CredentialResolver) {
            let dir = tempfile::TempDir::new().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(dir.path().join("config.json"), config).unwrap();
            let mut vars: HashMap<String, String> = extra
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            vars.insert(
                "DOCKER_CONFIG".to_string(),
                dir.path().to_string_lossy().into_owned(),
            );
            vars.insert("PATH".to_string(), bin.to_string_lossy().into_owned());
            (
                dir,
                bin,
                CredentialResolver::new(CredentialEnv::Fixed(vars)),
            )
        }

        #[tokio::test]
        async fn creds_store_helper_is_run_with_the_registry_on_stdin() {
            let secret = "synthetic-helper-secret-822";
            let (_dir, bin, resolver) = setup(r#"{"credsStore":"test"}"#, &[]);
            write_helper(
                &bin,
                "test",
                &format!(
                    r#"printf '{{"ServerURL":"%s","Username":"helper-user","Secret":"{secret}"}}' "$reg""#
                ),
            );
            assert_eq!(
                resolver.resolve_configured("reg.test").await,
                Some(basic("helper-user", secret))
            );
            assert_eq!(invocations(&bin, "test"), vec!["reg.test".to_string()]);
            let redacted = global_registry().redact_text(&format!("s={secret}"));
            assert!(
                !redacted.contains(secret),
                "helper secret was not registered for redaction"
            );
        }

        #[tokio::test]
        async fn a_token_username_means_an_identity_token() {
            let (_dir, bin, resolver) = setup(r#"{"credsStore":"test"}"#, &[]);
            write_helper(
                &bin,
                "test",
                r#"echo '{"Username":"<token>","Secret":"refresh-822"}'"#,
            );
            assert_eq!(
                resolver.resolve_configured("reg.test").await,
                Some(RegistryCredentials::IdentityToken {
                    token: "refresh-822".to_string()
                })
            );
        }

        #[tokio::test]
        async fn cred_helpers_entry_wins_over_creds_store() {
            let (_dir, bin, resolver) = setup(
                r#"{"credsStore":"store","credHelpers":{"reg.test":"perreg"}}"#,
                &[],
            );
            write_helper(
                &bin,
                "store",
                r#"echo '{"Username":"s","Secret":"from-store"}'"#,
            );
            write_helper(
                &bin,
                "perreg",
                r#"echo '{"Username":"p","Secret":"from-perreg"}'"#,
            );
            assert_eq!(
                resolver.resolve_configured("reg.test").await,
                Some(basic("p", "from-perreg"))
            );
            assert!(invocations(&bin, "store").is_empty());
            // Another registry uses credsStore.
            assert_eq!(
                resolver.resolve_configured("other.test").await,
                Some(basic("s", "from-store"))
            );
        }

        #[tokio::test]
        async fn a_failing_helper_falls_through_to_auths() {
            let content = format!(
                r#"{{"credsStore":"test","auths":{{"reg.test":{{"auth":"{}"}}}}}}"#,
                b64("u:fallback-pass")
            );
            let (_dir, bin, resolver) = setup(&content, &[]);
            write_helper(
                &bin,
                "test",
                "echo 'credentials not found in native keychain' >&2; exit 1",
            );
            assert_eq!(
                resolver.resolve_configured("reg.test").await,
                Some(basic("u", "fallback-pass"))
            );
            assert_eq!(invocations(&bin, "test").len(), 1);
        }

        #[tokio::test]
        async fn a_missing_helper_is_not_an_error() {
            let (_dir, _bin, resolver) = setup(r#"{"credsStore":"absent"}"#, &[]);
            assert_eq!(resolver.resolve_configured("reg.test").await, None);
        }

        #[tokio::test]
        async fn non_json_helper_output_is_ignored() {
            let (_dir, bin, resolver) = setup(r#"{"credsStore":"test"}"#, &[]);
            write_helper(&bin, "test", "echo 'user:plaintext-secret'");
            assert_eq!(resolver.resolve_configured("reg.test").await, None);
        }

        #[tokio::test]
        async fn a_hung_helper_times_out() {
            let (_dir, bin, resolver) = setup(r#"{"credsStore":"test"}"#, &[]);
            let resolver = resolver.with_helper_timeout(Duration::from_millis(300));
            write_helper(&bin, "test", "sleep 30");
            let started = std::time::Instant::now();
            assert_eq!(resolver.resolve_configured("reg.test").await, None);
            assert!(started.elapsed() < Duration::from_secs(10));
        }

        #[tokio::test]
        #[cfg(target_os = "linux")]
        async fn the_platform_default_helper_runs_only_when_the_config_defines_no_source() {
            // No credential source configured: `pass` is on PATH, so it is the default.
            let (_dir, bin, resolver) = setup(r#"{"experimental":"enabled"}"#, &[]);
            write_helper(
                &bin,
                "pass",
                r#"echo '{"Username":"pu","Secret":"from-pass"}'"#,
            );
            // `pass` must exist as a bare name too, which is what the reference probes
            // — and be executable, which is what `find_on_path` requires.
            write_executable(&bin.join("pass"), "#!/bin/sh\n");
            assert_eq!(resolver.resolve_configured("reg.test").await, None);
            assert_eq!(
                resolver.resolve_fallback("reg.test").await,
                Some(basic("pu", "from-pass"))
            );

            // A config that defines a source suppresses the platform default.
            let (_dir2, bin2, configured) = setup(r#"{"auths":{"elsewhere.test":{}}}"#, &[]);
            write_helper(
                &bin2,
                "pass",
                r#"echo '{"Username":"pu","Secret":"from-pass"}'"#,
            );
            write_executable(&bin2.join("pass"), "#!/bin/sh\n");
            assert_eq!(configured.resolve_fallback("reg.test").await, None);
            assert!(invocations(&bin2, "pass").is_empty());
        }
    }
}

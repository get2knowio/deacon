//! HTTP client implementations for OCI registry communication

use bytes::Bytes;

use super::auth_diagnostics::{OciAuthDiagnostics, OciAuthDiagnosticsSnapshot, OciAuthLookupKind};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use super::auth::{RegistryAuth, RegistryCredentials};
use super::credentials::CredentialResolver;
use super::types::HttpResponse;
use crate::host_ca::enumerate_host_roots;

/// Layer the **host OS trust store** roots and the additive
/// `DEACON_CUSTOM_CA_BUNDLE` onto a reqwest client builder, on top of the
/// webpki public roots that `rustls-tls` already provides.
///
/// This is what makes deacon's own feature/template pulls "just work" behind a
/// corporate TLS-intercepting proxy (016, US1): the resulting trust set is the
/// **union** of webpki public roots + host roots + the custom bundle. Host-root
/// enumeration failure is logged and tolerated (the webpki base still works for
/// public registries) rather than failing every pull; individual host certs
/// reqwest cannot parse are skipped.
fn apply_host_and_custom_roots(
    mut builder: reqwest::ClientBuilder,
) -> std::result::Result<reqwest::ClientBuilder, Box<dyn std::error::Error + Send + Sync>> {
    // Host OS trust store (union with the webpki base). Best-effort: a store
    // read failure is logged and tolerated so public-registry pulls still work.
    match enumerate_host_roots() {
        Ok(ders) => {
            let mut added = 0usize;
            for der in &ders {
                match reqwest::Certificate::from_der(der) {
                    Ok(cert) => {
                        builder = builder.add_root_certificate(cert);
                        added += 1;
                    }
                    Err(e) => debug!("Skipping unparseable host root for HTTP client: {}", e),
                }
            }
            debug!("Added {} host trust-store root(s) to HTTP client", added);
        }
        Err(e) => {
            debug!(
                "Host trust-store enumeration unavailable for HTTP client (continuing with public roots): {}",
                e
            );
        }
    }

    // Additive custom CA bundle. The user explicitly pointed at this file, so a
    // misconfiguration fails fast (unchanged from prior behavior — FR-002).
    if let Ok(ca_bundle_path) = env::var("DEACON_CUSTOM_CA_BUNDLE") {
        let ca_bundle = fs::read(&ca_bundle_path)?;
        let cert = reqwest::Certificate::from_pem(&ca_bundle)?;
        builder = builder.add_root_certificate(cert);
        debug!("Added custom CA certificate from: {}", ca_bundle_path);
    }

    Ok(builder)
}

/// HTTP client trait for OCI registry operations
#[async_trait::async_trait]
pub trait HttpClient: Send + Sync {
    /// Perform a GET request and return the response body
    async fn get(
        &self,
        url: &str,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>>;

    /// Get with custom headers
    async fn get_with_headers(
        &self,
        url: &str,
        headers: HashMap<String, String>,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>>;

    /// GET with custom headers that returns full response including headers (for pagination)
    async fn get_with_headers_and_response(
        &self,
        url: &str,
        headers: HashMap<String, String>,
    ) -> std::result::Result<HttpResponse, Box<dyn std::error::Error + Send + Sync>>;

    /// HEAD request to check resource existence without downloading body
    async fn head(
        &self,
        url: &str,
        headers: HashMap<String, String>,
    ) -> std::result::Result<u16, Box<dyn std::error::Error + Send + Sync>>;

    /// What OCI auth hardening would have blocked, as observed by this client.
    ///
    /// Defaulted to "nothing observed" so the many implementations — every mock in
    /// the test suite — need no change, per the trait-extension rule in CLAUDE.md.
    /// A client that performs no registry traffic has nothing to report, and that is
    /// exactly what the default says.
    fn auth_diagnostics(&self) -> OciAuthDiagnosticsSnapshot {
        OciAuthDiagnosticsSnapshot::default()
    }

    /// Set the lookup kind recorded on the next blocked-realm observation.
    ///
    /// Defaulted to a no-op so mocks need no change. [`ReqwestClient`] records
    /// into its shared accumulator.
    fn set_auth_lookup_kind(&self, _kind: OciAuthLookupKind) {}
}

/// Default HTTP client implementation using reqwest
#[derive(Debug, Clone)]
pub struct ReqwestClient {
    client: reqwest::Client,
    auth: RegistryAuth,
    /// The reference CLI's per-registry credential sources (`DEVCONTAINERS_OCI_AUTH`,
    /// Docker's `config.json` and credential helpers, `GITHUB_TOKEN`). `None` for a
    /// client built from an explicit [`RegistryAuth`] alone.
    resolver: Option<Arc<CredentialResolver>>,
    /// Credentials resolved per registry authority, so a helper runs at most once
    /// per registry per client (clones share it).
    resolved: Arc<Mutex<HashMap<String, RegistryCredentials>>>,
    /// Shared so a clone of this client reports into the same accumulator; the
    /// snapshot is read once after resolution finishes.
    auth_diagnostics: Arc<OciAuthDiagnostics>,
}

/// Default total request timeout for OCI HTTP operations.
///
/// Covers the slowest expected operation — large blob downloads. The
/// previous `None` (no timeout) default risked indefinite hangs on a
/// stalled connection, which is precisely the failure mode CI is supposed
/// to surface quickly. Callers needing a different bound should construct
/// via [`ReqwestClient::with_timeout`].
const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Default connect-phase timeout. Connect should be fast on a healthy
/// network — 10s is generous but bounds DNS + TCP handshake hangs.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The registry authority a request URL names — `host[:port]`.
///
/// The reference carries `ociRef.registry` into its auth path; deacon's `HttpClient`
/// is given a URL rather than a parsed ref, and the registry IS that URL's authority
/// for every distribution request. Falling back to the whole URL on an unparseable
/// input keeps the diagnostic honest: it will not match any origin, so the
/// conservative "would be blocked" answer is the one recorded.
fn registry_authority(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed.host_str().map(|host| match parsed.port() {
                Some(port) => format!("{}:{}", host.to_ascii_lowercase(), port),
                None => host.to_ascii_lowercase(),
            })
        })
        .unwrap_or_else(|| url.to_string())
}

impl ReqwestClient {
    /// Create a new ReqwestClient with sensible default timeouts
    /// (`DEFAULT_TOTAL_TIMEOUT` total, `DEFAULT_CONNECT_TIMEOUT` connect).
    /// Use [`Self::with_timeout`] for a custom total timeout, or
    /// [`Self::with_no_timeout`] for the legacy "wait forever" behavior
    /// (discouraged; reserved for explicit opt-in by callers that handle
    /// their own watchdogs).
    pub fn new() -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Self::with_timeout(Some(DEFAULT_TOTAL_TIMEOUT))
    }

    /// Create a client with timeouts disabled. Only call this when an
    /// upstream layer enforces its own timeout / cancellation token.
    pub fn with_no_timeout() -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>>
    {
        Self::with_timeout(None)
    }

    /// Parse a `Bearer` challenge from `WWW-Authenticate` and exchange it for a token.
    ///
    /// Implements the Distribution token flow the way the reference CLI does
    /// (`fetchRegistryBearerToken`, oracle 0.92.0): a `GET` on the challenge's realm
    /// with `service` and `scope`, carrying the registry's configured credentials as
    /// `Authorization: Basic …` when there are username/password credentials for it. If
    /// the token service answers 401 or 403 to those credentials, the request is retried
    /// once anonymously, so stale credentials do not break a public pull (#821).
    ///
    /// A `Bearer` credential (`DEACON_REGISTRY_TOKEN`) is a token FOR the registry, not
    /// a login for its token service, and is never forwarded here; with one, or with no
    /// credentials, the exchange is anonymous.
    async fn exchange_token(
        &self,
        www_authenticate: &str,
        registry: &str,
        credentials: &RegistryCredentials,
    ) -> std::result::Result<String, Box<dyn std::error::Error + Send + Sync>> {
        // Parse Bearer challenge: Bearer realm="...",service="...",scope="..."
        let mut realm = None;
        let mut service = None;
        let mut scope = None;

        // Simple parser for Bearer challenge parameters
        if let Some(bearer_params) = www_authenticate.strip_prefix("Bearer ") {
            for param in bearer_params.split(',') {
                let param = param.trim();
                if let Some((key, value)) = param.split_once('=') {
                    let value = value.trim_matches('"');
                    match key {
                        "realm" => realm = Some(value.to_string()),
                        "service" => service = Some(value.to_string()),
                        "scope" => scope = Some(value.to_string()),
                        _ => {}
                    }
                }
            }
        }

        let realm = realm.ok_or("Missing realm in WWW-Authenticate header")?;

        // Would hardening refuse to contact this token service? Recorded here, where
        // the realm is first known, and NOT gated on any flag — the reference records
        // it on the ordinary path too (#755).
        self.auth_diagnostics
            .observe_token_service_realm(registry, &realm);

        // Build token URL
        let mut token_url = realm.clone();
        let mut params = Vec::new();
        if let Some(service) = &service {
            params.push(format!("service={}", service));
        }
        if let Some(scope) = &scope {
            params.push(format!("scope={}", scope));
        }
        if !params.is_empty() {
            token_url.push('?');
            token_url.push_str(&params.join("&"));
        }

        // An identity token is a refresh token: the reference POSTs it to the realm
        // as an OAuth2 `refresh_token` grant (no query string, the parameters in a
        // form body), and falls back to an anonymous GET on a 401/403 just as it does
        // for rejected Basic credentials.
        if let RegistryCredentials::IdentityToken { token } = credentials {
            let realm_url = realm;
            debug!(
                "Requesting bearer token with a refresh token at: {}",
                realm_url
            );
            let form = [
                ("client_id", "devcontainer"),
                ("grant_type", "refresh_token"),
                ("service", service.as_deref().unwrap_or("")),
                ("scope", scope.as_deref().unwrap_or("")),
                ("refresh_token", token.as_str()),
            ];
            let response = self.client.post(&realm_url).form(&form).send().await?;
            self.auth_diagnostics
                .observe_token_request(&realm_url, response.url().as_str());
            let status = response.status();
            let response = if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                warn!(
                    "{}: the identity token for '{}' was refused by its token service and may be expired; retrying anonymously",
                    status.as_u16(),
                    registry
                );
                self.anonymous_token_request(&token_url).await?
            } else {
                response
            };
            return Self::token_from_response(response, registry).await;
        }

        let basic_auth = match credentials {
            RegistryCredentials::Basic { .. } => credentials.to_auth_header(),
            RegistryCredentials::None
            | RegistryCredentials::Bearer { .. }
            | RegistryCredentials::IdentityToken { .. } => None,
        };

        let response = match basic_auth {
            Some(authorization) => {
                debug!("Requesting bearer token with credentials at: {}", token_url);
                let response = self
                    .client
                    .get(&token_url)
                    .header("Authorization", authorization)
                    .send()
                    .await?;
                self.auth_diagnostics
                    .observe_token_request(&token_url, response.url().as_str());
                let status = response.status();
                if status == reqwest::StatusCode::UNAUTHORIZED
                    || status == reqwest::StatusCode::FORBIDDEN
                {
                    warn!(
                        "{}: credentials for '{}' were refused by its token service and may be expired; retrying anonymously",
                        status.as_u16(),
                        registry
                    );
                    self.anonymous_token_request(&token_url).await?
                } else {
                    response
                }
            }
            None => self.anonymous_token_request(&token_url).await?,
        };

        Self::token_from_response(response, registry).await
    }

    /// The `token` (or `access_token`) of a successful token-service response.
    async fn token_from_response(
        response: reqwest::Response,
        registry: &str,
    ) -> std::result::Result<String, Box<dyn std::error::Error + Send + Sync>> {
        if !response.status().is_success() {
            return Err(format!("Token exchange failed with status: {}", response.status()).into());
        }

        let token_response: serde_json::Value = response.json().await?;

        // Extract token from response
        let token = token_response
            .get("token")
            .or_else(|| token_response.get("access_token"))
            .and_then(|t| t.as_str())
            .ok_or("Token not found in response")?
            .to_string();

        debug!("Obtained bearer token for registry '{}'", registry);
        Ok(token)
    }

    /// One token request with no credentials.
    async fn anonymous_token_request(
        &self,
        token_url: &str,
    ) -> std::result::Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        debug!("Requesting anonymous bearer token at: {}", token_url);
        let response = self.client.get(token_url).send().await?;
        // Was the token request redirected? `Response::url()` is the FINAL url after
        // reqwest followed redirects, so a difference from what we asked for is the
        // faithful stand-in for the reference's `response.redirected`.
        self.auth_diagnostics
            .observe_token_request(token_url, response.url().as_str());
        Ok(response)
    }

    /// Create a new ReqwestClient with custom timeout configuration
    ///
    /// # Arguments
    /// * `timeout` - Optional timeout for all requests. If None, no timeout is applied.
    ///
    /// # Examples
    /// ```
    /// use deacon_core::oci::ReqwestClient;
    /// use std::time::Duration;
    ///
    /// // Create client with 2 second timeout
    /// let client = ReqwestClient::with_timeout(Some(Duration::from_secs(2)));
    /// ```
    pub fn with_timeout(
        timeout: Option<Duration>,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // Always bound the connect phase — DNS + TCP handshake should never
        // hang indefinitely even when the caller chose `None` for the total
        // timeout. The original `None`-without-connect-bound configuration
        // could turn a stalled registry into a CI deadlock.
        let mut client_builder =
            reqwest::Client::builder().connect_timeout(DEFAULT_CONNECT_TIMEOUT);

        // Configure timeout if specified
        if let Some(timeout_duration) = timeout {
            client_builder = client_builder.timeout(timeout_duration);
            debug!(
                "Configured HTTP client with timeout: {:?} (connect: {:?})",
                timeout_duration, DEFAULT_CONNECT_TIMEOUT
            );
        } else {
            debug!(
                "HTTP client with no total timeout (connect: {:?})",
                DEFAULT_CONNECT_TIMEOUT
            );
        }

        // Union the host OS trust store + additive DEACON_CUSTOM_CA_BUNDLE onto
        // the webpki base so deacon's own pulls trust a corporate proxy CA (US1).
        client_builder = apply_host_and_custom_roots(client_builder)?;

        // Build the client
        let client = client_builder.build()?;

        let mut auth = RegistryAuth::new();

        // The DEACON_REGISTRY_* default is read here. Every per-registry source is
        // resolved lazily, on the first request to that registry: a credential
        // helper is a subprocess, and running one for a registry the command never
        // contacts would be wasted work. None of them can fail construction — a
        // malformed `config.json` is logged and skipped, as in the reference (#823).
        auth.load_from_env()?;

        Ok(Self {
            client,
            auth,
            resolver: Some(Arc::new(CredentialResolver::from_process_env())),
            resolved: Arc::new(Mutex::new(HashMap::new())),
            auth_diagnostics: OciAuthDiagnostics::new_shared(),
        })
    }

    /// Create a new ReqwestClient with custom authentication configuration
    pub fn with_auth_config(
        auth: RegistryAuth,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let client_builder = reqwest::Client::builder();

        // Trust is consistent across every constructor: union the host OS trust
        // store + additive DEACON_CUSTOM_CA_BUNDLE here too (US1) so an
        // auth-configured client also validates a corporate proxy CA.
        let client_builder = apply_host_and_custom_roots(client_builder)?;

        // Build the client
        let client = client_builder.build()?;

        Ok(Self {
            client,
            auth,
            resolver: None,
            resolved: Arc::new(Mutex::new(HashMap::new())),
            auth_diagnostics: OciAuthDiagnostics::new_shared(),
        })
    }

    /// Also consult `resolver`'s per-registry sources (Docker `config.json`,
    /// credential helpers, `DEVCONTAINERS_OCI_AUTH`, `GITHUB_TOKEN`).
    ///
    /// [`Self::new`] and [`Self::with_timeout`] already attach one reading the
    /// process environment; this is for a client built with
    /// [`Self::with_auth_config`], typically a test injecting a fixed environment.
    pub fn with_credential_resolver(mut self, resolver: CredentialResolver) -> Self {
        self.resolver = Some(Arc::new(resolver));
        self.resolved = Arc::new(Mutex::new(HashMap::new()));
        self
    }

    /// Report into `diagnostics` instead of this client's own accumulator.
    ///
    /// [`crate::oci::default_fetcher`] and its siblings attach the
    /// per-invocation accumulator ([`OciAuthDiagnostics::invocation`]) so that a
    /// subcommand's result document can report what every fetch it made observed,
    /// however deep in the command the fetcher was built.
    pub fn with_auth_diagnostics(mut self, diagnostics: Arc<OciAuthDiagnostics>) -> Self {
        self.auth_diagnostics = diagnostics;
        self
    }

    /// The credentials to send to the registry `url` names.
    ///
    /// Precedence, first match wins:
    /// 1. an explicit per-registry entry in [`RegistryAuth`] (keyed by host);
    /// 2. the resolver's configured sources for the registry authority
    ///    (`DEVCONTAINERS_OCI_AUTH`, then Docker's `credHelpers`/`credsStore`/`auths`);
    /// 3. the `DEACON_REGISTRY_*` default;
    /// 4. the resolver's fallbacks (platform default helper, `GITHUB_TOKEN` for
    ///    `ghcr.io`);
    /// 5. none.
    async fn credentials_for_url(&self, url: &str) -> RegistryCredentials {
        let Some(host) = reqwest::Url::parse(url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_string))
        else {
            return self.auth.default_credentials.clone();
        };
        if let Some(explicit) = self.auth.registry_credentials.get(&host) {
            return explicit.clone();
        }
        let Some(resolver) = &self.resolver else {
            return self.auth.default_credentials.clone();
        };

        let registry = registry_authority(url);
        // Held across the resolution on purpose: concurrent first requests to the
        // same registry must not each run its credential helper.
        let mut resolved = self.resolved.lock().await;
        if let Some(credentials) = resolved.get(&registry) {
            return credentials.clone();
        }
        let credentials = match resolver.resolve_configured(&registry).await {
            Some(credentials) => credentials,
            None if self.auth.default_credentials != RegistryCredentials::None => {
                self.auth.default_credentials.clone()
            }
            None => resolver
                .resolve_fallback(&registry)
                .await
                .unwrap_or(RegistryCredentials::None),
        };
        if credentials == RegistryCredentials::None {
            debug!(
                "No authentication credentials found for registry '{}'; accessing anonymously",
                registry
            );
        }
        resolved.insert(registry, credentials.clone());
        credentials
    }

    /// Get access to the authentication configuration (for testing)
    pub fn auth(&self) -> &RegistryAuth {
        &self.auth
    }
}

// NOTE: deliberately no `Default` impl. Construction can still fail (a custom
// CA bundle that cannot be read), and callers must propagate that `Result`
// rather than fall back to some other client. A malformed
// `~/.docker/config.json` no longer fails construction: credential sources are
// best-effort and resolved per registry, as in the reference CLI (#823).

#[async_trait::async_trait]
impl HttpClient for ReqwestClient {
    fn auth_diagnostics(&self) -> OciAuthDiagnosticsSnapshot {
        self.auth_diagnostics.snapshot()
    }

    fn set_auth_lookup_kind(&self, kind: OciAuthLookupKind) {
        self.auth_diagnostics.set_lookup_kind(kind);
    }

    async fn get(
        &self,
        url: &str,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
        self.get_with_headers(url, HashMap::new()).await
    }

    async fn get_with_headers(
        &self,
        url: &str,
        mut headers: HashMap<String, String>,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
        // Add authentication header if available
        let credentials = self.credentials_for_url(url).await;
        if let Some(auth_header) = credentials.to_auth_header() {
            headers.insert("Authorization".to_string(), auth_header);
        }

        let mut request = self.client.get(url);
        for (key, value) in &headers {
            request = request.header(key, value);
        }

        let response = request.send().await.map_err(|e| {
            // Improve error messages for common network issues
            if e.is_timeout() {
                format!("Request timeout for URL: {}. Check network connectivity.", url)
            } else if e.is_connect() {
                format!(
                    "Connection failed for URL: {}. Check if the registry is accessible and network connectivity is available.",
                    url
                )
            } else if e.is_request() {
                format!("Request error for URL: {}: {}", url, e)
            } else {
                format!("Network error for URL: {}: {}", url, e)
            }
        })?;

        // Handle 401 authentication errors with token exchange
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            // Would hardening have withheld the registry's credentials here? True when
            // the request was not to the registry's own origin, or the challenge came
            // from somewhere else. Recorded before the exchange, on the ordinary path.
            let registry = registry_authority(url);
            self.auth_diagnostics
                .observe_auth_challenge(&registry, url, response.url().as_str());
            // Try to get WWW-Authenticate header for token exchange
            if let Some(www_auth) = response.headers().get("www-authenticate") {
                if let Ok(www_auth_str) = www_auth.to_str() {
                    if www_auth_str.starts_with("Bearer ") {
                        debug!("Got 401 with Bearer challenge, attempting token exchange");

                        // Exchange the challenge for a token, with this registry's
                        // configured credentials when it has username/password ones.
                        if let Ok(token) = self
                            .exchange_token(www_auth_str, &registry, &credentials)
                            .await
                        {
                            // Retry request with the obtained token
                            let mut retry_headers = headers.clone();
                            retry_headers
                                .insert("Authorization".to_string(), format!("Bearer {}", token));

                            let mut retry_request = self.client.get(url);
                            for (key, value) in retry_headers {
                                retry_request = retry_request.header(&key, &value);
                            }

                            let retry_response = retry_request.send().await?;

                            if retry_response.status().is_success() {
                                return Ok(retry_response.bytes().await?);
                            }
                        }
                    }
                }
            }

            return Err(format!("Authentication failed for URL: {}", url).into());
        }

        // Handle other HTTP errors
        if !response.status().is_success() {
            return Err(format!("HTTP {} for URL: {}", response.status(), url).into());
        }

        let bytes = response.bytes().await?;
        Ok(bytes)
    }

    async fn get_with_headers_and_response(
        &self,
        url: &str,
        mut headers: HashMap<String, String>,
    ) -> std::result::Result<HttpResponse, Box<dyn std::error::Error + Send + Sync>> {
        // Add authentication header if available
        let credentials = self.credentials_for_url(url).await;
        if let Some(auth_header) = credentials.to_auth_header() {
            headers.insert("Authorization".to_string(), auth_header);
        }

        let mut request = self.client.get(url);
        for (key, value) in &headers {
            request = request.header(key, value);
        }

        let response = request.send().await.map_err(|e| {
            // Improve error messages for common network issues
            if e.is_timeout() {
                format!("Request timeout for URL: {}. Check network connectivity.", url)
            } else if e.is_connect() {
                format!(
                    "Connection failed for URL: {}. Check if the registry is accessible and network connectivity is available.",
                    url
                )
            } else if e.is_request() {
                format!("Request error for URL: {}: {}", url, e)
            } else {
                format!("Network error for URL: {}: {}", url, e)
            }
        })?;

        // Handle 401 authentication errors with token exchange
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            // Would hardening have withheld the registry's credentials here? True when
            // the request was not to the registry's own origin, or the challenge came
            // from somewhere else. Recorded before the exchange, on the ordinary path.
            let registry = registry_authority(url);
            self.auth_diagnostics
                .observe_auth_challenge(&registry, url, response.url().as_str());
            // Try to get WWW-Authenticate header for token exchange
            if let Some(www_auth) = response.headers().get("www-authenticate") {
                if let Ok(www_auth_str) = www_auth.to_str() {
                    if www_auth_str.starts_with("Bearer ") {
                        debug!("Got 401 with Bearer challenge, attempting token exchange");

                        // Exchange the challenge for a token, with this registry's
                        // configured credentials when it has username/password ones.
                        if let Ok(token) = self
                            .exchange_token(www_auth_str, &registry, &credentials)
                            .await
                        {
                            // Retry request with the obtained token
                            let mut retry_headers = headers.clone();
                            retry_headers
                                .insert("Authorization".to_string(), format!("Bearer {}", token));

                            let mut retry_request = self.client.get(url);
                            for (key, value) in &retry_headers {
                                retry_request = retry_request.header(key, value);
                            }

                            let retry_response = retry_request.send().await?;
                            let status = retry_response.status().as_u16();

                            // Extract headers from retry response
                            let mut response_headers = HashMap::new();
                            for (key, value) in retry_response.headers() {
                                if let Ok(value_str) = value.to_str() {
                                    response_headers.insert(key.to_string(), value_str.to_string());
                                }
                            }

                            if retry_response.status().is_success() {
                                let bytes = retry_response.bytes().await?;
                                return Ok(HttpResponse {
                                    status,
                                    headers: response_headers,
                                    body: bytes,
                                });
                            }
                        }
                    }
                }
            }

            return Err(format!("Authentication failed for URL: {}", url).into());
        }

        let status = response.status().as_u16();

        // Extract headers
        let mut response_headers = HashMap::new();
        for (key, value) in response.headers() {
            if let Ok(value_str) = value.to_str() {
                response_headers.insert(key.to_string(), value_str.to_string());
            }
        }

        // Handle other HTTP errors
        if !response.status().is_success() {
            return Err(format!("HTTP {} for URL: {}", response.status(), url).into());
        }

        let bytes = response.bytes().await?;
        Ok(HttpResponse {
            status,
            headers: response_headers,
            body: bytes,
        })
    }

    async fn head(
        &self,
        url: &str,
        mut headers: HashMap<String, String>,
    ) -> std::result::Result<u16, Box<dyn std::error::Error + Send + Sync>> {
        // Add authentication header if available
        let credentials = self.credentials_for_url(url).await;
        if let Some(auth_header) = credentials.to_auth_header() {
            headers.insert("Authorization".to_string(), auth_header);
        }

        let mut request = self.client.head(url);
        for (key, value) in headers {
            request = request.header(&key, &value);
        }

        let response = request.send().await.map_err(|e| {
            // Improve error messages for common network issues
            if e.is_timeout() {
                format!("Request timeout for URL: {}. Check network connectivity.", url)
            } else if e.is_connect() {
                format!(
                    "Connection failed for URL: {}. Check if the registry is accessible and network connectivity is available.",
                    url
                )
            } else if e.is_request() {
                format!("Request error for URL: {}: {}", url, e)
            } else {
                format!("Network error for URL: {}: {}", url, e)
            }
        })?;

        Ok(response.status().as_u16())
    }
}

/// Mock HTTP client for testing
#[derive(Debug, Clone)]
pub struct MockHttpClient {
    responses: Arc<Mutex<HashMap<String, Bytes>>>,
    response_with_headers: Arc<Mutex<HashMap<String, HttpResponse>>>,
    head_responses: Arc<Mutex<HashMap<String, u16>>>,
}

impl MockHttpClient {
    pub fn new() -> Self {
        Self {
            responses: Arc::new(Mutex::new(HashMap::new())),
            response_with_headers: Arc::new(Mutex::new(HashMap::new())),
            head_responses: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn add_response(&self, url: String, response: Bytes) {
        let mut responses = self.responses.lock().await;
        responses.insert(url, response);
    }

    pub async fn add_response_with_headers(&self, url: String, response: HttpResponse) {
        let mut responses = self.response_with_headers.lock().await;
        responses.insert(url, response);
    }

    pub async fn add_head_response(&self, url: String, status: u16) {
        let mut responses = self.head_responses.lock().await;
        responses.insert(url, status);
    }
}

impl Default for MockHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl HttpClient for MockHttpClient {
    async fn get(
        &self,
        url: &str,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
        let responses = self.responses.lock().await;
        responses
            .get(url)
            .cloned()
            .ok_or_else(|| format!("No mock response for URL: {}", url).into())
    }

    async fn get_with_headers(
        &self,
        url: &str,
        _headers: HashMap<String, String>,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
        self.get(url).await
    }

    async fn get_with_headers_and_response(
        &self,
        url: &str,
        _headers: HashMap<String, String>,
    ) -> std::result::Result<HttpResponse, Box<dyn std::error::Error + Send + Sync>> {
        // Check for response with headers first
        let response_with_headers = self.response_with_headers.lock().await;
        if let Some(response) = response_with_headers.get(url) {
            return Ok(response.clone());
        }
        drop(response_with_headers);

        // Fall back to simple response
        let responses = self.responses.lock().await;
        responses
            .get(url)
            .cloned()
            .map(|body| HttpResponse {
                status: 200,
                headers: HashMap::new(),
                body,
            })
            .ok_or_else(|| format!("No mock response for URL: {}", url).into())
    }

    async fn head(
        &self,
        url: &str,
        _headers: HashMap<String, String>,
    ) -> std::result::Result<u16, Box<dyn std::error::Error + Send + Sync>> {
        let responses = self.head_responses.lock().await;
        responses
            .get(url)
            .copied()
            .ok_or_else(|| format!("No mock HEAD response for URL: {}", url).into())
    }
}

#[cfg(test)]
mod host_ca_trust_tests {
    use super::*;
    use crate::host_ca::enumerate_host_roots;

    /// A valid corporate CA PEM (shared with the host_ca discovery fixtures).
    const CORPORATE_CA_PEM: &str = include_str!("../host_ca/test_fixtures/corporate_ca.pem");

    #[test]
    fn host_root_enumeration_succeeds() {
        // US1: the same enumeration the HTTP client unions in. It must not
        // error on a normal host; on a CA-equipped host the count is > 0.
        let roots = enumerate_host_roots().expect("host root enumeration");
        // Don't hard-require > 0 (minimal CI images may have an empty store),
        // but where present the union is non-trivial.
        if !roots.is_empty() {
            assert!(reqwest::Certificate::from_der(&roots[0]).is_ok());
        }
    }

    #[test]
    fn client_builds_with_custom_bundle_additive() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bundle = tmp.path().join("extra-roots.pem");
        std::fs::write(&bundle, CORPORATE_CA_PEM).unwrap();

        // temp-env serializes + restores the env var (edition-2024 safe).
        temp_env::with_var(
            "DEACON_CUSTOM_CA_BUNDLE",
            Some(bundle.to_str().unwrap()),
            || {
                // The custom PEM is layered on top of host + webpki roots.
                ReqwestClient::new().expect("client builds with additive custom bundle");
                ReqwestClient::with_no_timeout()
                    .expect("no-timeout client builds with additive custom bundle");
            },
        );
    }

    #[test]
    fn unreadable_custom_bundle_fails_fast() {
        // An explicitly-configured bundle path that can't be read must surface
        // (No Silent Fallbacks) rather than silently degrade to host+webpki.
        temp_env::with_var(
            "DEACON_CUSTOM_CA_BUNDLE",
            Some("/nonexistent/deacon/extra-roots.pem"),
            || {
                assert!(ReqwestClient::new().is_err());
            },
        );
    }
}

#[cfg(test)]
mod auth_diagnostics_wiring_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The predicates are unit-tested in `oci::auth_diagnostics`; what THIS proves is
    /// the wiring — that a real `ReqwestClient` reaches the observation site and
    /// records a `true`. Without it the field could be permanently `false` and every
    /// parity case would still pass, which is the shape of a decorative field.
    ///
    /// Hermetic: a `wiremock` registry that answers one 401 with a Bearer challenge
    /// whose realm is on a DIFFERENT authority. The token exchange then fails (the
    /// realm host does not resolve) and that is fine — the diagnostic is recorded
    /// when the realm is parsed, before the request, exactly as upstream records it.
    ///
    /// Addressed as `localhost` rather than `127.0.0.1` on purpose: `registry_scheme`
    /// maps only the hostname `localhost` to `http`, so this keeps the request and the
    /// registry on the same origin and isolates the realm flag from the
    /// credential-forwarding one.
    #[tokio::test]
    async fn a_cross_origin_token_realm_records_that_hardening_would_block_it() {
        let server = MockServer::start().await;
        let port = server.address().port();

        Mock::given(method("GET"))
            .and(path("/v2/devcontainers/features/git/manifests/1"))
            .respond_with(ResponseTemplate::new(401).insert_header(
                "www-authenticate",
                r#"Bearer realm="http://auth.invalid.test:9/token",service="registry""#,
            ))
            .mount(&server)
            .await;

        let client = ReqwestClient::new().expect("client");
        assert!(
            !client.auth_diagnostics().auth_lookup_would_be_blocked,
            "nothing observed before any request"
        );

        let url = format!("http://localhost:{port}/v2/devcontainers/features/git/manifests/1");
        // The fetch itself fails — the realm does not resolve — and the diagnostic is
        // what we are asserting, so the result is deliberately discarded.
        let _ = client.get(&url).await;

        let snapshot = client.auth_diagnostics();
        assert!(
            snapshot.auth_lookup_would_be_blocked,
            "a realm on another authority must be recorded as blocked-under-hardening"
        );
        assert_eq!(
            snapshot.auth_lookup_blocked_kinds,
            vec![crate::oci::OciAuthLookupKind::Feature]
        );
        assert!(
            !snapshot.auth_lookup_blocked_reasons.is_empty(),
            "a blocked realm must record at least one reason: {snapshot:?}"
        );
        assert!(
            !snapshot.registry_redirect_would_prevent_credential_forwarding,
            "the challenge came from the registry itself, so this one must stay false: {snapshot:?}"
        );
    }
}

/// #821: on a `Bearer` challenge, the configured credentials must reach the token
/// service, as the reference CLI sends them (`fetchRegistryBearerToken`: a GET on the
/// realm carrying `Authorization: Basic …`, retried anonymously on a 401/403).
///
/// Hermetic: one `wiremock` server plays both the registry and its token service, the
/// way ghcr.io serves `/token` from its own origin. Addressed as `localhost` so the
/// request is plain HTTP and the credentials key is the bare host, which is what
/// `get_credentials_for_url` looks up.
#[cfg(test)]
mod bearer_token_exchange_tests {
    use super::*;
    use base64::Engine;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MANIFEST: &str = "/v2/acme/private/manifests/1";

    fn basic(user: &str, pass: &str) -> String {
        let raw = format!("{user}:{pass}");
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }

    fn client_with(credentials: RegistryCredentials, per_registry: bool) -> ReqwestClient {
        let mut auth = RegistryAuth::new();
        if per_registry {
            auth.set_credentials("localhost".to_string(), credentials);
        } else {
            auth.set_default_credentials(credentials);
        }
        ReqwestClient::with_auth_config(auth).expect("client")
    }

    /// A registry whose manifest answers only to `Bearer <token>`, and challenges
    /// everything else with a realm on its own origin.
    async fn registry_requiring(server: &MockServer, token: &str) {
        let port = server.address().port();
        Mock::given(method("GET"))
            .and(path(MANIFEST))
            .and(header("authorization", format!("Bearer {token}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string("private-manifest"))
            .with_priority(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(MANIFEST))
            .respond_with(ResponseTemplate::new(401).insert_header(
                "www-authenticate",
                format!(
                    r#"Bearer realm="http://localhost:{port}/token",service="localhost",scope="repository:acme/private:pull""#
                )
                .as_str(),
            ))
            .with_priority(5)
            .mount(server)
            .await;
    }

    fn manifest_url(server: &MockServer) -> String {
        format!("http://localhost:{}{MANIFEST}", server.address().port())
    }

    /// The `Authorization` headers the token service received, in order. `None`
    /// is an anonymous request.
    async fn token_request_auth(server: &MockServer) -> Vec<Option<String>> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|r| r.url.path() == "/token")
            .map(|r| {
                r.headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            })
            .collect()
    }

    #[tokio::test]
    async fn configured_basic_credentials_are_sent_to_the_token_service() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-from-creds").await;
        // The private repository grants a token only to the right user.
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header("authorization", basic("alice", "s3cret").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-from-creds"}"#),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(5)
            .mount(&server)
            .await;

        let client = client_with(
            RegistryCredentials::Basic {
                username: "alice".into(),
                password: "s3cret".into(),
            },
            true,
        );
        let url = manifest_url(&server);

        let body = client.get(&url).await.expect("get with credentials");
        assert_eq!(body.as_ref(), b"private-manifest");

        // The other request path (manifest fetches that need response headers) goes
        // through the same exchange and must succeed the same way.
        let response = client
            .get_with_headers_and_response(&url, HashMap::new())
            .await
            .expect("get_with_headers_and_response with credentials");
        assert_eq!(response.body.as_ref(), b"private-manifest");

        assert_eq!(
            token_request_auth(&server).await,
            vec![
                Some(basic("alice", "s3cret")),
                Some(basic("alice", "s3cret"))
            ],
            "each token request must carry the configured credentials"
        );
    }

    #[tokio::test]
    async fn a_default_basic_credential_is_sent_to_the_token_service_too() {
        // `DEACON_REGISTRY_USER`/`_PASS` land as the default, not per-registry.
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-default").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header("authorization", basic("ci", "pat").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-default"}"#))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(5)
            .mount(&server)
            .await;

        let client = client_with(
            RegistryCredentials::Basic {
                username: "ci".into(),
                password: "pat".into(),
            },
            false,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("get with default credentials");
        assert_eq!(body.as_ref(), b"private-manifest");
    }

    #[tokio::test]
    async fn rejected_credentials_fall_back_to_an_anonymous_token() {
        // Stale credentials must not break a PUBLIC pull: the reference retries the
        // token request anonymously on a 401/403 ("Credentials ... may be expired").
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header("authorization", basic("alice", "expired").as_str()))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .with_priority(5)
            .mount(&server)
            .await;

        let client = client_with(
            RegistryCredentials::Basic {
                username: "alice".into(),
                password: "expired".into(),
            },
            true,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous fallback");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(
            token_request_auth(&server).await,
            vec![Some(basic("alice", "expired")), None],
            "credentials first, then one anonymous retry"
        );
    }

    #[tokio::test]
    async fn without_credentials_the_token_request_is_anonymous() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;

        let client = ReqwestClient::with_auth_config(RegistryAuth::new()).expect("client");
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous pull");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(token_request_auth(&server).await, vec![None]);
    }

    #[tokio::test]
    async fn a_bearer_credential_is_not_forwarded_to_the_token_service() {
        // `DEACON_REGISTRY_TOKEN` is a token FOR the registry. The token service is
        // a different endpoint, and the reference has no equivalent of this knob to
        // copy, so deacon does not hand it on: the exchange stays anonymous.
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;

        let client = client_with(
            RegistryCredentials::Bearer {
                token: "registry-token".into(),
            },
            false,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("pull after an anonymous exchange");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(token_request_auth(&server).await, vec![None]);
    }

    /// A registry whose token service grants `token` only for an OAuth2
    /// `refresh_token` grant carrying `refresh`, POSTed as a form, as the reference
    /// sends an identity token.
    async fn token_service_accepting_refresh(server: &MockServer, refresh: &str, token: &str) {
        use wiremock::matchers::body_string_contains;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header("content-type", "application/x-www-form-urlencoded"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("client_id=devcontainer"))
            .and(body_string_contains("service=localhost"))
            .and(body_string_contains(
                "scope=repository%3Aacme%2Fprivate%3Apull",
            ))
            .and(body_string_contains(
                format!("refresh_token={refresh}").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(format!(r#"{{"access_token":"{token}"}}"#)),
            )
            .with_priority(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(5)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn an_identity_token_is_exchanged_as_a_refresh_token() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-from-refresh").await;
        token_service_accepting_refresh(&server, "idtok-823", "tok-from-refresh").await;

        let client = client_with(
            RegistryCredentials::IdentityToken {
                token: "idtok-823".into(),
            },
            true,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("pull with an identity token");
        assert_eq!(body.as_ref(), b"private-manifest");

        // The identity token itself never reaches the registry.
        let requests = server.received_requests().await.expect("recording");
        assert!(
            requests
                .iter()
                .filter(|r| r.url.path() == MANIFEST)
                .all(|r| r
                    .headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .is_none_or(|v| !v.contains("idtok-823"))),
            "the identity token was sent to the registry"
        );
    }

    #[tokio::test]
    async fn a_refused_identity_token_falls_back_to_an_anonymous_token() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        token_service_accepting_refresh(&server, "some-other-token", "unused").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;

        let client = client_with(
            RegistryCredentials::IdentityToken {
                token: "expired-idtok".into(),
            },
            true,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous fallback after a refused identity token");
        assert_eq!(body.as_ref(), b"private-manifest");
    }

    /// A client whose only credential source is a resolver over a fixed
    /// environment holding `DOCKER_CONFIG` and `PATH`, plus `vars`.
    fn client_with_resolver(
        docker_config_dir: &std::path::Path,
        path_dir: &std::path::Path,
        default: RegistryCredentials,
        vars: &[(&str, &str)],
    ) -> ReqwestClient {
        use crate::oci::credentials::CredentialEnv;
        let mut env: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        env.insert(
            "DOCKER_CONFIG".into(),
            docker_config_dir.to_string_lossy().into_owned(),
        );
        env.insert("PATH".into(), path_dir.to_string_lossy().into_owned());
        let mut auth = RegistryAuth::new();
        auth.set_default_credentials(default);
        ReqwestClient::with_auth_config(auth)
            .expect("client")
            .with_credential_resolver(CredentialResolver::new(CredentialEnv::Fixed(env)))
    }

    #[tokio::test]
    async fn precedence_across_every_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode("cfg:cfg-pass");
        std::fs::write(
            dir.path().join("config.json"),
            format!(r#"{{"auths":{{"configured.test":{{"auth":"{encoded}"}}}}}}"#),
        )
        .unwrap();
        let empty_path = dir.path().join("no-bin");
        let env_default = RegistryCredentials::Bearer {
            token: "deacon-default".into(),
        };
        let client = client_with_resolver(
            dir.path(),
            &empty_path,
            env_default.clone(),
            &[
                ("DEVCONTAINERS_OCI_AUTH", "oci-auth.test|oa|oa-pass"),
                ("GITHUB_TOKEN", "gh-pass"),
            ],
        );
        let basic_creds = |u: &str, p: &str| RegistryCredentials::Basic {
            username: u.into(),
            password: p.into(),
        };

        // DEVCONTAINERS_OCI_AUTH and config.json are per-registry: both beat the
        // DEACON_REGISTRY_* default.
        assert_eq!(
            client
                .credentials_for_url("https://oci-auth.test/v2/x/manifests/1")
                .await,
            basic_creds("oa", "oa-pass")
        );
        assert_eq!(
            client
                .credentials_for_url("https://configured.test/v2/x/manifests/1")
                .await,
            basic_creds("cfg", "cfg-pass")
        );
        // The DEACON_REGISTRY_* default beats the GITHUB_TOKEN fallback...
        assert_eq!(
            client
                .credentials_for_url("https://ghcr.io/v2/x/manifests/1")
                .await,
            env_default
        );

        // ...which applies when no default is set.
        let no_default = client_with_resolver(
            dir.path(),
            &empty_path,
            RegistryCredentials::None,
            &[("GITHUB_TOKEN", "gh-pass")],
        );
        assert_eq!(
            no_default
                .credentials_for_url("https://ghcr.io/v2/x/manifests/1")
                .await,
            basic_creds("USERNAME", "gh-pass")
        );
        assert_eq!(
            no_default
                .credentials_for_url("https://elsewhere.test/v2/x/manifests/1")
                .await,
            RegistryCredentials::None
        );
    }

    #[tokio::test]
    async fn a_malformed_config_json_does_not_fail_the_client_or_the_pull() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("config.json"), "{ not json").unwrap();
        let client = client_with_resolver(
            dir.path(),
            &dir.path().join("no-bin"),
            RegistryCredentials::None,
            &[],
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous pull despite a malformed config.json");
        assert_eq!(body.as_ref(), b"private-manifest");
    }

    /// #822 end to end: `credsStore: "test"` and a stub `docker-credential-test` on
    /// the resolver's PATH. The helper's credentials reach the token service, and
    /// the helper runs once for two requests to the same registry.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_creds_store_helper_supplies_the_token_service_credentials() {
        use std::os::unix::fs::PermissionsExt;

        let server = MockServer::start().await;
        let port = server.address().port();
        registry_requiring(&server, "tok-from-helper").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header(
                "authorization",
                basic("helper-user", "helper-secret-822").as_str(),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-from-helper"}"#),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(401))
            .with_priority(5)
            .mount(&server)
            .await;

        let dir = tempfile::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let log = dir.path().join("helper.log");
        let helper = bin.join("docker-credential-test");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\nreg=$(cat)\nprintf '%s\\n' \"$reg\" >> '{}'\nprintf '{{\"Username\":\"helper-user\",\"Secret\":\"helper-secret-822\"}}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"credsStore":"test"}"#).unwrap();

        let client = client_with_resolver(dir.path(), &bin, RegistryCredentials::None, &[]);
        let url = manifest_url(&server);
        assert_eq!(
            client.get(&url).await.expect("pull").as_ref(),
            b"private-manifest"
        );
        assert_eq!(
            client.get(&url).await.expect("second pull").as_ref(),
            b"private-manifest"
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("localhost:{port}\n"),
            "the helper must get the registry authority on stdin, once"
        );
    }
}

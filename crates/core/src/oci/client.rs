//! HTTP client implementations for OCI registry communication

use bytes::Bytes;

use super::auth_diagnostics::{
    OciAuthDiagnostics, OciAuthDiagnosticsSnapshot, OciAuthLookupKind, host_of,
    is_allowed_token_service_realm, is_oci_registry_origin,
};
use super::auth_policy::OciAuthPolicy;
use crate::strict::{StrictViolation, Strictness};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, warn};

use super::auth::{RegistryAuth, RegistryCredentials};
use super::credentials::{CredentialEnv, CredentialResolver};
use super::types::HttpResponse;
use crate::host_ca::enumerate_host_roots;

/// The **host OS trust store** roots and the additive `DEACON_CUSTOM_CA_BUNDLE`,
/// to layer onto a reqwest client builder on top of the webpki public roots that
/// `rustls-tls` already provides.
///
/// This is what makes deacon's own feature/template pulls "just work" behind a
/// corporate TLS-intercepting proxy (016, US1): the resulting trust set is the
/// **union** of webpki public roots + host roots + the custom bundle. Host-root
/// enumeration failure is logged and tolerated (the webpki base still works for
/// public registries) rather than failing every pull; individual host certs
/// reqwest cannot parse are skipped.
pub(crate) fn extra_root_certificates()
-> std::result::Result<Vec<reqwest::Certificate>, Box<dyn std::error::Error + Send + Sync>> {
    let mut roots = Vec::new();
    // Host OS trust store (union with the webpki base). Best-effort: a store
    // read failure is logged and tolerated so public-registry pulls still work.
    match enumerate_host_roots() {
        Ok(ders) => {
            let mut added = 0usize;
            for der in &ders {
                match reqwest::Certificate::from_der(der) {
                    Ok(cert) => {
                        roots.push(cert);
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
        roots.push(cert);
        debug!("Added custom CA certificate from: {}", ca_bundle_path);
    }

    Ok(roots)
}

/// The two clients a [`ReqwestClient`] holds, built from one `configure`d builder
/// and one read of the trust roots (see [`extra_root_certificates`]): the ordinary
/// one, which follows redirects (blob downloads redirect to a CDN), and one that
/// never does, for the single request that carries a secret in its body — the
/// identity-token `refresh_token` POST. A 307/308 re-sends a POST body to wherever
/// it points, and a refresh token must reach the realm the registry named and
/// nothing else.
fn build_clients(
    configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> std::result::Result<(reqwest::Client, reqwest::Client), Box<dyn std::error::Error + Send + Sync>>
{
    let roots = extra_root_certificates()?;
    let with_roots = |mut builder: reqwest::ClientBuilder| {
        for root in &roots {
            builder = builder.add_root_certificate(root.clone());
        }
        builder
    };
    let client = with_roots(configure(reqwest::Client::builder())).build()?;
    let no_redirect = with_roots(configure(reqwest::Client::builder()))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    Ok((client, no_redirect))
}

/// The request methods [`ReqwestClient`] sends through its authentication flow.
#[derive(Debug, Clone, Copy)]
enum RequestMethod {
    Get,
    Head,
}

/// One registry's credentials, resolved at most once (see
/// [`ReqwestClient::credentials_for_url`]).
type CredentialSlot = Arc<tokio::sync::OnceCell<RegistryCredentials>>;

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
    /// The same configuration with redirects disabled; see [`build_clients`].
    no_redirect_client: reqwest::Client,
    auth: RegistryAuth,
    /// The reference CLI's per-registry credential sources (`DEVCONTAINERS_OCI_AUTH`,
    /// Docker's `config.json` and credential helpers, `GITHUB_TOKEN`). `None` for a
    /// client built from an explicit [`RegistryAuth`] alone.
    resolver: Option<Arc<CredentialResolver>>,
    /// Credentials resolved per registry authority, so a helper runs at most once
    /// per registry per client (clones share it). One slot per registry: the map's
    /// lock is held only to find or create a slot, never across a resolution, so
    /// a slow helper for one registry does not hold up another's.
    resolved: Arc<std::sync::Mutex<HashMap<String, CredentialSlot>>>,
    /// Shared so a clone of this client reports into the same accumulator; the
    /// snapshot is read once after resolution finishes.
    auth_diagnostics: Arc<OciAuthDiagnostics>,
    /// `--oci-auth-hardening` and its trusted cross-origin mappings; the
    /// invocation's policy unless [`Self::with_auth_policy`] set one.
    auth_policy: OciAuthPolicy,
    /// `--strict` / `DEACON_STRICT`; the invocation's mode unless
    /// [`Self::with_strictness`] set one. Strict refuses to send Basic credentials
    /// to a plain-`http://` token realm named by an HTTPS registry.
    strictness: Strictness,
}

/// Default total request timeout for OCI HTTP operations.
///
/// Covers the slowest expected operation — large blob downloads. The
/// previous `None` (no timeout) default risked indefinite hangs on a
/// stalled connection, which is precisely the failure mode CI is supposed
/// to surface quickly. Callers needing a different bound should construct
/// via [`ReqwestClient::with_timeout`].
pub(crate) const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Default connect-phase timeout. Connect should be fast on a healthy
/// network — 10s is generous but bounds DNS + TCP handshake hangs.
pub(crate) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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

/// The largest response body deacon reads from a registry or a release host, in
/// bytes (1 GiB).
///
/// A body is held in memory whole (it is hashed before it is unpacked), so an
/// unbounded one is a way to exhaust memory. Feature and template archives are
/// kilobytes to a few megabytes; nothing a real artifact ships comes near this.
pub(crate) const MAX_RESPONSE_BODY_BYTES: u64 = 1 << 30;

/// Read a response body, refusing one larger than `limit` bytes.
///
/// A declared `Content-Length` over the limit is refused before anything is read;
/// a body without one (chunked) is refused as soon as it passes the limit, so at
/// most `limit` bytes are ever buffered.
pub(crate) async fn read_body_capped(
    mut response: reqwest::Response,
    limit: u64,
) -> std::result::Result<Bytes, String> {
    let url = response.url().to_string();
    let too_large = |size: String| {
        format!("Response from {url} is larger than the {limit}-byte limit ({size})")
    };
    if let Some(declared) = response.content_length() {
        if declared > limit {
            return Err(too_large(format!("Content-Length {declared}")));
        }
    }
    let capacity = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(0);
    let mut body = bytes::BytesMut::with_capacity(capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Failed to read response body from {url}: {e}"))?
    {
        if body.len() as u64 + chunk.len() as u64 > limit {
            return Err(too_large("body exceeded it while streaming".to_string()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// The token-service URL for a `Bearer` challenge: the realm with `service` and
/// `scope` set as query parameters.
///
/// `scope` is always set, empty when the challenge named none: the reference reads
/// `scope: scopeGroup ? scopeGroup[1] : ''` and then always calls
/// `url.searchParams.set('scope', scope)`, so its request carries `scope=`
/// (`src/spec-configuration/httpOCIRegistry.ts:299` and `:548`, 0.93.0).
///
/// Built the way the reference builds it (`fetchRegistryBearerToken`, 0.93.0:
/// `new URL(realm)` then `searchParams.set`): the values are form-encoded, so a
/// `&`, `#` or space in a challenge value cannot add a parameter or cut the query
/// short, a query the realm already carries is kept, and a `service` or `scope` it
/// already carries is replaced rather than repeated. A realm that is not a URL is
/// an error, as it is for the reference.
fn token_request_url(
    realm: &str,
    service: Option<&str>,
    scope: &str,
) -> std::result::Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let mut url = reqwest::Url::parse(realm)
        .map_err(|e| format!("Invalid realm '{realm}' in WWW-Authenticate header: {e}"))?;
    let replaced: Vec<(&str, &str)> = [("service", service), ("scope", Some(scope))]
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect();
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| !replaced.iter().any(|(name, _)| key == name))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    {
        let mut query = url.query_pairs_mut();
        query.clear();
        query.extend_pairs(kept);
        for (name, value) in replaced {
            query.append_pair(name, value);
        }
    }
    Ok(url.into())
}

/// Why `registry`'s Basic credentials must not be sent to `realm`, or `None` when
/// they may be.
///
/// Refused only in strict mode, only when the registry's challenge came over HTTPS,
/// and only for a plain-`http://` realm: that is a downgrade of a reusable password
/// to cleartext. The default mode sends them, as the reference CLI does. A registry
/// that is itself plain HTTP (`localhost`) already sends everything in the clear, so
/// refusing there would protect nothing.
fn strict_basic_realm_refusal(
    strictness: Strictness,
    challenge_is_https: bool,
    realm: &str,
    registry: &str,
) -> Option<String> {
    if !strictness.is_strict() || !challenge_is_https {
        return None;
    }
    let url = reqwest::Url::parse(realm).ok()?;
    (url.scheme() == "http").then(|| {
        format!(
            "Refusing to send the Basic credentials for HTTPS registry '{registry}' to the \
             plain-HTTP token realm '{realm}'"
        )
    })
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
        challenge_authority: &str,
        challenge_is_https: bool,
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
        // it on the ordinary path too (#755). Judged against the authority the
        // challenge came from, as the reference judges it.
        self.auth_diagnostics.observe_token_service_realm(
            challenge_authority,
            &realm,
            &self.auth_policy,
        );
        // With hardening on, it does refuse (#894).
        if self.auth_policy.hardening()
            && !is_allowed_token_service_realm(&realm, challenge_authority, &self.auth_policy)
        {
            let hint = match reqwest::Url::parse(&realm) {
                Ok(url) if url.scheme() == "https" => format!(
                    " Use '--allow-cross-origin-auth-host {}={}' to trust this registry-to-auth-host mapping.",
                    challenge_authority,
                    host_of(&realm).unwrap_or_default()
                ),
                _ => String::new(),
            };
            let message = format!(
                "Registry '{challenge_authority}' requested authentication from untrusted realm '{realm}'.{hint}"
            );
            warn!("{message}");
            return Err(message.into());
        }

        // A challenge with no `scope` still sends one, empty, as the reference does
        // (see `token_request_url`); the refresh-token form below appends the same
        // empty value (`src/spec-configuration/httpOCIRegistry.ts:571`, 0.93.0).
        let scope = scope.unwrap_or_default();
        let token_url = token_request_url(&realm, service.as_deref(), &scope)?;

        // An identity token is a refresh token: the reference POSTs it to the realm
        // as an OAuth2 `refresh_token` grant (no query string, the parameters in a
        // form body), and falls back to an anonymous GET on a 401/403 just as it does
        // for rejected Basic credentials.
        //
        // Sent through the client that never follows redirects: a 307/308 would
        // re-POST the refresh token to wherever it points. A redirect is treated
        // like a refusal — the token stays put and the exchange goes anonymous.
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
                ("scope", scope.as_str()),
                ("refresh_token", token.as_str()),
            ];
            let response = self
                .no_redirect_client
                .post(&realm_url)
                .form(&form)
                .send()
                .await?;
            let status = response.status();
            // No redirect was followed, so the response URL is the realm; the
            // redirect the reference's diagnostic records is the one refused here.
            let redirected_to = status
                .is_redirection()
                .then(|| {
                    response
                        .headers()
                        .get(reqwest::header::LOCATION)
                        .and_then(|location| location.to_str().ok())
                        .and_then(|location| response.url().join(location).ok())
                })
                .flatten();
            self.auth_diagnostics.observe_token_request(
                &realm_url,
                redirected_to
                    .as_ref()
                    .map_or(response.url().as_str(), |url| url.as_str()),
            );
            let response = if status.is_redirection() {
                warn!(
                    "{}: the token service for '{}' redirected the identity-token request; not following it with the token, retrying anonymously",
                    status.as_u16(),
                    registry
                );
                self.anonymous_token_request(&token_url).await?
            } else if status == reqwest::StatusCode::UNAUTHORIZED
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

        // Basic credentials are a reusable password. The reference sends them to
        // whatever realm the challenge names, `http://` included, and so does the
        // default mode. Strict mode refuses to downgrade them to plain HTTP when the
        // registry itself was reached over HTTPS (#1087).
        if basic_auth.is_some() {
            if let Some(message) =
                strict_basic_realm_refusal(self.strictness, challenge_is_https, &realm, registry)
            {
                return Err(Box::new(StrictViolation { message }));
            }
        }

        let response = match basic_auth {
            Some(authorization) => {
                debug!("Requesting bearer token with credentials at: {}", token_url);
                let response = self
                    .token_client()
                    .get(&token_url)
                    .header("Authorization", authorization)
                    .send()
                    .await?;
                self.refuse_token_redirect(&response, &token_url)?;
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
        let response = self.token_client().get(token_url).send().await?;
        self.refuse_token_redirect(&response, token_url)?;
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
        Self::with_timeout_and_env(timeout, CredentialEnv::Process)
    }

    /// [`Self::with_timeout`], reading every credential source — the
    /// `DEACON_REGISTRY_*` default and the per-registry sources — from `env`
    /// instead of the process environment.
    ///
    /// For tests that build a real client and must never read the host's
    /// credential setup: pass [`CredentialEnv::empty`].
    pub fn with_timeout_and_env(
        timeout: Option<Duration>,
        env: CredentialEnv,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // Always bound the connect phase — DNS + TCP handshake should never
        // hang indefinitely even when the caller chose `None` for the total
        // timeout. The original `None`-without-connect-bound configuration
        // could turn a stalled registry into a CI deadlock.
        if let Some(timeout_duration) = timeout {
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
        let (client, no_redirect_client) = build_clients(|builder| {
            let builder = builder.connect_timeout(DEFAULT_CONNECT_TIMEOUT);
            match timeout {
                Some(timeout_duration) => builder.timeout(timeout_duration),
                None => builder,
            }
        })?;

        let mut auth = RegistryAuth::new();

        // The DEACON_REGISTRY_* default is read here. Every per-registry source is
        // resolved lazily, only when a registry answers a request with an
        // authentication challenge: a credential helper is a subprocess, and
        // running one for a registry that serves anonymously would be wasted work.
        // None of them can fail construction — a malformed `config.json` is logged
        // and skipped, as in the reference (#823).
        auth.load_from(&env)?;

        Ok(Self {
            client,
            no_redirect_client,
            auth,
            resolver: Some(Arc::new(CredentialResolver::new(env))),
            resolved: Arc::default(),
            auth_diagnostics: OciAuthDiagnostics::new_shared(),
            auth_policy: OciAuthPolicy::invocation(),
            strictness: Strictness::invocation(),
        })
    }

    /// Create a new ReqwestClient with custom authentication configuration
    pub fn with_auth_config(
        auth: RegistryAuth,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // Trust is consistent across every constructor: union the host OS trust
        // store + additive DEACON_CUSTOM_CA_BUNDLE here too (US1) so an
        // auth-configured client also validates a corporate proxy CA.
        let (client, no_redirect_client) = build_clients(|builder| builder)?;

        Ok(Self {
            client,
            no_redirect_client,
            auth,
            resolver: None,
            resolved: Arc::default(),
            auth_diagnostics: OciAuthDiagnostics::new_shared(),
            auth_policy: OciAuthPolicy::invocation(),
            strictness: Strictness::invocation(),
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
        self.resolved = Arc::default();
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

    /// Apply `policy` instead of the invocation's (see [`OciAuthPolicy`]).
    pub fn with_auth_policy(mut self, policy: OciAuthPolicy) -> Self {
        self.auth_policy = policy;
        self
    }

    /// Apply `strictness` instead of the invocation's (see [`Strictness`]).
    pub fn with_strictness(mut self, strictness: Strictness) -> Self {
        self.strictness = strictness;
        self
    }

    /// The client token requests go through: under hardening, the one that never
    /// follows redirects (the reference fetches tokens with `maxRedirects: 0`).
    fn token_client(&self) -> &reqwest::Client {
        if self.auth_policy.hardening() {
            &self.no_redirect_client
        } else {
            &self.client
        }
    }

    /// Under hardening, a redirected token request is a failure, not a hop.
    fn refuse_token_redirect(
        &self,
        response: &reqwest::Response,
        token_url: &str,
    ) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.auth_policy.hardening() && response.status().is_redirection() {
            return Err(format!(
                "{}: the token request to '{}' was redirected, and OCI auth hardening does not follow token redirects",
                response.status().as_u16(),
                token_url
            )
            .into());
        }
        Ok(())
    }

    /// The credentials for the registry `url` names.
    ///
    /// Called only once that registry has answered a request with an
    /// authentication challenge — the reference CLI's timing (`requestEnsureAuthenticated`
    /// sends the first request anonymously and resolves credentials in its 401
    /// branch) — and resolved at most once per registry per client.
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
        // The map lock only finds (or creates) this registry's slot and is released
        // before resolving. The slot's `OnceCell` is what makes concurrent first
        // challenges from the same registry share one resolution — one helper run —
        // while a slow helper for one registry holds up no other registry.
        let slot: CredentialSlot = {
            let mut resolved = self
                .resolved
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(resolved.entry(registry.clone()).or_default())
        };
        slot.get_or_init(|| async {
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
            credentials
        })
        .await
        .clone()
    }

    /// One request, with `authorization` when given, and nothing else added.
    async fn send_once(
        &self,
        method: RequestMethod,
        url: &str,
        headers: &HashMap<String, String>,
        authorization: Option<&str>,
    ) -> std::result::Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        let mut request = match method {
            RequestMethod::Get => self.client.get(url),
            RequestMethod::Head => self.client.head(url),
        };
        for (key, value) in headers {
            // The caller's headers never carry credentials; this flow owns them.
            if key.eq_ignore_ascii_case("authorization") {
                continue;
            }
            request = request.header(key, value);
        }
        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }
        request.send().await.map_err(|e| {
            // Improve error messages for common network issues
            let message = if e.is_timeout() {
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
            };
            message.into()
        })
    }

    /// Send a request the way the reference CLI does (`requestEnsureAuthenticated`,
    /// oracle 0.92.0): first **anonymously**; then, only if the registry answers 401
    /// (or 403 with a `WWW-Authenticate` challenge), resolve this registry's
    /// credentials and answer the challenge once:
    ///
    /// - `Bearer`: exchange at the challenge's token service (see
    ///   [`Self::exchange_token`] — credentials go only there, with an anonymous
    ///   retry if it refuses them) and retry with the token;
    /// - `Basic`: retry with the registry's username/password, if it has any.
    ///
    /// A `DEACON_REGISTRY_TOKEN` bearer token, which the reference has no
    /// counterpart for, is a token for the registry itself: on a challenge it is
    /// presented as is, and only if that is refused too does a `Bearer` challenge
    /// fall back to an anonymous exchange.
    ///
    /// Returns the final response and whether a challenge was answered. A challenge
    /// that cannot be answered returns the challenge response itself.
    async fn send_authenticated(
        &self,
        method: RequestMethod,
        url: &str,
        headers: &HashMap<String, String>,
    ) -> std::result::Result<(reqwest::Response, bool), Box<dyn std::error::Error + Send + Sync>>
    {
        let response = self.send_once(method, url, headers, None).await?;
        let status = response.status();
        let challenge = response
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let challenged = status == reqwest::StatusCode::UNAUTHORIZED
            || (status == reqwest::StatusCode::FORBIDDEN && challenge.is_some());
        if !challenged {
            return Ok((response, false));
        }

        // Would hardening have withheld the registry's credentials here? True when
        // the request was not to the registry's own origin, or the challenge came
        // from somewhere else. Recorded before the exchange, on the ordinary path.
        let registry = registry_authority(url);
        self.auth_diagnostics
            .observe_auth_challenge(&registry, url, response.url().as_str());
        // Under hardening the registry's credentials go out only when the request
        // went to the registry's own origin AND the challenge came from there too
        // (the reference's `requestCanUseCredentials && challengeFromRegistry`).
        let challenge_authority = registry_authority(response.url().as_str());
        let challenge_is_https = response.url().scheme() == "https";
        let forward_credentials = !self.auth_policy.hardening()
            || (is_oci_registry_origin(url, &registry)
                && is_oci_registry_origin(response.url().as_str(), &registry));
        let Some(challenge) = challenge else {
            debug!(
                "{} from '{}' without a WWW-Authenticate challenge; nothing to answer",
                status.as_u16(),
                url
            );
            return Ok((response, true));
        };
        let scheme = challenge
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if scheme != "bearer" && scheme != "basic" {
            debug!(
                "Unsupported authentication scheme '{}' from '{}'",
                scheme, url
            );
            return Ok((response, true));
        }

        // Only now: this registry asked for credentials. Not even looked up when
        // hardening would withhold them, as in the reference.
        let credentials = if forward_credentials {
            self.credentials_for_url(url).await
        } else {
            RegistryCredentials::None
        };

        if let RegistryCredentials::Bearer { token } = &credentials {
            let retry = self
                .send_once(method, url, headers, Some(&format!("Bearer {token}")))
                .await?;
            if retry.status() != reqwest::StatusCode::UNAUTHORIZED || scheme != "bearer" {
                return Ok((retry, true));
            }
            debug!(
                "The configured bearer token was refused by '{}'; trying an anonymous token exchange",
                registry
            );
        }

        if scheme == "basic" {
            debug!("Got {} with a Basic challenge", status.as_u16());
            if !forward_credentials {
                warn!(
                    "Refusing to send registry '{}' credentials to '{}'.",
                    registry, challenge_authority
                );
                return Ok((response, true));
            }
            let Some(authorization) = (match &credentials {
                RegistryCredentials::Basic { .. } => credentials.to_auth_header(),
                _ => None,
            }) else {
                debug!(
                    "No basic auth credentials to send for registry '{}'",
                    registry
                );
                return Ok((response, true));
            };
            let retry = self
                .send_once(method, url, headers, Some(&authorization))
                .await?;
            debug!(
                "{} on reattempt after auth: {}",
                retry.status().as_u16(),
                url
            );
            return Ok((retry, true));
        }

        debug!(
            "Got {} with a Bearer challenge, attempting token exchange",
            status.as_u16()
        );
        match self
            .exchange_token(
                &challenge,
                &registry,
                &challenge_authority,
                challenge_is_https,
                &credentials,
            )
            .await
        {
            Ok(token) => {
                let retry = self
                    .send_once(method, url, headers, Some(&format!("Bearer {token}")))
                    .await?;
                debug!(
                    "{} on reattempt after auth: {}",
                    retry.status().as_u16(),
                    url
                );
                Ok((retry, true))
            }
            // A strict-mode refusal is the user's answer, not a failed exchange to
            // fall through: surface it instead of the registry's 401.
            Err(e) if e.downcast_ref::<StrictViolation>().is_some() => Err(e),
            Err(e) => {
                debug!("Failed to fetch a bearer token for '{}': {}", registry, e);
                Ok((response, true))
            }
        }
    }

    /// [`Self::send_authenticated`] for the two GET paths: a non-success answer is
    /// an error, reported as an authentication failure when a challenge was not
    /// satisfied (the fetcher matches on that wording).
    async fn get_checked(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
    ) -> std::result::Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        let (response, challenged) = self
            .send_authenticated(RequestMethod::Get, url, headers)
            .await?;
        if response.status().is_success() {
            return Ok(response);
        }
        if challenged {
            return Err(format!("Authentication failed for URL: {}", url).into());
        }
        Err(format!("HTTP {} for URL: {}", response.status(), url).into())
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
        headers: HashMap<String, String>,
    ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
        let response = self.get_checked(url, &headers).await?;
        Ok(read_body_capped(response, MAX_RESPONSE_BODY_BYTES).await?)
    }

    async fn get_with_headers_and_response(
        &self,
        url: &str,
        headers: HashMap<String, String>,
    ) -> std::result::Result<HttpResponse, Box<dyn std::error::Error + Send + Sync>> {
        let response = self.get_checked(url, &headers).await?;
        let status = response.status().as_u16();
        let mut response_headers = HashMap::new();
        for (key, value) in response.headers() {
            if let Ok(value_str) = value.to_str() {
                response_headers.insert(key.to_string(), value_str.to_string());
            }
        }
        let body = read_body_capped(response, MAX_RESPONSE_BODY_BYTES).await?;
        Ok(HttpResponse {
            status,
            headers: response_headers,
            body,
        })
    }

    async fn head(
        &self,
        url: &str,
        headers: HashMap<String, String>,
    ) -> std::result::Result<u16, Box<dyn std::error::Error + Send + Sync>> {
        // The reference sends HEAD through the same authentication flow as GET.
        let (response, _) = self
            .send_authenticated(RequestMethod::Head, url, &headers)
            .await?;
        Ok(response.status().as_u16())
    }
}

/// Mock HTTP client for testing: tests only, never a product code path (#1087).
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone)]
pub struct MockHttpClient {
    responses: Arc<tokio::sync::Mutex<HashMap<String, Bytes>>>,
    response_with_headers: Arc<tokio::sync::Mutex<HashMap<String, HttpResponse>>>,
    head_responses: Arc<tokio::sync::Mutex<HashMap<String, u16>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl MockHttpClient {
    pub fn new() -> Self {
        Self {
            responses: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            response_with_headers: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            head_responses: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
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

#[cfg(any(test, feature = "test-support"))]
impl Default for MockHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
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
mod body_limit_tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn serve(body: Vec<u8>) -> (MockServer, String) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/blob"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        let url = format!("{}/blob", server.uri());
        (server, url)
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let (_server, url) = serve(vec![7u8; 4096]).await;
        let response = reqwest::get(&url).await.unwrap();
        let err = read_body_capped(response, 1024).await.unwrap_err();
        assert!(err.contains("larger than the 1024-byte limit"), "{err}");
    }

    #[tokio::test]
    async fn a_body_within_the_limit_is_read_whole() {
        let (_server, url) = serve(vec![7u8; 4096]).await;
        let response = reqwest::get(&url).await.unwrap();
        let body = read_body_capped(response, 4096).await.unwrap();
        assert_eq!(body.len(), 4096);
    }
}

#[cfg(test)]
mod token_request_url_tests {
    use super::token_request_url;

    #[test]
    fn challenge_values_are_form_encoded() {
        let url = token_request_url(
            "https://auth.example.test/token",
            Some("registry.example.test"),
            "repository:acme/app:pull,push",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://auth.example.test/token?service=registry.example.test&scope=repository%3Aacme%2Fapp%3Apull%2Cpush"
        );
    }

    /// A `&`, `#` or `=` in a challenge value stays inside that value: it cannot
    /// add a parameter or end the query, as it could when the URL was concatenated.
    #[test]
    fn a_value_cannot_inject_a_parameter_or_truncate_the_query() {
        let url = token_request_url(
            "https://auth.example.test/token",
            Some("svc&account=admin"),
            "repo#frag x",
        )
        .unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(parsed.fragment(), None);
        let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            [
                ("service".to_string(), "svc&account=admin".to_string()),
                ("scope".to_string(), "repo#frag x".to_string()),
            ]
        );
    }

    /// As `URLSearchParams.set` does: the realm's own query survives, and a
    /// `service`/`scope` it already names is replaced, not repeated.
    #[test]
    fn the_realm_query_is_kept_and_challenge_keys_replaced() {
        let url = token_request_url(
            "https://auth.example.test/token?client=x&service=stale&scope=stale",
            Some("fresh"),
            "repository:acme/app:pull",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://auth.example.test/token?client=x&service=fresh&scope=repository%3Aacme%2Fapp%3Apull"
        );
    }

    /// #1087: a challenge with no `scope` still sends `scope=` (empty), as the
    /// reference's `url.searchParams.set('scope', '')` does — it used to send none.
    /// A `scope` the realm already carries is replaced by the empty value too.
    #[test]
    fn without_a_challenge_scope_an_empty_scope_is_sent() {
        assert_eq!(
            token_request_url("https://auth.example.test/token?a=1", None, "").unwrap(),
            "https://auth.example.test/token?a=1&scope="
        );
        assert_eq!(
            token_request_url(
                "https://auth.example.test/token?scope=stale",
                Some("registry"),
                ""
            )
            .unwrap(),
            "https://auth.example.test/token?service=registry&scope="
        );
    }

    #[test]
    fn a_realm_that_is_not_a_url_is_an_error() {
        let err = token_request_url("not a url", Some("s"), "").unwrap_err();
        assert!(err.to_string().contains("Invalid realm"), "{err}");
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

        // Hermetic: no credential source from the host can take part.
        let client = ReqwestClient::with_timeout_and_env(
            Some(DEFAULT_TOTAL_TIMEOUT),
            CredentialEnv::empty(),
        )
        .expect("client");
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

        // The identity token itself never reaches the registry, in any encoding:
        // the registry sees exactly one anonymous request, then the exchanged
        // bearer token — nothing else (no `Basic` header, whatever it encodes).
        assert_eq!(
            manifest_request_auth(&server).await,
            vec![None, Some("Bearer tok-from-refresh".to_string())],
        );
    }

    /// The `Authorization` headers the registry's manifest endpoint received, in
    /// order. `None` is an anonymous request.
    async fn manifest_request_auth(server: &MockServer) -> Vec<Option<String>> {
        server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|r| r.url.path() == MANIFEST)
            .map(|r| {
                r.headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            })
            .collect()
    }

    /// #7: the refresh-token POST never follows a redirect. A realm that answers
    /// 307 to another server must not hand that server the identity token; the
    /// exchange goes anonymous instead, and a public pull still succeeds.
    #[tokio::test]
    async fn the_refresh_token_post_does_not_follow_a_redirect() {
        let server = MockServer::start().await;
        let elsewhere = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/token", elsewhere.uri()).as_str()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-stolen"}"#))
            .mount(&elsewhere)
            .await;

        let client = client_with(
            RegistryCredentials::IdentityToken {
                token: "idtok-must-stay-put".into(),
            },
            true,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous fallback after a redirected refresh-token request");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert!(
            elsewhere
                .received_requests()
                .await
                .expect("recording")
                .is_empty(),
            "the redirect target received the refresh-token request"
        );
        assert!(
            client.auth_diagnostics().auth_server_redirect,
            "the refused redirect is still recorded as a token-service redirect"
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

    /// A stub `docker-credential-<name>` in `bin` that logs each registry it is
    /// asked for to `<bin>/<name>.log`, optionally sleeps, then answers `user`/`secret`.
    #[cfg(unix)]
    fn write_logging_helper(
        bin: &std::path::Path,
        name: &str,
        sleep: &str,
        user: &str,
        secret: &str,
    ) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(bin).unwrap();
        let helper = bin.join(format!("docker-credential-{name}"));
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\nreg=$(cat)\nprintf '%s\\n' \"$reg\" >> '{}'\nsleep {sleep}\nprintf '{{\"Username\":\"{user}\",\"Secret\":\"{secret}\"}}'\n",
                bin.join(format!("{name}.log")).display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn helper_log(bin: &std::path::Path, name: &str) -> Vec<String> {
        std::fs::read_to_string(bin.join(format!("{name}.log")))
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    /// Lazy resolution, (a): a registry that serves anonymously never challenges,
    /// so no credential source is consulted — no helper runs — and the request
    /// carries no `Authorization` header, even with credentials configured for it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_registry_that_never_challenges_runs_no_helper_and_gets_no_credentials() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(MANIFEST))
            .respond_with(ResponseTemplate::new(200).set_body_string("public-manifest"))
            .mount(&server)
            .await;
        Mock::given(method("HEAD"))
            .and(path(MANIFEST))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let dir = tempfile::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        write_logging_helper(&bin, "test", "0", "helper-user", "helper-secret");
        std::fs::write(dir.path().join("config.json"), r#"{"credsStore":"test"}"#).unwrap();
        let client = client_with_resolver(
            dir.path(),
            &bin,
            RegistryCredentials::Basic {
                username: "ci".into(),
                password: "pat".into(),
            },
            &[],
        );
        let url = manifest_url(&server);
        assert_eq!(
            client.get(&url).await.expect("pull").as_ref(),
            b"public-manifest"
        );
        assert_eq!(
            client
                .get_with_headers_and_response(&url, HashMap::new())
                .await
                .expect("pull with headers")
                .body
                .as_ref(),
            b"public-manifest"
        );
        assert_eq!(client.head(&url, HashMap::new()).await.expect("head"), 200);

        assert!(
            helper_log(&bin, "test").is_empty(),
            "a helper ran for a public registry"
        );
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|r| r.headers.get("authorization").is_none()),
            "credentials were sent to a registry that never asked for them"
        );
    }

    /// Lazy resolution, (b): a bad credential for a registry whose anonymous token
    /// works does not break the pull. The first request is anonymous; the bad
    /// credential goes only to the token service, which refuses it; the anonymous
    /// retry there succeeds. (`DEVCONTAINERS_OCI_AUTH` stands in for an expired
    /// `GITHUB_TOKEN`, which only applies to `ghcr.io` itself.)
    #[tokio::test]
    async fn a_bad_credential_does_not_break_a_pull_the_anonymous_token_allows() {
        let server = MockServer::start().await;
        let port = server.address().port();
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(header(
                "authorization",
                basic("someone", "expired").as_str(),
            ))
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

        let dir = tempfile::TempDir::new().unwrap();
        let client = client_with_resolver(
            dir.path(),
            &dir.path().join("no-bin"),
            RegistryCredentials::None,
            &[(
                "DEVCONTAINERS_OCI_AUTH",
                format!("localhost:{port}|someone|expired").as_str(),
            )],
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("the anonymous token still serves the pull");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(
            manifest_request_auth(&server).await,
            vec![None, Some("Bearer tok-anon".to_string())],
            "the registry never sees the credential itself"
        );
        assert_eq!(
            token_request_auth(&server).await,
            vec![Some(basic("someone", "expired")), None]
        );
    }

    // ---- `--oci-auth-hardening` (#894) ----------------------------------------
    //
    // Each case runs twice, without and with hardening, and asserts the two differ
    // where the reference says they do: a test that passed both ways would cover
    // nothing.

    fn alice() -> RegistryCredentials {
        RegistryCredentials::Basic {
            username: "alice".into(),
            password: "s3cret".into(),
        }
    }

    fn hardened(client: ReqwestClient, on: bool) -> ReqwestClient {
        client.with_auth_policy(if on {
            OciAuthPolicy::hardened()
        } else {
            OciAuthPolicy::default()
        })
    }

    /// A token service on another authority (here, another port of `localhost`,
    /// over HTTP) is contacted normally, and refused under hardening: no request
    /// reaches it and the pull is an authentication failure.
    #[tokio::test]
    async fn hardening_refuses_a_token_service_on_another_authority() {
        for on in [false, true] {
            let registry = MockServer::start().await;
            let tokens = MockServer::start().await;
            let token_port = tokens.address().port();
            Mock::given(method("GET"))
                .and(path(MANIFEST))
                .and(header("authorization", "Bearer tok"))
                .respond_with(ResponseTemplate::new(200).set_body_string("private-manifest"))
                .with_priority(1)
                .mount(&registry)
                .await;
            Mock::given(method("GET"))
                .and(path(MANIFEST))
                .respond_with(
                    ResponseTemplate::new(401).insert_header(
                        "www-authenticate",
                        format!(
                            r#"Bearer realm="http://localhost:{token_port}/token",service="s""#
                        )
                        .as_str(),
                    ),
                )
                .with_priority(5)
                .mount(&registry)
                .await;
            Mock::given(method("GET"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok"}"#))
                .mount(&tokens)
                .await;

            let client = hardened(client_with(alice(), true), on);
            let result = client.get(&manifest_url(&registry)).await;
            let token_requests = token_request_auth(&tokens).await;
            if on {
                assert!(result.is_err(), "the untrusted realm was used");
                assert!(
                    token_requests.is_empty(),
                    "hardening contacted {token_requests:?}"
                );
            } else {
                assert_eq!(result.expect("pull").as_ref(), b"private-manifest");
                assert_eq!(token_requests, vec![Some(basic("alice", "s3cret"))]);
            }
            // Recorded either way: the diagnostic is not gated on the flag.
            assert!(client.auth_diagnostics().auth_lookup_would_be_blocked);
        }
    }

    /// A token request that redirects is followed normally, and is a failure
    /// under hardening: the redirect target never hears from deacon.
    #[tokio::test]
    async fn hardening_does_not_follow_a_token_redirect() {
        for on in [false, true] {
            let registry = MockServer::start().await;
            let elsewhere = MockServer::start().await;
            registry_requiring(&registry, "tok").await;
            Mock::given(method("GET"))
                .and(path("/token"))
                .respond_with(
                    ResponseTemplate::new(307)
                        .insert_header("location", format!("{}/token", elsewhere.uri()).as_str()),
                )
                .mount(&registry)
                .await;
            Mock::given(method("GET"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok"}"#))
                .mount(&elsewhere)
                .await;

            let client = hardened(
                ReqwestClient::with_auth_config(RegistryAuth::new()).expect("client"),
                on,
            );
            let result = client.get(&manifest_url(&registry)).await;
            let followed = token_request_auth(&elsewhere).await.len();
            if on {
                assert!(result.is_err(), "a redirected token request was used");
                assert_eq!(followed, 0, "hardening followed the token redirect");
            } else {
                assert_eq!(result.expect("pull").as_ref(), b"private-manifest");
                assert_eq!(followed, 1);
            }
        }
    }

    /// A registry request redirected to another authority, which answers with a
    /// `Bearer` challenge: normally the registry's credentials go to that token
    /// service; under hardening the exchange is anonymous.
    #[tokio::test]
    async fn hardening_withholds_credentials_from_a_challenge_that_came_from_elsewhere() {
        for on in [false, true] {
            let registry = MockServer::start().await;
            let elsewhere = MockServer::start().await;
            let port = elsewhere.address().port();
            Mock::given(method("GET"))
                .and(path(MANIFEST))
                .respond_with(ResponseTemplate::new(307).insert_header(
                    "location",
                    format!("http://localhost:{port}{MANIFEST}").as_str(),
                ))
                .mount(&registry)
                .await;
            registry_requiring(&elsewhere, "tok").await;
            Mock::given(method("GET"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok"}"#))
                .mount(&elsewhere)
                .await;

            let client = hardened(client_with(alice(), true), on);
            let _ = client.get(&manifest_url(&registry)).await;
            let expected = if on {
                vec![None]
            } else {
                vec![Some(basic("alice", "s3cret"))]
            };
            assert_eq!(
                token_request_auth(&elsewhere).await,
                expected,
                "hardening={on}"
            );
        }
    }

    /// The same, with a `Basic` challenge: normally answered with the registry's
    /// credentials (a second request to the registry); under hardening refused
    /// without a retry.
    #[tokio::test]
    async fn hardening_refuses_basic_credentials_for_a_challenge_from_elsewhere() {
        for on in [false, true] {
            let registry = MockServer::start().await;
            let elsewhere = MockServer::start().await;
            let port = elsewhere.address().port();
            Mock::given(method("GET"))
                .and(path(MANIFEST))
                .respond_with(ResponseTemplate::new(307).insert_header(
                    "location",
                    format!("http://localhost:{port}{MANIFEST}").as_str(),
                ))
                .mount(&registry)
                .await;
            basic_registry_requiring(&elsewhere, &basic("alice", "s3cret")).await;

            let client = hardened(client_with(alice(), true), on);
            let _ = client.get(&manifest_url(&registry)).await;
            let registry_requests = manifest_request_auth(&registry).await;
            let expected = if on {
                vec![None]
            } else {
                vec![None, Some(basic("alice", "s3cret"))]
            };
            assert_eq!(registry_requests, expected, "hardening={on}");
        }
    }

    /// Hardening changes nothing for a registry that keeps its token service on
    /// its own origin: credentials still reach it.
    #[tokio::test]
    async fn hardening_keeps_a_same_origin_token_exchange() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok"}"#))
            .mount(&server)
            .await;
        let client = hardened(client_with(alice(), true), true);
        assert_eq!(
            client
                .get(&manifest_url(&server))
                .await
                .expect("pull")
                .as_ref(),
            b"private-manifest"
        );
        assert_eq!(
            token_request_auth(&server).await,
            vec![Some(basic("alice", "s3cret"))]
        );
    }

    /// A registry whose manifest answers only to `authorization`, and challenges
    /// everything else with `Basic realm=...`.
    async fn basic_registry_requiring(server: &MockServer, authorization: &str) {
        for verb in ["GET", "HEAD"] {
            Mock::given(method(verb))
                .and(path(MANIFEST))
                .and(header("authorization", authorization))
                .respond_with(ResponseTemplate::new(200).set_body_string("basic-manifest"))
                .with_priority(1)
                .mount(server)
                .await;
            Mock::given(method(verb))
                .and(path(MANIFEST))
                .respond_with(
                    ResponseTemplate::new(401)
                        .insert_header("www-authenticate", r#"Basic realm="registry""#),
                )
                .with_priority(5)
                .mount(server)
                .await;
        }
    }

    /// Lazy resolution, (c) for a `Basic` challenge: one anonymous request, then
    /// one retry carrying the registry's username/password — for GET and HEAD.
    #[tokio::test]
    async fn a_basic_challenge_is_answered_with_the_registry_credentials() {
        let server = MockServer::start().await;
        basic_registry_requiring(&server, &basic("alice", "s3cret")).await;
        let client = client_with(
            RegistryCredentials::Basic {
                username: "alice".into(),
                password: "s3cret".into(),
            },
            true,
        );
        let url = manifest_url(&server);
        assert_eq!(
            client.get(&url).await.expect("pull").as_ref(),
            b"basic-manifest"
        );
        assert_eq!(client.head(&url, HashMap::new()).await.expect("head"), 200);
        assert_eq!(
            manifest_request_auth(&server).await,
            vec![
                None,
                Some(basic("alice", "s3cret")),
                None,
                Some(basic("alice", "s3cret"))
            ],
        );
    }

    /// Without username/password credentials there is nothing to answer a `Basic`
    /// challenge with: the reference gives up, and so does deacon.
    #[tokio::test]
    async fn a_basic_challenge_without_credentials_is_an_authentication_failure() {
        let server = MockServer::start().await;
        basic_registry_requiring(&server, &basic("alice", "s3cret")).await;
        let client = ReqwestClient::with_auth_config(RegistryAuth::new()).expect("client");
        let url = manifest_url(&server);
        let err = client.get(&url).await.expect_err("no credentials");
        assert!(err.to_string().contains("Authentication failed"), "{err}");
        assert_eq!(client.head(&url, HashMap::new()).await.expect("head"), 401);
        assert_eq!(manifest_request_auth(&server).await, vec![None, None]);
    }

    /// `DEACON_REGISTRY_TOKEN` (a bearer token for the registry itself) is
    /// presented as is once the registry challenges.
    #[tokio::test]
    async fn a_configured_bearer_token_answers_a_challenge_directly() {
        let server = MockServer::start().await;
        registry_requiring(&server, "registry-token").await;
        let client = client_with(
            RegistryCredentials::Bearer {
                token: "registry-token".into(),
            },
            false,
        );
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("pull with the configured bearer token");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(
            manifest_request_auth(&server).await,
            vec![None, Some("Bearer registry-token".to_string())]
        );
        assert!(token_request_auth(&server).await.is_empty());
    }

    /// Resolution is per registry: a slow helper for one registry does not hold up
    /// resolving another, and concurrent challenges from the slow registry still
    /// share a single helper run.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_helper_for_one_registry_does_not_block_another() {
        let dir = tempfile::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        write_logging_helper(&bin, "slow", "2", "slow-user", "slow-secret");
        let encoded = base64::engine::general_purpose::STANDARD.encode("fast:fast-pass");
        std::fs::write(
            dir.path().join("config.json"),
            format!(
                r#"{{"credHelpers":{{"slow.test":"slow"}},"auths":{{"fast.test":{{"auth":"{encoded}"}}}}}}"#
            ),
        )
        .unwrap();
        let client = client_with_resolver(dir.path(), &bin, RegistryCredentials::None, &[]);

        let slow_a = tokio::spawn({
            let client = client.clone();
            async move { client.credentials_for_url("https://slow.test/v2/a").await }
        });
        let slow_b = tokio::spawn({
            let client = client.clone();
            async move { client.credentials_for_url("https://slow.test/v2/b").await }
        });
        // Let the slow resolution start and claim its slot.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let fast = tokio::time::timeout(
            Duration::from_secs(1),
            client.credentials_for_url("https://fast.test/v2/x"),
        )
        .await
        .expect("resolving fast.test waited on slow.test's helper");
        assert_eq!(
            fast,
            RegistryCredentials::Basic {
                username: "fast".into(),
                password: "fast-pass".into()
            }
        );

        let expected = RegistryCredentials::Basic {
            username: "slow-user".into(),
            password: "slow-secret".into(),
        };
        assert_eq!(slow_a.await.unwrap(), expected);
        assert_eq!(slow_b.await.unwrap(), expected);
        assert_eq!(
            helper_log(&bin, "slow"),
            vec!["slow.test".to_string()],
            "the helper must run once for concurrent challenges from one registry"
        );
    }

    /// The real constructor (`new`/`with_timeout`'s path), pointed at a malformed
    /// `config.json` through an injected environment: construction must not fail,
    /// and neither must a pull.
    #[tokio::test]
    async fn a_malformed_config_json_does_not_fail_the_real_constructor() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok-anon").await;
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok-anon"}"#))
            .mount(&server)
            .await;
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("config.json"), "{ not json").unwrap();
        let client = ReqwestClient::with_timeout_and_env(
            Some(DEFAULT_TOTAL_TIMEOUT),
            CredentialEnv::fixed([
                ("DOCKER_CONFIG", dir.path().to_string_lossy().into_owned()),
                (
                    "PATH",
                    dir.path().join("no-bin").to_string_lossy().into_owned(),
                ),
            ]),
        )
        .expect("a malformed config.json must not fail client construction");
        let body = client
            .get(&manifest_url(&server))
            .await
            .expect("anonymous pull despite a malformed config.json");
        assert_eq!(body.as_ref(), b"private-manifest");
    }

    // ---- `--strict`: Basic credentials and a plain-HTTP realm (#1087) ----------
    //
    // A registry reached over HTTPS that names an `http://` token realm would have
    // its Basic credentials sent in cleartext. The default sends them, as the
    // reference does; strict refuses. Wiremock serves plain HTTP only, so the
    // exchange is driven directly with `challenge_is_https` set, the value
    // `send_authenticated` derives from the challenge response's URL.

    async fn token_service(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"token":"tok"}"#))
            .mount(server)
            .await;
    }

    fn plain_http_challenge(server: &MockServer) -> String {
        format!(
            r#"Bearer realm="http://localhost:{}/token",service="registry.example.test",scope="repository:acme/private:pull""#,
            server.address().port()
        )
    }

    #[tokio::test]
    async fn strict_refuses_basic_credentials_to_a_plain_http_realm_of_an_https_registry() {
        for strictness in [Strictness::Reference, Strictness::Strict] {
            let tokens = MockServer::start().await;
            token_service(&tokens).await;
            let client = client_with(alice(), false).with_strictness(strictness);
            let result = client
                .exchange_token(
                    &plain_http_challenge(&tokens),
                    "registry.example.test",
                    "registry.example.test",
                    true,
                    &alice(),
                )
                .await;
            let token_requests = token_request_auth(&tokens).await;
            match strictness {
                Strictness::Reference => {
                    assert_eq!(result.expect("default mode exchanges"), "tok");
                    assert_eq!(
                        token_requests,
                        vec![Some(basic("alice", "s3cret"))],
                        "the default sends the credentials, as the reference does"
                    );
                }
                Strictness::Strict => {
                    let err = result.expect_err("strict must refuse");
                    assert!(
                        err.downcast_ref::<StrictViolation>().is_some(),
                        "a strict refusal must stay a StrictViolation so \
                         send_authenticated surfaces it: {err:?}"
                    );
                    let message = err.to_string();
                    let realm = format!("http://localhost:{}/token", tokens.address().port());
                    for needle in [realm.as_str(), "registry.example.test", "--strict"] {
                        assert!(message.contains(needle), "{needle:?} not in {message:?}");
                    }
                    assert!(
                        token_requests.is_empty(),
                        "strict contacted the realm: {token_requests:?}"
                    );
                }
            }
        }
    }

    /// Strict leaves a plain-HTTP REGISTRY alone (`localhost`): everything already
    /// travels in the clear there. Driven end to end through `get`.
    #[tokio::test]
    async fn strict_still_sends_basic_credentials_when_the_registry_is_plain_http() {
        let server = MockServer::start().await;
        registry_requiring(&server, "tok").await;
        token_service(&server).await;
        let client = client_with(alice(), true).with_strictness(Strictness::Strict);
        let body = client.get(&manifest_url(&server)).await.expect("pull");
        assert_eq!(body.as_ref(), b"private-manifest");
        assert_eq!(
            token_request_auth(&server).await,
            vec![Some(basic("alice", "s3cret"))]
        );
    }

    /// Strict without Basic credentials: an anonymous exchange carries no secret,
    /// so a plain-HTTP realm is contacted as before.
    #[tokio::test]
    async fn strict_allows_an_anonymous_exchange_with_a_plain_http_realm() {
        let tokens = MockServer::start().await;
        token_service(&tokens).await;
        let client =
            client_with(RegistryCredentials::None, false).with_strictness(Strictness::Strict);
        let token = client
            .exchange_token(
                &plain_http_challenge(&tokens),
                "registry.example.test",
                "registry.example.test",
                true,
                &RegistryCredentials::None,
            )
            .await
            .expect("anonymous exchange");
        assert_eq!(token, "tok");
        assert_eq!(token_request_auth(&tokens).await, vec![None]);
    }

    #[test]
    fn the_strict_realm_rule_covers_exactly_https_registry_to_http_realm() {
        let refuse = |strictness, https, realm| {
            strict_basic_realm_refusal(strictness, https, realm, "registry.example.test")
        };
        assert!(refuse(Strictness::Strict, true, "http://auth.example.test/token").is_some());
        assert!(
            refuse(
                Strictness::Reference,
                true,
                "http://auth.example.test/token"
            )
            .is_none()
        );
        assert!(refuse(Strictness::Strict, false, "http://auth.example.test/token").is_none());
        assert!(refuse(Strictness::Strict, true, "https://auth.example.test/token").is_none());
    }

    // ---- a challenge without `scope` (#1087) -----------------------------------

    /// The token request carries `scope=` (empty) when the challenge names none, as
    /// the reference's does (`httpOCIRegistry.ts:299`, `:548`); deacon used to omit
    /// the parameter.
    #[tokio::test]
    async fn a_challenge_without_a_scope_sends_an_empty_scope() {
        let server = MockServer::start().await;
        let port = server.address().port();
        Mock::given(method("GET"))
            .and(path(MANIFEST))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(200).set_body_string("private-manifest"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(MANIFEST))
            .respond_with(
                ResponseTemplate::new(401).insert_header(
                    "www-authenticate",
                    format!(r#"Bearer realm="http://localhost:{port}/token",service="localhost""#)
                        .as_str(),
                ),
            )
            .with_priority(5)
            .mount(&server)
            .await;
        token_service(&server).await;

        let client = client_with(RegistryCredentials::None, false);
        let body = client.get(&manifest_url(&server)).await.expect("pull");
        assert_eq!(body.as_ref(), b"private-manifest");

        let queries: Vec<Vec<(String, String)>> = server
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|r| r.url.path() == "/token")
            .map(|r| r.url.query_pairs().into_owned().collect())
            .collect();
        assert_eq!(
            queries,
            vec![vec![
                ("service".to_string(), "localhost".to_string()),
                ("scope".to_string(), String::new()),
            ]]
        );
    }
}

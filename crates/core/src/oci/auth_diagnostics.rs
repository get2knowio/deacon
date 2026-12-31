//! What OCI auth hardening WOULD do, observed while not enforcing it.
//!
//! The reference CLI emits an `ociAuthDiagnostics` object from
//! `read-configuration` (added at oracle 0.89.0; kinds/reasons at 0.91.0), and it
//! is easy to mistake for the output of a feature deacon does not have. It is not.
//! Upstream's `recordOCIAuthDiagnostic` never consults `params.ociAuthHardening` —
//! the flag gates ENFORCEMENT at five separate sites, while these fields are
//! recorded unconditionally on the ordinary path. They answer a migration question:
//! *if you turned hardening on, what would have broken?*
//!
//! So this is an observation, not a capability. Every input is something deacon
//! already handles — it performs the token request, it parses the `realm` out of the
//! `WWW-Authenticate` challenge, and it knows which registry the reference named.
//! What was missing was the small policy predicate, which is ported here.
//!
//! Booleans default to `false`, and the kind/reason arrays default to empty. Empty
//! here means "not observed", which is the truth when no registry was contacted at
//! all. That matters for parity: the reference emits the object on every
//! `read-configuration`, including one that resolves no Features, so the absence of
//! traffic is reported as three falses and two empty arrays rather than as missing
//! fields (oracle 0.92.0).

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tracing::info;

use super::auth_policy::OciAuthPolicy;
use super::utils::registry_scheme;

/// Hostnames Docker Hub answers distribution requests on.
///
/// Upstream keeps the same set (`dockerHubRegistryHosts`) because a Docker Hub
/// reference and the request it produces legitimately use different authorities — a
/// challenge arriving from `auth.docker.io` for a `registry-1.docker.io` request is
/// the registry talking to itself, not a redirect somewhere else. Comparing origins
/// without this equivalence would record a diagnostic on every Docker Hub pull.
const DOCKER_HUB_REGISTRY_HOSTS: &[&str] = &[
    "docker.io",
    "index.docker.io",
    "registry-1.docker.io",
    "registry.hub.docker.com",
];

/// What kind of OCI lookup was in flight when a token realm would be blocked.
///
/// Upstream's `OCIAuthLookupKind`. Deacon's consumer surface records `feature` and
/// `template` today; `image` is reserved for symmetry with the reference.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OciAuthLookupKind {
    Image,
    #[default]
    Feature,
    Template,
}

/// Why hardening would refuse a token-service realm.
///
/// Upstream's `OCIAuthLookupBlockedReason`, checked in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OciAuthLookupBlockedReason {
    HttpRealm,
    DifferentPort,
    ParentDomain,
    DifferentHost,
}

/// The observations, as the reference serializes them (oracle 0.92.0).
///
/// Emitted, always with all five fields, by `read-configuration`, by `up` on
/// success AND on error, and by `build` on success — the four documents the
/// reference attaches it to. Not by `build`'s error document, `set-up`,
/// `run-user-commands` or `exec`, which do not carry it there either.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciAuthDiagnosticsSnapshot {
    /// A token-service realm that hardening would refuse to contact: not
    /// same-authority with the registry, and not a configured cross-origin host.
    pub auth_lookup_would_be_blocked: bool,
    /// Lookup kinds that recorded a blocked realm (empty when none observed).
    pub auth_lookup_blocked_kinds: Vec<OciAuthLookupKind>,
    /// Reasons those realms would be blocked (empty when none observed).
    pub auth_lookup_blocked_reasons: Vec<OciAuthLookupBlockedReason>,
    /// A request or challenge origin that hardening would refuse to forward the
    /// registry's credentials to.
    pub registry_redirect_would_prevent_credential_forwarding: bool,
    /// The token request was redirected.
    pub auth_server_redirect: bool,
}

/// Accumulator shared with whatever is making registry requests.
///
/// Atomics for the independent set-once flags; a mutex for the ordered unique
/// kind/reason arrays (upstream pushes then sorts). `Relaxed` is sufficient for the
/// flags because nothing orders on them — the snapshot is read after the work
/// completes, and each flag's only transition is `false -> true`.
#[derive(Debug, Default)]
pub struct OciAuthDiagnostics {
    auth_lookup_would_be_blocked: AtomicBool,
    registry_redirect_would_prevent_credential_forwarding: AtomicBool,
    auth_server_redirect: AtomicBool,
    blocked_kinds: Mutex<Vec<OciAuthLookupKind>>,
    blocked_reasons: Mutex<Vec<OciAuthLookupBlockedReason>>,
    /// Kind of the in-flight lookup. Defaults to Feature — the surface deacon's
    /// OCI client serves for Features. Callers that fetch templates set Template.
    lookup_kind: Mutex<OciAuthLookupKind>,
}

impl OciAuthDiagnostics {
    /// A fresh accumulator, shareable by clone.
    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The accumulator for this whole CLI invocation.
    ///
    /// The reference creates ONE `ociAuthDiagnostics` object per command and
    /// threads it into every registry request the command makes; the result
    /// document reports that object. A deacon process is one invocation, and its
    /// fetchers are built deep inside `up`'s and `build`'s Feature resolution,
    /// so the default fetchers report here and the result document reads
    /// [`Self::invocation_snapshot`] — the same object, without threading it
    /// through every layer in between. A client constructed directly keeps its
    /// own accumulator, which is what isolated tests want.
    pub fn invocation() -> Arc<Self> {
        static INVOCATION: OnceLock<Arc<OciAuthDiagnostics>> = OnceLock::new();
        Arc::clone(INVOCATION.get_or_init(Self::new_shared))
    }

    /// What this invocation's registry traffic observed so far. "Nothing" —
    /// three falses and two empty arrays — when it made none.
    pub fn invocation_snapshot() -> OciAuthDiagnosticsSnapshot {
        Self::invocation().snapshot()
    }

    /// Set the kind recorded on the next blocked-realm observation.
    pub fn set_lookup_kind(&self, kind: OciAuthLookupKind) {
        if let Ok(mut guard) = self.lookup_kind.lock() {
            *guard = kind;
        }
    }

    /// Record once, and log the reason the first time — mirroring upstream, which
    /// writes its explanatory message only on the transition so a repeated
    /// observation does not repeat the line.
    fn record(flag: &AtomicBool, message: &str) {
        if !flag.swap(true, Ordering::Relaxed) {
            info!("OCI auth diagnostics: {}", message);
        }
    }

    /// Insert `value` into a sorted unique list. Returns whether it was new.
    fn push_unique<T: Ord + Copy>(list: &Mutex<Vec<T>>, value: T) -> bool {
        let Ok(mut guard) = list.lock() else {
            return false;
        };
        if guard.contains(&value) {
            return false;
        }
        guard.push(value);
        guard.sort_unstable();
        true
    }

    /// The token request for `requested_url` ended at `final_url`.
    ///
    /// Upstream sets the flag whenever the response was redirected, whether or not
    /// the origin changed, and distinguishes the two only in the message. reqwest
    /// exposes no `redirected` boolean, so the faithful proxy is that the final URL
    /// differs from the requested one.
    pub fn observe_token_request(&self, requested_url: &str, final_url: &str) {
        if requested_url == final_url {
            return;
        }
        let requested_origin = origin_of(requested_url);
        let final_origin = origin_of(final_url);
        let where_to = match (&requested_origin, &final_origin) {
            (Some(a), Some(b)) if a == b => format!("within origin '{a}'"),
            (Some(a), Some(b)) => format!("from origin '{a}' to '{b}'"),
            _ => format!("from '{requested_url}' to '{final_url}'"),
        };
        Self::record(
            &self.auth_server_redirect,
            &format!("Authentication server redirected a token request {where_to}."),
        );
    }

    /// A `401`/`403` challenge arrived for `requested_url`, answered from
    /// `response_url`, while fetching from `registry`.
    ///
    /// Upstream records when EITHER the request was not to the registry's own origin
    /// or the challenge did not come from it — under hardening, the registry's
    /// credentials would be withheld in both cases.
    pub fn observe_auth_challenge(&self, registry: &str, requested_url: &str, response_url: &str) {
        let request_can_use_credentials = is_oci_registry_origin(requested_url, registry);
        let challenge_from_registry = is_oci_registry_origin(response_url, registry);
        if request_can_use_credentials && challenge_from_registry {
            return;
        }
        let requested_host = host_of(requested_url).unwrap_or_else(|| requested_url.to_string());
        let challenge_host = host_of(response_url).unwrap_or_else(|| response_url.to_string());
        Self::record(
            &self.registry_redirect_would_prevent_credential_forwarding,
            &format!(
                "Request to '{requested_host}' with authentication challenge from \
                 '{challenge_host}' would prevent forwarding registry '{registry}' \
                 credentials with OCI auth hardening."
            ),
        );
    }

    /// The challenge named `realm` as its token service, for `registry`.
    /// `registry` is the authority the challenge came from, and `policy` supplies
    /// the trusted cross-origin mappings (the built-in defaults plus
    /// `--allow-cross-origin-auth-host`, which the reference unions here too).
    pub fn observe_token_service_realm(&self, registry: &str, realm: &str, policy: &OciAuthPolicy) {
        if is_allowed_token_service_realm(realm, registry, policy) {
            return;
        }
        let Some(reason) = blocked_realm_reason(registry, realm) else {
            return;
        };
        let kind = self
            .lookup_kind
            .lock()
            .map(|g| *g)
            .unwrap_or(OciAuthLookupKind::Feature);
        let kind_new = Self::push_unique(&self.blocked_kinds, kind);
        let reason_new = Self::push_unique(&self.blocked_reasons, reason);
        self.auth_lookup_would_be_blocked
            .store(true, Ordering::Relaxed);
        if kind_new || reason_new {
            let realm_origin = origin_of(realm).unwrap_or_else(|| realm.to_string());
            let registry_host = host_of(registry)
                .or_else(|| Some(registry.to_string()))
                .unwrap_or_default();
            let reason_label = match reason {
                OciAuthLookupBlockedReason::HttpRealm => "httpRealm",
                OciAuthLookupBlockedReason::DifferentPort => "differentPort",
                OciAuthLookupBlockedReason::ParentDomain => "parentDomain",
                OciAuthLookupBlockedReason::DifferentHost => "differentHost",
            };
            let kind_label = match kind {
                OciAuthLookupKind::Image => "image",
                OciAuthLookupKind::Feature => "feature",
                OciAuthLookupKind::Template => "template",
            };
            info!(
                "OCI auth diagnostics: Authentication lookup for {kind_label} from registry \
                 '{registry_host}' to realm origin '{realm_origin}' would be blocked by OCI \
                 auth hardening ({reason_label})."
            );
        }
    }

    /// Read the accumulated observations.
    pub fn snapshot(&self) -> OciAuthDiagnosticsSnapshot {
        OciAuthDiagnosticsSnapshot {
            auth_lookup_would_be_blocked: self.auth_lookup_would_be_blocked.load(Ordering::Relaxed),
            auth_lookup_blocked_kinds: self
                .blocked_kinds
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default(),
            auth_lookup_blocked_reasons: self
                .blocked_reasons
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default(),
            registry_redirect_would_prevent_credential_forwarding: self
                .registry_redirect_would_prevent_credential_forwarding
                .load(Ordering::Relaxed),
            auth_server_redirect: self.auth_server_redirect.load(Ordering::Relaxed),
        }
    }
}

/// `scheme://host[:port]` of `url`, lowercased, or `None` if it does not parse.
fn origin_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(match parsed.port() {
        Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
        None => format!("{}://{}", parsed.scheme(), host),
    })
}

/// Authority (`host[:port]`) of `url`, lowercased.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// Hostname only (no port), lowercased.
fn hostname_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    Some(parsed.host_str()?.to_ascii_lowercase())
}

/// Is `url` the registry's own origin — upstream's `isOCIRegistryOrigin`?
///
/// Exact origin match, or both sides HTTPS Docker Hub authorities.
pub(crate) fn is_oci_registry_origin(url: &str, registry: &str) -> bool {
    let Some(url_origin) = origin_of(url) else {
        return false;
    };
    let registry_url = format!("{}://{}", registry_scheme(registry), registry);
    let Some(registry_origin) = origin_of(&registry_url) else {
        return false;
    };
    if url_origin == registry_origin {
        return true;
    }
    let (Some(url_host), Some(registry_host)) = (host_of(url), host_of(&registry_url)) else {
        return false;
    };
    url_origin.starts_with("https://")
        && registry_origin.starts_with("https://")
        && DOCKER_HUB_REGISTRY_HOSTS.contains(&url_host.as_str())
        && DOCKER_HUB_REGISTRY_HOSTS.contains(&registry_host.as_str())
}

/// Would hardening permit contacting `realm` as `registry`'s token service?
///
/// Upstream's `isAllowedTokenServiceRealmForPolicy` / `isSameAuthorityHttpOrHttps`:
/// same host AND (HTTPS, or HTTP to localhost), or HTTPS to a cross-origin host
/// `policy` trusts (the built-in defaults plus `--allow-cross-origin-auth-host`).
/// An HTTP realm on a non-localhost same host is blocked (`httpRealm`) — matching
/// the reference, not a lenient same-host-only check.
pub(crate) fn is_allowed_token_service_realm(
    realm: &str,
    registry: &str,
    policy: &OciAuthPolicy,
) -> bool {
    let Ok(realm_url) = reqwest::Url::parse(realm) else {
        return false;
    };
    let registry_url = format!("{}://{}", registry_scheme(registry), registry);
    let Some(registry_host) = host_of(&registry_url) else {
        return false;
    };
    let Some(realm_host) = host_of(realm) else {
        return false;
    };
    if realm_host == registry_host {
        return realm_url.scheme() == "https"
            || (realm_url.scheme() == "http"
                && realm_url
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case("localhost")));
    }
    realm_url.scheme() == "https" && policy.trusts_cross_origin(&registry_host, &realm_host)
}

/// Classify why `realm` would be blocked for `registry` — upstream's reason order.
fn blocked_realm_reason(registry: &str, realm: &str) -> Option<OciAuthLookupBlockedReason> {
    let realm_url = reqwest::Url::parse(realm).ok()?;
    if realm_url.scheme() != "https" {
        return Some(OciAuthLookupBlockedReason::HttpRealm);
    }
    let registry_url = format!("{}://{}", registry_scheme(registry), registry);
    let registry_host = hostname_of(&registry_url)?;
    let realm_host = realm_url.host_str()?.to_ascii_lowercase();
    if realm_host == registry_host {
        return Some(OciAuthLookupBlockedReason::DifferentPort);
    }
    if registry_host.ends_with(&format!(".{realm_host}")) {
        return Some(OciAuthLookupBlockedReason::ParentDomain);
    }
    Some(OciAuthLookupBlockedReason::DifferentHost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_accumulator_reports_nothing_observed() {
        // The reference emits the object on every `read-configuration`, including one
        // that contacts no registry, so "no traffic" must read as three falses and two
        // empty arrays rather than as missing fields.
        let d = OciAuthDiagnostics::default();
        let snap = d.snapshot();
        assert_eq!(snap, OciAuthDiagnosticsSnapshot::default());
        assert!(!snap.auth_server_redirect);
        assert!(snap.auth_lookup_blocked_kinds.is_empty());
        assert!(snap.auth_lookup_blocked_reasons.is_empty());
    }

    #[test]
    fn empty_diagnostics_serialize_with_empty_kind_and_reason_arrays() {
        let json = serde_json::to_value(OciAuthDiagnosticsSnapshot::default()).unwrap();
        assert_eq!(json["authLookupWouldBeBlocked"], false);
        assert_eq!(json["authLookupBlockedKinds"], serde_json::json!([]));
        assert_eq!(json["authLookupBlockedReasons"], serde_json::json!([]));
        assert_eq!(
            json["registryRedirectWouldPreventCredentialForwarding"],
            false
        );
        assert_eq!(json["authServerRedirect"], false);
    }

    #[test]
    fn a_redirected_token_request_is_recorded_and_an_unredirected_one_is_not() {
        let d = OciAuthDiagnostics::default();
        d.observe_token_request("https://ghcr.io/token?x=1", "https://ghcr.io/token?x=1");
        assert!(
            !d.snapshot().auth_server_redirect,
            "same URL is no redirect"
        );

        d.observe_token_request("https://ghcr.io/token", "https://auth.ghcr.io/token");
        assert!(d.snapshot().auth_server_redirect);
    }

    #[test]
    fn a_same_origin_redirect_still_counts() {
        // Upstream sets the flag on `response.redirected` regardless of origin and
        // uses the origin only to word the message. A rule that required an origin
        // CHANGE would miss a within-origin redirect the reference reports.
        let d = OciAuthDiagnostics::default();
        d.observe_token_request("https://ghcr.io/token", "https://ghcr.io/token/v2");
        assert!(d.snapshot().auth_server_redirect);
    }

    #[test]
    fn a_challenge_from_the_registry_itself_is_not_a_credential_forwarding_risk() {
        let d = OciAuthDiagnostics::default();
        d.observe_auth_challenge(
            "ghcr.io",
            "https://ghcr.io/v2/x/manifests/1",
            "https://ghcr.io/v2/x/manifests/1",
        );
        assert!(
            !d.snapshot()
                .registry_redirect_would_prevent_credential_forwarding,
            "the ordinary case must not record a diagnostic"
        );
    }

    #[test]
    fn a_challenge_from_elsewhere_is_recorded() {
        let d = OciAuthDiagnostics::default();
        d.observe_auth_challenge(
            "ghcr.io",
            "https://ghcr.io/v2/x/manifests/1",
            "https://cdn.example.com/v2/x/manifests/1",
        );
        assert!(
            d.snapshot()
                .registry_redirect_would_prevent_credential_forwarding
        );
    }

    #[test]
    fn docker_hubs_several_authorities_are_the_same_registry() {
        // Without this equivalence a diagnostic would be recorded on every Docker Hub
        // pull, which is the noise upstream's `dockerHubRegistryHosts` exists to avoid.
        assert!(is_oci_registry_origin(
            "https://registry-1.docker.io/v2/library/alpine/manifests/3.19",
            "docker.io"
        ));
        assert!(is_oci_registry_origin(
            "https://index.docker.io/v2/",
            "registry.hub.docker.com"
        ));
        assert!(
            !is_oci_registry_origin("https://ghcr.io/v2/", "docker.io"),
            "the equivalence must not reach beyond Docker Hub"
        );
    }

    #[test]
    fn a_same_authority_realm_is_allowed_and_a_cross_origin_one_is_not() {
        assert!(is_allowed_token_service_realm(
            "https://ghcr.io/token",
            "ghcr.io",
            &OciAuthPolicy::default(),
        ));
        // deacon has no `--allow-cross-origin-auth-host`, so only upstream's
        // built-in mappings are trusted, and a realm outside them would be blocked.
        assert!(!is_allowed_token_service_realm(
            "https://auth.ghcr.io/token",
            "ghcr.io",
            &OciAuthPolicy::default(),
        ));
        assert!(!is_allowed_token_service_realm(
            "not a url",
            "ghcr.io",
            &OciAuthPolicy::default()
        ));
    }

    #[test]
    fn docker_hub_and_gitlab_token_services_are_trusted_by_default() {
        // Upstream's `defaultAllowedCrossOriginAuthHosts`. Without them every
        // Docker Hub Feature pull would report `authLookupWouldBeBlocked: true`,
        // which the reference never does.
        for registry in [
            "registry-1.docker.io",
            "registry.docker.io",
            "docker.io",
            "index.docker.io",
        ] {
            assert!(
                is_allowed_token_service_realm(
                    "https://auth.docker.io/token",
                    registry,
                    &OciAuthPolicy::default()
                ),
                "{registry} -> auth.docker.io"
            );
        }
        assert!(is_allowed_token_service_realm(
            "https://gitlab.com/jwt/auth",
            "registry.gitlab.com",
            &OciAuthPolicy::default(),
        ));
        // HTTPS only, and only in the listed direction.
        assert!(!is_allowed_token_service_realm(
            "http://auth.docker.io/token",
            "registry-1.docker.io",
            &OciAuthPolicy::default(),
        ));
        assert!(!is_allowed_token_service_realm(
            "https://auth.docker.io/token",
            "ghcr.io",
            &OciAuthPolicy::default(),
        ));
        let d = OciAuthDiagnostics::default();
        d.observe_token_service_realm(
            "registry-1.docker.io",
            "https://auth.docker.io/token",
            &OciAuthPolicy::default(),
        );
        assert_eq!(d.snapshot(), OciAuthDiagnosticsSnapshot::default());
    }

    #[test]
    fn the_invocation_accumulator_is_one_object() {
        // Every default fetcher reports into it and the result document reads
        // it, so two handles must observe each other's writes.
        let a = OciAuthDiagnostics::invocation();
        let b = OciAuthDiagnostics::invocation();
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn the_snapshot_serializes_in_the_references_shape() {
        // The exact document the reference prints when nothing was observed
        // (`createOCIAuthDiagnostics()`), key for key, oracle 0.92.0.
        let json = serde_json::to_value(OciAuthDiagnosticsSnapshot::default()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "authLookupWouldBeBlocked": false,
                "authLookupBlockedKinds": [],
                "authLookupBlockedReasons": [],
                "registryRedirectWouldPreventCredentialForwarding": false,
                "authServerRedirect": false
            })
        );
    }

    #[test]
    fn a_localhost_registry_is_matched_over_http_including_with_a_port() {
        // `registry_scheme` takes the HOSTNAME, so the port does not defeat it — the
        // shape every local-registry test uses.
        assert_eq!(registry_scheme("localhost:5000"), "http");
        assert_eq!(registry_scheme("LOCALHOST"), "http");
        assert_eq!(registry_scheme("ghcr.io"), "https");
        assert!(is_oci_registry_origin(
            "http://localhost:5000/v2/x/manifests/1",
            "localhost:5000"
        ));
        assert!(is_allowed_token_service_realm(
            "http://localhost:5000/token",
            "localhost:5000",
            &OciAuthPolicy::default(),
        ));
    }

    #[test]
    fn recording_twice_stays_recorded() {
        let d = OciAuthDiagnostics::default();
        d.observe_token_request("https://a.test/t", "https://b.test/t");
        d.observe_token_request("https://a.test/t", "https://b.test/t");
        assert!(d.snapshot().auth_server_redirect);
    }

    #[test]
    fn a_blocked_realm_populates_kinds_and_reasons() {
        let d = OciAuthDiagnostics::default();
        d.set_lookup_kind(OciAuthLookupKind::Feature);
        d.observe_token_service_realm(
            "ghcr.io",
            "https://auth.ghcr.io/token",
            &OciAuthPolicy::default(),
        );
        let snap = d.snapshot();
        assert!(snap.auth_lookup_would_be_blocked);
        assert_eq!(
            snap.auth_lookup_blocked_kinds,
            vec![OciAuthLookupKind::Feature]
        );
        assert_eq!(
            snap.auth_lookup_blocked_reasons,
            vec![OciAuthLookupBlockedReason::DifferentHost]
        );

        // A second observation of the same kind/reason stays unique.
        d.observe_token_service_realm(
            "ghcr.io",
            "https://other.example/token",
            &OciAuthPolicy::default(),
        );
        let snap = d.snapshot();
        assert_eq!(
            snap.auth_lookup_blocked_kinds,
            vec![OciAuthLookupKind::Feature]
        );
        assert_eq!(
            snap.auth_lookup_blocked_reasons,
            vec![OciAuthLookupBlockedReason::DifferentHost]
        );

        d.set_lookup_kind(OciAuthLookupKind::Template);
        d.observe_token_service_realm(
            "registry.example.com",
            "http://registry.example.com/token",
            &OciAuthPolicy::default(),
        );
        let snap = d.snapshot();
        assert_eq!(
            snap.auth_lookup_blocked_kinds,
            vec![OciAuthLookupKind::Feature, OciAuthLookupKind::Template]
        );
        assert!(
            snap.auth_lookup_blocked_reasons
                .contains(&OciAuthLookupBlockedReason::HttpRealm)
        );

        let json = serde_json::to_value(&snap).unwrap();
        assert_eq!(
            json["authLookupBlockedKinds"],
            serde_json::json!(["feature", "template"])
        );
        assert!(
            json["authLookupBlockedReasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "httpRealm")
        );
    }

    #[test]
    fn blocked_realm_reason_order_matches_upstream() {
        assert_eq!(
            blocked_realm_reason("ghcr.io", "http://ghcr.io/token"),
            Some(OciAuthLookupBlockedReason::HttpRealm)
        );
        assert_eq!(
            blocked_realm_reason("ghcr.io", "https://ghcr.io:8443/token"),
            Some(OciAuthLookupBlockedReason::DifferentPort)
        );
        assert_eq!(
            blocked_realm_reason("registry.example.com", "https://example.com/token"),
            Some(OciAuthLookupBlockedReason::ParentDomain)
        );
        assert_eq!(
            blocked_realm_reason("ghcr.io", "https://auth.ghcr.io/token"),
            Some(OciAuthLookupBlockedReason::DifferentHost)
        );
    }

    /// `--allow-cross-origin-auth-host` extends the trusted mappings, for HTTPS
    /// realms only, and the diagnostic honors it as the reference's does (#894).
    #[test]
    fn a_flagged_mapping_trusts_an_https_cross_origin_realm() {
        let policy = OciAuthPolicy::from_flags(true, &["reg.example=auth.example".to_string()])
            .expect("valid mapping");
        assert!(is_allowed_token_service_realm(
            "https://auth.example/token",
            "reg.example",
            &policy
        ));
        assert!(!is_allowed_token_service_realm(
            "http://auth.example/token",
            "reg.example",
            &policy
        ));
        assert!(!is_allowed_token_service_realm(
            "https://auth.example/token",
            "reg.example",
            &OciAuthPolicy::default()
        ));
        let d = OciAuthDiagnostics::default();
        d.observe_token_service_realm("reg.example", "https://auth.example/token", &policy);
        assert!(!d.snapshot().auth_lookup_would_be_blocked);
    }
}

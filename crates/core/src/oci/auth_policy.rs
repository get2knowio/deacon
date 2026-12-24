//! `--oci-auth-hardening` and `--allow-cross-origin-auth-host` (#894).
//!
//! The reference CLI's two global flags, measured against its compiled source at
//! oracle 0.92.0 (`parseAllowedCrossOriginAuthHosts`, `isSameAuthorityHttpOrHttps`
//! and `requestEnsureAuthenticated`). With hardening on, deacon's registry client:
//!
//! - sends a registry's credentials, to the registry or to its token service, only
//!   when the request went to the registry's own origin AND the challenge came
//!   from there too;
//! - refuses a token service on another host unless the registry-to-auth-host
//!   mapping is trusted (a built-in default, or `--allow-cross-origin-auth-host`);
//! - does not follow redirects on token requests.
//!
//! With hardening off, nothing changes: what hardening WOULD block is still
//! reported through [`super::OciAuthDiagnostics`], as in the reference.
//!
//! The policy is resolved once at the CLI tier and installed for the invocation
//! ([`OciAuthPolicy::install_for_invocation`]); every [`super::ReqwestClient`]
//! constructor reads it, the way the fetchers built deep inside Feature
//! resolution already report into [`super::OciAuthDiagnostics::invocation`].
//! A test that needs a specific policy sets it on the client directly
//! ([`super::ReqwestClient::with_auth_policy`]).

use std::sync::OnceLock;

/// Registry-to-token-service mappings trusted without being told to.
///
/// The reference's `defaultAllowedCrossOriginAuthHosts`, which it unions with
/// `--allow-cross-origin-auth-host`. Without them every Docker Hub pull, whose
/// realm is `auth.docker.io`, would be refused under hardening.
pub(crate) const DEFAULT_CROSS_ORIGIN_AUTH_HOSTS: &[(&str, &str)] = &[
    ("registry-1.docker.io", "auth.docker.io"),
    ("registry.docker.io", "auth.docker.io"),
    ("docker.io", "auth.docker.io"),
    ("index.docker.io", "auth.docker.io"),
    ("registry.gitlab.com", "gitlab.com"),
];

/// Why the two flags were refused. The messages are the reference's own.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OciAuthPolicyError {
    #[error("--allow-cross-origin-auth-host requires --oci-auth-hardening.")]
    RequiresHardening,
    #[error("Invalid cross-origin auth host '{0}'. Expected '<registry-host>=<auth-host>'.")]
    InvalidMapping(String),
    #[error("Invalid authority '{0}'.")]
    InvalidAuthority(String),
    #[error("the OCI auth policy is already set for this invocation")]
    AlreadyInstalled,
}

/// How deacon's registry client treats credentials and token services.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OciAuthPolicy {
    hardening: bool,
    /// `(registry authority, auth authority)`, lowercased, from
    /// `--allow-cross-origin-auth-host`; the built-in defaults are not repeated here.
    cross_origin_auth_hosts: Vec<(String, String)>,
}

static INVOCATION: OnceLock<OciAuthPolicy> = OnceLock::new();

impl OciAuthPolicy {
    /// The policy the two flags describe, validated the way the reference
    /// validates them: a mapping without hardening is refused first, then each
    /// mapping must be `<registry-host>=<auth-host>` with two valid authorities.
    pub fn from_flags(
        hardening: bool,
        cross_origin_auth_hosts: &[String],
    ) -> Result<Self, OciAuthPolicyError> {
        if !cross_origin_auth_hosts.is_empty() && !hardening {
            return Err(OciAuthPolicyError::RequiresHardening);
        }
        let cross_origin_auth_hosts = cross_origin_auth_hosts
            .iter()
            .map(|mapping| parse_mapping(mapping))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            hardening,
            cross_origin_auth_hosts,
        })
    }

    /// Hardening on, with no extra mappings.
    pub fn hardened() -> Self {
        Self {
            hardening: true,
            cross_origin_auth_hosts: Vec::new(),
        }
    }

    /// Is hardening on?
    pub fn hardening(&self) -> bool {
        self.hardening
    }

    /// Make this the policy of every registry client built from now on in this
    /// process. Set once, by the CLI, before any client exists.
    pub fn install_for_invocation(self) -> Result<(), OciAuthPolicyError> {
        INVOCATION
            .set(self)
            .map_err(|_| OciAuthPolicyError::AlreadyInstalled)
    }

    /// The installed policy, or the default (hardening off) when none was.
    pub fn invocation() -> Self {
        INVOCATION.get().cloned().unwrap_or_default()
    }

    /// May `registry` (an authority, `host[:port]`) send its clients to a token
    /// service at `auth` (an authority)? The built-in defaults, then the flags.
    pub(crate) fn trusts_cross_origin(&self, registry: &str, auth: &str) -> bool {
        let registry = registry.to_ascii_lowercase();
        let auth = auth.to_ascii_lowercase();
        DEFAULT_CROSS_ORIGIN_AUTH_HOSTS
            .iter()
            .any(|(from, to)| registry == *from && auth == *to)
            || self
                .cross_origin_auth_hosts
                .iter()
                .any(|(from, to)| registry == *from && auth == *to)
    }
}

/// One `<registry-host>=<auth-host>` mapping: exactly one `=`, with something on
/// both sides (the reference's `parseAllowedCrossOriginAuthHosts`).
fn parse_mapping(mapping: &str) -> Result<(String, String), OciAuthPolicyError> {
    let invalid = || OciAuthPolicyError::InvalidMapping(mapping.to_string());
    let index = mapping.find('=').ok_or_else(invalid)?;
    if index == 0 || Some(index) != mapping.rfind('=') || index == mapping.len() - 1 {
        return Err(invalid());
    }
    Ok((
        parse_authority(&mapping[..index])?,
        parse_authority(&mapping[index + 1..])?,
    ))
}

/// A bare authority, `host[:port]`, lowercased, without the default HTTPS port —
/// what the reference's `parseAuthority` makes of `new URL("https://" + value).host`.
/// Credentials, a path, a query or a fragment make it invalid.
fn parse_authority(value: &str) -> Result<String, OciAuthPolicyError> {
    let invalid = || OciAuthPolicyError::InvalidAuthority(value.to_string());
    let url = reqwest::Url::parse(&format!("https://{value}")).map_err(|_| invalid())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        // A bare `?` or `#` is an EMPTY query or fragment, which WHATWG `search` and
        // `hash` (the reference's test) report as "" and accept.
        || url.query().is_some_and(|query| !query.is_empty())
        || url.fragment().is_some_and(|fragment| !fragment.is_empty())
    {
        return Err(invalid());
    }
    let host = url.host_str().ok_or_else(invalid)?.to_ascii_lowercase();
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(hardening: bool, hosts: &[&str]) -> Result<OciAuthPolicy, OciAuthPolicyError> {
        let hosts: Vec<String> = hosts.iter().map(|h| h.to_string()).collect();
        OciAuthPolicy::from_flags(hardening, &hosts)
    }

    #[test]
    fn a_mapping_without_hardening_is_refused_first() {
        // Refused for the missing flag even though the mapping is also malformed,
        // the order the reference checks in.
        assert_eq!(
            flags(false, &["no-equals"]),
            Err(OciAuthPolicyError::RequiresHardening)
        );
        assert_eq!(
            OciAuthPolicyError::RequiresHardening.to_string(),
            "--allow-cross-origin-auth-host requires --oci-auth-hardening."
        );
        assert_eq!(flags(false, &[]), Ok(OciAuthPolicy::default()));
    }

    #[test]
    fn a_mapping_needs_exactly_one_equals_with_both_sides() {
        for bad in ["ab", "=b", "a=", "a=b=c"] {
            let err = flags(true, &[bad]).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "Invalid cross-origin auth host '{bad}'. Expected '<registry-host>=<auth-host>'."
                )
            );
        }
    }

    #[test]
    fn each_side_must_be_a_bare_authority() {
        for (mapping, side) in [
            ("a=b/c", "b/c"),
            ("u@a=b", "u@a"),
            ("a=b?q", "b?q"),
            ("a=b#f", "b#f"),
            ("a b=c", "a b"),
        ] {
            let err = flags(true, &[mapping]).unwrap_err();
            assert_eq!(err.to_string(), format!("Invalid authority '{side}'."));
        }
    }

    #[test]
    fn authorities_are_lowercased_and_drop_the_default_port() {
        // Each expectation measured with Node's WHATWG URL, which the reference uses.
        let policy = flags(
            true,
            &[
                "Reg.Example:443=Auth.Example:8443",
                "[::1]:5000=a?",
                "b#=a:0",
            ],
        )
        .unwrap();
        assert!(policy.trusts_cross_origin("reg.example", "auth.example:8443"));
        assert!(!policy.trusts_cross_origin("reg.example", "auth.example"));
        assert!(policy.trusts_cross_origin("[::1]:5000", "a"));
        assert!(policy.trusts_cross_origin("b", "a:0"));
    }

    #[test]
    fn the_built_in_mappings_are_trusted_without_flags() {
        let policy = OciAuthPolicy::hardened();
        assert!(policy.trusts_cross_origin("registry-1.docker.io", "auth.docker.io"));
        assert!(policy.trusts_cross_origin("registry.gitlab.com", "gitlab.com"));
        assert!(!policy.trusts_cross_origin("ghcr.io", "auth.docker.io"));
    }
}

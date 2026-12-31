//! Feature reference type detection and parsing
//!
//! This module provides types and functions for detecting and parsing different types
//! of feature references used in devcontainer.json files. Features can be referenced
//! via OCI registries, local filesystem paths, or HTTPS tarball URLs.
//!
//! # Reference Types
//!
//! - **OCI Registry**: Standard registry references (e.g., `ghcr.io/devcontainers/features/node:18`)
//! - **Local Path**: Relative paths starting with `./` or `../` (e.g., `./my-feature`)
//! - **HTTPS Tarball**: Direct HTTPS URLs to feature tarballs (e.g., `https://example.com/feature.tgz`)
//!
//! # Examples
//!
//! ```
//! use deacon_core::feature_ref::parse_feature_reference;
//!
//! // OCI registry reference
//! let oci_ref = parse_feature_reference("ghcr.io/devcontainers/features/node:18");
//! assert!(oci_ref.is_ok());
//!
//! // Local path reference
//! let local_ref = parse_feature_reference("./my-feature");
//! assert!(local_ref.is_ok());
//!
//! // HTTPS tarball reference
//! let https_ref = parse_feature_reference("https://example.com/feature.tgz");
//! assert!(https_ref.is_ok());
//! ```

use crate::registry_parser::parse_registry_reference;
use std::path::PathBuf;
use thiserror::Error;

/// Errors that can occur when parsing feature references
#[derive(Error, Debug)]
pub enum FeatureRefError {
    /// HTTP URLs are not supported (HTTPS required)
    #[error("HTTP not supported, use HTTPS: {0}")]
    HttpNotSupported(String),

    /// Invalid HTTPS URL format
    #[error("Invalid HTTPS URL: {0}")]
    InvalidHttpsUrl(String),

    /// Invalid OCI reference format
    #[error("Invalid OCI reference: {0}")]
    InvalidOciReference(String),

    /// Absolute paths are not supported (must be relative)
    #[error("Absolute paths not supported, use relative paths (./path or ../path): {0}")]
    AbsolutePathNotSupported(String),

    /// A bare (single-segment) id that is not one of the deprecated v1 Features
    /// the reference CLI still maps. Wording mirrors the reference's own
    /// diagnostic so the two CLIs give a user the same guidance.
    #[error(
        "Legacy feature '{0}' not supported. Please check https://containers.dev/features for replacements.\n\
         If you were hoping to use local Features, remember to prepend your Feature name with \"./\". \
         Please check https://containers.dev/implementors/features-distribution/#addendum-locally-referenced for more information."
    )]
    LegacyFeatureNotSupported(String),

    /// A GitHub Releases id (`owner/repo/feature[@tag]`) carrying more than one
    /// `@`. Wording is the reference's (`processFeatureIdentifier`).
    #[error("Parse error. Use the '@' symbol only to designate a version tag.")]
    GithubReleaseVersionParse(String),

    /// An `https://` key whose last path segment is not
    /// `devcontainer-feature-<id>.tgz` with an `<id>` of `[a-zA-Z0-9_-]`. The
    /// reference logs the reason and then fails the Feature with
    /// `Failed to process feature`.
    #[error(
        "Failed to process feature '{0}': expected the tarball name to follow the 'devcontainer-feature-<feature-id>.tgz' format, with a feature id of alphanumeric, dash, or underscore characters."
    )]
    DirectTarballName(String),

    /// A registry-less id that is not a well-formed `owner/repo/feature` triple.
    /// Wording is the reference's final fallback in `processFeatureIdentifier`.
    #[error(
        "Could not resolve Feature '{0}'.  Ensure the Feature is published and accessible from your current environment."
    )]
    UnresolvableFeature(String),
}

/// The base of the GitHub web host the reference downloads release assets from.
const GITHUB_WEB_BASE: &str = "https://github.com";

/// The base of the GitHub REST API the reference asks for release assets when a
/// `GITHUB_TOKEN` is set.
const GITHUB_API_BASE: &str = "https://api.github.com";

/// A deprecated GitHub Releases Feature: `<owner>/<repo>/<feature>[@<tag>]`.
///
/// The reference CLI resolves a `features` key to this source when no OCI
/// manifest can be found for it (`getFeatureIdType` in
/// `containerFeaturesConfiguration.ts`, 0.93.0), which for a key whose first
/// segment is not a registry host happens without a single request: its
/// `fetchOCIManifestIfExists` refuses a registry that contains no `.` and does
/// not start with `localhost`. The specification calls this form deprecated and
/// unsupported (`devcontainer-features.md:53`, `devcontainer-lockfile.md:32`).
///
/// The parts keep the case they were written in: the reference lowercases only
/// its OCI parse, never this one, and GitHub asset names are case-sensitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubReleaseFeatureRef {
    /// Repository owner (`codspace`).
    pub owner: String,
    /// Repository name (`myfeatures`).
    pub repo: String,
    /// The Feature's id inside the release (`helloworld`).
    pub id: String,
    /// The release tag after `@`, or `None` for the latest release.
    pub tag: Option<String>,
    /// The `features` key exactly as written.
    pub user_feature_id: String,
}

impl GithubReleaseFeatureRef {
    /// The release API URL the reference asks when a `GITHUB_TOKEN` is set
    /// (`apiUri`).
    pub fn api_uri(&self) -> String {
        match &self.tag {
            None => format!(
                "{GITHUB_API_BASE}/repos/{}/{}/releases/latest",
                self.owner, self.repo
            ),
            Some(tag) => format!(
                "{GITHUB_API_BASE}/repos/{}/{}/releases/tags/{tag}",
                self.owner, self.repo
            ),
        }
    }

    /// The release download base the reference appends asset names to
    /// (`unauthenticatedUri`).
    pub fn unauthenticated_uri(&self) -> String {
        match &self.tag {
            None => format!(
                "{GITHUB_WEB_BASE}/{}/{}/releases/latest/download",
                self.owner, self.repo
            ),
            Some(tag) => format!(
                "{GITHUB_WEB_BASE}/{}/{}/releases/download/{tag}",
                self.owner, self.repo
            ),
        }
    }

    /// The unauthenticated asset URLs, in the order the reference tries them:
    /// the per-Feature v2 asset `<feature>.tgz`, then the v1 collection
    /// `devcontainer-features.tgz`.
    pub fn unauthenticated_asset_uris(&self) -> [String; 2] {
        let base = self.unauthenticated_uri();
        [
            format!("{base}/{}", self.v2_asset_name()),
            format!("{base}/{V1_RELEASE_ASSET_NAME}"),
        ]
    }

    /// The per-Feature (v2) release asset name: `<feature>.tgz`.
    pub fn v2_asset_name(&self) -> String {
        format!("{}.tgz", self.id)
    }

    /// The key without its version, as the reference's
    /// `userFeatureIdWithoutVersion` (`split('@')[0]`).
    pub fn user_feature_id_without_version(&self) -> &str {
        self.user_feature_id
            .split('@')
            .next()
            .unwrap_or(&self.user_feature_id)
    }
}

/// The v1 collection release asset (`V1_ASSET_NAME` in the reference).
pub const V1_RELEASE_ASSET_NAME: &str = "devcontainer-features.tgz";

/// A Feature referenced by a direct `https://` tarball URL
/// (`devcontainer-features-distribution.md`, "Directly referencing a tarball").
///
/// Parsed the way the reference's `processFeatureIdentifier` does for a
/// `direct-tarball` id (`containerFeaturesConfiguration.ts`, 0.93.0): the key is
/// a WHATWG URL, its last path segment must match `devcontainer-feature-(.*).tgz`
/// and the captured id `^[a-zA-Z0-9_-]*$` (non-empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectTarballFeatureRef {
    /// The URL as the reference serializes it (`new URL(id).toString()`): what it
    /// downloads, records as the lockfile `resolved`, and looks the lockfile
    /// `integrity` up by.
    pub tarball_uri: String,
    /// The Feature id the tarball name carries (`D` for `devcontainer-feature-D.tgz`).
    pub id: String,
    /// The `features` key exactly as written.
    pub user_feature_id: String,
}

/// Is `user_feature_id` a direct tarball reference? The reference's test in
/// `getFeatureIdType` is exactly this prefix.
pub fn is_direct_tarball_feature_id(user_feature_id: &str) -> bool {
    user_feature_id.starts_with("https://")
}

/// Parse a direct tarball `features` key (see [`DirectTarballFeatureRef`]).
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::parse_direct_tarball_feature_id;
///
/// let r = parse_direct_tarball_feature_id(
///     "https://github.com/o/r/releases/download/0.0.2/devcontainer-feature-D.tgz",
/// )
/// .unwrap();
/// assert_eq!(r.id, "D");
/// assert!(parse_direct_tarball_feature_id("https://example.com/features.tgz").is_err());
/// ```
pub fn parse_direct_tarball_feature_id(user_feature_id: &str) -> Result<DirectTarballFeatureRef> {
    let invalid = || FeatureRefError::DirectTarballName(user_feature_id.to_string());
    let url = reqwest::Url::parse(user_feature_id)
        .map_err(|_| FeatureRefError::InvalidHttpsUrl(user_feature_id.to_string()))?;
    if url.scheme() != "https" {
        return Err(FeatureRefError::InvalidHttpsUrl(
            user_feature_id.to_string(),
        ));
    }
    let path = url.path();
    let tarball_name = &path[path.rfind('/').map_or(0, |i| i + 1)..];
    // `new RegExp('devcontainer-feature-(.*).tgz').exec(name)`: unanchored, the
    // `.` before `tgz` matches any character, and `(.*)` is greedy — so the id
    // runs from the first `devcontainer-feature-` to the last `<any>tgz`.
    const PREFIX: &str = "devcontainer-feature-";
    let start = tarball_name.find(PREFIX).ok_or_else(invalid)? + PREFIX.len();
    let rest = &tarball_name[start..];
    let end = rest
        .char_indices()
        .rev()
        .filter(|(i, _)| rest[*i..].starts_with("tgz"))
        .filter_map(|(i, _)| rest[..i].char_indices().last().map(|(j, _)| j))
        .next()
        .ok_or_else(invalid)?;
    let id = &rest[..end];
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(invalid());
    }
    Ok(DirectTarballFeatureRef {
        tarball_uri: url.to_string(),
        id: id.to_string(),
        user_feature_id: user_feature_id.to_string(),
    })
}

/// Where a non-local `features` key is resolved from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFeatureSource {
    /// An OCI reference, canonicalized (`ghcr.io/devcontainers/features/node:1`).
    Oci(String),
    /// A deprecated GitHub Releases Feature.
    GithubRelease(GithubReleaseFeatureRef),
    /// A Feature downloaded from a direct `https://` tarball URL.
    DirectTarball(DirectTarballFeatureRef),
}

/// The registry the reference's `getRef` would read from `user_feature_id`, or
/// `None` when the key has no `/` at all.
///
/// Mirrors `getRef`: lowercase the whole input, drop a digest after the last
/// `@` and a tag after a `:` that follows the last `/`, then take the first
/// path segment.
fn reference_registry_segment(user_feature_id: &str) -> Option<(String, usize)> {
    let input = user_feature_id.to_lowercase();
    let mut resource = match input.rfind('@') {
        Some(at) => input[..at].to_string(),
        None => input.clone(),
    };
    let last_slash = resource.rfind('/')?;
    if let Some(colon) = resource.rfind(':') {
        if colon > last_slash {
            resource.truncate(colon);
        }
    }
    let segments = resource.split('/').count();
    resource
        .split('/')
        .next()
        .map(|registry| (registry.to_string(), segments))
}

/// Is `user_feature_id` the deprecated GitHub Releases form — three path
/// segments whose first one is not a registry host?
///
/// "Not a registry host" is the reference's own test in
/// `fetchOCIManifestIfExists` (no `.`, does not start with `localhost`), so
/// for such a key the reference never makes an OCI request and goes straight to
/// GitHub Releases. deacon also keeps a first segment carrying a `:` (a
/// `host:port` registry with no dot) on the OCI path, where the reference would
/// try GitHub Releases for it too. Local paths and URLs are never this form.
pub fn is_github_release_feature_id(user_feature_id: &str) -> bool {
    if user_feature_id.starts_with("./")
        || user_feature_id.starts_with("../")
        || user_feature_id.starts_with('/')
        || user_feature_id.starts_with("https://")
        || user_feature_id.starts_with("http://")
        || user_feature_id.contains('\\')
    {
        return false;
    }
    match reference_registry_segment(user_feature_id) {
        Some((registry, 3)) => {
            !registry.contains('.') && !registry.contains(':') && !registry.starts_with("localhost")
        }
        _ => false,
    }
}

/// Parse a GitHub Releases `features` key the way the reference's
/// `processFeatureIdentifier` does once it has given up on OCI: at most one
/// `@` (the tag), then exactly three non-empty `/` segments, the last of which
/// must match `^[a-zA-Z0-9_-]*$`.
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::parse_github_release_feature_id;
///
/// let r = parse_github_release_feature_id("codspace/myfeatures/helloworld").unwrap();
/// assert_eq!(r.tag, None);
/// assert_eq!(
///     r.unauthenticated_uri(),
///     "https://github.com/codspace/myfeatures/releases/latest/download"
/// );
/// let r = parse_github_release_feature_id("codspace/myfeatures/helloworld@v0.0.8").unwrap();
/// assert_eq!(r.tag.as_deref(), Some("v0.0.8"));
/// // A `:tag` is not a GitHub Releases version: the id fails the reference's check.
/// assert!(parse_github_release_feature_id("codspace/myfeatures/helloworld:1").is_err());
/// ```
pub fn parse_github_release_feature_id(user_feature_id: &str) -> Result<GithubReleaseFeatureRef> {
    let split_on_at: Vec<&str> = user_feature_id.split('@').collect();
    if split_on_at.len() > 2 {
        return Err(FeatureRefError::GithubReleaseVersionParse(
            user_feature_id.to_string(),
        ));
    }
    let tag = split_on_at.get(1).map(|tag| tag.to_string());
    let segments: Vec<&str> = split_on_at[0].split('/').collect();
    let id_is_allowed = |id: &str| {
        id.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    if segments.len() != 3 || segments.iter().any(|s| s.is_empty()) || !id_is_allowed(segments[2]) {
        return Err(FeatureRefError::UnresolvableFeature(
            user_feature_id.to_string(),
        ));
    }
    Ok(GithubReleaseFeatureRef {
        owner: segments[0].to_string(),
        repo: segments[1].to_string(),
        id: segments[2].to_string(),
        tag,
        user_feature_id: user_feature_id.to_string(),
    })
}

/// Classify a non-local, non-URL `features` key: a deprecated GitHub Releases
/// Feature (see [`is_github_release_feature_id`]), or an OCI reference
/// canonicalized by [`canonicalize_user_feature_id`].
///
/// This is the one place every Feature-resolving path decides between the two,
/// so `up`, `build`, `read-configuration`, `features resolve-dependencies` and
/// `run-user-commands` cannot disagree about a key.
pub fn classify_remote_feature_id(user_feature_id: &str) -> Result<RemoteFeatureSource> {
    if is_direct_tarball_feature_id(user_feature_id) {
        return parse_direct_tarball_feature_id(user_feature_id)
            .map(RemoteFeatureSource::DirectTarball);
    }
    if is_github_release_feature_id(user_feature_id) {
        return parse_github_release_feature_id(user_feature_id)
            .map(RemoteFeatureSource::GithubRelease);
    }
    canonicalize_user_feature_id(user_feature_id)
        .map(|canonical| RemoteFeatureSource::Oci(canonical.into_owned()))
}

/// The v2 collection the deprecated v1 (GitHub Release era) Feature ids live in.
const V1_FEATURE_COLLECTION: &str = "ghcr.io/devcontainers/features";

/// The major version the reference CLI pins a mapped v1 id to.
const V1_FEATURE_MAJOR: &str = "1";

/// Deprecated v1 Feature ids that kept their name in the v2 collection.
///
/// Mirrors `getBackwardCompatibleFeatureId` in devcontainers/cli (measured at
/// v0.87.0). The list is exact, not a prefix rule: an id outside it is rejected
/// rather than turned into a registry path that does not exist.
const DEPRECATED_V1_FEATURE_IDS: &[&str] = &[
    "aws-cli",
    "azure-cli",
    "desktop-lite",
    "docker-in-docker",
    "docker-from-docker",
    "dotnet",
    "git",
    "git-lfs",
    "github-cli",
    "java",
    "kubectl-helm-minikube",
    "node",
    "powershell",
    "python",
    "ruby",
    "rust",
    "sshd",
    "terraform",
];

/// Deprecated v1 Feature ids that were renamed on the way into the v2 collection.
const RENAMED_V1_FEATURE_IDS: &[(&str, &str)] = &[("golang", "go"), ("common", "common-utils")];

/// Canonicalize a `features` map key into the OCI reference to fetch.
///
/// A key carrying any path segment (`ghcr.io/devcontainers/features/node:1`,
/// `myorg/myfeature`) is already an OCI reference and passes through, downcased:
/// the reference's `getRef` lowercases the WHOLE input before parsing it
/// (`containerCollectionsOCI.ts`, "Normalize input by downcasing entire string"),
/// so `ghcr.io/codspace/dependson/C` names the repository `…/c`. OCI repository
/// names are lowercase-only, so an uppercase reference could only ever 404 here.
/// A bare single-segment key is the deprecated v1 (GitHub Release) form, which
/// the reference CLI resolves through a fixed table onto
/// `ghcr.io/devcontainers/features/<name>:1` — measured at oracle 0.87.0, and
/// applied unconditionally there. `--skip-feature-auto-mapping` does not gate it:
/// the gate exists as `processFeatureIdentifier`'s sixth parameter, but
/// `generateFeaturesConfig` calls that function with five arguments and never
/// supplies it, so the flag is inert (#498). Anything else bare is rejected at
/// ingress, which is the spec's "fatal
/// error" option for a deprecated identifier; deriving a registry path from it
/// only yields a 401 against a repository that does not exist.
///
/// Callers must handle local paths (`./`, `../`, absolute) and `https://`
/// tarballs before reaching here — those are not OCI references at all.
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::canonicalize_user_feature_id;
///
/// assert_eq!(
///     canonicalize_user_feature_id("terraform").unwrap(),
///     "ghcr.io/devcontainers/features/terraform:1"
/// );
/// // Renamed on the way into the v2 collection.
/// assert_eq!(
///     canonicalize_user_feature_id("golang").unwrap(),
///     "ghcr.io/devcontainers/features/go:1"
/// );
/// // Already qualified: untouched.
/// assert_eq!(
///     canonicalize_user_feature_id("ghcr.io/devcontainers/features/node:1").unwrap(),
///     "ghcr.io/devcontainers/features/node:1"
/// );
/// // ... except for case, which the reference folds.
/// assert_eq!(
///     canonicalize_user_feature_id("ghcr.io/codspace/dependson/C").unwrap(),
///     "ghcr.io/codspace/dependson/c"
/// );
/// // Not a known deprecated id: rejected, not mis-derived.
/// assert!(canonicalize_user_feature_id("my-feature").is_err());
/// ```
pub fn canonicalize_user_feature_id(user_feature_id: &str) -> Result<std::borrow::Cow<'_, str>> {
    if user_feature_id.contains('/') {
        return Ok(if user_feature_id.chars().any(char::is_uppercase) {
            std::borrow::Cow::Owned(user_feature_id.to_lowercase())
        } else {
            std::borrow::Cow::Borrowed(user_feature_id)
        });
    }

    let mapped = if DEPRECATED_V1_FEATURE_IDS.contains(&user_feature_id) {
        Some(user_feature_id)
    } else {
        RENAMED_V1_FEATURE_IDS
            .iter()
            .find(|(old, _)| *old == user_feature_id)
            .map(|(_, new)| *new)
    };

    match mapped {
        Some(name) => Ok(std::borrow::Cow::Owned(format!(
            "{}/{}:{}",
            V1_FEATURE_COLLECTION, name, V1_FEATURE_MAJOR
        ))),
        None => Err(FeatureRefError::LegacyFeatureNotSupported(
            user_feature_id.to_string(),
        )),
    }
}

/// Strip the version component from a `features` map key, the way the reference
/// CLI derives `sourceInformation.userFeatureIdWithoutVersion` from
/// `userFeatureId`.
///
/// The reference's rule is one regular expression, `/[:@][^/]*$/`, applied to the
/// id the CONFIGURATION wrote: everything from the last `:` (tag) or `@` (digest)
/// that is not inside a path segment is dropped, and an id carrying no version at
/// all is returned unchanged. It is deliberately NOT a re-derivation from the
/// resolved reference — reporting `…/git:latest` for an author who wrote `…/git`
/// puts a resolved value in a field whose contract is the declared one (#490,
/// same class as #407 and #491).
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::strip_user_feature_id_version;
///
/// assert_eq!(
///     strip_user_feature_id_version("ghcr.io/devcontainers/features/git:1"),
///     "ghcr.io/devcontainers/features/git"
/// );
/// assert_eq!(
///     strip_user_feature_id_version("ghcr.io/devcontainers/features/git@sha256:abc"),
///     "ghcr.io/devcontainers/features/git"
/// );
/// // No version component: unchanged, tag NOT invented.
/// assert_eq!(
///     strip_user_feature_id_version("ghcr.io/devcontainers/features/git"),
///     "ghcr.io/devcontainers/features/git"
/// );
/// // A `:` inside an earlier path segment (a registry port) is not a version.
/// assert_eq!(
///     strip_user_feature_id_version("localhost:5000/features/git"),
///     "localhost:5000/features/git"
/// );
/// // Tag AND digest: the reference's match is LEFTMOST, so both go.
/// assert_eq!(
///     strip_user_feature_id_version("ghcr.io/devcontainers/features/git:1@sha256:abc"),
///     "ghcr.io/devcontainers/features/git"
/// );
/// ```
pub fn strip_user_feature_id_version(user_feature_id: &str) -> &str {
    // The regex matches leftmost-first, so the cut is at the FIRST `:`/`@` of the
    // final path segment — `git:1@sha256:abc` loses the tag and the digest alike.
    let segment_start = user_feature_id
        .rfind('/')
        .map(|idx| idx + 1)
        .unwrap_or_default();
    match user_feature_id[segment_start..].find([':', '@']) {
        Some(idx) => &user_feature_id[..segment_start + idx],
        None => user_feature_id,
    }
}

/// Result type for feature reference operations
pub type Result<T> = std::result::Result<T, FeatureRefError>;

/// Discriminated union for feature reference types
///
/// Feature references in devcontainer.json can be specified in multiple formats.
/// This enum captures the three supported formats and their parsed components.
///
/// # Variants
///
/// - `Oci`: OCI registry reference (e.g., `ghcr.io/devcontainers/features/node:18`)
/// - `LocalPath`: Relative filesystem path (e.g., `./my-feature`, `../shared/feature`)
/// - `HttpsTarball`: HTTPS URL to a feature tarball (e.g., `https://example.com/feature.tgz`)
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::{FeatureRefType, parse_feature_reference};
///
/// // Parse different reference types
/// let oci = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
/// let local = parse_feature_reference("./my-feature").unwrap();
/// let https = parse_feature_reference("https://example.com/feature.tgz").unwrap();
///
/// // Pattern match on the type
/// match oci {
///     FeatureRefType::Oci(ref_info) => {
///         println!("OCI feature: {}", ref_info.name);
///     },
///     _ => unreachable!(),
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum FeatureRefType {
    /// OCI registry reference with parsed components
    Oci(OciFeatureRef),
    /// Local filesystem path (relative)
    LocalPath(PathBuf),
    /// HTTPS tarball URL
    HttpsTarball(String),
    /// Deprecated GitHub Releases Feature (`owner/repo/feature[@tag]`)
    GithubRelease(GithubReleaseFeatureRef),
}

/// Parsed components of an OCI feature reference
///
/// OCI references follow the pattern: `[registry/][namespace/]name[:tag]`
/// where registry and namespace may have default values.
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::{OciFeatureRef, parse_feature_reference, FeatureRefType};
///
/// let result = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
///
/// match result {
///     FeatureRefType::Oci(ref_info) => {
///         assert_eq!(ref_info.registry, "ghcr.io");
///         assert_eq!(ref_info.namespace, "devcontainers/features");
///         assert_eq!(ref_info.name, "node");
///         assert_eq!(ref_info.tag, Some("18".to_string()));
///     },
///     _ => panic!("Expected OCI reference"),
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciFeatureRef {
    /// Registry hostname (e.g., "ghcr.io")
    pub registry: String,
    /// Namespace path (e.g., "devcontainers/features")
    pub namespace: String,
    /// Feature name (e.g., "node")
    pub name: String,
    /// Optional tag (e.g., "18"), None for "latest"
    pub tag: Option<String>,
}

/// Parse a feature reference string into a typed reference
///
/// Detects and parses feature references from devcontainer.json into one of three types:
/// OCI registry references, local paths, or HTTPS tarball URLs.
///
/// # Detection Rules
///
/// 1. **Local Path**: References starting with `./` or `../` are treated as local paths
/// 2. **HTTPS URL**: References starting with `https://` are treated as tarball URLs
/// 3. **GitHub Releases**: `owner/repo/feature[@tag]` whose first segment is not a
///    registry host is the deprecated GitHub Releases form (#1012)
/// 4. **OCI Reference**: All other references are treated as OCI registry references
///
/// # Arguments
///
/// * `reference` - Feature reference string from devcontainer.json features key
///
/// # Returns
///
/// * `Ok(FeatureRefType)` - Successfully parsed and typed reference
/// * `Err(FeatureRefError)` - Invalid reference format
///
/// # Errors
///
/// Returns an error if:
/// - The reference uses `http://` instead of `https://` (HTTP not supported)
/// - The HTTPS URL is malformed
/// - The OCI reference cannot be parsed
/// - An absolute path is provided instead of a relative path
///
/// # Examples
///
/// ```
/// use deacon_core::feature_ref::{parse_feature_reference, FeatureRefType};
///
/// // OCI registry reference
/// let oci = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
/// assert!(matches!(oci, FeatureRefType::Oci(_)));
///
/// // Local path reference
/// let local = parse_feature_reference("./my-feature").unwrap();
/// assert!(matches!(local, FeatureRefType::LocalPath(_)));
///
/// // HTTPS tarball reference
/// let https = parse_feature_reference("https://example.com/feature.tgz").unwrap();
/// assert!(matches!(https, FeatureRefType::HttpsTarball(_)));
///
/// // HTTP is not supported (returns error)
/// let result = parse_feature_reference("http://example.com/feature.tgz");
/// assert!(result.is_err());
/// ```
pub fn parse_feature_reference(reference: &str) -> Result<FeatureRefType> {
    // Reject empty or whitespace-only references
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return Err(FeatureRefError::InvalidOciReference(
            "Feature reference cannot be empty".to_string(),
        ));
    }

    // Rule 1: Local path detection (starts with ./ or ../)
    if reference.starts_with("./") || reference.starts_with("../") {
        return Ok(FeatureRefType::LocalPath(PathBuf::from(reference)));
    }

    // Check for absolute paths (not allowed)
    if reference.starts_with('/') {
        return Err(FeatureRefError::AbsolutePathNotSupported(
            reference.to_string(),
        ));
    }

    // Rule 2: HTTPS URL detection (starts with https://)
    if reference.starts_with("https://") {
        // Validate the URL format
        // We use a simple validation here - reqwest::Url will do more thorough validation later
        if reference == "https://" || reference.len() <= 8 {
            return Err(FeatureRefError::InvalidHttpsUrl(reference.to_string()));
        }
        return Ok(FeatureRefType::HttpsTarball(reference.to_string()));
    }

    // Check for HTTP (not allowed - must use HTTPS)
    if reference.starts_with("http://") {
        return Err(FeatureRefError::HttpNotSupported(reference.to_string()));
    }

    // Rule 3: a registry-less `owner/repo/feature` key is the deprecated GitHub
    // Releases form (#1012).
    if is_github_release_feature_id(reference) {
        return parse_github_release_feature_id(reference).map(FeatureRefType::GithubRelease);
    }

    // Rule 4: OCI reference (default for everything else). A bare id is the
    // deprecated v1 form and is mapped (or rejected) before parsing.
    let canonical = canonicalize_user_feature_id(reference)?;
    let (registry, namespace, name, tag) = parse_registry_reference(&canonical)
        .map_err(|e| FeatureRefError::InvalidOciReference(format!("{}: {}", reference, e)))?;

    Ok(FeatureRefType::Oci(OciFeatureRef {
        registry,
        namespace,
        name,
        tag,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference's `processFeatureIdentifier` tarball branch
    /// (`containerFeaturesConfiguration.ts`): `devcontainer-feature-(.*).tgz`,
    /// greedy, on the last path segment; the id must be `[a-zA-Z0-9_-]*` (#992).
    #[test]
    fn direct_tarball_ids_follow_the_references_name_rule() {
        let r = parse_direct_tarball_feature_id(
            "https://github.com/codspace/features/releases/download/tarball02/devcontainer-feature-docker-in-docker.tgz",
        )
        .unwrap();
        assert_eq!(r.id, "docker-in-docker");
        assert_eq!(
            r.tarball_uri,
            "https://github.com/codspace/features/releases/download/tarball02/devcontainer-feature-docker-in-docker.tgz"
        );
        assert_eq!(
            classify_remote_feature_id(&r.tarball_uri).unwrap(),
            RemoteFeatureSource::DirectTarball(r.clone())
        );
        // Greedy: the id runs to the LAST `.tgz`.
        assert!(matches!(
            parse_direct_tarball_feature_id("https://h/devcontainer-feature-a.tgz-b.tgz"),
            Err(FeatureRefError::DirectTarballName(_))
        ));
        for bad in [
            "https://example.com/feature.tgz",
            "https://example.com/devcontainer-feature-a.b.tgz",
        ] {
            assert!(
                matches!(
                    parse_direct_tarball_feature_id(bad),
                    Err(FeatureRefError::DirectTarballName(_))
                ),
                "{bad}"
            );
        }
        assert!(is_direct_tarball_feature_id("https://x/y"));
        assert!(!is_direct_tarball_feature_id(
            "http://x/devcontainer-feature-a.tgz"
        ));
        assert!(!is_direct_tarball_feature_id("ghcr.io/x/y:1"));
    }

    #[test]
    fn test_parse_oci_reference() {
        // Full OCI reference
        let result = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "devcontainers/features");
                assert_eq!(ref_info.name, "node");
                assert_eq!(ref_info.tag, Some("18".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }

        // Bare deprecated v1 id: mapped onto the v2 collection at major 1, the
        // same reference the CLI resolves it to (#491). A bare id carrying a tag
        // (`node:18`) is NOT in the table and is rejected — see
        // `test_bare_id_with_tag_is_rejected`.
        let result = parse_feature_reference("node").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "devcontainers/features");
                assert_eq!(ref_info.name, "node");
                assert_eq!(ref_info.tag, Some("1".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }

        // Namespace/name form
        let result = parse_feature_reference("myteam/myfeature").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "myteam");
                assert_eq!(ref_info.name, "myfeature");
                assert_eq!(ref_info.tag, None);
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_parse_local_path() {
        // Current directory relative
        let result = parse_feature_reference("./my-feature").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./my-feature"));
            }
            _ => panic!("Expected LocalPath reference"),
        }

        // Parent directory relative
        let result = parse_feature_reference("../shared/feature").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("../shared/feature"));
            }
            _ => panic!("Expected LocalPath reference"),
        }

        // Deeply nested path
        let result = parse_feature_reference("./deeply/nested/feature").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./deeply/nested/feature"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_parse_https_url() {
        // Simple HTTPS URL
        let result = parse_feature_reference("https://example.com/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://example.com/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }

        // GitHub release URL
        let result = parse_feature_reference(
            "https://github.com/user/repo/releases/download/v1.0/feature.tar.gz",
        )
        .unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(
                    url,
                    "https://github.com/user/repo/releases/download/v1.0/feature.tar.gz"
                );
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_http_not_supported() {
        let result = parse_feature_reference("http://example.com/feature.tgz");
        assert!(result.is_err());
        assert!(matches!(result, Err(FeatureRefError::HttpNotSupported(_))));
    }

    #[test]
    fn test_absolute_path_not_supported() {
        let result = parse_feature_reference("/absolute/path/feature");
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(FeatureRefError::AbsolutePathNotSupported(_))
        ));
    }

    #[test]
    fn test_invalid_https_url() {
        // Just the protocol
        let result = parse_feature_reference("https://");
        assert!(result.is_err());
        assert!(matches!(result, Err(FeatureRefError::InvalidHttpsUrl(_))));
    }

    #[test]
    fn test_feature_ref_type_equality() {
        let ref1 = parse_feature_reference("./my-feature").unwrap();
        let ref2 = parse_feature_reference("./my-feature").unwrap();
        assert_eq!(ref1, ref2);

        let ref3 = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
        let ref4 = parse_feature_reference("ghcr.io/devcontainers/features/node:18").unwrap();
        assert_eq!(ref3, ref4);
    }

    #[test]
    fn test_oci_feature_ref_components() {
        let result = parse_feature_reference("registry.io/org/suborg/name:tag").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "registry.io");
                assert_eq!(ref_info.namespace, "org/suborg");
                assert_eq!(ref_info.name, "name");
                assert_eq!(ref_info.tag, Some("tag".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    // === Additional Comprehensive Tests ===

    #[test]
    fn test_oci_reference_without_tag() {
        // OCI reference with no tag should parse successfully
        let result = parse_feature_reference("ghcr.io/devcontainers/features/node").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "devcontainers/features");
                assert_eq!(ref_info.name, "node");
                assert_eq!(ref_info.tag, None);
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_oci_reference_minimal() {
        // A bare id is only accepted when it is one of the deprecated v1
        // Features; `common` is the renamed one that becomes `common-utils`.
        // `common-utils` itself is NOT a v1 id and must be written in full.
        let result = parse_feature_reference("common").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "devcontainers/features");
                assert_eq!(ref_info.name, "common-utils");
                assert_eq!(ref_info.tag, Some("1".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }
        assert!(parse_feature_reference("common-utils").is_err());
    }

    #[test]
    fn github_release_ids_are_registry_less_triples() {
        for id in [
            "codspace/myfeatures/helloworld",
            "codspace/myfeatures/helloworld@v0.0.8",
            "codspace/myfeatures/helloworld@latest",
            "Owner/Repo/Feature",
            // A `:tag` still leaves a registry-less triple; the reference then fails
            // the id in its GitHub parse rather than asking a registry.
            "codspace/myfeatures/helloworld:1",
        ] {
            assert!(is_github_release_feature_id(id), "{id}");
        }
        for id in [
            // Registry hosts: a dot, `localhost`, or (deacon) a port.
            "ghcr.io/devcontainers/features/node",
            "ghcr.io/owner/feature",
            "localhost/owner/feature",
            "localhost:5000/owner/feature",
            "myregistry:5000/owner/feature",
            // Not three segments.
            "myteam/myfeature",
            "a/b/c/d",
            // Local paths and URLs.
            "./owner/repo/feature",
            "../owner/repo/feature",
            "/owner/repo/feature",
            "https://example.com/a/b/c",
            // Bare ids.
            "node",
        ] {
            assert!(!is_github_release_feature_id(id), "{id}");
        }
    }

    #[test]
    fn github_release_urls_follow_the_reference() {
        let latest = parse_github_release_feature_id("codspace/myfeatures/helloworld").unwrap();
        assert_eq!(latest.owner, "codspace");
        assert_eq!(latest.repo, "myfeatures");
        assert_eq!(latest.id, "helloworld");
        assert_eq!(latest.tag, None);
        assert_eq!(
            latest.api_uri(),
            "https://api.github.com/repos/codspace/myfeatures/releases/latest"
        );
        assert_eq!(
            latest.unauthenticated_asset_uris(),
            [
                "https://github.com/codspace/myfeatures/releases/latest/download/helloworld.tgz"
                    .to_string(),
                "https://github.com/codspace/myfeatures/releases/latest/download/devcontainer-features.tgz"
                    .to_string(),
            ]
        );
        assert_eq!(
            latest.user_feature_id_without_version(),
            "codspace/myfeatures/helloworld"
        );

        let tagged =
            parse_github_release_feature_id("codspace/myfeatures/helloworld@v0.0.8").unwrap();
        assert_eq!(tagged.tag.as_deref(), Some("v0.0.8"));
        assert_eq!(
            tagged.api_uri(),
            "https://api.github.com/repos/codspace/myfeatures/releases/tags/v0.0.8"
        );
        assert_eq!(
            tagged.unauthenticated_uri(),
            "https://github.com/codspace/myfeatures/releases/download/v0.0.8"
        );
        assert_eq!(
            tagged.user_feature_id_without_version(),
            "codspace/myfeatures/helloworld"
        );
    }

    #[test]
    fn github_release_parse_errors_use_the_reference_wording() {
        let err = parse_github_release_feature_id("a/b/c@1@2").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Parse error. Use the '@' symbol only to designate a version tag."
        );
        for id in ["a/b/c:1", "a//c", "a/b/c.d"] {
            let err = parse_github_release_feature_id(id).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "Could not resolve Feature '{id}'.  Ensure the Feature is published and accessible from your current environment."
                )
            );
        }
    }

    #[test]
    fn classification_routes_every_remote_key() {
        assert!(matches!(
            classify_remote_feature_id("codspace/myfeatures/helloworld").unwrap(),
            RemoteFeatureSource::GithubRelease(ref r) if r.id == "helloworld"
        ));
        assert_eq!(
            classify_remote_feature_id("ghcr.io/devcontainers/features/node:1").unwrap(),
            RemoteFeatureSource::Oci("ghcr.io/devcontainers/features/node:1".to_string())
        );
        assert_eq!(
            classify_remote_feature_id("node").unwrap(),
            RemoteFeatureSource::Oci("ghcr.io/devcontainers/features/node:1".to_string())
        );
        assert!(classify_remote_feature_id("codspace/myfeatures/helloworld:1").is_err());
        assert!(matches!(
            parse_feature_reference("codspace/myfeatures/helloworld@v1").unwrap(),
            FeatureRefType::GithubRelease(ref r) if r.tag.as_deref() == Some("v1")
        ));
    }

    #[test]
    fn test_bare_id_with_tag_is_rejected() {
        // The reference CLI's table is keyed on the exact id, so `node:18`
        // misses it and is rejected rather than mis-derived (#491).
        let err = parse_feature_reference("node:18").unwrap_err();
        assert!(
            matches!(err, FeatureRefError::LegacyFeatureNotSupported(ref id) if id == "node:18"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_unknown_bare_id_is_rejected_with_guidance() {
        let err = canonicalize_user_feature_id("my-feature").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Legacy feature 'my-feature' not supported"),
            "{msg}"
        );
        assert!(
            msg.contains("prepend your Feature name with \"./\""),
            "{msg}"
        );
    }

    #[test]
    fn test_canonicalize_passes_through_qualified_ids() {
        for id in [
            "ghcr.io/devcontainers/features/node:1",
            "myteam/myfeature",
            "ghcr.io/devcontainers/features/docker-in-docker@sha256:abc123",
        ] {
            assert_eq!(canonicalize_user_feature_id(id).unwrap(), id);
        }
    }

    #[test]
    fn test_oci_reference_with_port() {
        // Registry with port number
        let result = parse_feature_reference("localhost:5000/myfeature:latest").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "localhost:5000");
                assert_eq!(ref_info.namespace, "devcontainers");
                assert_eq!(ref_info.name, "myfeature");
                assert_eq!(ref_info.tag, Some("latest".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_oci_reference_complex_tag() {
        // Tag with semver and metadata
        let result =
            parse_feature_reference("ghcr.io/org/feature:1.2.3-alpha.1+build.123").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "org");
                assert_eq!(ref_info.name, "feature");
                assert_eq!(ref_info.tag, Some("1.2.3-alpha.1+build.123".to_string()));
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_local_path_nested_directories() {
        // Deeply nested local path
        let result = parse_feature_reference("./features/dev/custom").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./features/dev/custom"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_local_path_parent_multiple_levels() {
        // Multiple parent directory references
        let result = parse_feature_reference("../../shared/features/common").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("../../shared/features/common"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_local_path_current_dir_only() {
        // Just current directory marker with a name
        let result = parse_feature_reference("./feature").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./feature"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_local_path_with_spaces() {
        // Path with spaces (valid PathBuf)
        let result = parse_feature_reference("./my feature with spaces").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./my feature with spaces"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_https_url_with_port() {
        // HTTPS URL with custom port
        let result = parse_feature_reference("https://example.com:8443/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://example.com:8443/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_with_query_params() {
        // HTTPS URL with query parameters
        let result =
            parse_feature_reference("https://example.com/feature.tgz?version=1.0&arch=amd64")
                .unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(
                    url,
                    "https://example.com/feature.tgz?version=1.0&arch=amd64"
                );
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_with_fragment() {
        // HTTPS URL with fragment
        let result = parse_feature_reference("https://example.com/feature.tgz#section").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://example.com/feature.tgz#section");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_with_authentication() {
        // HTTPS URL with user info (though not recommended for security)
        let result = parse_feature_reference("https://user:pass@example.com/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://user:pass@example.com/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_github_raw() {
        // GitHub raw content URL
        let result = parse_feature_reference(
            "https://raw.githubusercontent.com/user/repo/main/feature.tar.gz",
        )
        .unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(
                    url,
                    "https://raw.githubusercontent.com/user/repo/main/feature.tar.gz"
                );
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_long_path() {
        // HTTPS URL with long nested path
        let result = parse_feature_reference(
            "https://cdn.example.com/releases/2024/01/features/v1.0/stable/feature.tgz",
        )
        .unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(
                    url,
                    "https://cdn.example.com/releases/2024/01/features/v1.0/stable/feature.tgz"
                );
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    // === Invalid Input Tests ===

    #[test]
    fn test_http_with_port_not_supported() {
        // HTTP with port should still be rejected
        let result = parse_feature_reference("http://localhost:8080/feature.tgz");
        assert!(result.is_err());
        assert!(matches!(result, Err(FeatureRefError::HttpNotSupported(_))));
    }

    #[test]
    fn test_absolute_path_unix() {
        // Unix absolute path
        let result = parse_feature_reference("/usr/local/features/custom");
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(FeatureRefError::AbsolutePathNotSupported(_))
        ));
    }

    #[test]
    fn test_absolute_path_with_spaces() {
        // Absolute path with spaces
        let result = parse_feature_reference("/usr/local/my feature");
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(FeatureRefError::AbsolutePathNotSupported(_))
        ));
    }

    #[test]
    fn test_windows_style_path_rejected() {
        // Windows-style absolute path (should be treated as OCI and fail parsing)
        // Note: This will be parsed as an OCI reference and likely fail in parse_registry_reference
        let result = parse_feature_reference("C:\\features\\custom");
        // The exact error depends on how parse_registry_reference handles this
        // It should either be InvalidOciReference or could potentially succeed with weird parsing
        // Let's just verify it doesn't become a LocalPath
        // Any result other than LocalPath is acceptable (error or weird OCI parse)
        if let Ok(FeatureRefType::LocalPath(_)) = result {
            panic!("Windows paths should not be recognized as local paths")
        }
    }

    #[test]
    fn test_invalid_https_empty_host() {
        // HTTPS with just slashes
        let result = parse_feature_reference("https:///feature.tgz");
        // This might pass our simple validation but would fail later
        // Our current implementation just checks length > 8
        match result {
            Ok(FeatureRefType::HttpsTarball(url)) => {
                assert_eq!(url, "https:///feature.tgz");
            }
            Err(FeatureRefError::InvalidHttpsUrl(_)) => {
                // Also acceptable
            }
            _ => panic!("Unexpected result type"),
        }
    }

    #[test]
    fn test_https_short_but_valid() {
        // Short but technically valid HTTPS URL
        let result = parse_feature_reference("https://a.b/c").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://a.b/c");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_mixed_slashes_not_local_path() {
        // Path that doesn't start with ./ or ../
        let result = parse_feature_reference("some/path/feature").unwrap();
        // Not local: a registry-less triple is the deprecated GitHub Releases form,
        // as the reference classifies it (#1012).
        match result {
            FeatureRefType::GithubRelease(release) => {
                assert_eq!(release.owner, "some");
                assert_eq!(release.repo, "path");
                assert_eq!(release.id, "feature");
            }
            other => panic!("Expected GitHub Releases reference, got {other:?}"),
        }
    }

    #[test]
    fn test_dot_only_not_local_path() {
        // A single dot without a slash is not a local path. It falls through to
        // the OCI branch, where — being bare and not a known deprecated v1 id —
        // it is rejected rather than silently pointed at a registry (#491).
        let err = parse_feature_reference(".feature").unwrap_err();
        assert!(
            matches!(err, FeatureRefError::LegacyFeatureNotSupported(_)),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_double_dot_only_not_local_path() {
        // Same as above for a leading `..` with no slash.
        let err = parse_feature_reference("..feature").unwrap_err();
        assert!(
            matches!(err, FeatureRefError::LegacyFeatureNotSupported(_)),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_oci_with_digest() {
        // OCI reference with digest instead of tag
        let result =
            parse_feature_reference("ghcr.io/devcontainers/features/node@sha256:abc123def456")
                .unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "ghcr.io");
                assert_eq!(ref_info.namespace, "devcontainers/features");
                assert_eq!(ref_info.name, "node");
                // Digest handling depends on parse_registry_reference implementation
                // Just verify it's parsed as OCI
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_feature_ref_clone() {
        // Test that FeatureRefType implements Clone properly
        let ref1 = parse_feature_reference("./my-feature").unwrap();
        let ref2 = ref1.clone();
        assert_eq!(ref1, ref2);
    }

    #[test]
    fn test_feature_ref_debug() {
        // Test that FeatureRefType implements Debug properly
        let ref1 = parse_feature_reference("ghcr.io/test/feature:1.0").unwrap();
        let debug_str = format!("{:?}", ref1);
        assert!(debug_str.contains("Oci"));
        assert!(debug_str.contains("test"));
    }

    #[test]
    fn test_oci_feature_ref_equality() {
        // Test OciFeatureRef Eq implementation
        let ref1 = parse_feature_reference("ghcr.io/test/feature:1.0").unwrap();
        let ref2 = parse_feature_reference("ghcr.io/test/feature:1.0").unwrap();

        match (ref1, ref2) {
            (FeatureRefType::Oci(oci1), FeatureRefType::Oci(oci2)) => {
                assert_eq!(oci1, oci2);
            }
            _ => panic!("Expected OCI references"),
        }
    }

    #[test]
    fn test_local_path_with_trailing_slash() {
        // Local path with trailing slash
        let result = parse_feature_reference("./my-feature/").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./my-feature/"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_parent_path_with_trailing_slash() {
        // Parent path with trailing slash
        let result = parse_feature_reference("../shared-feature/").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("../shared-feature/"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_https_url_with_multiple_extensions() {
        // HTTPS URL with multiple file extensions
        let result = parse_feature_reference("https://example.com/feature.tar.gz.gpg").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://example.com/feature.tar.gz.gpg");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_ftp_not_supported() {
        // FTP should be parsed as OCI (and likely fail)
        let result = parse_feature_reference("ftp://example.com/feature.tgz");
        match result {
            Ok(FeatureRefType::HttpsTarball(_)) => {
                panic!("FTP should not be recognized as HTTPS tarball")
            }
            Ok(FeatureRefType::LocalPath(_)) => {
                panic!("FTP should not be recognized as local path")
            }
            _ => {} // OCI or error is acceptable
        }
    }

    #[test]
    fn test_file_url_not_supported() {
        // file:// URL should be parsed as OCI (and likely fail)
        let result = parse_feature_reference("file:///path/to/feature");
        match result {
            Ok(FeatureRefType::LocalPath(_)) => {
                panic!("file:// URLs should not be recognized as local paths")
            }
            Ok(FeatureRefType::HttpsTarball(_)) => {
                panic!("file:// URLs should not be recognized as HTTPS tarballs")
            }
            _ => {} // OCI or error is acceptable
        }
    }

    #[test]
    fn test_empty_string_error() {
        // Empty string should fail
        let result = parse_feature_reference("");
        assert!(result.is_err());
    }

    #[test]
    fn test_whitespace_only_error() {
        // Whitespace-only string should fail
        let result = parse_feature_reference("   ");
        assert!(result.is_err());
    }

    #[test]
    fn test_local_path_with_special_chars() {
        // Local path with hyphens, underscores, dots
        let result = parse_feature_reference("./my-custom_feature.v2").unwrap();
        match result {
            FeatureRefType::LocalPath(path) => {
                assert_eq!(path, PathBuf::from("./my-custom_feature.v2"));
            }
            _ => panic!("Expected LocalPath reference"),
        }
    }

    #[test]
    fn test_oci_reference_uppercase() {
        // OCI references with uppercase (should be handled by parse_registry_reference)
        let result = parse_feature_reference("GHCR.IO/ORG/FEATURE:TAG").unwrap();
        match result {
            FeatureRefType::Oci(_) => {
                // Parsed successfully as OCI
            }
            _ => panic!("Expected OCI reference"),
        }
    }

    #[test]
    fn test_https_url_localhost() {
        // HTTPS URL to localhost
        let result = parse_feature_reference("https://localhost/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://localhost/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_ip_address() {
        // HTTPS URL with IP address
        let result = parse_feature_reference("https://192.168.1.1/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://192.168.1.1/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_https_url_ipv6() {
        // HTTPS URL with IPv6 address
        let result = parse_feature_reference("https://[::1]/feature.tgz").unwrap();
        match result {
            FeatureRefType::HttpsTarball(url) => {
                assert_eq!(url, "https://[::1]/feature.tgz");
            }
            _ => panic!("Expected HttpsTarball reference"),
        }
    }

    #[test]
    fn test_oci_reference_is_case_insensitive() {
        // An OCI reference is case-insensitive: the reference's `getRef` downcases the
        // whole input before parsing it, and OCI repository names are lowercase-only.
        let lower = parse_feature_reference("myorg/myfeature:v1").unwrap();
        let upper = parse_feature_reference("MyOrg/MyFeature:v1").unwrap();
        assert_eq!(lower, upper);
    }

    /// #490: `userFeatureIdWithoutVersion` is derived from the id the
    /// CONFIGURATION wrote by stripping its version component — the reference's
    /// `/[:@][^/]*$/`, leftmost-first — and never re-derived from the resolved
    /// reference, which would invent a `:latest` for an untagged id.
    #[test]
    fn test_strip_user_feature_id_version() {
        for (authored, expected) in [
            // Untagged: unchanged. The whole point of #490.
            (
                "ghcr.io/devcontainers/features/git",
                "ghcr.io/devcontainers/features/git",
            ),
            (
                "ghcr.io/devcontainers/features/git:1",
                "ghcr.io/devcontainers/features/git",
            ),
            (
                "ghcr.io/devcontainers/features/git@sha256:abc",
                "ghcr.io/devcontainers/features/git",
            ),
            // Tag AND digest: the reference's match is leftmost, so both go.
            (
                "ghcr.io/devcontainers/features/git:1@sha256:abc",
                "ghcr.io/devcontainers/features/git",
            ),
            // A registry port lives in an earlier segment and is not a version.
            ("localhost:5000/features/git", "localhost:5000/features/git"),
            (
                "localhost:5000/features/git:2",
                "localhost:5000/features/git",
            ),
            // A bare deprecated v1 id carries no version at all (#491).
            ("terraform", "terraform"),
        ] {
            assert_eq!(
                strip_user_feature_id_version(authored),
                expected,
                "stripping {authored}"
            );
        }
    }

    #[test]
    fn test_special_oci_names() {
        // OCI reference with underscores, hyphens, dots
        let result = parse_feature_reference("my.org/my_namespace/my-feature.name:v1.0").unwrap();
        match result {
            FeatureRefType::Oci(ref_info) => {
                assert_eq!(ref_info.registry, "my.org");
                assert_eq!(ref_info.namespace, "my_namespace");
                assert_eq!(ref_info.name, "my-feature.name");
            }
            _ => panic!("Expected OCI reference"),
        }
    }
}

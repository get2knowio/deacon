//! Core helpers for the `outdated` subcommand
//!
//! Provides data structures and helper functions used by the CLI command
//! implementation in `crates/deacon` to compute current/wanted/latest versions
//! for Dev Container Features.

use crate::lockfile;
use crate::oci::{FeatureRef, default_fetcher};
use crate::semver_utils;
use semver::Version;

/// Per-feature version information reported by `outdated`
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FeatureVersionInfo {
    /// The feature identifier exactly as the configuration declared it, tag and
    /// all (e.g. `"ghcr.io/devcontainers/features/node:1.6.1"`).
    ///
    /// This is the DECLARED reference, not the canonical untagged id, and the
    /// distinction is load-bearing (#407). Two Features that differ only by tag
    /// are distinct keys in `devcontainer.json` but collapse to one canonical
    /// id, so reporting canonically dropped a declared Feature from the report
    /// entirely — with a zero exit and no warning. It also matches the reference
    /// CLI, which echoes the declared reference.
    ///
    /// The lockfile is looked up by the same declared reference (see
    /// [`derive_current_version`], #922), the key `upgrade` writes.
    pub id: String,

    /// Current version (lockfile or wanted fallback)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,

    /// Wanted version derived from configuration (tags/digest rules)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wanted: Option<String>,

    /// Latest stable semver tag discovered in registry
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,

    /// Wanted major version (e.g., "1" or "2")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wanted_major: Option<String>,

    /// Latest major version (e.g., "1" or "2")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_major: Option<String>,
}

/// Aggregate outdated result (simple vector form)
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OutdatedResult {
    pub features: Vec<FeatureVersionInfo>,
}

/// Check if a feature reference is a valid OCI registry reference.
///
/// Returns `true` for OCI registry references (e.g., `ghcr.io/owner/feature:tag`),
/// `false` for local paths (e.g., `./local-feature`), direct URLs (e.g., `https://...`),
/// or other non-OCI identifiers.
///
/// Per spec §9 and §14, only OCI-based identifiers can be enumerated for versions.
/// Local paths, direct tarballs, and legacy identifiers are not versionable and should
/// be filtered out.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::is_oci_feature_ref;
///
/// // Valid OCI references
/// assert!(is_oci_feature_ref("ghcr.io/devcontainers/features/node:1.2.3"));
/// assert!(is_oci_feature_ref("ghcr.io/devcontainers/features/node"));
/// assert!(is_oci_feature_ref("registry.io/ns/feature@sha256:abcd"));
/// assert!(is_oci_feature_ref("devcontainers/features/node")); // implicit registry
///
/// // Invalid non-OCI references (should be skipped)
/// assert!(!is_oci_feature_ref("./local-feature"));
/// assert!(!is_oci_feature_ref("../relative/path"));
/// assert!(!is_oci_feature_ref("/absolute/path"));
/// assert!(!is_oci_feature_ref("https://example.com/feature.tgz"));
/// assert!(!is_oci_feature_ref("http://example.com/feature.tgz"));
/// assert!(!is_oci_feature_ref("file:///path/to/feature"));
/// ```
pub fn is_oci_feature_ref(reference: &str) -> bool {
    // Filter out local file paths
    if reference.starts_with("./") || reference.starts_with("../") || reference.starts_with('/') {
        return false;
    }

    // Filter out direct HTTP(S) URLs
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return false;
    }

    // Filter out file:// URLs
    if reference.starts_with("file://") {
        return false;
    }

    // Must contain at least one '/' to be a valid OCI ref (namespace/name at minimum)
    // This filters out bare names like "myfeature" which are legacy forms
    // Note: Actually, per the registry_parser.rs, bare names are allowed and default
    // to ghcr.io/devcontainers/myfeature, so we should allow them
    // The key discriminator is really the scheme-based checks above

    // Additional check: if it looks like a Windows path (e.g., C:\path), skip it
    #[cfg(target_os = "windows")]
    {
        if reference.len() >= 3
            && reference.chars().nth(1) == Some(':')
            && reference.chars().nth(2) == Some('\\')
        {
            return false;
        }
    }

    true
}

pub use crate::features::canonical_feature_id;

/// Compute the "wanted" version for a declared feature reference.
///
/// Extracts version information from tag-based references. Leading `v` prefixes are stripped
/// for normalization (e.g., `v1.2.3` becomes `1.2.3`).
///
/// # Returns
///
/// - `Some(version)` if a tag is present (e.g., `:1.2.3`)
/// - `None` if digest-based (`@sha256:...`) or no version specified
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::compute_wanted_version;
///
/// // Tag with version
/// assert_eq!(compute_wanted_version("ghcr.io/devcontainers/features/node:18"), Some("18".to_string()));
///
/// // Tag with v prefix
/// assert_eq!(compute_wanted_version("ghcr.io/devcontainers/features/node:v1.2.3"), Some("1.2.3".to_string()));
///
/// // Digest reference
/// assert_eq!(compute_wanted_version("ghcr.io/devcontainers/features/node@sha256:abcd"), None);
///
/// // No version
/// assert_eq!(compute_wanted_version("ghcr.io/devcontainers/features/node"), None);
/// ```
pub fn compute_wanted_version(reference: &str) -> Option<String> {
    if reference.contains('@') {
        // Digest-based reference: wanted cannot be derived without registry metadata
        return None;
    }

    // Try to find a tag after the last ':' when it's after the last '/'
    if let Some(last_colon) = reference.rfind(':') {
        if let Some(last_slash) = reference.rfind('/') {
            if last_colon > last_slash {
                let mut tag = reference[last_colon + 1..].to_string();
                // Strip leading 'v' for normalization (e.g., v1.2.3 -> 1.2.3)
                if tag.starts_with('v') {
                    tag = tag.trim_start_matches('v').to_string();
                }
                return Some(tag);
            }
        }
    }

    None
}

/// Return the major portion of a version string, if parseable as semver.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::wanted_major;
///
/// assert_eq!(wanted_major(&Some("1.2.3".to_string())), Some("1".to_string()));
/// assert_eq!(wanted_major(&Some("2.0.0".to_string())), Some("2".to_string()));
/// assert_eq!(wanted_major(&None), None);
/// assert_eq!(wanted_major(&Some("invalid".to_string())), None);
/// ```
pub fn wanted_major(version: &Option<String>) -> Option<String> {
    version
        .as_ref()
        .and_then(|v| semver_utils::parse_version(v).map(|ver: Version| format!("{}", ver.major)))
}

/// Derive the "current" version for a declared feature given an optional lockfile.
///
/// Determines the currently installed version by checking the lockfile first,
/// then falling back to the wanted version from the configuration.
///
/// # Logic
///
/// 1. If the lockfile has an entry under the DECLARED reference, exactly as the
///    configuration wrote it (tag or digest included), return its `version` field.
///    That is the key both CLIs' `upgrade` write an entry under, and the only key
///    the reference's `outdated` reads one by (`lx` in its compiled
///    `devContainersSpecCLI.js`, 0.93.0: `lockfile?.features[userFeatureId]?.version`,
///    with no fallback to any other spelling). Looking it up by the canonical
///    untagged id missed every lockfile `upgrade` writes for a tagged reference (#922).
/// 2. Otherwise, fall back to the newest published version satisfying the reference.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::derive_current_version;
/// use deacon_core::lockfile::{LockedVersions, Lockfile, LockfileFeature};
/// use std::collections::HashMap;
///
/// // Without lockfile, falls back to wanted: the newest published version the tag allows
/// let reference = "ghcr.io/devcontainers/features/node:18";
/// let published = vec!["20.0.0".to_string(), "18.2.0".to_string()];
/// assert_eq!(derive_current_version(reference, None, &published), Some("18.2.0".to_string()));
///
/// // With a lockfile entry under the declared reference, as `upgrade` writes it
/// let mut features = HashMap::new();
/// features.insert(
///     "ghcr.io/devcontainers/features/node:18".to_string(),
///     LockfileFeature {
///         version: "16.0.0".to_string(),
///         resolved: "ghcr.io/devcontainers/features/node@sha256:abc".to_string(),
///         integrity: "sha256:abc".to_string(),
///         depends_on: None,
///     }
/// );
/// let lockfile = Lockfile { features };
/// let locked = LockedVersions::from(&lockfile);
/// assert_eq!(derive_current_version(reference, Some(&locked), &[]), Some("16.0.0".to_string()));
///
/// // An entry under any other spelling of the same Feature is not this one's
/// let mut features = HashMap::new();
/// features.insert(
///     "ghcr.io/devcontainers/features/node".to_string(),
///     LockfileFeature {
///         version: "16.0.0".to_string(),
///         resolved: "ghcr.io/devcontainers/features/node@sha256:abc".to_string(),
///         integrity: "sha256:abc".to_string(),
///         depends_on: None,
///     }
/// );
/// let locked = LockedVersions::from(&Lockfile { features });
/// assert_eq!(derive_current_version(reference, Some(&locked), &published), Some("18.2.0".to_string()));
/// ```
pub fn derive_current_version(
    reference: &str,
    locked: Option<&lockfile::LockedVersions>,
    stable_tags: &[String],
) -> Option<String> {
    // No lockfile entry: what is installed is whatever the declared reference resolves
    // to, which for a partial pin is the newest published version satisfying it — the
    // same resolution `wanted` performs (#407). Returning the pin's literal text here
    // reported `"current": "1"`, which is not a version. A digest reference needs the
    // pinned manifest's version, which this helper does not have; see
    // [`resolve_report_versions`].
    resolve_report_versions(reference, locked, stable_tags, None).0
}

/// The registry coordinates of a declared reference, for the registry calls
/// `outdated` makes. `version` carries the digest of a digest-pinned reference
/// (so a manifest request names it), and is `None` otherwise.
fn feature_ref_for(reference: &str) -> Option<FeatureRef> {
    // A best-effort parse: registry is the first path segment, repository is the
    // remainder. For nested namespaces we keep them.
    // `getRef` lowercases the whole key before reading the repository from it.
    let canonical = canonical_feature_id(&reference.to_lowercase());
    let mut parts = canonical.splitn(2, '/');
    let registry = parts.next()?.to_string();
    let remainder = parts.next()?; // e.g., "devcontainers/features/node"

    // Namespace is everything except the final segment
    let mut repo_parts: Vec<&str> = remainder.split('/').collect();
    let name = repo_parts.pop()?.to_string();
    let namespace = repo_parts.join("/");

    let digest = pinned_digest(reference).map(str::to_string);
    Some(FeatureRef::new(registry, namespace, name, digest))
}

/// The digest a digest-pinned reference names (`sha256:…`, the text after `@`),
/// or `None` for a tagged or untagged reference.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::pinned_digest;
///
/// assert_eq!(
///     pinned_digest("ghcr.io/devcontainers/features/git@sha256:abcd"),
///     Some("sha256:abcd")
/// );
/// assert_eq!(pinned_digest("ghcr.io/devcontainers/features/git:1"), None);
/// assert_eq!(pinned_digest("ghcr.io/devcontainers/features/git"), None);
/// ```
pub fn pinned_digest(reference: &str) -> Option<&str> {
    reference
        .split_once('@')
        .map(|(_, digest)| digest)
        .filter(|d| !d.is_empty())
}

/// Fetch the published versions of the given declared feature reference, highest
/// first: the reference's `getVersionsStrictSorted` (`containerCollectionsOCI.ts`,
/// 0.93.0), reversed as its `loadVersionInfo` reverses it.
///
/// Only tags that are a full `major.minor.patch` version are kept (node-semver's
/// strict `semver.valid`, so `1`, `1.3` and `latest` are dropped and a prerelease is
/// kept), as written, sorted by version. Returns `None` when the tag list cannot be
/// fetched, which the report treats as an empty list (#994).
pub async fn fetch_stable_tags_descending(reference: &str) -> Option<Vec<String>> {
    // List tags with no specific version: the tag list is per repository.
    let mut feature_ref = feature_ref_for(reference)?;
    feature_ref.version = None;

    let fetcher = default_fetcher().ok()?;
    let tags = fetcher.list_tags(&feature_ref).await.ok()?;
    Some(strict_versions_descending(&tags))
}

/// The tags that node-semver's strict `semver.valid` accepts, highest version first.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::strict_versions_descending;
///
/// let tags: Vec<String> = ["1", "1.3", "1.3.0", "latest", "1.10.0", "2.0.0-rc.1"]
///     .iter()
///     .map(|t| t.to_string())
///     .collect();
/// assert_eq!(strict_versions_descending(&tags), vec!["2.0.0-rc.1", "1.10.0", "1.3.0"]);
/// ```
pub fn strict_versions_descending(tags: &[String]) -> Vec<String> {
    let mut versions: Vec<(Version, String)> = tags
        .iter()
        .filter_map(|tag| strict_version(tag).map(|v| (v, tag.clone())))
        .collect();
    // `semver.compare` ignores build metadata; sort on the precedence part only.
    versions.sort_by(|(a, _), (b, _)| b.cmp_precedence(a));
    versions.into_iter().map(|(_, tag)| tag).collect()
}

/// A tag as node-semver's strict `semver.valid` reads it: a full
/// `major.minor.patch[-pre][+build]`, optionally after a leading `v`.
fn strict_version(tag: &str) -> Option<Version> {
    Version::parse(tag.trim_start_matches('v')).ok()
}

/// The highest stable published version, i.e. the first of
/// [`fetch_stable_tags_descending`].
pub async fn fetch_latest_stable_version(reference: &str) -> Option<String> {
    fetch_stable_tags_descending(reference)
        .await?
        .into_iter()
        .next()
}

/// The annotation an OCI Feature manifest carries its `devcontainer-feature.json` in.
pub const FEATURE_METADATA_ANNOTATION: &str = "dev.containers.metadata";

/// Where a pinned manifest's Feature `version` comes from, decided from the manifest
/// alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestVersion {
    /// The manifest carries a `dev.containers.metadata` annotation; this is its
    /// `version`, `None` when the annotation has none (or is not a JSON object).
    Annotated(Option<String>),
    /// No annotation: the version is only in the Feature's own
    /// `devcontainer-feature.json`, inside the layer.
    NotAnnotated,
}

/// Read the Feature `version` from a raw OCI manifest's `dev.containers.metadata`
/// annotation, the way the reference's `outdated` does for a digest-pinned Feature
/// (`J9` in its compiled `devContainersSpecCLI.js`, 0.93.0: parse the annotation and
/// take `.version`; only when the annotation is ABSENT does it read the layer).
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::{ManifestVersion, manifest_annotated_version};
/// use serde_json::json;
///
/// let manifest = json!({
///     "annotations": {"dev.containers.metadata": "{\"id\":\"git\",\"version\":\"1.3.2\"}"}
/// });
/// assert_eq!(
///     manifest_annotated_version(&manifest),
///     ManifestVersion::Annotated(Some("1.3.2".to_string()))
/// );
/// assert_eq!(manifest_annotated_version(&json!({})), ManifestVersion::NotAnnotated);
/// ```
pub fn manifest_annotated_version(manifest: &serde_json::Value) -> ManifestVersion {
    let Some(annotation) = manifest
        .get("annotations")
        .and_then(|a| a.get(FEATURE_METADATA_ANNOTATION))
        .and_then(|a| a.as_str())
    else {
        return ManifestVersion::NotAnnotated;
    };
    let version = serde_json::from_str::<serde_json::Value>(annotation)
        .ok()
        .and_then(|metadata| {
            metadata
                .get("version")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
    ManifestVersion::Annotated(version)
}

/// Fetch the Feature `version` a digest-pinned reference's manifest declares.
///
/// The reference's `outdated` does this for a digest reference with no lockfile entry
/// (#936): it fetches the pinned manifest and reads `version` from its
/// `dev.containers.metadata` annotation, and only when the manifest has no such
/// annotation does it download the layer and read `devcontainer-feature.json`. Both
/// steps are ported. The manifest is requested BY the pinned digest and the body is
/// re-checked against it, so a registry serving other content is not believed.
///
/// Returns `None` for a reference that is not digest-pinned and on any registry
/// failure, which reports as `null` like every other field `outdated` cannot look up.
pub async fn fetch_pinned_manifest_version(reference: &str) -> Option<String> {
    let digest = pinned_digest(reference)?.to_string();
    let feature_ref = feature_ref_for(reference)?;
    let fetcher = default_fetcher().ok()?;

    let (manifest, _) = fetcher.get_manifest_with_digest(&feature_ref).await.ok()?;
    match manifest_annotated_version(&manifest) {
        ManifestVersion::Annotated(version) => version,
        ManifestVersion::NotAnnotated => fetcher
            .fetch_feature_pinned(&feature_ref, Some(&digest))
            .await
            .ok()?
            .metadata
            .version
            .clone(),
    }
}

/// The version and digest the reference's `getRef` reads from a declared Feature
/// key, or `None` for a key `getRef` rejects — which is how the reference's
/// `outdated` leaves a key out of its report (`loadVersionInfo`: "Filters out
/// Feature identifiers that cannot be versioned (e.g. local paths, deprecated,
/// etc..)"), #994.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionableRef {
    /// The tag: the one written, `latest` when neither a tag nor a digest is, and
    /// `None` for a digest written without a tag.
    pub tag: Option<String>,
    /// The `sha256:…` digest, when one is written.
    pub digest: Option<String>,
}

/// Port of the reference's `getRef` (`containerCollectionsOCI.ts:154`, 0.93.0), for
/// what `outdated` needs from it: whether the key is versionable at all, and its
/// tag and digest.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::versionable_ref;
///
/// let r = versionable_ref("ghcr.io/devcontainers/features/git:1.0").unwrap();
/// assert_eq!(r.tag.as_deref(), Some("1.0"));
/// assert_eq!(
///     versionable_ref("ghcr.io/devcontainers/features/git").unwrap().tag.as_deref(),
///     Some("latest")
/// );
/// let r = versionable_ref("ghcr.io/devcontainers/features/git@sha256:abcd").unwrap();
/// assert_eq!((r.tag, r.digest.as_deref()), (None, Some("sha256:abcd")));
/// // A legacy bare id, a local path and a tarball URL are not versionable.
/// assert!(versionable_ref("terraform").is_none());
/// assert!(versionable_ref("./features/local").is_none());
/// assert!(versionable_ref("https://example.com/features.tgz").is_none());
/// ```
pub fn versionable_ref(reference: &str) -> Option<VersionableRef> {
    use std::sync::LazyLock;
    static PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[a-z0-9]+([._-][a-z0-9]+)*(/[a-z0-9]+([._-][a-z0-9]+)*)*$")
            .expect("static regex")
    });
    static TAG: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}$").expect("static regex")
    });

    let input = reference.to_lowercase();
    if input.starts_with('.') {
        return None;
    }
    let last_slash = input.rfind('/');
    let after_last_slash = |i: usize| last_slash.is_none_or(|s| i > s);

    let (resource, tag, digest) = if let Some(at) = input.rfind('@') {
        let mut resource = &input[..at];
        let mut tag = None;
        if let Some(colon) = resource.rfind(':') {
            if resource.rfind('/').is_none_or(|s| colon > s) {
                tag = Some(resource[colon + 1..].to_string());
                resource = &resource[..colon];
            }
        }
        let digest = &input[at + 1..];
        let parts: Vec<&str> = digest.split(':').collect();
        if parts.len() != 2 || parts[0] != "sha256" {
            return None;
        }
        (resource, tag, Some(digest.to_string()))
    } else if let Some(colon) = input.rfind(':').filter(|c| after_last_slash(*c)) {
        (&input[..colon], Some(input[colon + 1..].to_string()), None)
    } else {
        (input.as_str(), Some("latest".to_string()), None)
    };

    if tag.as_deref().is_some_and(|t| !TAG.is_match(t)) {
        return None;
    }

    let segments: Vec<&str> = resource.split('/').collect();
    let id = segments.last()?;
    let namespace = segments
        .get(1..segments.len().saturating_sub(1))
        .unwrap_or_default()
        .join("/");
    if !PATH.is_match(&format!("{namespace}/{id}")) {
        return None;
    }
    Some(VersionableRef { tag, digest })
}

/// node-semver's `semver.satisfies(version, range)` for the ranges a Feature tag can
/// spell (`[a-zA-Z0-9._-]` only, so no operators and no spaces): an X-range —
/// `1`, `1.3`, `1.x`, `*` — or an exact version, with an optional leading `v`.
/// Anything else is not a valid range and satisfies nothing, as in node-semver.
///
/// A prerelease version satisfies only an exact range naming that same
/// prerelease (node-semver's default `includePrerelease: false`).
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::tag_range_satisfied_by;
///
/// assert!(tag_range_satisfied_by("1.0.5", "1.0"));
/// assert!(!tag_range_satisfied_by("1.3.0", "1.0"));
/// assert!(!tag_range_satisfied_by("1.3.0", "0"));
/// assert!(tag_range_satisfied_by("0.3.1", "0.3.1"));
/// assert!(!tag_range_satisfied_by("1.3.0", "dev"));
/// assert!(!tag_range_satisfied_by("2.0.0-rc.1", "2"));
/// ```
pub fn tag_range_satisfied_by(version: &str, range: &str) -> bool {
    let Some(version) = strict_version(version) else {
        return false;
    };
    let range = range.trim_start_matches(['v', '=']);
    if range.is_empty() {
        return false;
    }
    let numeric =
        |p: &str| p == "0" || (!p.starts_with('0') && p.chars().all(|c| c.is_ascii_digit()));
    let wildcard = |p: &str| matches!(p, "x" | "X" | "*");

    // An exact version, prerelease and all.
    if let Ok(exact) = Version::parse(range) {
        return version.cmp_precedence(&exact) == std::cmp::Ordering::Equal;
    }

    // An X-range: up to three parts, each numeric or a wildcard; once a part is a
    // wildcard the rest must be too.
    let parts: Vec<&str> = range.split('.').collect();
    if parts.len() > 3 || parts.iter().any(|p| !(numeric(p) || wildcard(p))) {
        return false;
    }
    if !version.pre.is_empty() {
        return false;
    }
    let fixed: Vec<u64> = parts
        .iter()
        .take_while(|p| !wildcard(p))
        .map_while(|p| p.parse::<u64>().ok())
        .collect();
    if parts.iter().skip(fixed.len()).any(|p| !wildcard(p)) {
        return false;
    }
    let have = [version.major, version.minor, version.patch];
    fixed
        .iter()
        .zip(have.iter())
        .all(|(want, have)| want == have)
}

/// Resolve the version a declared reference asks for, given its published versions
/// highest first — the reference's `wanted` for a tagged key (`loadVersionInfo`,
/// `containerFeaturesConfiguration.ts:524`, 0.93.0):
///
/// ```text
/// tag === 'latest' ? versions[0] : versions.find(v => semver.satisfies(v, tag))
/// ```
///
/// An untagged key is `latest`. A tag nothing published satisfies — an exact pin
/// the registry does not have, a named channel, or any tag when the list could not
/// be fetched — has no `wanted`; deacon used to echo the tag back (#994). A digest
/// written without a tag yields `None` here: its version comes from the lockfile or
/// the pinned manifest, see [`resolve_report_versions`].
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::resolve_wanted_version;
///
/// let tags = vec!["1.3.8".to_string(), "1.3.2".to_string(), "1.2.1".to_string()];
/// let git = "ghcr.io/devcontainers/features/git";
/// assert_eq!(resolve_wanted_version(git, &tags).as_deref(), Some("1.3.8"));
/// assert_eq!(resolve_wanted_version(&format!("{git}:latest"), &tags).as_deref(), Some("1.3.8"));
/// assert_eq!(resolve_wanted_version(&format!("{git}:1.2"), &tags).as_deref(), Some("1.2.1"));
/// assert_eq!(resolve_wanted_version(&format!("{git}:0"), &tags), None);
/// assert_eq!(resolve_wanted_version(&format!("{git}@sha256:abcd"), &tags), None);
/// ```
pub fn resolve_wanted_version(reference: &str, versions_desc: &[String]) -> Option<String> {
    let tag = versionable_ref(reference)?.tag?;
    if tag == "latest" {
        return versions_desc.first().cloned();
    }
    versions_desc
        .iter()
        .find(|v| tag_range_satisfied_by(v, &tag))
        .cloned()
}

/// Whether `outdated` must fetch the pinned manifest to report `reference`: a digest
/// written without a tag, with no lockfile entry under its declared key (#936). The
/// reference makes the same request under the same condition
/// (`else if (featureRef.digest && !wanted)`) and no other.
pub fn needs_pinned_manifest_version(
    reference: &str,
    locked: Option<&lockfile::LockedVersions>,
) -> bool {
    versionable_ref(reference).is_some_and(|r| r.tag.is_none() && r.digest.is_some())
        && locked.and_then(|l| l.get(reference)).is_none()
}

/// The `current` and `wanted` versions `outdated` reports for one declared reference,
/// in that order.
///
/// The reference's rule, ported exactly (`loadVersionInfo`, 0.93.0):
///
/// ```text
/// locked = lockfile.features[declaredReference]?.version
/// wanted = locked
/// if tag (an untagged reference is `latest`): wanted = resolve(tag, publishedVersions)
/// else if digest && !wanted:                   wanted = pinnedManifest.version
/// current = locked || wanted
/// ```
///
/// So for a tagged or untagged reference the lockfile supplies only `current` and
/// `wanted` is always recomputed from the published versions (#935), and is absent
/// when none satisfies the tag (#994); for a digest reference `wanted` IS the locked
/// version, else the version the pinned manifest declares (`pinned_manifest_version`,
/// see [`fetch_pinned_manifest_version`]), and `current` is the same value (#936).
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::resolve_report_versions;
///
/// let tags = vec!["1.3.8".to_string()];
/// let digest = "ghcr.io/devcontainers/features/git@sha256:abcd";
/// assert_eq!(
///     resolve_report_versions(digest, None, &tags, Some("1.3.2")),
///     (Some("1.3.2".to_string()), Some("1.3.2".to_string()))
/// );
/// assert_eq!(
///     resolve_report_versions("ghcr.io/devcontainers/features/git", None, &tags, None),
///     (Some("1.3.8".to_string()), Some("1.3.8".to_string()))
/// );
/// // Nothing published satisfies `:0`, and nothing is locked.
/// assert_eq!(
///     resolve_report_versions("ghcr.io/devcontainers/features/git:0", None, &tags, None),
///     (None, None)
/// );
/// ```
pub fn resolve_report_versions(
    reference: &str,
    locked: Option<&lockfile::LockedVersions>,
    versions_desc: &[String],
    pinned_manifest_version: Option<&str>,
) -> (Option<String>, Option<String>) {
    let Some(parsed) = versionable_ref(reference) else {
        return (None, None);
    };
    let locked_version = locked.and_then(|l| l.get(reference)).map(str::to_string);
    let wanted = if parsed.tag.is_some() {
        resolve_wanted_version(reference, versions_desc)
    } else if parsed.digest.is_some() && locked_version.is_none() {
        pinned_manifest_version.map(str::to_string)
    } else {
        locked_version.clone()
    };
    let current = locked_version.or_else(|| wanted.clone());
    (current, wanted)
}

/// Return the major portion of the latest stable version string.
///
/// # Examples
///
/// ```
/// use deacon_core::outdated::latest_major;
///
/// assert_eq!(latest_major(&Some("3.11.2".to_string())), Some("3".to_string()));
/// assert_eq!(latest_major(&Some("20.0.1".to_string())), Some("20".to_string()));
/// assert_eq!(latest_major(&None), None);
/// ```
pub fn latest_major(version: &Option<String>) -> Option<String> {
    version
        .as_ref()
        .and_then(|v| semver_utils::parse_version(v).map(|ver: Version| format!("{}", ver.major)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // T037: Unit tests for core helpers

    // is_oci_feature_ref tests
    #[test]
    fn test_is_oci_feature_ref_valid_full() {
        assert!(is_oci_feature_ref(
            "ghcr.io/devcontainers/features/node:1.2.3"
        ));
        assert!(is_oci_feature_ref("ghcr.io/devcontainers/features/node"));
        assert!(is_oci_feature_ref("registry.io/ns/feature@sha256:abcd"));
    }

    #[test]
    fn test_is_oci_feature_ref_valid_implicit_registry() {
        assert!(is_oci_feature_ref("devcontainers/features/node"));
        assert!(is_oci_feature_ref("myorg/myfeature:1.0.0"));
    }

    #[test]
    fn test_is_oci_feature_ref_invalid_local_paths() {
        // Relative paths
        assert!(!is_oci_feature_ref("./local-feature"));
        assert!(!is_oci_feature_ref("../relative/path"));
        assert!(!is_oci_feature_ref("./feature-a"));

        // Absolute paths
        assert!(!is_oci_feature_ref("/absolute/path"));
        assert!(!is_oci_feature_ref("/usr/local/feature"));
    }

    #[test]
    fn test_is_oci_feature_ref_invalid_http_urls() {
        assert!(!is_oci_feature_ref("https://example.com/feature.tgz"));
        assert!(!is_oci_feature_ref("http://example.com/feature.tar.gz"));
        assert!(!is_oci_feature_ref(
            "https://github.com/user/repo/releases/download/v1.0.0/feature.tgz"
        ));
    }

    #[test]
    fn test_is_oci_feature_ref_invalid_file_urls() {
        assert!(!is_oci_feature_ref("file:///path/to/feature"));
        assert!(!is_oci_feature_ref("file://./local/feature"));
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_is_oci_feature_ref_invalid_windows_paths() {
        assert!(!is_oci_feature_ref("C:\\path\\to\\feature"));
        assert!(!is_oci_feature_ref("D:\\features\\myfeature"));
    }

    // canonical_feature_id tests
    #[test]
    fn test_canonical_feature_id_tag() {
        let input = "ghcr.io/devcontainers/features/node:1.2.3";
        assert_eq!(
            canonical_feature_id(input),
            "ghcr.io/devcontainers/features/node"
        );
    }

    #[test]
    fn test_canonical_feature_id_digest() {
        let input = "ghcr.io/devcontainers/features/node@sha256:abcdef";
        assert_eq!(
            canonical_feature_id(input),
            "ghcr.io/devcontainers/features/node"
        );
    }

    #[test]
    fn test_canonical_feature_id_no_version() {
        let input = "ghcr.io/devcontainers/features/node";
        assert_eq!(canonical_feature_id(input), input);
    }

    #[test]
    fn test_canonical_feature_id_with_port() {
        // Registry with port should not be confused with tag separator
        let input = "localhost:5000/myfeature/test:1.0.0";
        assert_eq!(canonical_feature_id(input), "localhost:5000/myfeature/test");
    }

    #[test]
    fn test_canonical_feature_id_nested_namespace() {
        let input = "ghcr.io/org/team/project/feature:v2.1.0";
        assert_eq!(
            canonical_feature_id(input),
            "ghcr.io/org/team/project/feature"
        );
    }

    // compute_wanted_version tests
    #[test]
    fn test_compute_wanted_version_tag() {
        let input = "ghcr.io/devcontainers/features/node:18";
        assert_eq!(compute_wanted_version(input).unwrap(), "18");
    }

    #[test]
    fn test_compute_wanted_version_tag_with_v_prefix() {
        let input = "ghcr.io/devcontainers/features/node:v1.2.3";
        assert_eq!(compute_wanted_version(input).unwrap(), "1.2.3");
    }

    #[test]
    fn test_compute_wanted_version_digest() {
        let input = "ghcr.io/devcontainers/features/node@sha256:abcdef";
        assert!(compute_wanted_version(input).is_none());
    }

    #[test]
    fn test_compute_wanted_version_no_version() {
        let input = "ghcr.io/devcontainers/features/node";
        assert!(compute_wanted_version(input).is_none());
    }

    #[test]
    fn test_compute_wanted_version_semver() {
        let input = "ghcr.io/devcontainers/features/python:3.11.2";
        assert_eq!(compute_wanted_version(input).unwrap(), "3.11.2");
    }

    // wanted_major tests
    // -- resolve_wanted_version (#407 divergence 2) ---------------------------------

    fn tags(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A partial pin resolves to the newest published version satisfying it — NOT the
    /// pin's literal text, which is what deacon used to report.
    #[test]
    fn wanted_resolves_a_major_only_pin_to_the_newest_matching_version() {
        let published = tags(&["2.1.0", "1.7.1", "1.6.0", "1.3.2"]);
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/node:1", &published),
            Some("1.7.1".to_string())
        );
    }

    #[test]
    fn wanted_resolves_a_minor_pin_within_that_minor() {
        let published = tags(&["1.7.1", "1.3.8", "1.3.2"]);
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/git:1.3", &published),
            Some("1.3.8".to_string())
        );
    }

    /// An exact pin is already the answer and must not drift to a newer patch.
    #[test]
    fn wanted_leaves_an_exact_pin_alone() {
        let published = tags(&["1.3.8", "1.3.2"]);
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/git:1.3.2", &published),
            Some("1.3.2".to_string())
        );
    }

    /// `1` must not match `10.x`: the comparison is per component, not textual prefix.
    #[test]
    fn wanted_does_not_match_a_longer_major() {
        let published = tags(&["10.0.0", "1.2.0"]);
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/z:1", &published),
            Some("1.2.0".to_string())
        );
    }

    /// A pin nothing published satisfies — or any pin, when the registry could not
    /// list versions — has no `wanted`, as in the reference's `versions.find` (#994).
    /// deacon used to echo the declared text.
    #[test]
    fn wanted_is_absent_when_nothing_published_satisfies_the_pin() {
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/z:9", &tags(&["1.0.0"])),
            None
        );
        assert_eq!(resolve_wanted_version("ghcr.io/x/y/z:1", &[]), None);
        assert_eq!(resolve_wanted_version("ghcr.io/x/y/z:1.2.3", &[]), None);
    }

    /// A non-numeric tag other than `latest` is not a semver range, so no version
    /// satisfies it (#994).
    #[test]
    fn wanted_is_absent_for_a_non_numeric_tag() {
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/z:stable", &tags(&["2.0.0"])),
            None
        );
    }

    /// The suite's own fixture, `lockfile-outdated-command`: `azure-cli:0` with only
    /// `1.x` published reports neither `current` nor `wanted` (#994).
    #[test]
    fn a_major_pin_nothing_satisfies_reports_only_latest() {
        let published =
            strict_versions_descending(&tags(&["1", "1.3", "1.3.0", "1.2.1", "latest"]));
        assert_eq!(published, tags(&["1.3.0", "1.2.1"]));
        assert_eq!(
            resolve_report_versions(
                "ghcr.io/devcontainers/features/azure-cli:0",
                None,
                &published,
                None
            ),
            (None, None)
        );
    }

    #[test]
    fn versionable_ref_follows_get_ref() {
        // `getRef` lowercases first; the path must match its regex.
        assert!(versionable_ref("GHCR.IO/Devcontainers/Features/Git:1").is_some());
        assert!(versionable_ref("ghcr.io/codspace/doesnotexist:0.1.2").is_some());
        assert!(versionable_ref("/absolute/path").is_some());
        for skipped in [
            "terraform",
            "./mylocalfeature",
            "../x/y",
            "https://myfeatures.com/features.tgz",
            "ghcr.io/x/y@md5:abcd",
            "ghcr.io/x/y:-bad",
        ] {
            assert!(versionable_ref(skipped).is_none(), "{skipped}");
        }
        let r = versionable_ref("ghcr.io/x/y:1.0@sha256:abcd").unwrap();
        assert_eq!(r.tag.as_deref(), Some("1.0"));
        assert_eq!(r.digest.as_deref(), Some("sha256:abcd"));
    }

    #[test]
    fn tag_ranges_follow_node_semver() {
        assert!(tag_range_satisfied_by("1.0.5", "1.0"));
        assert!(tag_range_satisfied_by("1.9.0", "1"));
        assert!(tag_range_satisfied_by("1.9.0", "1.x"));
        assert!(tag_range_satisfied_by("1.9.0", "v1"));
        assert!(tag_range_satisfied_by("3.0.0", "*"));
        assert!(tag_range_satisfied_by("1.2.3", "1.2.3"));
        assert!(tag_range_satisfied_by("1.2.3-rc.1", "1.2.3-rc.1"));
        assert!(!tag_range_satisfied_by("1.2.3-rc.1", "1.2"));
        assert!(!tag_range_satisfied_by("1.2.4", "1.2.3"));
        assert!(!tag_range_satisfied_by("10.0.0", "1"));
        assert!(!tag_range_satisfied_by("1.0.0", "01"));
        assert!(!tag_range_satisfied_by("1.0.0", "latest"));
        assert!(!tag_range_satisfied_by("1.0.0", "1.2.3.4"));
    }

    /// `latest`, spelled out or implied by an untagged reference, is the newest published
    /// version, as the reference resolves it (#935). deacon reported `null` for an
    /// untagged reference and the literal `"latest"` for an explicit one.
    #[test]
    fn wanted_resolves_latest_and_an_untagged_reference_to_the_newest_version() {
        let published = tags(&["1.3.8", "1.3.2"]);
        for reference in ["ghcr.io/x/y/git", "ghcr.io/x/y/git:latest"] {
            assert_eq!(
                resolve_wanted_version(reference, &published),
                Some("1.3.8".to_string()),
                "{reference}"
            );
        }
        // Nothing published (or unreachable): nothing to want, as on the reference.
        assert_eq!(resolve_wanted_version("ghcr.io/x/y/git", &[]), None);
    }

    /// A registry with a port is not a tag: `localhost:5000/x/git` is untagged.
    #[test]
    fn wanted_treats_a_registry_port_as_untagged() {
        assert_eq!(
            resolve_wanted_version("localhost:5000/x/git", &tags(&["2.0.0"])),
            Some("2.0.0".to_string())
        );
    }

    fn some(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    /// #935, the three rows measured at oracle 0.93.0: an untagged reference reports the
    /// newest version as `wanted` whether or not anything is locked, and `current` is the
    /// locked version when there is one.
    #[test]
    fn report_versions_for_an_untagged_reference() {
        let git = "ghcr.io/devcontainers/features/git";
        let published = tags(&["1.3.8", "1.3.0"]);
        assert_eq!(
            resolve_report_versions(git, None, &published, None),
            (some("1.3.8"), some("1.3.8"))
        );
        assert_eq!(
            resolve_report_versions(git, Some(&locked(&[(git, "1.3.8")])), &published, None),
            (some("1.3.8"), some("1.3.8"))
        );
        assert_eq!(
            resolve_report_versions(git, Some(&locked(&[(git, "1.3.0")])), &published, None),
            (some("1.3.0"), some("1.3.8"))
        );
    }

    /// #936, the three rows measured at oracle 0.93.0: a digest reference's `wanted` is
    /// the locked version, else the pinned manifest's, and `current` is the same value.
    /// A locked version WINS over the manifest's, even when it disagrees with it.
    #[test]
    fn report_versions_for_a_digest_reference() {
        let pinned = "ghcr.io/devcontainers/features/git@sha256:63c9";
        let published = tags(&["1.3.8", "1.3.2"]);
        assert_eq!(
            resolve_report_versions(pinned, None, &published, Some("1.3.2")),
            (some("1.3.2"), some("1.3.2"))
        );
        assert_eq!(
            resolve_report_versions(
                pinned,
                Some(&locked(&[(pinned, "1.3.2")])),
                &published,
                None
            ),
            (some("1.3.2"), some("1.3.2"))
        );
        assert_eq!(
            resolve_report_versions(
                pinned,
                Some(&locked(&[(pinned, "1.3.1")])),
                &published,
                Some("1.3.2")
            ),
            (some("1.3.1"), some("1.3.1"))
        );
        // Neither a lock nor a manifest version: nothing is known.
        assert_eq!(
            resolve_report_versions(pinned, None, &published, None),
            (None, None)
        );
        // An entry under another spelling of the Feature is not this reference's.
        assert_eq!(
            resolve_report_versions(
                pinned,
                Some(&locked(&[("ghcr.io/devcontainers/features/git", "1.0.0")])),
                &published,
                Some("1.3.2")
            ),
            (some("1.3.2"), some("1.3.2"))
        );
    }

    /// A tagged reference's `wanted` ignores the lockfile; only `current` reads it.
    #[test]
    fn report_versions_for_a_tagged_reference_recompute_wanted() {
        let git = "ghcr.io/devcontainers/features/git:1";
        assert_eq!(
            resolve_report_versions(
                git,
                Some(&locked(&[(git, "1.3.0")])),
                &tags(&["1.3.8"]),
                Some("9.9.9")
            ),
            (some("1.3.0"), some("1.3.8"))
        );
    }

    /// The manifest is fetched for a digest reference only when nothing is locked under
    /// its declared key, the reference's own condition.
    #[test]
    fn the_pinned_manifest_is_needed_only_for_an_unlocked_digest_reference() {
        let pinned = "ghcr.io/x/y/git@sha256:abc";
        assert!(needs_pinned_manifest_version(pinned, None));
        assert!(needs_pinned_manifest_version(
            pinned,
            Some(&locked(&[("ghcr.io/x/y/git", "1.0.0")]))
        ));
        assert!(!needs_pinned_manifest_version(
            pinned,
            Some(&locked(&[(pinned, "1.0.0")]))
        ));
        assert!(!needs_pinned_manifest_version("ghcr.io/x/y/git", None));
        assert!(!needs_pinned_manifest_version("ghcr.io/x/y/git:1", None));
    }

    #[test]
    fn the_manifest_annotation_supplies_the_version() {
        let annotated = |metadata: &str| {
            serde_json::json!({
                "schemaVersion": 2,
                "annotations": {FEATURE_METADATA_ANNOTATION: metadata}
            })
        };
        assert_eq!(
            manifest_annotated_version(&annotated(r#"{"id":"git","version":"1.3.2"}"#)),
            ManifestVersion::Annotated(some("1.3.2"))
        );
        // Present but carrying no version (or not JSON): the annotation is still the
        // answer, and the layer is not consulted, as on the reference.
        assert_eq!(
            manifest_annotated_version(&annotated(r#"{"id":"git"}"#)),
            ManifestVersion::Annotated(None)
        );
        assert_eq!(
            manifest_annotated_version(&annotated("not json")),
            ManifestVersion::Annotated(None)
        );
        assert_eq!(
            manifest_annotated_version(&serde_json::json!({"annotations": {}})),
            ManifestVersion::NotAnnotated
        );
    }

    #[test]
    fn feature_ref_for_a_digest_reference_names_the_digest() {
        let r = feature_ref_for("ghcr.io/devcontainers/features/git@sha256:abc").unwrap();
        assert_eq!(r.registry, "ghcr.io");
        assert_eq!(r.namespace, "devcontainers/features");
        assert_eq!(r.name, "git");
        assert_eq!(r.tag(), "sha256:abc");
        let r = feature_ref_for("ghcr.io/devcontainers/features/git:1").unwrap();
        assert_eq!(r.version, None);
    }

    /// A digest reference carries no version to want.
    #[test]
    fn wanted_is_none_for_a_digest_reference() {
        assert_eq!(
            resolve_wanted_version("ghcr.io/x/y/z@sha256:abc", &tags(&["2.0.0"])),
            None
        );
    }

    /// Without a lockfile, `current` resolves the same way `wanted` does — reporting the
    /// pin's literal text said `"current": "1"`, which is not a version.
    #[test]
    fn current_without_a_lockfile_resolves_the_pin() {
        assert_eq!(
            derive_current_version("ghcr.io/x/y/node:1", None, &tags(&["1.7.1", "1.6.0"])),
            Some("1.7.1".to_string())
        );
    }

    #[test]
    fn test_wanted_major_valid() {
        assert_eq!(
            wanted_major(&Some("1.2.3".to_string())),
            Some("1".to_string())
        );
        assert_eq!(
            wanted_major(&Some("18.0.0".to_string())),
            Some("18".to_string())
        );
    }

    #[test]
    fn test_wanted_major_none() {
        assert_eq!(wanted_major(&None), None);
    }

    #[test]
    fn test_wanted_major_invalid() {
        assert_eq!(wanted_major(&Some("invalid".to_string())), None);
        assert_eq!(wanted_major(&Some("".to_string())), None);
    }

    // latest_major tests
    #[test]
    fn test_latest_major_valid() {
        assert_eq!(
            latest_major(&Some("20.1.0".to_string())),
            Some("20".to_string())
        );
        assert_eq!(
            latest_major(&Some("3.11.5".to_string())),
            Some("3".to_string())
        );
    }

    #[test]
    fn test_latest_major_none() {
        assert_eq!(latest_major(&None), None);
    }

    #[test]
    fn test_latest_major_invalid() {
        assert_eq!(latest_major(&Some("not-semver".to_string())), None);
    }

    // derive_current_version tests
    #[test]
    fn test_derive_current_version_no_lockfile() {
        let reference = "ghcr.io/devcontainers/features/node:18";
        // Nothing published is known: nothing to report (#994).
        assert_eq!(derive_current_version(reference, None, &[]), None);
        assert_eq!(
            derive_current_version(reference, None, &tags(&["20.0.0", "18.2.0"])),
            Some("18.2.0".to_string())
        );
    }

    #[test]
    fn test_derive_current_version_with_lockfile_entry() {
        let reference = "ghcr.io/devcontainers/features/node:20";
        let mut features = HashMap::new();
        features.insert(
            "ghcr.io/devcontainers/features/node:20".to_string(),
            lockfile::LockfileFeature {
                version: "18.5.0".to_string(),
                resolved: "ghcr.io/devcontainers/features/node@sha256:abc123".to_string(),
                integrity: "sha256:abc123".to_string(),
                depends_on: None,
            },
        );
        let lockfile = lockfile::Lockfile { features };

        // Should return lockfile version, not wanted version
        assert_eq!(
            derive_current_version(
                reference,
                Some(&lockfile::LockedVersions::from(&lockfile)),
                &[]
            ),
            Some("18.5.0".to_string())
        );
    }

    #[test]
    fn test_derive_current_version_lockfile_no_match() {
        let reference = "ghcr.io/devcontainers/features/python:3.11";
        let mut features = HashMap::new();
        features.insert(
            "ghcr.io/devcontainers/features/node".to_string(),
            lockfile::LockfileFeature {
                version: "18.0.0".to_string(),
                resolved: "ghcr.io/devcontainers/features/node@sha256:def456".to_string(),
                integrity: "sha256:def456".to_string(),
                depends_on: None,
            },
        );
        let lockfile = lockfile::Lockfile { features };

        // No match in lockfile, should fall back to wanted
        assert_eq!(
            derive_current_version(
                reference,
                Some(&lockfile::LockedVersions::from(&lockfile)),
                &tags(&["3.12.0", "3.11.4"])
            ),
            Some("3.11.4".to_string())
        );
    }

    fn locked(entries: &[(&str, &str)]) -> lockfile::LockedVersions {
        let features = entries
            .iter()
            .map(|(id, version)| {
                (
                    id.to_string(),
                    lockfile::LockfileFeature {
                        version: version.to_string(),
                        resolved: "ghcr.io/devcontainers/features/git@sha256:abc".to_string(),
                        integrity: "sha256:abc".to_string(),
                        depends_on: None,
                    },
                )
            })
            .collect();
        lockfile::LockedVersions::from(&lockfile::Lockfile { features })
    }

    /// #922: the entry is looked up by the reference exactly as declared, which is
    /// how both CLIs' `upgrade` key it. MEASURED at oracle 0.93.0 with `git:1`
    /// locked at 1.3.0: the reference reports `current` 1.3.0.
    #[test]
    fn current_comes_from_the_entry_under_the_declared_reference() {
        let tags = tags(&["1.3.8", "1.3.0"]);
        let lock = locked(&[("ghcr.io/devcontainers/features/git:1", "1.3.0")]);
        assert_eq!(
            derive_current_version("ghcr.io/devcontainers/features/git:1", Some(&lock), &tags),
            Some("1.3.0".to_string())
        );
    }

    /// The reference reads `features[declared]` and nothing else: an entry under the
    /// untagged id (what deacon used to look up) is not the entry of a tagged
    /// declaration, and one under another tag belongs to that other declaration.
    #[test]
    fn current_ignores_entries_under_other_spellings_of_the_feature() {
        let tags = tags(&["1.3.8", "1.2.1"]);
        let lock = locked(&[
            ("ghcr.io/devcontainers/features/git", "1.1.0"),
            ("ghcr.io/devcontainers/features/git:1.2", "1.2.0"),
        ]);
        assert_eq!(
            derive_current_version("ghcr.io/devcontainers/features/git:1", Some(&lock), &tags),
            Some("1.3.8".to_string())
        );
        assert_eq!(
            derive_current_version("ghcr.io/devcontainers/features/git:1.2", Some(&lock), &tags),
            Some("1.2.0".to_string())
        );
        // An untagged declaration IS keyed by the untagged id, and so is a digest one
        // by its digest reference.
        assert_eq!(
            derive_current_version("ghcr.io/devcontainers/features/git", Some(&lock), &tags),
            Some("1.1.0".to_string())
        );
        let digest = "ghcr.io/devcontainers/features/git@sha256:aa0f";
        let lock = locked(&[(digest, "1.3.0")]);
        assert_eq!(
            derive_current_version(digest, Some(&lock), &tags),
            Some("1.3.0".to_string())
        );
    }

    #[test]
    fn test_derive_current_version_digest_no_lockfile() {
        let reference = "ghcr.io/devcontainers/features/node@sha256:abcdef";
        // Digest with no lockfile should return None (can't derive version)
        assert_eq!(derive_current_version(reference, None, &[]), None);
    }

    // FeatureVersionInfo serialization tests
    #[test]
    fn test_feature_version_info_serialization() {
        let info = FeatureVersionInfo {
            id: "ghcr.io/devcontainers/features/node".to_string(),
            current: Some("18.0.0".to_string()),
            wanted: Some("18".to_string()),
            latest: Some("20.1.0".to_string()),
            wanted_major: Some("18".to_string()),
            latest_major: Some("20".to_string()),
        };

        let json = serde_json::to_string(&info).unwrap();
        let deserialized: FeatureVersionInfo = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, info.id);
        assert_eq!(deserialized.current, info.current);
        assert_eq!(deserialized.wanted, info.wanted);
        assert_eq!(deserialized.latest, info.latest);
    }

    #[test]
    fn test_feature_version_info_with_nulls() {
        let info = FeatureVersionInfo {
            id: "ghcr.io/devcontainers/features/node".to_string(),
            current: None,
            wanted: None,
            latest: None,
            wanted_major: None,
            latest_major: None,
        };

        let json = serde_json::to_string(&info).unwrap();
        let deserialized: FeatureVersionInfo = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, info.id);
        assert_eq!(deserialized.current, None);
        assert_eq!(deserialized.wanted, None);
        assert_eq!(deserialized.latest, None);
    }
}

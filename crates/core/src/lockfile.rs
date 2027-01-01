//! Lockfile data structures and I/O operations
//!
//! This module provides complete lockfile support for DevContainer configurations,
//! following the DevContainer specification. It implements data structures for
//! representing feature lock entries and provides functions for reading, writing,
//! and merging lockfiles.
//!
//! ## Overview
//!
//! Lockfiles track resolved feature versions and their integrity information,
//! enabling reproducible container builds and version management.
//!
//! ## Data Structures
//!
//! - [`Lockfile`] - Top-level lockfile structure containing feature entries
//! - [`LockfileFeature`] - Individual feature lock entry with version and integrity info
//!
//! ## Path Derivation
//!
//! Lockfile names follow a convention based on the config file basename:
//! - Config starting with `.` → `.devcontainer-lock.json`
//! - Otherwise → `devcontainer-lock.json`
//! - Location: Same directory as config file
//!
//! ## Operations
//!
//! - [`get_lockfile_path`] - Derive lockfile path from config path
//! - [`read_lockfile`] - Read and parse lockfile (returns None if not found)
//! - [`write_lockfile`] - Write lockfile with atomic operation
//! - [`merge_lockfile_features`] - Merge two lockfiles with conflict resolution
//!
//! ## Examples
//!
//! ```rust
//! use deacon_core::lockfile::{Lockfile, LockfileFeature, get_lockfile_path};
//! use std::path::Path;
//! use std::collections::HashMap;
//!
//! // Determine lockfile path
//! let config_path = Path::new(".devcontainer/devcontainer.json");
//! let lockfile_path = get_lockfile_path(config_path);
//! assert_eq!(lockfile_path, Path::new(".devcontainer/devcontainer-lock.json"));
//!
//! // Create a new lockfile
//! let mut lockfile = Lockfile {
//!     features: HashMap::new(),
//! };
//!
//! lockfile.features.insert(
//!     "ghcr.io/devcontainers/features/node".to_string(),
//!     LockfileFeature {
//!         version: "1.2.3".to_string(),
//!         resolved: "ghcr.io/devcontainers/features/node@sha256:abc123".to_string(),
//!         integrity: "sha256:abc123".to_string(),
//!         depends_on: None,
//!     },
//! );
//! ```

use crate::errors::LockfileError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::fs;

/// Convenience `Result` alias for lockfile operations
pub type Result<T, E = LockfileError> = std::result::Result<T, E>;

/// Lockfile structure per DevContainer specification
///
/// Contains a map of feature identifiers to their lock entries.
/// The map keys are typically OCI references or feature identifiers.
///
/// # Examples
///
/// ```rust
/// use deacon_core::lockfile::{Lockfile, LockfileFeature};
/// use std::collections::HashMap;
///
/// let mut lockfile = Lockfile {
///     features: HashMap::new(),
/// };
///
/// lockfile.features.insert(
///     "ghcr.io/devcontainers/features/docker".to_string(),
///     LockfileFeature {
///         version: "2.0.0".to_string(),
///         resolved: "ghcr.io/devcontainers/features/docker@sha256:def456".to_string(),
///         integrity: "sha256:def456".to_string(),
///         depends_on: Some(vec!["ghcr.io/devcontainers/features/common".to_string()]),
///     },
/// );
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Lockfile {
    /// Map of feature identifiers to their lock entries
    pub features: HashMap<String, LockfileFeature>,
}

/// Individual feature lock entry
///
/// Contains version information and integrity data for a single feature.
///
/// # Examples
///
/// ```rust
/// use deacon_core::lockfile::LockfileFeature;
///
/// let feature = LockfileFeature {
///     version: "1.0.0".to_string(),
///     resolved: "ghcr.io/devcontainers/features/node@sha256:abc123".to_string(),
///     integrity: "sha256:abc123".to_string(),
///     depends_on: None,
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LockfileFeature {
    /// Semantic version (e.g., "2.11.1")
    pub version: String,

    /// Full OCI reference with digest (e.g., "ghcr.io/owner/feature@sha256:...")
    pub resolved: String,

    /// SHA256 digest for integrity checking (e.g., "sha256:...")
    pub integrity: String,

    /// Optional feature dependencies. Spec emits this field as `dependsOn`
    /// (camelCase) — see upstream `generateLockfile` in
    /// `devcontainers/cli` `src/spec-configuration/lockfile.ts`.
    #[serde(rename = "dependsOn", skip_serializing_if = "Option::is_none", default)]
    pub depends_on: Option<Vec<String>>,
}

impl LockfileFeature {
    /// Construct a lockfile entry in the upstream canonical form.
    ///
    /// Mirrors `generateLockfile` in `devcontainers/cli`
    /// `src/spec-configuration/lockfile.ts`:
    ///   resolved  = `{registry}/{repository}@{digest}`
    ///   integrity = `{digest}`
    /// The `digest` argument MUST be in `sha256:<64-hex>` form (the manifest
    /// digest returned by the OCI fetcher).
    ///
    /// `depends_on` should be an alphabetically-sorted vec of feature IDs, or
    /// `None` for features with no dependencies.
    pub fn from_resolved(
        registry: &str,
        repository: &str,
        digest: &str,
        version: String,
        depends_on: Option<Vec<String>>,
    ) -> Self {
        Self {
            version,
            resolved: format!("{}/{}@{}", registry, repository, digest),
            integrity: digest.to_string(),
            depends_on,
        }
    }
}

/// The content pins an on-disk lockfile imposes on Feature resolution, keyed by
/// the Feature id **exactly as written** in `devcontainer.json` (which is the
/// key `generateLockfile` writes and the key the reference looks up).
///
/// This is deliberately NOT a [`Lockfile`]. A lockfile is READ for two
/// different purposes and the two want different strictness:
///
/// - `--frozen-lockfile` compares the file to what resolution produced, so it
///   wants the fully-modeled, fully-validated [`read_lockfile`].
/// - Resolution PINS from it (#571), and there the reference does nothing but
///   `JSON.parse` and index `lockfile.features[id].integrity`. Applying
///   deacon's structural validation here would fail builds the reference
///   completes — a `version` that is not semver, a dangling `dependsOn`, which
///   [`read_lockfile`] rejects. That is a surprise failure for a migrating
///   user, on a path where deacon has no reason to be the stricter of the two.
///
/// So: parse strictly (a file that is not JSON is an error on both CLIs),
/// model loosely, and validate exactly the one field that is about to be used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockfilePins {
    pins: HashMap<String, String>,
}

impl LockfilePins {
    /// The `sha256:` digest recorded for `user_feature_id`, if the lockfile
    /// pinned one.
    pub fn pin_for(&self, user_feature_id: &str) -> Option<&str> {
        self.pins.get(user_feature_id).map(String::as_str)
    }

    /// Are there no pins at all? True for a missing, empty, or Feature-less
    /// lockfile.
    pub fn is_empty(&self) -> bool {
        self.pins.is_empty()
    }

    /// How many Features are pinned.
    pub fn len(&self) -> usize {
        self.pins.len()
    }
}

/// Read the `integrity` pins from the lockfile at `path`.
///
/// Mirrors the reference's `readLockfile` (`fI` in the 0.87.0 bundle) and the
/// single use it makes of the result:
///
/// ```js
/// async function fI(A) {
///   try { let e = await XA(yQ(A));
///     return e.toString().trim() === "" ? { initLockfile: true } : { lockfile: JSON.parse(e.toString()) };
///   } catch (e) { if (e?.code === "ENOENT") return {}; throw e }
/// }
/// // …later, per Feature:
/// let r = await kb(A, e, t?.features[e]?.integrity);
/// ```
///
/// - A missing lockfile is not an error — there is simply nothing to pin.
/// - An EMPTY file is not an error either (the reference's `initLockfile`
///   branch): it pins nothing.
/// - Anything else MUST parse as JSON; a corrupt lockfile is an error on both
///   CLIs (measured at oracle 0.87.0: `build` on a workspace whose
///   `.devcontainer-lock.json` is not JSON exits 1 and builds nothing).
/// - A recorded `integrity` that is not a `sha256:<64-hex>` digest is rejected
///   rather than ignored. It goes into a registry URL path, so passing
///   arbitrary workspace-authored text through would let a lockfile steer the
///   request somewhere else; and ignoring it would make corrupting the field
///   into free text a way to *disable* the very check it exists to perform. The
///   reference reaches the same exit code by a slower route — it requests the
///   garbage as a manifest reference and fails to resolve it.
/// - Everything else the reference tolerates is tolerated here too, and reported
///   in [`LenientLockfilePins::invalid`] rather than failing the read (#1029):
///   the pins never depend on it, and whether it fails the run is strict mode's
///   call, made by the caller.
pub async fn read_lockfile_pins(path: &Path) -> Result<LenientLockfilePins> {
    let contents = match fs::read_to_string(path).await {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LenientLockfilePins::default());
        }
        Err(source) => {
            return Err(LockfileError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    if contents.trim().is_empty() {
        return Ok(LenientLockfilePins::default());
    }

    let document: serde_json::Value =
        serde_json::from_str(&contents).map_err(|source| LockfileError::Json {
            path: path.to_path_buf(),
            source,
        })?;

    let mut pins = HashMap::new();
    let features = match &document {
        serde_json::Value::Object(map) => match map.get("features") {
            None | Some(serde_json::Value::Null) => Err("has no `features` member"),
            Some(serde_json::Value::Object(features)) => Ok(features),
            Some(_) => Err("has a `features` member that is not an object"),
        },
        _ => Err("is not a JSON object"),
    };
    let features = match features {
        Ok(features) => features,
        Err(problem) => {
            return Ok(LenientLockfilePins {
                pins: LockfilePins { pins },
                invalid: Some(LockfileError::Validation {
                    message: format!("the document {problem}, so it pins nothing"),
                }),
            });
        }
    };

    // The first entry that records no `integrity` as a string: it installs
    // unpinned, which is the one thing a lockfile exists to prevent
    // (`devcontainer-lockfile.md:16`), so it is named in preference to whatever
    // else the schema check would say.
    let mut unpinned: Option<String> = None;
    for (feature_id, entry) in features {
        let Some(integrity) = entry.get("integrity").and_then(|i| i.as_str()) else {
            if unpinned.is_none() {
                unpinned = Some(feature_id.clone());
            }
            continue;
        };
        validate_sha256_digest(integrity).map_err(|msg| LockfileError::Validation {
            message: format!(
                "Invalid integrity field for feature '{}' in '{}': {}",
                feature_id,
                path.display(),
                msg
            ),
        })?;
        pins.insert(feature_id.clone(), integrity.to_string());
    }

    let invalid = match unpinned {
        Some(feature_id) => Some(LockfileError::Validation {
            message: format!(
                "entry '{feature_id}' has no `integrity`, so that Feature installs unpinned"
            ),
        }),
        None => schema_problem(document, path),
    };

    Ok(LenientLockfilePins {
        pins: LockfilePins { pins },
        invalid,
    })
}

/// A lockfile read for its `integrity` pins, the way the reference reads one to
/// install from (#1029): the pins, plus what the spec-shaped reading of the same
/// document objects to.
///
/// The reference pins from whatever string `integrity` each entry records and
/// never checks the rest, so `pins` are exactly what it would use. `invalid` is
/// what [`read_lockfile`] would have rejected the document for — the same check
/// [`LenientLockfile::invalid`] carries for `outdated` — plus the two shapes the
/// reference's lookup tolerates as "no pins": a document that is not an object or
/// has no object `features`, and an entry with no `integrity`, which installs
/// unpinned. Whether it fails the run is the caller's decision (strict mode).
#[derive(Debug, Default)]
pub struct LenientLockfilePins {
    /// The pins the reference would apply.
    pub pins: LockfilePins,
    /// Why the document is not a spec-shaped lockfile, if it is not.
    pub invalid: Option<LockfileError>,
}

/// Why `document` fails [`read_lockfile`]'s schema check, if it does: the
/// strict reading kept as a value rather than returned as an error.
fn schema_problem(document: serde_json::Value, path: &Path) -> Option<LockfileError> {
    match serde_json::from_value::<Lockfile>(document) {
        Ok(lockfile) => validate_lockfile(&lockfile).err(),
        Err(source) => Some(LockfileError::Json {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Get lockfile path adjacent to config file
///
/// Implements the lockfile naming convention:
/// - If config basename starts with `.` → `.devcontainer-lock.json`
/// - Otherwise → `devcontainer-lock.json`
/// - Location: Same directory as config file
///
/// # Arguments
///
/// * `config_path` - Path to the DevContainer configuration file
///
/// # Returns
///
/// Path to the lockfile in the same directory as the config file
///
/// # Examples
///
/// ```rust
/// use deacon_core::lockfile::get_lockfile_path;
/// use std::path::Path;
///
/// // Config with dot prefix
/// let config = Path::new(".devcontainer/devcontainer.json");
/// let lockfile = get_lockfile_path(config);
/// assert_eq!(lockfile, Path::new(".devcontainer/devcontainer-lock.json"));
///
/// // Hidden config file
/// let config = Path::new(".devcontainer/.devcontainer.json");
/// let lockfile = get_lockfile_path(config);
/// assert_eq!(lockfile, Path::new(".devcontainer/.devcontainer-lock.json"));
/// ```
pub fn get_lockfile_path(config_path: &Path) -> PathBuf {
    let config_dir = config_path.parent().unwrap_or(Path::new("."));
    let config_basename = config_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("devcontainer.json");

    let lockfile_name = if config_basename.starts_with('.') {
        ".devcontainer-lock.json"
    } else {
        "devcontainer-lock.json"
    };

    config_dir.join(lockfile_name)
}

/// Read lockfile from disk
///
/// Reads and parses a lockfile from the specified path. Returns `None` if the
/// file doesn't exist (not an error condition). Invalid JSON or I/O errors
/// are returned as errors.
///
/// # Arguments
///
/// * `path` - Path to the lockfile
///
/// # Returns
///
/// - `Ok(Some(Lockfile))` if file exists and is valid
/// - `Ok(None)` if file doesn't exist
/// - `Err(...)` for I/O errors or invalid JSON
///
/// # Examples
///
/// ```rust,no_run
/// use deacon_core::lockfile::read_lockfile;
/// use std::path::Path;
///
/// # async fn run() {
/// // Non-existent file returns None (not an error)
/// let result = read_lockfile(Path::new("/tmp/nonexistent-lockfile.json")).await.unwrap();
/// assert!(result.is_none());
/// # }
/// ```
pub async fn read_lockfile(path: &Path) -> Result<Option<Lockfile>> {
    // Read file contents; map NotFound to Ok(None) so a missing lockfile is not an error.
    let contents = match fs::read_to_string(path).await {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(LockfileError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    // Parse JSON
    let lockfile: Lockfile =
        serde_json::from_str(&contents).map_err(|source| LockfileError::Json {
            path: path.to_path_buf(),
            source,
        })?;

    // Validate lockfile
    validate_lockfile(&lockfile)?;

    Ok(Some(lockfile))
}

/// The `version` each Feature entry of a lockfile records, keyed as the file keys it.
///
/// This is the one field `outdated` reads from a lockfile, and the only one the
/// reference reads there either (`lx` in its compiled `devContainersSpecCLI.js`,
/// 0.93.0: `current: lockfile?.features[id]?.version || wanted`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockedVersions {
    versions: HashMap<String, String>,
}

impl LockedVersions {
    /// The version recorded for `feature_id`, if the lockfile has an entry for it
    /// that records one as a string.
    pub fn get(&self, feature_id: &str) -> Option<&str> {
        self.versions.get(feature_id).map(String::as_str)
    }
}

impl From<&Lockfile> for LockedVersions {
    fn from(lockfile: &Lockfile) -> Self {
        LockedVersions {
            versions: lockfile
                .features
                .iter()
                .map(|(id, entry)| (id.clone(), entry.version.clone()))
                .collect(),
        }
    }
}

/// A lockfile read the way the reference reads one for `outdated`: for the
/// versions it records, without requiring the rest of each entry to be valid.
#[derive(Debug)]
pub struct LenientLockfile {
    /// The `version` of every entry that records one as a string.
    pub versions: LockedVersions,
    /// Why the document fails [`read_lockfile`]'s schema check, if it does. The
    /// reference never makes that check, so a caller decides what this costs.
    pub invalid: Option<LockfileError>,
}

/// Read the Feature versions a lockfile records, tolerating what the reference
/// tolerates.
///
/// MEASURED against the reference 0.93.0, which reads the file with `JSON.parse`
/// and then looks up `lockfile.features[id].version`:
///
/// - absent, or empty / whitespace-only → `Ok(None)`. The reference reads an empty
///   lockfile as "initialize one" (`{ initLockfile: true }`), not as a mistake.
/// - unreadable (a directory, a permission error) → `Err`, as the reference exits 1.
/// - not JSON → `Err`, as the reference exits 1.
/// - JSON with no `features` (a missing or `null` member, or a top-level value
///   that is not an object) → `Err`, as the reference exits 1 on the lookup. A
///   top-level `null` is the exception: the reference's lookup tolerates it, and
///   so does this, as an empty and invalid document.
/// - anything else is read, entry by entry, for a string `version`, and
///   [`LenientLockfile::invalid`] carries whatever [`read_lockfile`] would have
///   rejected it for (a `resolved` that is not a digest reference, a missing
///   `integrity`, …). The reference reports from such a file with exit 0.
pub async fn read_lockfile_versions(path: &Path) -> Result<Option<LenientLockfile>> {
    let contents = match fs::read_to_string(path).await {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(LockfileError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if contents.trim().is_empty() {
        return Ok(None);
    }

    let document: serde_json::Value =
        serde_json::from_str(&contents).map_err(|source| LockfileError::Json {
            path: path.to_path_buf(),
            source,
        })?;

    let entries = match &document {
        serde_json::Value::Null => None,
        serde_json::Value::Object(map) => match map.get("features") {
            None | Some(serde_json::Value::Null) => {
                return Err(LockfileError::Validation {
                    message: format!("'{}' has no `features` member", path.display()),
                });
            }
            Some(features) => features.as_object(),
        },
        _ => {
            return Err(LockfileError::Validation {
                message: format!("'{}' is not a JSON object", path.display()),
            });
        }
    };

    let versions = LockedVersions {
        versions: entries
            .into_iter()
            .flatten()
            .filter_map(|(id, entry)| {
                let version = entry.get("version")?.as_str()?;
                Some((id.clone(), version.to_string()))
            })
            .collect(),
    };

    // The strict reading of the same document, kept as a value rather than
    // returned as an error: whether it fails the run is the caller's decision.
    let invalid = schema_problem(document, path);

    Ok(Some(LenientLockfile { versions, invalid }))
}

/// Write lockfile to disk
///
/// Writes a lockfile to the specified path with atomic operation (write to temp,
/// then rename). Creates parent directories if needed. Formats JSON with 2-space
/// indentation for readability.
///
/// # Arguments
///
/// * `path` - Path to write the lockfile
/// * `lockfile` - Lockfile data to write
/// * `force_init` - If true, always write; if false, may skip in certain conditions
///
/// # Returns
///
/// Result indicating success or failure
///
/// # Examples
///
/// ```rust,no_run
/// use deacon_core::lockfile::{Lockfile, write_lockfile};
/// use std::collections::HashMap;
/// use std::path::Path;
///
/// # async fn run() {
/// let lockfile = Lockfile {
///     features: HashMap::new(),
/// };
///
/// write_lockfile(Path::new("/tmp/test-lock.json"), &lockfile, false).await.unwrap();
/// # }
/// ```
pub async fn write_lockfile(path: &Path, lockfile: &Lockfile, force_init: bool) -> Result<()> {
    // Check if file exists and force_init is false. Use async metadata to avoid blocking.
    if !force_init && fs::metadata(path).await.is_ok() {
        return Err(LockfileError::AlreadyExists {
            path: path.to_path_buf(),
        });
    }

    // Validate lockfile before writing
    validate_lockfile(lockfile)?;

    // Ensure parent directory exists
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .await
            .map_err(|source| LockfileError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
    }

    // Serialize to the one canonical form shared by every writer (see
    // `canonical_lockfile_json`).
    let json = canonical_lockfile_json(lockfile).map_err(|source| LockfileError::Json {
        path: path.to_path_buf(),
        source,
    })?;

    // Atomic write: write to temp file in same directory, then rename
    // Using same directory ensures same filesystem for atomic rename on all platforms
    let temp_path = if let Some(parent) = path.parent() {
        parent.join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("lockfile")
        ))
    } else {
        PathBuf::from(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("lockfile")
        ))
    };

    fs::write(&temp_path, json.as_bytes())
        .await
        .map_err(|source| LockfileError::Io {
            path: temp_path.clone(),
            source,
        })?;

    // On Windows, remove destination file if it exists before rename
    #[cfg(windows)]
    if fs::metadata(path).await.is_ok() {
        fs::remove_file(path)
            .await
            .map_err(|source| LockfileError::Io {
                path: path.to_path_buf(),
                source,
            })?;
    }

    fs::rename(&temp_path, path)
        .await
        .map_err(|source| LockfileError::Io {
            path: path.to_path_buf(),
            source,
        })?;

    Ok(())
}

/// Merge two lockfiles
///
/// Combines feature entries from two lockfiles. When a feature exists in both
/// lockfiles, the entry from `new` takes precedence. Features only in `existing`
/// are preserved.
///
/// # Arguments
///
/// * `existing` - Current lockfile
/// * `new` - New lockfile with updates
///
/// # Returns
///
/// Merged lockfile combining both inputs
///
/// # Examples
///
/// ```rust
/// use deacon_core::lockfile::{Lockfile, LockfileFeature, merge_lockfile_features};
/// use std::collections::HashMap;
///
/// let mut existing = Lockfile { features: HashMap::new() };
/// existing.features.insert(
///     "feature-a".to_string(),
///     LockfileFeature {
///         version: "1.0.0".to_string(),
///         resolved: "registry/feature-a@sha256:old".to_string(),
///         integrity: "sha256:old".to_string(),
///         depends_on: None,
///     },
/// );
///
/// let mut new = Lockfile { features: HashMap::new() };
/// new.features.insert(
///     "feature-a".to_string(),
///     LockfileFeature {
///         version: "2.0.0".to_string(),
///         resolved: "registry/feature-a@sha256:new".to_string(),
///         integrity: "sha256:new".to_string(),
///         depends_on: None,
///     },
/// );
///
/// let merged = merge_lockfile_features(&existing, &new);
/// assert_eq!(merged.features.get("feature-a").unwrap().version, "2.0.0");
/// ```
pub fn merge_lockfile_features(existing: &Lockfile, new: &Lockfile) -> Lockfile {
    let mut merged_features = existing.features.clone();

    // Overlay new features (new wins on conflicts)
    for (feature_id, feature_entry) in &new.features {
        merged_features.insert(feature_id.clone(), feature_entry.clone());
    }

    Lockfile {
        features: merged_features,
    }
}

/// Validate lockfile structure and contents
///
/// Checks that all fields contain valid data:
/// - Version fields are valid semver
/// - Resolved fields are valid OCI references
/// - Integrity fields are valid SHA256 digests
/// - Dependency references exist in the lockfile
/// - No circular dependencies
fn validate_lockfile(lockfile: &Lockfile) -> Result<()> {
    for (feature_id, feature) in &lockfile.features {
        // Validate version is valid semver
        validate_semver(&feature.version).map_err(|msg| LockfileError::Validation {
            message: format!(
                "Invalid version field for feature '{}': {}",
                feature_id, msg
            ),
        })?;

        // Validate resolved: the tarball URL for a direct tarball Feature, which
        // `generateLockfile` records as `source.tarballUri` (#992), else an OCI
        // reference with a digest.
        if crate::feature_ref::is_direct_tarball_feature_id(feature_id) {
            if !crate::feature_ref::is_direct_tarball_feature_id(&feature.resolved) {
                return Err(LockfileError::Validation {
                    message: format!(
                        "Invalid resolved field for feature '{}': a direct tarball Feature must resolve to its https:// URL, got '{}'",
                        feature_id, feature.resolved
                    ),
                });
            }
        } else {
            validate_oci_reference(&feature.resolved).map_err(|msg| LockfileError::Validation {
                message: format!(
                    "Invalid resolved field for feature '{}': {}",
                    feature_id, msg
                ),
            })?;
        }

        // Validate integrity is a valid SHA256 digest
        validate_sha256_digest(&feature.integrity).map_err(|msg| LockfileError::Validation {
            message: format!(
                "Invalid integrity field for feature '{}': {}",
                feature_id, msg
            ),
        })?;

        // Validate dependencies exist in lockfile
        if let Some(deps) = &feature.depends_on {
            for dep in deps {
                if !lockfile.features.contains_key(dep) {
                    return Err(LockfileError::Validation {
                        message: format!(
                            "Feature '{}' has dependency '{}' in depends_on field which is not present in the lockfile",
                            feature_id, dep
                        ),
                    });
                }
            }
        }
    }

    // Check for circular dependencies
    detect_dependency_cycles(lockfile)?;

    Ok(())
}

/// Detect circular dependencies in the lockfile
fn detect_dependency_cycles(lockfile: &Lockfile) -> Result<()> {
    use std::collections::HashSet;

    fn visit(
        feature_id: &str,
        lockfile: &Lockfile,
        visited: &mut HashSet<String>,
        rec_stack: &mut HashSet<String>,
        path: &mut Vec<String>,
    ) -> Result<()> {
        visited.insert(feature_id.to_string());
        rec_stack.insert(feature_id.to_string());
        path.push(feature_id.to_string());

        if let Some(feature) = lockfile.features.get(feature_id) {
            if let Some(deps) = &feature.depends_on {
                for dep in deps {
                    if !visited.contains(dep) {
                        visit(dep, lockfile, visited, rec_stack, path)?;
                    } else if rec_stack.contains(dep) {
                        // Found a cycle
                        path.push(dep.to_string());
                        let cycle_path = path.join(" -> ");
                        return Err(LockfileError::DependencyCycle { cycle_path });
                    }
                }
            }
        }

        path.pop();
        rec_stack.remove(feature_id);
        Ok(())
    }

    let mut visited = HashSet::new();
    let mut rec_stack = HashSet::new();
    let mut path = Vec::new();

    for feature_id in lockfile.features.keys() {
        if !visited.contains(feature_id) {
            visit(
                feature_id,
                lockfile,
                &mut visited,
                &mut rec_stack,
                &mut path,
            )?;
        }
    }

    Ok(())
}

/// The lockfile's canonical JSON *document*, before serialisation.
///
/// This is the single definition of lockfile shape in the codebase. Every
/// writer (`write_lockfile`, `up`'s `--frozen-lockfile` comparison, `upgrade
/// --dry-run`) goes through it, so a lockfile's bytes never depend on which
/// subcommand produced it.
///
/// Two ordering decisions, both transcribed from the reference CLI's
/// `generateLockfile` / `writeLockfile` (`src/spec-configuration/lockfile.ts`,
/// minified as `wQ`/`mQ` in `dist/spec-node/devContainersSpecCLI.js` at
/// `@devcontainers/cli@0.87.0`):
///
/// 1. **Entry keys are `version, resolved, integrity, dependsOn`** — the order
///    the reference builds its entry object literal in, and the order every
///    example in `parity/spec/c95ffeed/devcontainer-lockfile.md` uses. This is
///    simply `LockfileFeature`'s declaration order, preserved because
///    `serde_json` is built with `preserve_order`. Do NOT re-sort it: writing
///    the keys alphabetically is what made deacon reject every lockfile the
///    reference CLI writes (#557).
/// 2. **Feature ids are sorted.** The reference sorts them
///    (`.sort((a, b) => a.id.localeCompare(b.id))`) before inserting into the
///    `features` map. We sort by Unicode code point, which agrees with
///    `localeCompare` for every legal lowercase OCI feature reference we have
///    measured (`ghcr.io/…/name[:tag]` over `[a-z0-9./-]`). The two collations
///    can differ for ids containing `_`, or where one id's name is a digit-
///    extension of another's at the `:` boundary; matching ICU exactly would
///    pin us to one ICU version *and* one host locale, which is strictly worse
///    than a stable code-point order.
fn canonical_lockfile_value(
    lockfile: &Lockfile,
) -> std::result::Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(lockfile)?;

    // `Lockfile::features` is a `HashMap`, so `to_value` hands back an
    // arbitrary key order. Sort it; leave every nested object (the entries)
    // exactly as the struct declared them.
    if let Some(features) = value.get_mut("features").and_then(|v| v.as_object_mut()) {
        let mut ids: Vec<String> = features.keys().cloned().collect();
        ids.sort();
        let mut sorted = serde_json::Map::with_capacity(ids.len());
        for id in ids {
            if let Some(entry) = features.remove(&id) {
                sorted.insert(id, entry);
            }
        }
        *features = sorted;
    }

    Ok(value)
}

/// The exact bytes `write_lockfile` puts on disk, as a `String`.
///
/// 2-space pretty-print plus a trailing newline, matching the reference CLI's
/// `JSON.stringify(lockfile, null, 2) + '\n'`. See
/// [`canonical_lockfile_value`] for the ordering rules.
pub fn canonical_lockfile_json(
    lockfile: &Lockfile,
) -> std::result::Result<String, serde_json::Error> {
    let value = canonical_lockfile_value(lockfile)?;
    let mut json = serde_json::to_string_pretty(&value)?;
    json.push('\n');
    Ok(json)
}

/// Compare an on-disk lockfile's raw text against the freshly-resolved
/// lockfile **as documents**, not as bytes.
///
/// This is what `--frozen-lockfile` needs to ask: *would resolution change
/// what this file says?* Key order, indentation and a trailing newline are
/// serialisation choices, not content, so a lockfile written by the reference
/// CLI — or by an editor that reformatted it — still matches. The reference
/// normalises the same way before comparing (`JSON.stringify(JSON.parse(raw),
/// null, 2) + '\n'`), and carries a dedicated test for it, `frozen lockfile
/// matches despite formatting differences`.
///
/// Text that is not valid JSON never matches, mirroring the reference's
/// `try { … } catch {}` leaving its normalised form undefined.
pub fn lockfile_text_matches(on_disk: &str, lockfile: &Lockfile) -> bool {
    let Ok(actual) = serde_json::from_str::<serde_json::Value>(on_disk) else {
        return false;
    };
    match canonical_lockfile_value(lockfile) {
        Ok(expected) => actual == expected,
        Err(_) => false,
    }
}

/// Validate semantic version format
fn validate_semver(version: &str) -> std::result::Result<(), String> {
    // Use semver crate for proper validation
    use semver::Version;

    Version::parse(version).map_err(|e| {
        format!(
            "Invalid semantic version '{}': must be in format X.Y.Z (e.g., '1.2.3'): {}",
            version, e
        )
    })?;

    Ok(())
}

/// Validate OCI reference format
///
/// Basic validation that the reference contains required components
fn validate_oci_reference(reference: &str) -> std::result::Result<(), String> {
    // Must contain @ for digest-based reference
    if !reference.contains('@') {
        return Err(format!(
            "OCI reference '{}' must contain '@' separator with digest (expected format: 'registry/path@sha256:...')",
            reference
        ));
    }

    // Must contain sha256: in the digest part
    if !reference.contains("sha256:") {
        return Err(format!(
            "OCI reference '{}' must contain 'sha256:' digest (expected format: 'registry/path@sha256:...')",
            reference
        ));
    }

    Ok(())
}

/// Validate SHA256 digest format
fn validate_sha256_digest(digest: &str) -> std::result::Result<(), String> {
    // Must start with sha256:
    if !digest.starts_with("sha256:") {
        return Err(format!(
            "Digest '{}' must start with 'sha256:' (expected format: 'sha256:<64-hex-chars>')",
            digest
        ));
    }

    // `starts_with("sha256:")` guarantees the prefix is present.
    let hash = digest.strip_prefix("sha256:").unwrap_or_default();

    // Hash should be 64 hex characters
    if hash.len() != 64 {
        return Err(format!(
            "SHA256 hash in '{}' must be exactly 64 characters, got {} (expected format: 'sha256:<64-hex-chars>')",
            digest,
            hash.len()
        ));
    }

    // All characters should be valid hex
    if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "SHA256 hash in '{}' must contain only hexadecimal characters (0-9, a-f, A-F)",
            digest
        ));
    }

    Ok(())
}

/// Result of validating a lockfile against configuration.
///
/// Describes whether the lockfile matches the configuration's declared features,
/// or details of any mismatch.
#[derive(Debug, Clone, PartialEq)]
pub enum LockfileValidationResult {
    /// Lockfile matches configuration - all declared features are locked
    /// and no extra features exist in the lockfile.
    Matched,

    /// Lockfile is missing entirely when validation was requested.
    Missing {
        /// Expected lockfile path
        expected_path: PathBuf,
    },

    /// Features declared in config but missing from lockfile.
    MissingFromLockfile {
        /// Feature IDs that are in config but not in lockfile
        features: Vec<String>,
    },

    /// Features in lockfile but not declared in config.
    ExtraInLockfile {
        /// Feature IDs that are in lockfile but not in config
        features: Vec<String>,
    },

    /// Both missing and extra features found.
    Mismatch {
        /// Feature IDs that are in config but not in lockfile
        missing_from_lockfile: Vec<String>,
        /// Feature IDs that are in lockfile but not in config
        extra_in_lockfile: Vec<String>,
    },
}

impl LockfileValidationResult {
    /// Returns true if the validation result indicates a match.
    pub fn is_matched(&self) -> bool {
        matches!(self, LockfileValidationResult::Matched)
    }

    /// Format the validation result as an error message.
    ///
    /// Returns a user-friendly error message describing the mismatch,
    /// including actionable guidance on how to resolve the issue. The leading
    /// summary line mirrors the canonical upstream `devcontainers/cli` strings
    /// (`"Lockfile does not exist."` / `"Lockfile does not match."`) so
    /// existing CI scripts that match on those messages continue to work.
    pub fn format_error(&self) -> String {
        match self {
            LockfileValidationResult::Matched => "Lockfile validation passed".to_string(),
            LockfileValidationResult::Missing { expected_path } => {
                format!(
                    "Lockfile does not exist.\nExpected at '{}'.\n\
                     Run without --frozen-lockfile to generate a lockfile, or \
                     generate one with `deacon upgrade`.",
                    expected_path.display()
                )
            }
            LockfileValidationResult::MissingFromLockfile { features } => {
                format!(
                    "Lockfile does not match.\nFeatures declared in config but missing from lockfile:\n  \
                     - {}\n\
                     Run without --frozen-lockfile to update the lockfile, or run `deacon upgrade`.",
                    features.join("\n  - ")
                )
            }
            LockfileValidationResult::ExtraInLockfile { features } => {
                format!(
                    "Lockfile does not match.\nFeatures in lockfile but not declared in config:\n  \
                     - {}\n\
                     Update the lockfile to remove stale entries (e.g. via `deacon upgrade`), \
                     or add these features to your config.",
                    features.join("\n  - ")
                )
            }
            LockfileValidationResult::Mismatch {
                missing_from_lockfile,
                extra_in_lockfile,
            } => {
                format!(
                    "Lockfile does not match.\n\
                     Features declared in config but missing from lockfile:\n  - {}\n\
                     Features in lockfile but not declared in config:\n  - {}\n\
                     Run without --frozen-lockfile to update the lockfile, or run `deacon upgrade`.",
                    missing_from_lockfile.join("\n  - "),
                    extra_in_lockfile.join("\n  - ")
                )
            }
        }
    }
}

/// Extract feature IDs from a DevContainer config features object.
///
/// The features field in DevContainerConfig is a serde_json::Value that
/// should be an object with feature IDs as keys.
///
/// # Arguments
///
/// * `features` - The features field from DevContainerConfig
///
/// # Returns
///
/// A sorted vector of feature ID strings, or an empty vector if features
/// is not an object or is empty.
pub fn extract_feature_ids_from_config(features: &serde_json::Value) -> Vec<String> {
    match features.as_object() {
        Some(obj) => {
            let mut ids: Vec<String> = obj.keys().cloned().collect();
            ids.sort();
            ids
        }
        None => Vec::new(),
    }
}

/// Validate a lockfile against the features declared in configuration.
///
/// This function compares the features declared in a DevContainer configuration
/// against the features locked in a lockfile. It is used to implement frozen
/// lockfile validation where builds should fail if the lockfile doesn't match.
///
/// # Arguments
///
/// * `lockfile` - The lockfile to validate (can be None if missing)
/// * `config_features` - The features field from DevContainerConfig
/// * `lockfile_path` - Path where the lockfile was expected (for error messages)
///
/// # Returns
///
/// A `LockfileValidationResult` indicating whether the lockfile matches,
/// or details about the mismatch.
///
/// # Examples
///
/// ```rust
/// use deacon_core::lockfile::{Lockfile, LockfileFeature, validate_lockfile_against_config, LockfileValidationResult};
/// use std::collections::HashMap;
/// use std::path::Path;
///
/// // Create a lockfile with one feature
/// let mut features = HashMap::new();
/// features.insert(
///     "ghcr.io/devcontainers/features/node:1".to_string(),
///     LockfileFeature {
///         version: "1.0.0".to_string(),
///         resolved: "ghcr.io/devcontainers/features/node@sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string(),
///         integrity: "sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string(),
///         depends_on: None,
///     },
/// );
/// let lockfile = Lockfile { features };
///
/// // Config with matching feature
/// let config_features = serde_json::json!({
///     "ghcr.io/devcontainers/features/node:1": {}
/// });
///
/// let result = validate_lockfile_against_config(
///     Some(&lockfile),
///     &config_features,
///     Path::new("devcontainer-lock.json"),
/// );
///
/// assert!(result.is_matched());
/// ```
pub fn validate_lockfile_against_config(
    lockfile: Option<&Lockfile>,
    config_features: &serde_json::Value,
    lockfile_path: &Path,
) -> LockfileValidationResult {
    // If lockfile is missing, return Missing result
    let lockfile = match lockfile {
        Some(lf) => lf,
        None => {
            return LockfileValidationResult::Missing {
                expected_path: lockfile_path.to_path_buf(),
            };
        }
    };

    // Extract feature IDs from config
    let config_feature_ids = extract_feature_ids_from_config(config_features);

    // Get feature IDs from lockfile
    let mut lockfile_feature_ids: Vec<String> = lockfile.features.keys().cloned().collect();
    lockfile_feature_ids.sort();

    // Find features in config but not in lockfile
    let missing_from_lockfile: Vec<String> = config_feature_ids
        .iter()
        .filter(|id| !lockfile.features.contains_key(*id))
        .cloned()
        .collect();

    // Find features in lockfile but not in config
    let config_feature_set: std::collections::HashSet<&String> =
        config_feature_ids.iter().collect();
    let extra_in_lockfile: Vec<String> = lockfile_feature_ids
        .iter()
        .filter(|id| !config_feature_set.contains(id))
        .cloned()
        .collect();

    // Determine result based on findings
    match (
        missing_from_lockfile.is_empty(),
        extra_in_lockfile.is_empty(),
    ) {
        (true, true) => LockfileValidationResult::Matched,
        (false, true) => LockfileValidationResult::MissingFromLockfile {
            features: missing_from_lockfile,
        },
        (true, false) => LockfileValidationResult::ExtraInLockfile {
            features: extra_in_lockfile,
        },
        (false, false) => LockfileValidationResult::Mismatch {
            missing_from_lockfile,
            extra_in_lockfile,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// #992: the reference keys a direct-tarball Feature by its URL and records the
    /// URL as `resolved`; `read_lockfile` must accept the lockfile it writes for one
    /// (the suite's `lockfile/expected.devcontainer-lock.json` entry), and still
    /// reject an entry of that kind whose `resolved` is not an `https://` URL.
    #[tokio::test]
    async fn read_lockfile_accepts_a_direct_tarball_entry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-lock.json");
        let url = "https://github.com/codspace/features/releases/download/tarball02/devcontainer-feature-docker-in-docker.tgz";
        let entry = |resolved: &str| {
            serde_json::json!({ "features": { url: {
                "version": "2.0.1",
                "resolved": resolved,
                "integrity": "sha256:41607bd6aba3975adcd0641cc479e67b04abd21763ba8a41ea053bcc04a6a818"
            }}})
            .to_string()
        };
        std::fs::write(&path, entry(url)).unwrap();
        let read = read_lockfile(&path).await.unwrap().unwrap();
        assert_eq!(read.features[url].resolved, url);

        std::fs::write(&path, entry("ghcr.io/x/y@sha256:41607bd6aba3975adcd0641cc479e67b04abd21763ba8a41ea053bcc04a6a818")).unwrap();
        assert!(read_lockfile(&path).await.is_err());
    }

    /// `read_lockfile_versions` on `contents`, as the reference reads it (#916).
    async fn lenient(contents: &str) -> Result<Option<LenientLockfile>> {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-lock.json");
        std::fs::write(&path, contents).unwrap();
        read_lockfile_versions(&path).await
    }

    #[tokio::test]
    async fn lenient_read_takes_versions_from_an_invalid_lockfile() {
        let read = lenient(
            r#"{"features":{"a/b/c:1":{"version":"1.2.3","resolved":"x"},"a/b/d":{"version":5}}}"#,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(read.versions.get("a/b/c:1"), Some("1.2.3"));
        // A non-string version is no version, as the reference's `||` makes it.
        assert_eq!(read.versions.get("a/b/d"), None);
        assert!(
            read.invalid.is_some(),
            "the strict reading must still object"
        );
    }

    #[tokio::test]
    async fn lenient_read_of_a_valid_lockfile_reports_nothing_invalid() {
        let digest = "a".repeat(64);
        let json = format!(
            r#"{{"features":{{"ghcr.io/x/y/z:1":{{"version":"1.0.0","resolved":"ghcr.io/x/y/z@sha256:{digest}","integrity":"sha256:{digest}"}}}}}}"#
        );
        let read = lenient(&json).await.unwrap().unwrap();
        assert_eq!(read.versions.get("ghcr.io/x/y/z:1"), Some("1.0.0"));
        assert!(read.invalid.is_none(), "{:?}", read.invalid);
    }

    #[tokio::test]
    async fn lenient_read_treats_absent_and_empty_as_no_lockfile() {
        assert!(lenient("").await.unwrap().is_none());
        assert!(lenient(" \n\t").await.unwrap().is_none());
        let dir = TempDir::new().unwrap();
        let missing = read_lockfile_versions(&dir.path().join("nope.json")).await;
        assert!(missing.unwrap().is_none());
    }

    /// What the reference itself fails on (measured at 0.93.0, exit 1) stays an error.
    #[tokio::test]
    async fn lenient_read_rejects_what_the_reference_rejects() {
        for contents in [
            "{ not json",
            "{}",
            r#"{"features":null}"#,
            "[1]",
            "\"s\"",
            "5",
        ] {
            assert!(
                lenient(contents).await.is_err(),
                "{contents:?} must be an error"
            );
        }
        let dir = TempDir::new().unwrap();
        assert!(
            read_lockfile_versions(dir.path()).await.is_err(),
            "a directory"
        );
    }

    /// A top-level `null` and a non-object `features` are tolerated by the
    /// reference's lookup, so they are read as empty — and invalid.
    #[tokio::test]
    async fn lenient_read_tolerates_what_the_reference_lookup_tolerates() {
        for contents in ["null", r#"{"features":[]}"#, r#"{"features":"s"}"#] {
            let read = lenient(contents).await.unwrap().unwrap();
            assert_eq!(read.versions, LockedVersions::default(), "{contents:?}");
            assert!(read.invalid.is_some(), "{contents:?}");
        }
    }

    /// Build a lockfile from `(id, version, digest_hex)` triples.
    fn lockfile_of(entries: &[(&str, &str, &str)]) -> Lockfile {
        let mut features = HashMap::new();
        for (id, version, digest) in entries {
            let repo = id.rsplit_once(':').map(|(r, _)| r).unwrap_or(id);
            features.insert(
                (*id).to_string(),
                LockfileFeature {
                    version: (*version).to_string(),
                    resolved: format!("{}@sha256:{}", repo, digest),
                    integrity: format!("sha256:{}", digest),
                    depends_on: None,
                },
            );
        }
        Lockfile { features }
    }

    /// The reference CLI writes a Feature entry as `version, resolved,
    /// integrity` — the order its `generateLockfile` object literal declares
    /// and the order every example in `devcontainer-lockfile.md` uses.
    /// deacon alphabetised them, which is why it rejected every lockfile the
    /// reference wrote (#557). Assert on the TEXT, since the whole claim is
    /// about serialisation.
    #[test]
    fn canonical_json_emits_spec_entry_key_order() {
        let lockfile = lockfile_of(&[("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", "ab")]);
        let json = canonical_lockfile_json(&lockfile).expect("canonicalize");

        let version = json.find("\"version\"").expect("version key");
        let resolved = json.find("\"resolved\"").expect("resolved key");
        let integrity = json.find("\"integrity\"").expect("integrity key");
        assert!(
            version < resolved && resolved < integrity,
            "expected `version, resolved, integrity`, got:\n{json}"
        );
    }

    /// `dependsOn` trails the three required keys, matching the reference's
    /// entry literal.
    #[test]
    fn canonical_json_puts_depends_on_last() {
        let mut lockfile = lockfile_of(&[("ghcr.io/o/f:1", "1.0.0", "cd")]);
        lockfile
            .features
            .get_mut("ghcr.io/o/f:1")
            .expect("entry")
            .depends_on = Some(vec!["ghcr.io/o/dep:1".to_string()]);
        let json = canonical_lockfile_json(&lockfile).expect("canonicalize");

        let integrity = json.find("\"integrity\"").expect("integrity key");
        let depends_on = json.find("\"dependsOn\"").expect("dependsOn key");
        assert!(
            integrity < depends_on,
            "expected `dependsOn` last, got:\n{json}"
        );
    }

    /// The reference sorts Feature ids before inserting them into the map, so
    /// the file is stable regardless of declaration order. `features` is a
    /// `HashMap`, so without the explicit sort this output would be random.
    #[test]
    fn canonical_json_sorts_feature_ids() {
        let lockfile = lockfile_of(&[
            ("ghcr.io/devcontainers/features/node:1", "1.7.1", "01"),
            ("ghcr.io/devcontainers/features/git-lfs:1", "1.2.5", "02"),
            (
                "ghcr.io/devcontainers/features/common-utils:2",
                "2.5.9",
                "03",
            ),
            ("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", "04"),
        ]);
        let json = canonical_lockfile_json(&lockfile).expect("canonicalize");

        let order: Vec<&str> = ["common-utils:2", "git-lfs:1", "git:1.3.2", "node:1"].to_vec();
        let positions: Vec<usize> = order
            .iter()
            .map(|id| json.find(id).unwrap_or_else(|| panic!("missing {id}")))
            .collect();
        assert!(
            positions.windows(2).all(|w| w[0] < w[1]),
            "feature ids not in sorted order; got:\n{json}"
        );
    }

    /// deacon's bytes MUST equal the reference CLI's bytes for the same input.
    /// The expectation is not hand-written: it is
    /// `parity/fixtures/fx-upstream-lockfile-frozen/.devcontainer-lock.json`,
    /// which is the file the reference wrote for that fixture at oracle
    /// 0.87.0, copied verbatim (see the fixture's UPSTREAM.md). Pinned `-text`
    /// in `.gitattributes`, so its bytes survive a Windows checkout.
    #[test]
    fn canonical_json_is_byte_identical_to_the_reference_output() {
        const DIGEST: &str = "63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d";
        let lockfile =
            lockfile_of(&[("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", DIGEST)]);

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../parity/fixtures/fx-upstream-lockfile-frozen/.devcontainer-lock.json");
        let reference_bytes = std::fs::read_to_string(&fixture)
            .unwrap_or_else(|e| panic!("read {}: {e}", fixture.display()));

        assert_eq!(
            canonical_lockfile_json(&lockfile).expect("canonicalize"),
            reference_bytes,
            "deacon's lockfile bytes diverged from the reference CLI's own output"
        );
    }

    /// `--frozen-lockfile` asks whether resolution would change what the file
    /// SAYS. Serialisation choices the reference (or an editor) happens to
    /// make must not be reported as a mismatch (#557).
    #[test]
    fn text_matches_across_formatting_differences() {
        let lockfile = lockfile_of(&[("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", "ef")]);
        let canonical = canonical_lockfile_json(&lockfile).expect("canonicalize");

        // Same document, four different serialisations.
        assert!(lockfile_text_matches(&canonical, &lockfile));
        assert!(
            lockfile_text_matches(canonical.trim_end(), &lockfile),
            "stripped trailing newline must still match"
        );

        let value: serde_json::Value = serde_json::from_str(&canonical).unwrap();
        assert!(
            lockfile_text_matches(&serde_json::to_string(&value).unwrap(), &lockfile),
            "minified must still match"
        );

        // Alphabetised entry keys — exactly what deacon itself wrote before
        // this change, so old lockfiles keep validating across the rewrite.
        let alphabetised = "{\"features\":{\"ghcr.io/devcontainers/features/git:1.3.2\":{\
             \"integrity\":\"sha256:ef\",\
             \"resolved\":\"ghcr.io/devcontainers/features/git@sha256:ef\",\
             \"version\":\"1.3.2\"}}}";
        assert!(
            lockfile_text_matches(alphabetised, &lockfile),
            "a lockfile deacon wrote before #557 must still validate"
        );
    }

    /// Tolerance is about FORMATTING only — a genuine content difference, a
    /// missing entry, an extra entry or unparseable text must all still fail.
    #[test]
    fn text_does_not_match_on_real_differences() {
        let lockfile = lockfile_of(&[("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", "ef")]);
        let canonical = canonical_lockfile_json(&lockfile).expect("canonicalize");

        assert!(
            !lockfile_text_matches(&canonical.replace("1.3.2\",", "1.3.3\","), &lockfile),
            "a changed version must not match"
        );
        assert!(
            !lockfile_text_matches("{\"features\":{}}", &lockfile),
            "a missing entry must not match"
        );
        assert!(
            !lockfile_text_matches("not json at all", &lockfile),
            "unparseable text must not match"
        );
        assert!(
            !lockfile_text_matches("", &lockfile),
            "empty text must not match"
        );

        let extra = lockfile_of(&[
            ("ghcr.io/devcontainers/features/git:1.3.2", "1.3.2", "ef"),
            ("ghcr.io/devcontainers/features/node:1", "1.7.1", "ef"),
        ]);
        let extra_json = canonical_lockfile_json(&extra).expect("canonicalize");
        assert!(
            !lockfile_text_matches(&extra_json, &lockfile),
            "an extra entry must not match"
        );
    }

    #[test]
    fn test_get_lockfile_path_normal_config() {
        let config = Path::new(".devcontainer/devcontainer.json");
        let lockfile = get_lockfile_path(config);
        assert_eq!(lockfile, Path::new(".devcontainer/devcontainer-lock.json"));
    }

    #[test]
    fn test_get_lockfile_path_hidden_config() {
        let config = Path::new(".devcontainer/.devcontainer.json");
        let lockfile = get_lockfile_path(config);
        assert_eq!(lockfile, Path::new(".devcontainer/.devcontainer-lock.json"));
    }

    #[test]
    fn test_get_lockfile_path_root_directory() {
        let config = Path::new("devcontainer.json");
        let lockfile = get_lockfile_path(config);
        assert_eq!(lockfile, Path::new("devcontainer-lock.json"));
    }

    #[test]
    fn test_get_lockfile_path_hidden_root() {
        let config = Path::new(".devcontainer.json");
        let lockfile = get_lockfile_path(config);
        assert_eq!(lockfile, Path::new(".devcontainer-lock.json"));
    }

    #[test]
    fn test_lockfile_serialization_roundtrip() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        lockfile.features.insert(
            "ghcr.io/devcontainers/features/node".to_string(),
            LockfileFeature {
                version: "1.2.3".to_string(),
                resolved: "ghcr.io/devcontainers/features/node@sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string(),
                integrity: "sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string(),
                depends_on: None,
            },
        );

        // Serialize
        let json = serde_json::to_string_pretty(&lockfile).unwrap();

        // Deserialize
        let parsed: Lockfile = serde_json::from_str(&json).unwrap();

        // Verify equality
        assert_eq!(lockfile, parsed);
    }

    #[test]
    fn test_lockfile_with_dependencies() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        lockfile.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: Some(vec!["feature-b".to_string()]),
            },
        );

        lockfile.features.insert(
            "feature-b".to_string(),
            LockfileFeature {
                version: "2.0.0".to_string(),
                resolved: "registry/feature-b@sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                integrity: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                depends_on: None,
            },
        );

        // Validation should pass
        validate_lockfile(&lockfile).unwrap();
    }

    #[test]
    fn test_merge_lockfile_features_basic() {
        let mut existing = Lockfile {
            features: HashMap::new(),
        };
        existing.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        let mut new = Lockfile {
            features: HashMap::new(),
        };
        new.features.insert(
            "feature-b".to_string(),
            LockfileFeature {
                version: "2.0.0".to_string(),
                resolved: "registry/feature-b@sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                integrity: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                depends_on: None,
            },
        );

        let merged = merge_lockfile_features(&existing, &new);

        assert_eq!(merged.features.len(), 2);
        assert!(merged.features.contains_key("feature-a"));
        assert!(merged.features.contains_key("feature-b"));
    }

    #[test]
    fn test_merge_lockfile_features_conflict() {
        let mut existing = Lockfile {
            features: HashMap::new(),
        };
        existing.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        let mut new = Lockfile {
            features: HashMap::new(),
        };
        new.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "2.0.0".to_string(),
                resolved: "registry/feature-a@sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                integrity: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                depends_on: None,
            },
        );

        let merged = merge_lockfile_features(&existing, &new);

        // New should win
        assert_eq!(merged.features.len(), 1);
        assert_eq!(merged.features.get("feature-a").unwrap().version, "2.0.0");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_read_nonexistent_lockfile() {
        let temp_dir = TempDir::new().unwrap();
        let lockfile_path = temp_dir.path().join("nonexistent.json");

        let result = read_lockfile(&lockfile_path).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_write_and_read_lockfile() {
        let temp_dir = TempDir::new().unwrap();
        let lockfile_path = temp_dir.path().join("test-lock.json");

        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        lockfile.features.insert(
            "test-feature".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/test@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        // Write lockfile
        write_lockfile(&lockfile_path, &lockfile, false)
            .await
            .unwrap();

        // Read it back
        let read_lockfile = read_lockfile(&lockfile_path).await.unwrap().unwrap();

        // Verify
        assert_eq!(lockfile, read_lockfile);
    }

    #[test]
    fn test_validate_semver() {
        assert!(validate_semver("1.2.3").is_ok());
        assert!(validate_semver("0.0.1").is_ok());
        assert!(validate_semver("10.20.30").is_ok());
        assert!(validate_semver("1.0.0-alpha").is_ok());
        assert!(validate_semver("1.0.0+build").is_ok());

        assert!(validate_semver("invalid").is_err());
        assert!(validate_semver("1.2").is_err());
        assert!(validate_semver("1").is_err());
    }

    #[test]
    fn test_validate_oci_reference() {
        assert!(validate_oci_reference(
            "ghcr.io/devcontainers/features/node@sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd"
        )
        .is_ok());

        assert!(validate_oci_reference(
            "registry/path@sha256:1111111111111111111111111111111111111111111111111111111111111111"
        )
        .is_ok());

        assert!(validate_oci_reference("no-digest").is_err());
        assert!(validate_oci_reference("no-sha@digest:1234").is_err());
    }

    #[test]
    fn test_validate_sha256_digest() {
        assert!(
            validate_sha256_digest(
                "sha256:1111111111111111111111111111111111111111111111111111111111111111"
            )
            .is_ok()
        );
        assert!(
            validate_sha256_digest(
                "sha256:abc123def456abc123def456abc123def456abc123def456abc123def456abcd"
            )
            .is_ok()
        );

        assert!(validate_sha256_digest("no-prefix").is_err());
        assert!(validate_sha256_digest("sha256:tooshort").is_err());
        assert!(
            validate_sha256_digest(
                "sha256:1111111111111111111111111111111111111111111111111111111111111111111"
            )
            .is_err()
        ); // too long
        assert!(
            validate_sha256_digest(
                "sha256:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
            )
            .is_err()
        ); // invalid hex
    }

    #[test]
    fn test_validate_lockfile_missing_dependency() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        lockfile.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: Some(vec!["missing-feature".to_string()]),
            },
        );

        let result = validate_lockfile(&lockfile);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("missing-feature"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_atomic_write_behavior() {
        let temp_dir = TempDir::new().unwrap();
        let lockfile_path = temp_dir.path().join("atomic-test.json");

        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        lockfile.features.insert(
            "test".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/test@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        // Write lockfile
        write_lockfile(&lockfile_path, &lockfile, false)
            .await
            .unwrap();

        // Verify temp file was cleaned up (new naming: .atomic-test.json.tmp)
        let temp_path = temp_dir.path().join(".atomic-test.json.tmp");
        assert!(!temp_path.exists());

        // Verify final file exists
        assert!(lockfile_path.exists());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_unicode_handling() {
        let temp_dir = TempDir::new().unwrap();
        let lockfile_path = temp_dir.path().join("unicode-test.json");

        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        // Feature ID with unicode characters
        lockfile.features.insert(
            "registry/feature-名前@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-名前@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        // Write and read back
        write_lockfile(&lockfile_path, &lockfile, false)
            .await
            .unwrap();
        let read_back = read_lockfile(&lockfile_path).await.unwrap().unwrap();

        assert_eq!(lockfile, read_back);
    }

    #[test]
    fn test_circular_dependency_detection() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        // Create a circular dependency: A -> B -> C -> A
        lockfile.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: Some(vec!["feature-b".to_string()]),
            },
        );

        lockfile.features.insert(
            "feature-b".to_string(),
            LockfileFeature {
                version: "2.0.0".to_string(),
                resolved: "registry/feature-b@sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                integrity: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                depends_on: Some(vec!["feature-c".to_string()]),
            },
        );

        lockfile.features.insert(
            "feature-c".to_string(),
            LockfileFeature {
                version: "3.0.0".to_string(),
                resolved: "registry/feature-c@sha256:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
                integrity: "sha256:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
                depends_on: Some(vec!["feature-a".to_string()]),
            },
        );

        let result = validate_lockfile(&lockfile);
        assert!(result.is_err());
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("Circular dependency"));
    }

    #[test]
    fn test_self_referencing_dependency() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        // Feature depends on itself
        lockfile.features.insert(
            "feature-a".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/feature-a@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: Some(vec!["feature-a".to_string()]),
            },
        );

        let result = validate_lockfile(&lockfile);
        assert!(result.is_err());
        let error_msg = result.unwrap_err().to_string();
        assert!(error_msg.contains("Circular dependency"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_deterministic_json_ordering() {
        let temp_dir = TempDir::new().unwrap();
        let lockfile_path = temp_dir.path().join("ordered-test.json");

        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };

        // Add features in non-alphabetical order
        lockfile.features.insert(
            "z-feature".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "registry/z@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        lockfile.features.insert(
            "a-feature".to_string(),
            LockfileFeature {
                version: "2.0.0".to_string(),
                resolved: "registry/a@sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                integrity: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
                depends_on: None,
            },
        );

        lockfile.features.insert(
            "m-feature".to_string(),
            LockfileFeature {
                version: "3.0.0".to_string(),
                resolved: "registry/m@sha256:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
                integrity: "sha256:3333333333333333333333333333333333333333333333333333333333333333".to_string(),
                depends_on: None,
            },
        );

        // Write twice and verify output is identical
        write_lockfile(&lockfile_path, &lockfile, false)
            .await
            .unwrap();
        let content1 = std::fs::read_to_string(&lockfile_path).unwrap();

        std::fs::remove_file(&lockfile_path).unwrap();
        write_lockfile(&lockfile_path, &lockfile, false)
            .await
            .unwrap();
        let content2 = std::fs::read_to_string(&lockfile_path).unwrap();

        assert_eq!(content1, content2);

        // Verify keys are in alphabetical order in the JSON
        assert!(content1.find("a-feature").unwrap() < content1.find("m-feature").unwrap());
        assert!(content1.find("m-feature").unwrap() < content1.find("z-feature").unwrap());
    }

    // =========================================================================
    // Lockfile Validation Tests
    // =========================================================================

    #[test]
    fn test_validate_lockfile_against_config_matched() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        lockfile.features.insert(
            "ghcr.io/devcontainers/features/node:1".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "ghcr.io/devcontainers/features/node@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        let config_features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {}
        });

        let result = validate_lockfile_against_config(
            Some(&lockfile),
            &config_features,
            Path::new("devcontainer-lock.json"),
        );

        assert!(result.is_matched());
        assert_eq!(result, LockfileValidationResult::Matched);
    }

    #[test]
    fn test_validate_lockfile_against_config_missing_lockfile() {
        let config_features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {}
        });

        let result = validate_lockfile_against_config(
            None,
            &config_features,
            Path::new("/path/to/devcontainer-lock.json"),
        );

        assert!(!result.is_matched());
        match result {
            LockfileValidationResult::Missing { expected_path } => {
                assert_eq!(
                    expected_path,
                    PathBuf::from("/path/to/devcontainer-lock.json")
                );
            }
            _ => panic!("Expected Missing result"),
        }
    }

    #[test]
    fn test_validate_lockfile_against_config_missing_from_lockfile() {
        let lockfile = Lockfile {
            features: HashMap::new(),
        };

        let config_features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {}
        });

        let result = validate_lockfile_against_config(
            Some(&lockfile),
            &config_features,
            Path::new("devcontainer-lock.json"),
        );

        assert!(!result.is_matched());
        match result {
            LockfileValidationResult::MissingFromLockfile { features } => {
                assert_eq!(features, vec!["ghcr.io/devcontainers/features/node:1"]);
            }
            _ => panic!("Expected MissingFromLockfile result"),
        }
    }

    #[test]
    fn test_validate_lockfile_against_config_extra_in_lockfile() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        lockfile.features.insert(
            "ghcr.io/devcontainers/features/node:1".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "ghcr.io/devcontainers/features/node@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        // Empty config features
        let config_features = serde_json::json!({});

        let result = validate_lockfile_against_config(
            Some(&lockfile),
            &config_features,
            Path::new("devcontainer-lock.json"),
        );

        assert!(!result.is_matched());
        match result {
            LockfileValidationResult::ExtraInLockfile { features } => {
                assert_eq!(features, vec!["ghcr.io/devcontainers/features/node:1"]);
            }
            _ => panic!("Expected ExtraInLockfile result"),
        }
    }

    #[test]
    fn test_validate_lockfile_against_config_mismatch() {
        let mut lockfile = Lockfile {
            features: HashMap::new(),
        };
        lockfile.features.insert(
            "ghcr.io/devcontainers/features/go:1".to_string(),
            LockfileFeature {
                version: "1.0.0".to_string(),
                resolved: "ghcr.io/devcontainers/features/go@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
                depends_on: None,
            },
        );

        let config_features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {}
        });

        let result = validate_lockfile_against_config(
            Some(&lockfile),
            &config_features,
            Path::new("devcontainer-lock.json"),
        );

        assert!(!result.is_matched());
        match result {
            LockfileValidationResult::Mismatch {
                missing_from_lockfile,
                extra_in_lockfile,
            } => {
                assert_eq!(
                    missing_from_lockfile,
                    vec!["ghcr.io/devcontainers/features/node:1"]
                );
                assert_eq!(
                    extra_in_lockfile,
                    vec!["ghcr.io/devcontainers/features/go:1"]
                );
            }
            _ => panic!("Expected Mismatch result"),
        }
    }

    #[test]
    fn test_validate_lockfile_against_config_empty_both() {
        let lockfile = Lockfile {
            features: HashMap::new(),
        };
        let config_features = serde_json::json!({});

        let result = validate_lockfile_against_config(
            Some(&lockfile),
            &config_features,
            Path::new("devcontainer-lock.json"),
        );

        assert!(result.is_matched());
    }

    #[test]
    fn test_extract_feature_ids_from_config() {
        let features = serde_json::json!({
            "ghcr.io/devcontainers/features/node:1": {},
            "ghcr.io/devcontainers/features/go:1": {"version": "1.20"}
        });

        let mut ids = extract_feature_ids_from_config(&features);
        ids.sort();

        assert_eq!(
            ids,
            vec![
                "ghcr.io/devcontainers/features/go:1",
                "ghcr.io/devcontainers/features/node:1"
            ]
        );
    }

    #[test]
    fn test_extract_feature_ids_from_config_empty() {
        let features = serde_json::json!({});
        let ids = extract_feature_ids_from_config(&features);
        assert!(ids.is_empty());
    }

    #[test]
    fn test_extract_feature_ids_from_config_not_object() {
        let features = serde_json::json!(["feature1", "feature2"]);
        let ids = extract_feature_ids_from_config(&features);
        assert!(ids.is_empty());
    }

    #[test]
    fn test_validation_result_format_error_matched() {
        let result = LockfileValidationResult::Matched;
        assert_eq!(result.format_error(), "Lockfile validation passed");
    }

    // =========================================================================
    // Upstream wire-format parity tests
    // =========================================================================

    /// The `dependsOn` field MUST serialize as camelCase per upstream
    /// `devcontainers/cli` `generateLockfile`. Deserialization must accept
    /// the camelCase form too.
    #[test]
    fn test_depends_on_serializes_as_camel_case() {
        let entry = LockfileFeature {
            version: "1.0.0".to_string(),
            resolved: "ghcr.io/x/y@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
            integrity: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
            depends_on: Some(vec!["dep-a".to_string()]),
        };
        let json = serde_json::to_string(&entry).unwrap();
        assert!(
            json.contains("\"dependsOn\""),
            "expected camelCase `dependsOn` on the wire, got: {}",
            json
        );
        assert!(
            !json.contains("\"depends_on\""),
            "snake_case `depends_on` must not be emitted, got: {}",
            json
        );

        // Round-trip both wire forms.
        let from_camel: LockfileFeature = serde_json::from_str(&json).unwrap();
        assert_eq!(from_camel, entry);
    }

    /// Writer emits a trailing newline to match upstream
    /// `JSON.stringify(..., 2) + '\n'`.
    #[tokio::test(flavor = "current_thread")]
    async fn test_write_lockfile_emits_trailing_newline() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("lf.json");
        let lockfile = Lockfile {
            features: HashMap::new(),
        };
        write_lockfile(&path, &lockfile, true).await.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            bytes.last().copied(),
            Some(b'\n'),
            "lockfile output must end with a single trailing newline"
        );
    }

    /// `LockfileFeature::from_resolved` constructs entries in the upstream
    /// canonical form: `{registry}/{repository}@{digest}` for `resolved`,
    /// digest alone for `integrity`.
    #[test]
    fn test_from_resolved_constructs_upstream_form() {
        let entry = LockfileFeature::from_resolved(
            "ghcr.io",
            "devcontainers/features/node",
            "sha256:1111111111111111111111111111111111111111111111111111111111111111",
            "1.2.3".to_string(),
            None,
        );
        assert_eq!(entry.version, "1.2.3");
        assert_eq!(
            entry.resolved,
            "ghcr.io/devcontainers/features/node@sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        assert_eq!(
            entry.integrity,
            "sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        assert!(entry.depends_on.is_none());
    }

    #[test]
    fn test_validation_result_format_error_missing() {
        let result = LockfileValidationResult::Missing {
            expected_path: PathBuf::from("/path/to/lockfile.json"),
        };
        let error = result.format_error();
        // Upstream-aligned strings (devcontainers/cli writeLockfile errors).
        assert!(error.contains("Lockfile does not exist."));
        assert!(error.contains("/path/to/lockfile.json"));
        assert!(error.contains("--frozen-lockfile"));
    }

    #[test]
    fn test_validation_result_format_error_missing_from_lockfile() {
        let result = LockfileValidationResult::MissingFromLockfile {
            features: vec!["feature-a".to_string(), "feature-b".to_string()],
        };
        let error = result.format_error();
        assert!(error.contains("Lockfile does not match."));
        assert!(error.contains("Features declared in config but missing from lockfile"));
        assert!(error.contains("feature-a"));
        assert!(error.contains("feature-b"));
    }

    #[test]
    fn test_validation_result_format_error_extra_in_lockfile() {
        let result = LockfileValidationResult::ExtraInLockfile {
            features: vec!["stale-feature".to_string()],
        };
        let error = result.format_error();
        assert!(error.contains("Lockfile does not match."));
        assert!(error.contains("Features in lockfile but not declared in config"));
        assert!(error.contains("stale-feature"));
    }

    #[test]
    fn test_validation_result_format_error_mismatch() {
        let result = LockfileValidationResult::Mismatch {
            missing_from_lockfile: vec!["new-feature".to_string()],
            extra_in_lockfile: vec!["old-feature".to_string()],
        };
        let error = result.format_error();
        assert!(error.contains("Lockfile does not match."));
        assert!(error.contains("new-feature"));
        assert!(error.contains("old-feature"));
    }

    // ---- `read_lockfile_pins` (#571) ------------------------------------
    //
    // The pin read is deliberately NOT `read_lockfile`: it parses strictly and
    // models loosely. These tests pin both halves of that, because either one
    // sliding turns a security check into a migration hazard.

    #[tokio::test]
    async fn pins_are_empty_when_no_lockfile_exists() {
        let temp = tempfile::tempdir().unwrap();
        let pins = read_lockfile_pins(&temp.path().join(".devcontainer-lock.json"))
            .await
            .unwrap()
            .pins;
        assert!(pins.is_empty());
    }

    #[tokio::test]
    async fn an_empty_lockfile_pins_nothing_and_is_not_an_error() {
        // The reference's `initLockfile` branch: `e.toString().trim() === ""`
        // yields no lockfile rather than a parse failure.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        tokio::fs::write(&path, "   \n").await.unwrap();
        assert!(read_lockfile_pins(&path).await.unwrap().pins.is_empty());
    }

    #[tokio::test]
    async fn a_lockfile_that_is_not_json_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        tokio::fs::write(&path, "{ this is not json").await.unwrap();
        let err = read_lockfile_pins(&path).await.unwrap_err().to_string();
        assert!(err.contains("JSON"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn pins_are_keyed_by_the_feature_id_as_written() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        tokio::fs::write(
            &path,
            r#"{"features":{"ghcr.io/devcontainers/features/git:1.3.2":{
                 "version":"1.3.2",
                 "resolved":"ghcr.io/devcontainers/features/git@sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d",
                 "integrity":"sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d"}}}"#,
        )
        .await
        .unwrap();
        let pins = read_lockfile_pins(&path).await.unwrap().pins;
        assert_eq!(pins.len(), 1);
        assert_eq!(
            pins.pin_for("ghcr.io/devcontainers/features/git:1.3.2"),
            Some("sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d")
        );
        // The lockfile key is the id AS WRITTEN, so a differently-spelled
        // reference for the same Feature is not a pin for it.
        assert_eq!(pins.pin_for("ghcr.io/devcontainers/features/git"), None);
    }

    /// A lockfile entry [`read_lockfile`]'s structural validation rejects (here a
    /// `version` that is not semver) must still pin: refusing here would fail
    /// builds the reference completes, on a file deacon did not write.
    #[tokio::test]
    async fn pins_do_not_apply_the_structural_validation_read_lockfile_does() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        let text = r#"{"features":{"https://example.com/devcontainer-feature-foo.tgz":{
             "version":"not-semver",
             "resolved":"https://example.com/devcontainer-feature-foo.tgz",
             "integrity":"sha256:1111111111111111111111111111111111111111111111111111111111111111"}}}"#;
        tokio::fs::write(&path, text).await.unwrap();

        assert!(
            read_lockfile(&path).await.is_err(),
            "the strict read is expected to reject this; if it stops doing so, \
             this test is no longer proving the two reads differ"
        );
        let pins = read_lockfile_pins(&path).await.unwrap().pins;
        assert_eq!(
            pins.pin_for("https://example.com/devcontainer-feature-foo.tgz"),
            Some("sha256:1111111111111111111111111111111111111111111111111111111111111111")
        );
    }

    #[tokio::test]
    async fn an_entry_without_an_integrity_pins_nothing_rather_than_failing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        tokio::fs::write(&path, r#"{"features":{"foo":{"version":"1.0.0"}}}"#)
            .await
            .unwrap();
        assert!(read_lockfile_pins(&path).await.unwrap().pins.is_empty());
    }

    /// An `integrity` that is not a digest is REJECTED, not ignored. It is
    /// interpolated into a registry URL path, and ignoring it would make
    /// corrupting the field into free text a way to disable the check.
    #[tokio::test]
    async fn a_non_digest_integrity_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".devcontainer-lock.json");
        tokio::fs::write(
            &path,
            r#"{"features":{"foo":{"version":"1.0.0","resolved":"x@sha256:y","integrity":"../../etc/passwd"}}}"#,
        )
        .await
        .unwrap();
        let err = read_lockfile_pins(&path).await.unwrap_err().to_string();
        assert!(err.contains("Invalid integrity field"), "unexpected: {err}");
    }

    // ---- `LenientLockfilePins::invalid` (#1029) ---------------------------
    //
    // The pins are what the reference uses; `invalid` is what the spec-shaped
    // reading objects to. Each case checks BOTH: the pins must not move because
    // the document is wrong, and the objection must be there.

    const DIGEST: &str = "sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d";

    async fn pins_of(contents: &str) -> LenientLockfilePins {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("devcontainer-lock.json");
        tokio::fs::write(&path, contents).await.unwrap();
        read_lockfile_pins(&path).await.unwrap()
    }

    fn valid_entry(version: &str) -> String {
        format!(
            r#"{{"version":"{version}","resolved":"ghcr.io/x/y/z@{DIGEST}","integrity":"{DIGEST}"}}"#
        )
    }

    #[tokio::test]
    async fn a_valid_lockfile_pins_and_reports_nothing_invalid() {
        let read = pins_of(&format!(
            r#"{{"features":{{"ghcr.io/x/y/z:1":{}}}}}"#,
            valid_entry("1.0.0")
        ))
        .await;
        assert_eq!(read.pins.pin_for("ghcr.io/x/y/z:1"), Some(DIGEST));
        assert!(read.invalid.is_none(), "{:?}", read.invalid);
    }

    #[tokio::test]
    async fn absent_and_empty_lockfiles_report_nothing_invalid() {
        let temp = tempfile::tempdir().unwrap();
        let absent = read_lockfile_pins(&temp.path().join("nope.json"))
            .await
            .unwrap();
        assert!(absent.pins.is_empty() && absent.invalid.is_none());
        let empty = pins_of(" \n").await;
        assert!(empty.pins.is_empty() && empty.invalid.is_none());
    }

    #[tokio::test]
    async fn an_entry_without_integrity_is_named_and_the_others_still_pin() {
        let read = pins_of(&format!(
            r#"{{"features":{{"ghcr.io/x/y/z:1":{},"ghcr.io/x/y/w:1":{{"version":"1.0.0","resolved":"ghcr.io/x/y/w@{DIGEST}"}}}}}}"#,
            valid_entry("1.0.0")
        ))
        .await;
        assert_eq!(read.pins.len(), 1);
        assert_eq!(read.pins.pin_for("ghcr.io/x/y/z:1"), Some(DIGEST));
        let problem = read
            .invalid
            .expect("a missing integrity is invalid")
            .to_string();
        assert!(
            problem.contains("entry 'ghcr.io/x/y/w:1' has no `integrity`")
                && problem.contains("installs unpinned"),
            "{problem}"
        );
    }

    #[tokio::test]
    async fn a_non_object_document_or_features_pins_nothing_and_is_invalid() {
        for (contents, says) in [
            ("null", "is not a JSON object"),
            ("[1]", "is not a JSON object"),
            ("{}", "has no `features` member"),
            (r#"{"features":null}"#, "has no `features` member"),
            (
                r#"{"features":[]}"#,
                "`features` member that is not an object",
            ),
            (
                r#"{"features":"s"}"#,
                "`features` member that is not an object",
            ),
        ] {
            let read = pins_of(contents).await;
            assert!(read.pins.is_empty(), "{contents:?}");
            let problem = read.invalid.expect(contents).to_string();
            assert!(problem.contains(says), "{contents:?}: {problem}");
        }
    }

    /// The fields the pin read never looks at are held to the spec by the same
    /// check `outdated` makes (`read_lockfile`'s schema and `validate_lockfile`).
    #[tokio::test]
    async fn invalid_version_resolved_or_depends_on_is_reported_without_moving_the_pins() {
        for (entry, says) in [
            (
                format!(r#"{{"resolved":"ghcr.io/x/y/z@{DIGEST}","integrity":"{DIGEST}"}}"#),
                "version",
            ),
            (valid_entry("not-semver"), "Invalid version field"),
            (
                format!(r#"{{"version":"1.0.0","resolved":"x","integrity":"{DIGEST}"}}"#),
                "Invalid resolved field",
            ),
            (
                format!(
                    r#"{{"version":"1.0.0","resolved":"ghcr.io/x/y/z@{DIGEST}","integrity":"{DIGEST}","dependsOn":["ghcr.io/x/y/absent:1"]}}"#
                ),
                "not present in the lockfile",
            ),
        ] {
            let read = pins_of(&format!(r#"{{"features":{{"ghcr.io/x/y/z:1":{entry}}}}}"#)).await;
            assert_eq!(
                read.pins.pin_for("ghcr.io/x/y/z:1"),
                Some(DIGEST),
                "{entry}"
            );
            let problem = read.invalid.expect(&entry).to_string();
            assert!(problem.contains(says), "{entry}: {problem}");
        }
    }

    /// An `integrity` that is present but not a digest stays an error in both
    /// modes: it is never downgraded to `invalid`.
    #[tokio::test]
    async fn a_malformed_integrity_is_still_an_error_not_a_tolerance() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("devcontainer-lock.json");
        tokio::fs::write(
            &path,
            r#"{"features":{"ghcr.io/x/y/z:1":{"version":"1.0.0","resolved":"ghcr.io/x/y/z@sha256:y","integrity":"sha256:not-hex"}}}"#,
        )
        .await
        .unwrap();
        assert!(read_lockfile_pins(&path).await.is_err());
    }
}

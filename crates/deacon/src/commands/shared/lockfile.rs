//! Shared lockfile policy for the subcommands that resolve Features.
//!
//! `up` and `build` both resolve the declared Features and both then have to
//! decide what to do about `.devcontainer-lock.json`. The reference CLI makes
//! that decision ONCE, in `writeLockfile`
//! (`src/spec-configuration/lockfile.ts`), reached from
//! `generateFeaturesConfig` — so both of its subcommands get the same answer by
//! construction. deacon reached it from two places and, until #556, only `up`
//! consulted the flags at all: `build` parsed `--no-lockfile` /
//! `--frozen-lockfile` and dropped them.
//!
//! This module is the single decision, so a lockfile's fate never depends on
//! which subcommand resolved the Features.
//!
//! ## The reference's shape, transcribed
//!
//! From the pinned oracle's bundle (`@devcontainers/cli@0.87.0`,
//! `dist/spec-node/devContainersSpecCLI.js`, minified `mQ`):
//!
//! ```js
//! if (params.noLockfile) return;
//! const existing = await readFile(path).catch(ENOENT => undefined);
//! const next = JSON.stringify(lockfile, null, 2) + "\n";
//! if (params.frozenLockfile && !existing) throw new Error("Lockfile does not exist.");
//! let normalized;
//! if (existing) try { normalized = JSON.stringify(JSON.parse(existing), null, 2) + "\n"; } catch {}
//! if (!normalized || normalized !== next) {
//!     if (params.frozenLockfile) throw new Error("Lockfile does not match.");
//!     await writeFile(path, next);
//! }
//! ```
//!
//! Two properties of that are load-bearing and are why the gate below exists:
//!
//! - The comparison is **semantic**: the on-disk text is re-serialized before
//!   being compared, so key order and whitespace are not content (#563 landed
//!   the same rule on deacon's side as
//!   [`deacon_core::lockfile::lockfile_text_matches`]).
//! - `writeLockfile` is only reached from `generateFeaturesConfig`, which
//!   returns early when the configuration declares **no Features**. So a
//!   configuration with no `features` never consults the lockfile — measured at
//!   0.87.0: `build --frozen-lockfile` on `{"image": "debian:bookworm-slim"}`
//!   with no lockfile on disk exits **0**.

use anyhow::{Context, Result};
use deacon_core::lockfile::{
    Lockfile, LockfilePins, LockfileValidationResult, get_lockfile_path, lockfile_text_matches,
    read_lockfile, read_lockfile_pins, validate_lockfile_against_config, write_lockfile,
};
use deacon_core::strict::{StrictViolation, Strictness};
use std::io;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// Linux `EROFS` errno value — "Read-only file system". Checked by raw errno in
/// the best-effort write path because `io::ErrorKind::ReadOnlyFilesystem` was
/// stabilized in Rust 1.83 and this workspace's MSRV predates it.
#[cfg(unix)]
const EROFS: i32 = 30;

/// A `--frozen-lockfile` refusal: the reference's own sentence, and nothing
/// else, so it is the whole `message` of the `build`/`up` result (#990).
///
/// The reference throws `new Error('Lockfile does not exist.')` and
/// `new Error('Lockfile does not match.')` from `writeLockfile`
/// (`src/spec-configuration/lockfile.ts:64-81`, 0.93.0), and both subcommands
/// report an error's `message` as the result's `message`. deacon's longer
/// explanation (where the file was expected, which Features differ, how to fix
/// it) goes to stderr as a warning just before the refusal is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockfileRefusal {
    /// `--frozen-lockfile` with no lockfile on disk.
    DoesNotExist,
    /// `--frozen-lockfile` with a lockfile that is empty, not JSON, or says
    /// something resolution does not.
    DoesNotMatch,
}

impl LockfileRefusal {
    /// The reference's sentence.
    pub(crate) fn sentence(self) -> &'static str {
        match self {
            Self::DoesNotExist => "Lockfile does not exist.",
            Self::DoesNotMatch => "Lockfile does not match.",
        }
    }

    /// Log `explanation` on stderr, then return the refusal as an error.
    fn refuse(self, explanation: &str) -> anyhow::Error {
        warn!("{explanation}");
        anyhow::Error::new(self)
    }
}

impl std::fmt::Display for LockfileRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.sentence())
    }
}

impl std::error::Error for LockfileRefusal {}

/// What the CLI flags ask us to do with the lockfile.
///
/// `--no-lockfile` and `--frozen-lockfile` are rejected together at the CLI
/// tier (`bhv-lockfile-flags-mutually-exclusive`), so the two-flag pair only
/// ever names one of these three. [`LockfilePolicy::from_flags`] is still
/// defensive about the impossible combination and resolves it the way the
/// reference does — `noLockfile` is tested first, so it wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockfilePolicy {
    /// `--no-lockfile`: never read, compare or write the lockfile.
    Skip,
    /// `--frozen-lockfile`: the lockfile must already exist and must already
    /// say what resolution says. Never written.
    Frozen,
    /// Default: write the freshly-resolved lockfile next to the config.
    Write,
}

impl LockfilePolicy {
    /// Resolve the policy from the two CLI flags.
    pub(crate) fn from_flags(no_lockfile: bool, frozen_lockfile: bool) -> Self {
        if no_lockfile {
            Self::Skip
        } else if frozen_lockfile {
            Self::Frozen
        } else {
            Self::Write
        }
    }
}

/// Does this configuration declare any Features?
///
/// The reference reaches its lockfile policy only through
/// `generateFeaturesConfig`, which returns before touching the lockfile when
/// the user declared no Features. Local (`./…`) Features count: the reference's
/// early return keys off the *declared* set, and only the lockfile's CONTENT is
/// filtered to OCI / direct-tarball sources.
fn declares_features(config_features: &serde_json::Value) -> bool {
    config_features
        .as_object()
        .is_some_and(|obj| !obj.is_empty())
}

/// The `integrity` pins the on-disk lockfile imposes on this run's Feature
/// resolution — the read half of the lockfile contract (#571).
///
/// `--no-lockfile` means "do not READ", not merely "do not write": the
/// reference computes its lockfile as
/// `A.noLockfile ? {lockfile: undefined} : await fI(t)` and threads that
/// `undefined` into every Feature lookup, so a `--no-lockfile` run resolves by
/// tag and a tampered lockfile cannot fail it. Measured at oracle 0.87.0 on
/// `fx-upstream-lockfile-oci-integrity`: the same workspace that exits 1 on a
/// plain `build` exits 0 under `--no-lockfile`.
///
/// `--frozen-lockfile` is NOT a carve-out — the reference reads for pinning
/// under it exactly as it does by default; only the WRITE is suppressed.
pub(crate) async fn resolve_lockfile_pins(
    policy: LockfilePolicy,
    config_path: &Path,
) -> Result<LockfilePins> {
    if policy == LockfilePolicy::Skip {
        debug!("--no-lockfile set; resolution will not be pinned by the lockfile");
        return Ok(LockfilePins::default());
    }

    let lockfile_path = get_lockfile_path(config_path);
    let pins = read_lockfile_pins(&lockfile_path)
        .await
        .with_context(|| lockfile_read_failure_context(&lockfile_path))?
        .pins;
    if !pins.is_empty() {
        debug!(
            pinned = pins.len(),
            "Resolution is pinned by '{}'",
            lockfile_path.display()
        );
    }
    Ok(pins)
}

/// Read the lockfile the way resolution will pin from it, and hold what it reads
/// to the spec's shape (#1029) — the same check `outdated` makes of the same file.
///
/// The reference pins from whatever string `integrity` each entry records and
/// looks at nothing else, so a lockfile with no object `features`, an entry with
/// no `integrity` (that Feature installs unpinned), or an entry whose `version`,
/// `resolved` or `dependsOn` is not what `devcontainer-lockfile.md:22-34`
/// describes drives a build without a word. By default deacon does the same and
/// says so ONCE on stderr; under `--strict` the run fails here, before anything
/// is fetched. The pins themselves are never changed by this check.
///
/// Unparseable JSON and an `integrity` that is present but not a `sha256:`
/// digest stay errors in both modes (see [`read_lockfile_pins`]).
///
/// Called once per run — from [`ensure_lockfile_usable`] for `up` and `build`,
/// and by `features resolve-dependencies` — so the warning is not repeated when
/// resolution later reads the pins again through [`resolve_lockfile_pins`].
///
/// `failure_context` is what a failure to read or accept the file is reported
/// under, so each subcommand keeps the advice that fits its own flags.
pub(crate) async fn check_lockfile_shape(
    lockfile_path: &Path,
    strictness: Strictness,
    failure_context: &str,
) -> Result<LockfilePins> {
    let read = read_lockfile_pins(lockfile_path)
        .await
        .with_context(|| failure_context.to_string())?;
    if let Some(problem) = read.invalid {
        let tolerated = strictness.tolerate(format!(
            "ignoring what is invalid in '{}' and pinning from the `integrity` fields it does \
             record, as the reference does: {problem}",
            lockfile_path.display()
        ));
        if tolerated.is_err() {
            return Err(anyhow::Error::new(StrictViolation {
                message: format!("'{}': {problem}", lockfile_path.display()),
            })
            .context(failure_context.to_string()));
        }
    }
    Ok(read.pins)
}

/// The advice attached to every failure to READ a lockfile, so the two read
/// sites cannot describe the same file two different ways.
fn lockfile_read_failure_context(lockfile_path: &Path) -> String {
    format!(
        "Failed to read lockfile at '{}'. \
         The file may be corrupted or contain invalid JSON. \
         To regenerate it, remove the file and build again; \
         to ignore it for this run, pass --no-lockfile.",
        lockfile_path.display()
    )
}

/// Refuse, before anything is built, when the lockfile cannot be used.
///
/// Two refusals, one ordering. A lockfile that cannot be READ fails every
/// non-`--no-lockfile` run (its `integrity` pins resolution, so an unreadable
/// one is not a detail that can be skipped — measured at oracle 0.87.0: a
/// `.devcontainer-lock.json` that is not JSON exits 1 on a plain `build` and
/// builds nothing). A `--frozen-lockfile` run additionally needs the file to
/// exist and to name the Features the configuration declares.
///
/// The reference throws `Lockfile does not exist.` from the same pass that
/// resolves Features, i.e. before it builds the Feature-extended image, and
/// leaves the workspace untouched. Checking here rather than after the build
/// keeps that ordering: the user asked for "resolution must not change the
/// lockfile", and with no lockfile on disk there is nothing resolution could
/// agree with, so no image needs building to know the answer.
///
/// The id-set comparison against the declared Features is deacon's own earlier,
/// cheaper diagnostic — the reference only learns of a mismatch after
/// resolution computes digests, which deacon also still checks in
/// [`apply_lockfile_policy`]. Both report the upstream-aligned summary strings
/// (`Lockfile does not exist.` / `Lockfile does not match.`).
///
/// A no-op under [`LockfilePolicy::Skip`], and a no-op when the configuration
/// declares no Features (see [`declares_features`]) — the reference reaches its
/// lockfile pass only through `generateFeaturesConfig`, which returns first.
pub(crate) async fn ensure_lockfile_usable(
    policy: LockfilePolicy,
    config_path: &Path,
    config_features: &serde_json::Value,
    strictness: Strictness,
) -> Result<()> {
    if policy == LockfilePolicy::Skip || !declares_features(config_features) {
        return Ok(());
    }

    let lockfile_path = get_lockfile_path(config_path);

    // Readability first, and for every policy that reads: an unparseable
    // lockfile must not be discovered after an image has been built. A lockfile
    // that parses but is not spec-shaped warns here, or fails under `--strict`
    // (#1029).
    check_lockfile_shape(
        &lockfile_path,
        strictness,
        &lockfile_read_failure_context(&lockfile_path),
    )
    .await?;

    if policy != LockfilePolicy::Frozen {
        return Ok(());
    }

    info!(
        "Frozen lockfile mode enabled: validating features against '{}'",
        lockfile_path.display()
    );

    // An EMPTY lockfile is the reference's "initialize me" marker when the
    // lockfile is written, but under `--frozen-lockfile` it is a file whose
    // content cannot match: `writeLockfile` finds it present (an empty Buffer is
    // truthy), fails to parse it, and throws `Lockfile does not match.`.
    if let Ok(text) = tokio::fs::read_to_string(&lockfile_path).await {
        if text.trim().is_empty() {
            return Err(LockfileRefusal::DoesNotMatch.refuse(&format!(
                "The lockfile at '{}' is empty, so it cannot match the resolved Features. \
                 Run without --frozen-lockfile to fill it in, or run `deacon upgrade`.",
                lockfile_path.display()
            )));
        }
    }

    let lockfile = read_lockfile(&lockfile_path)
        .await
        .with_context(|| lockfile_read_failure_context(&lockfile_path))?;

    match validate_lockfile_against_config(lockfile.as_ref(), config_features, &lockfile_path) {
        LockfileValidationResult::Matched => {
            info!(
                "Lockfile validation passed: all features match '{}'",
                lockfile_path.display()
            );
            Ok(())
        }
        missing @ LockfileValidationResult::Missing { .. } => {
            Err(LockfileRefusal::DoesNotExist.refuse(&missing.format_error()))
        }
        other => Err(LockfileRefusal::DoesNotMatch.refuse(&other.format_error())),
    }
}

/// Apply the lockfile policy once the Features have been resolved.
///
/// - [`LockfilePolicy::Skip`]: do nothing at all — no read, no compare, no
///   write. Measured at 0.87.0: `--no-lockfile` leaves even a stale existing
///   lockfile byte-identical.
/// - [`LockfilePolicy::Frozen`]: compare the on-disk file to the freshly
///   resolved set **as documents** and fail with the upstream-aligned string if
///   they differ. Never writes.
/// - [`LockfilePolicy::Write`]: write the freshly resolved lockfile.
///
/// Returns the path written, or `None` when nothing was written (skipped,
/// frozen, or a read-only workspace).
///
/// On read-only workspaces (`EROFS`/`EACCES` on write) the write is downgraded
/// to a WARN so a read-only mount doesn't break the command. Frozen mode never
/// reaches that branch — it only reads — so the fallback is write-side only.
pub(crate) async fn apply_lockfile_policy(
    policy: LockfilePolicy,
    config_path: &Path,
    lockfile: &Lockfile,
) -> Result<Option<PathBuf>> {
    if policy == LockfilePolicy::Skip {
        debug!("--no-lockfile set; skipping lockfile write/compare");
        return Ok(None);
    }

    let lockfile_path = get_lockfile_path(config_path);

    if policy == LockfilePolicy::Frozen {
        compare_lockfile_frozen(&lockfile_path, lockfile).await?;
        return Ok(None);
    }

    write_lockfile_best_effort(&lockfile_path, lockfile).await
}

/// Frozen-mode comparison: compare the on-disk lockfile to the freshly-resolved
/// one **as documents**, not as bytes.
///
/// `--frozen-lockfile` asks "would resolution change what this file says?", and
/// key order, indentation and a trailing newline are serialisation choices
/// rather than content. Byte-comparing answered a different question and made
/// deacon reject every lockfile the reference CLI writes (#557); the reference
/// normalises before comparing for exactly this reason and carries the test
/// `frozen lockfile matches despite formatting differences`.
///
/// A missing file, unparseable text, or a genuine content difference all fail
/// with the upstream-aligned summary string.
async fn compare_lockfile_frozen(lockfile_path: &Path, lockfile: &Lockfile) -> Result<()> {
    let actual_text = match tokio::fs::read_to_string(lockfile_path).await {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(LockfileRefusal::DoesNotExist.refuse(&format!(
                "No lockfile at '{}'. Run without --frozen-lockfile to generate a lockfile, \
                 or generate one with `deacon upgrade`.",
                lockfile_path.display()
            )));
        }
        Err(e) => {
            return Err(anyhow::Error::from(e).context(format!(
                "Failed to read existing lockfile at '{}'",
                lockfile_path.display()
            )));
        }
    };

    if !lockfile_text_matches(&actual_text, lockfile) {
        return Err(LockfileRefusal::DoesNotMatch.refuse(&format!(
            "The on-disk lockfile at '{}' differs from the freshly-resolved feature set. \
             Run without --frozen-lockfile to update the lockfile, or run `deacon upgrade`.",
            lockfile_path.display()
        )));
    }

    info!(
        "Lockfile up-to-date: '{}' matches the resolved feature set",
        lockfile_path.display()
    );
    Ok(())
}

/// Best-effort write: succeeds normally, but downgrades EROFS/EACCES to WARN so
/// a read-only workspace (CI mount, read-only volume) doesn't break the
/// command. All other write errors propagate.
async fn write_lockfile_best_effort(
    lockfile_path: &Path,
    lockfile: &Lockfile,
) -> Result<Option<PathBuf>> {
    match write_lockfile(lockfile_path, lockfile, true).await {
        Ok(()) => {
            debug!("Wrote lockfile to '{}'", lockfile_path.display());
            Ok(Some(lockfile_path.to_path_buf()))
        }
        Err(e) => {
            let e = anyhow::Error::from(e);
            if is_readonly_fs_error(&e) {
                warn!(
                    path = %lockfile_path.display(),
                    error = %e,
                    "Lockfile write skipped (read-only workspace); continuing without persisting lockfile"
                );
                Ok(None)
            } else {
                Err(e).with_context(|| {
                    format!("Failed to write lockfile to '{}'", lockfile_path.display())
                })
            }
        }
    }
}

/// Inspect an anyhow error chain for an `io::Error` whose kind indicates a
/// read-only / permission-denied filesystem.
///
/// `EACCES` surfaces as `io::ErrorKind::PermissionDenied`. `EROFS` is checked
/// via `raw_os_error()` because the dedicated `ErrorKind::ReadOnlyFilesystem`
/// variant was stabilized in Rust 1.83 and our MSRV predates it.
fn is_readonly_fs_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let Some(io_err) = cause.downcast_ref::<io::Error>() else {
            return false;
        };
        if io_err.kind() == io::ErrorKind::PermissionDenied {
            return true;
        }
        #[cfg(unix)]
        {
            if io_err.raw_os_error() == Some(EROFS) {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::lockfile::{LockfileFeature, canonical_lockfile_json};
    use std::collections::HashMap;
    use tempfile::TempDir;

    /// `seed` is expanded to a full 64-hex digest — `write_lockfile` validates
    /// the integrity field's shape, so a short stand-in fails on the write path
    /// rather than on the thing under test.
    fn one_feature_lockfile(id: &str, version: &str, seed: char) -> Lockfile {
        let digest_hex: String = std::iter::repeat_n(seed, 64).collect();
        let mut features = HashMap::new();
        let repo = id.rsplit_once(':').map(|(r, _)| r).unwrap_or(id);
        features.insert(
            id.to_string(),
            LockfileFeature {
                version: version.to_string(),
                resolved: format!("{}@sha256:{}", repo, digest_hex),
                integrity: format!("sha256:{}", digest_hex),
                depends_on: None,
            },
        );
        Lockfile { features }
    }

    fn config_path_in(tmp: &TempDir) -> PathBuf {
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        config_path
    }

    #[test]
    fn policy_resolves_from_flags() {
        assert_eq!(
            LockfilePolicy::from_flags(false, false),
            LockfilePolicy::Write
        );
        assert_eq!(
            LockfilePolicy::from_flags(false, true),
            LockfilePolicy::Frozen
        );
        assert_eq!(
            LockfilePolicy::from_flags(true, false),
            LockfilePolicy::Skip
        );
        // The CLI rejects the pair, but the reference tests `noLockfile` first
        // and so does this.
        assert_eq!(LockfilePolicy::from_flags(true, true), LockfilePolicy::Skip);
    }

    /// The gate the reference gets for free by only reaching its lockfile
    /// policy from `generateFeaturesConfig`: a configuration with no Features
    /// never consults the lockfile, so `--frozen-lockfile` cannot fail on one.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_precheck_is_a_noop_without_features() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);

        ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &serde_json::json!({}),
            Strictness::Reference,
        )
        .await
        .expect("featureless config must not require a lockfile");

        ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &serde_json::Value::Null,
            Strictness::Reference,
        )
        .await
        .expect("absent features must not require a lockfile");
    }

    /// …but a configuration that DOES declare a Feature is refused before
    /// anything is built, with the upstream string.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_precheck_refuses_missing_lockfile_when_features_declared() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);

        let err = ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &serde_json::json!({ "ghcr.io/devcontainers/features/git:1": {} }),
            Strictness::Reference,
        )
        .await
        .expect_err("frozen + missing lockfile must refuse");
        let msg = format!("{:#}", err);
        assert!(
            msg.contains("Lockfile does not exist."),
            "expected the upstream summary, got: {msg}"
        );
        assert!(
            !get_lockfile_path(&config_path).exists(),
            "the refusal must not create the lockfile it refused over"
        );
    }

    /// #990: the refusal is the reference's bare sentence, typed so the error
    /// documents can carry it verbatim — not a sentence wrapped in deacon's own
    /// explanation.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_refusals_are_the_reference_sentences() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let features = serde_json::json!({ "ghcr.io/devcontainers/features/git:1": {} });

        let err = ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &features,
            Strictness::Reference,
        )
        .await
        .expect_err("missing");
        assert_eq!(err.to_string(), "Lockfile does not exist.");
        assert_eq!(
            err.downcast_ref::<LockfileRefusal>(),
            Some(&LockfileRefusal::DoesNotExist)
        );

        // An empty file is present, so it does not "not exist": it cannot match.
        for empty in ["", "\n", "  \n"] {
            std::fs::write(get_lockfile_path(&config_path), empty).unwrap();
            let err = ensure_lockfile_usable(
                LockfilePolicy::Frozen,
                &config_path,
                &features,
                Strictness::Reference,
            )
            .await
            .expect_err("empty");
            assert_eq!(err.to_string(), "Lockfile does not match.", "{empty:?}");
            assert_eq!(
                std::fs::read_to_string(get_lockfile_path(&config_path)).unwrap(),
                empty,
                "a frozen refusal must not touch the file"
            );
        }

        // A lockfile that pins some other Feature: the declared one is missing from it.
        std::fs::write(
            get_lockfile_path(&config_path),
            canonical_lockfile_json(&one_feature_lockfile(
                "ghcr.io/devcontainers/features/node:1",
                "1.0.0",
                'a',
            ))
            .unwrap(),
        )
        .unwrap();
        let err = ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &features,
            Strictness::Reference,
        )
        .await
        .expect_err("unpinned Feature");
        assert!(err.downcast_ref::<LockfileRefusal>().is_some(), "{err:#}");
    }

    /// A local (`./…`) Feature counts toward the gate: the reference's early
    /// return keys off the DECLARED set, and only the lockfile's content is
    /// filtered to OCI / tarball sources.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_precheck_counts_local_features() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);

        let err = ensure_lockfile_usable(
            LockfilePolicy::Frozen,
            &config_path,
            &serde_json::json!({ "./features/local": {} }),
            Strictness::Reference,
        )
        .await
        .expect_err("a declared local Feature still requires the lockfile to exist");
        assert!(format!("{:#}", err).contains("Lockfile does not exist."));
    }

    /// `--no-lockfile` short-circuits both halves: no refusal, no write.
    #[tokio::test(flavor = "current_thread")]
    async fn skip_policy_does_no_io_at_all() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let lockfile = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.0.0", 'a');

        ensure_lockfile_usable(
            LockfilePolicy::Skip,
            &config_path,
            &serde_json::json!({ "ghcr.io/devcontainers/features/git:1": {} }),
            Strictness::Reference,
        )
        .await
        .expect("skip policy never refuses");

        let written = apply_lockfile_policy(LockfilePolicy::Skip, &config_path, &lockfile)
            .await
            .expect("skip policy never fails");
        assert!(written.is_none());
        assert!(
            !get_lockfile_path(&config_path).exists(),
            "--no-lockfile must not write the lockfile to disk"
        );
    }

    /// `--no-lockfile` also leaves an EXISTING lockfile untouched — measured at
    /// oracle 0.87.0 with a deliberately stale file, which came back
    /// byte-identical.
    #[tokio::test(flavor = "current_thread")]
    async fn skip_policy_leaves_an_existing_lockfile_untouched() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let lockfile_path = get_lockfile_path(&config_path);
        let stale = "{\"features\":{\"stale\":{\"version\":\"0.0.0\",\"resolved\":\"x\",\"integrity\":\"y\"}}}";
        std::fs::write(&lockfile_path, stale).unwrap();

        let fresh = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.0.0", 'b');
        apply_lockfile_policy(LockfilePolicy::Skip, &config_path, &fresh)
            .await
            .expect("skip policy never fails");

        assert_eq!(
            std::fs::read_to_string(&lockfile_path).unwrap(),
            stale,
            "--no-lockfile must not rewrite an existing lockfile"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn write_policy_writes_canonical_bytes() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let lockfile = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.3.2", 'c');

        let written = apply_lockfile_policy(LockfilePolicy::Write, &config_path, &lockfile)
            .await
            .expect("write policy")
            .expect("a path is reported");
        assert_eq!(written, get_lockfile_path(&config_path));
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            canonical_lockfile_json(&lockfile).expect("canonicalize"),
        );
    }

    /// Frozen mode accepts a lockfile whose CONTENT matches even when its
    /// serialization differs (#563's rule, now shared with `build`).
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_policy_matches_despite_formatting_differences() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let lockfile = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.3.2", 'd');

        // Re-serialize compactly with no trailing newline: same document,
        // different bytes.
        let compact = serde_json::to_string(&lockfile).unwrap();
        std::fs::write(get_lockfile_path(&config_path), compact).unwrap();

        apply_lockfile_policy(LockfilePolicy::Frozen, &config_path, &lockfile)
            .await
            .expect("formatting is not content");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn frozen_policy_rejects_a_different_document() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        let on_disk = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.3.2", 'e');
        std::fs::write(
            get_lockfile_path(&config_path),
            canonical_lockfile_json(&on_disk).unwrap(),
        )
        .unwrap();

        let resolved = one_feature_lockfile("ghcr.io/devcontainers/features/git:1", "1.3.8", 'f');
        let err = apply_lockfile_policy(LockfilePolicy::Frozen, &config_path, &resolved)
            .await
            .expect_err("a changed resolution must be refused");
        assert!(format!("{:#}", err).contains("Lockfile does not match."));
    }

    #[test]
    fn is_readonly_filesystem_error_detects_permission_denied() {
        // EACCES surfaces as PermissionDenied — the most common cause of
        // a "can't write the lockfile" path on container CI mounts.
        let inner = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let err: anyhow::Error = anyhow::anyhow!(inner).context("write failed");
        assert!(is_readonly_fs_error(&err));
    }

    #[test]
    fn is_readonly_filesystem_error_ignores_unrelated_io_errors() {
        // Other IO errors (NotFound, BrokenPipe, etc.) must propagate —
        // downgrading them all would hide real bugs.
        let inner = std::io::Error::from(std::io::ErrorKind::NotFound);
        let err: anyhow::Error = anyhow::anyhow!(inner).context("read failed");
        assert!(!is_readonly_fs_error(&err));
    }

    #[test]
    fn is_readonly_filesystem_error_ignores_non_io_errors() {
        let err = anyhow::anyhow!("not an io error");
        assert!(!is_readonly_fs_error(&err));
    }

    // ---- the READ half: `integrity` pins (#571) --------------------------

    /// `--no-lockfile` means "do not READ". The reference threads
    /// `A.noLockfile ? {lockfile: undefined} : await fI(t)` into every Feature
    /// lookup, so a `--no-lockfile` run resolves by tag and cannot be failed by
    /// a lockfile — not even one that is not JSON.
    #[tokio::test(flavor = "current_thread")]
    async fn no_lockfile_neither_pins_nor_reads() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        tokio::fs::write(get_lockfile_path(&config_path), "{ not json")
            .await
            .unwrap();

        assert!(
            resolve_lockfile_pins(LockfilePolicy::Skip, &config_path)
                .await
                .unwrap()
                .is_empty()
        );
        ensure_lockfile_usable(
            LockfilePolicy::Skip,
            &config_path,
            &serde_json::json!({ "ghcr.io/devcontainers/features/git:1": {} }),
            Strictness::Reference,
        )
        .await
        .expect("--no-lockfile must not read the lockfile at all");
    }

    /// The default path DOES read, so an unusable lockfile is refused before
    /// anything is built rather than discovered after an image exists.
    #[tokio::test(flavor = "current_thread")]
    async fn a_lockfile_that_cannot_be_read_refuses_the_default_build() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        tokio::fs::write(get_lockfile_path(&config_path), "{ not json")
            .await
            .unwrap();

        let err = ensure_lockfile_usable(
            LockfilePolicy::Write,
            &config_path,
            &serde_json::json!({ "ghcr.io/devcontainers/features/git:1": {} }),
            Strictness::Reference,
        )
        .await
        .expect_err("an unparseable lockfile must refuse");
        let msg = format!("{:#}", err);
        assert!(msg.contains("Failed to read lockfile"), "got: {msg}");
    }

    /// …but only once Features are declared, for the same reason the frozen
    /// gate is scoped that way: the reference never reaches its lockfile pass.
    #[tokio::test(flavor = "current_thread")]
    async fn an_unreadable_lockfile_is_irrelevant_without_features() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        tokio::fs::write(get_lockfile_path(&config_path), "{ not json")
            .await
            .unwrap();

        ensure_lockfile_usable(
            LockfilePolicy::Write,
            &config_path,
            &serde_json::json!({}),
            Strictness::Reference,
        )
        .await
        .expect("featureless config never consults the lockfile");
    }

    /// `--frozen-lockfile` is not a carve-out from the READ — the reference
    /// pins under it exactly as it does by default; only the WRITE is
    /// suppressed.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_still_pins() {
        let tmp = TempDir::new().unwrap();
        let config_path = config_path_in(&tmp);
        tokio::fs::write(
            get_lockfile_path(&config_path),
            r#"{"features":{"ghcr.io/devcontainers/features/git:1":{
                 "version":"1.3.2",
                 "resolved":"ghcr.io/devcontainers/features/git@sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d",
                 "integrity":"sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d"}}}"#,
        )
        .await
        .unwrap();

        for policy in [LockfilePolicy::Frozen, LockfilePolicy::Write] {
            let pins = resolve_lockfile_pins(policy, &config_path).await.unwrap();
            assert_eq!(
                pins.pin_for("ghcr.io/devcontainers/features/git:1"),
                Some("sha256:63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d"),
                "{policy:?} must pin"
            );
        }
    }

    // ---- spec-shape check on the pin read (#1029) -------------------------
    //
    // Default mode tolerates (warns once) and pins exactly what it pinned
    // before; strict mode refuses before anything is fetched. A valid lockfile
    // passes STRICT, which proves the tolerance is never reached for it — and so
    // that default mode prints no warning for it, as both modes take the same
    // branch up to the `tolerate` call.

    const GIT: &str = "ghcr.io/devcontainers/features/git:1";

    fn git_features() -> serde_json::Value {
        serde_json::json!({ GIT: {} })
    }

    async fn gate(
        config_path: &Path,
        features: &serde_json::Value,
        strictness: Strictness,
    ) -> Result<()> {
        ensure_lockfile_usable(LockfilePolicy::Write, config_path, features, strictness).await
    }

    /// Write `text` as the lockfile next to a fresh config, and return the config path.
    fn lockfile_workspace(tmp: &TempDir, text: &str) -> PathBuf {
        let config_path = config_path_in(tmp);
        std::fs::write(get_lockfile_path(&config_path), text).unwrap();
        config_path
    }

    fn valid_lockfile_text(id: &str) -> String {
        canonical_lockfile_json(&one_feature_lockfile(id, "1.3.2", 'a')).unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_valid_lockfile_passes_both_modes() {
        let tmp = TempDir::new().unwrap();
        let config_path = lockfile_workspace(&tmp, &valid_lockfile_text(GIT));
        for strictness in [Strictness::Reference, Strictness::Strict] {
            gate(&config_path, &git_features(), strictness)
                .await
                .unwrap_or_else(|e| panic!("{strictness:?}: {e:#}"));
        }
    }

    /// Not JSON stays an error in BOTH modes, as it is on the reference.
    #[tokio::test(flavor = "current_thread")]
    async fn a_malformed_lockfile_fails_both_modes() {
        let tmp = TempDir::new().unwrap();
        let config_path = lockfile_workspace(&tmp, "{ not json");
        for strictness in [Strictness::Reference, Strictness::Strict] {
            let err = gate(&config_path, &git_features(), strictness)
                .await
                .expect_err("not JSON");
            assert!(
                !format!("{err:#}").contains("strict mode"),
                "{strictness:?}: not a strict-only refusal: {err:#}"
            );
        }
    }

    /// Parses, but is not the spec's shape: tolerated by default, refused under
    /// `--strict` with the file and the problem named.
    #[tokio::test(flavor = "current_thread")]
    async fn a_lockfile_that_is_not_spec_shaped_is_refused_only_under_strict() {
        let digest = format!("sha256:{}", "a".repeat(64));
        for (text, says) in [
            ("{}".to_string(), "has no `features` member"),
            (r#"{"features":[]}"#.to_string(), "not an object"),
            (
                format!(
                    r#"{{"features":{{"{GIT}":{{"version":"1.3.2","resolved":"ghcr.io/devcontainers/features/git@{digest}"}}}}}}"#
                ),
                "has no `integrity`",
            ),
            (
                format!(
                    r#"{{"features":{{"{GIT}":{{"version":"1.3.2","resolved":"x","integrity":"{digest}"}}}}}}"#
                ),
                "Invalid resolved field",
            ),
            (
                format!(
                    r#"{{"features":{{"{GIT}":{{"resolved":"ghcr.io/devcontainers/features/git@{digest}","integrity":"{digest}"}}}}}}"#
                ),
                "version",
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            let config_path = lockfile_workspace(&tmp, &text);
            gate(&config_path, &git_features(), Strictness::Reference)
                .await
                .unwrap_or_else(|e| panic!("default mode must tolerate {text}: {e:#}"));
            let err = gate(&config_path, &git_features(), Strictness::Strict)
                .await
                .expect_err(&text);
            let msg = format!("{err:#}");
            assert!(msg.contains(says), "{text}: {msg}");
            assert!(msg.contains("rejected because strict mode is on"), "{msg}");
            assert!(
                msg.contains(&get_lockfile_path(&config_path).display().to_string()),
                "the file is named: {msg}"
            );
        }
    }

    /// An `integrity` that is present but not a digest stays an error in both
    /// modes (it would be interpolated into a registry URL).
    #[tokio::test(flavor = "current_thread")]
    async fn an_invalid_integrity_fails_both_modes() {
        let tmp = TempDir::new().unwrap();
        let config_path = lockfile_workspace(
            &tmp,
            &format!(
                r#"{{"features":{{"{GIT}":{{"version":"1.3.2","resolved":"ghcr.io/devcontainers/features/git@sha256:y","integrity":"../../etc/passwd"}}}}}}"#
            ),
        );
        for strictness in [Strictness::Reference, Strictness::Strict] {
            let err = gate(&config_path, &git_features(), strictness)
                .await
                .expect_err("a non-digest integrity");
            assert!(
                format!("{err:#}").contains("Invalid integrity field"),
                "{strictness:?}: {err:#}"
            );
        }
    }

    /// A lockfile whose entries do not match the configuration is NOT a
    /// mistake outside `--frozen-lockfile`: it is what the lockfile looks like
    /// right after a Feature is added, and the run rewrites it. Strict mode
    /// leaves that to `--frozen-lockfile` rather than turning every Feature
    /// addition into a refusal.
    #[tokio::test(flavor = "current_thread")]
    async fn a_valid_lockfile_that_does_not_match_the_config_passes_both_modes() {
        let tmp = TempDir::new().unwrap();
        let config_path = lockfile_workspace(
            &tmp,
            &valid_lockfile_text("ghcr.io/devcontainers/features/node:1"),
        );
        for strictness in [Strictness::Reference, Strictness::Strict] {
            gate(&config_path, &git_features(), strictness)
                .await
                .unwrap_or_else(|e| panic!("{strictness:?}: {e:#}"));
        }
    }

    /// Default mode pins exactly what it pinned before: the valid entry, and
    /// nothing for the entry with no `integrity`.
    #[tokio::test(flavor = "current_thread")]
    async fn default_mode_pins_are_unchanged_by_the_check() {
        let tmp = TempDir::new().unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        let config_path = lockfile_workspace(
            &tmp,
            &format!(
                r#"{{"features":{{"{GIT}":{{"version":"1.3.2","resolved":"ghcr.io/devcontainers/features/git@{digest}","integrity":"{digest}"}},"ghcr.io/x/y/z:1":{{"version":"1.0.0"}}}}}}"#
            ),
        );
        let lockfile_path = get_lockfile_path(&config_path);
        let checked = check_lockfile_shape(&lockfile_path, Strictness::Reference, "ctx")
            .await
            .unwrap();
        let resolved = resolve_lockfile_pins(LockfilePolicy::Write, &config_path)
            .await
            .unwrap();
        assert_eq!(checked, resolved);
        assert_eq!(checked.len(), 1);
        assert_eq!(checked.pin_for(GIT), Some(digest.as_str()));
        assert_eq!(checked.pin_for("ghcr.io/x/y/z:1"), None);
        assert!(
            check_lockfile_shape(&lockfile_path, Strictness::Strict, "ctx")
                .await
                .is_err()
        );
    }

    /// `--no-lockfile` never reads, so it never checks either — in strict mode too.
    #[tokio::test(flavor = "current_thread")]
    async fn no_lockfile_skips_the_check_under_strict() {
        let tmp = TempDir::new().unwrap();
        let config_path = lockfile_workspace(&tmp, "{}");
        ensure_lockfile_usable(
            LockfilePolicy::Skip,
            &config_path,
            &git_features(),
            Strictness::Strict,
        )
        .await
        .expect("--no-lockfile does not read the lockfile");
    }
}

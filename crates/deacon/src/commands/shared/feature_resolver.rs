//! Shared feature resolution.
//!
//! Resolves the features declared in a `DevContainerConfig` into an ordered
//! `Vec<ResolvedFeature>` (full metadata included), honoring local paths
//! (`./`, `../` — an absolute path is rejected per #495) and OCI
//! references, then applies dependency / install
//! order resolution. This is the common primitive behind `read-configuration`
//! (which groups the result by registry) and `run-user-commands` (which feeds
//! it to `aggregate_lifecycle_commands` for feature-contributed lifecycle
//! hooks).

use anyhow::{Context, Result};
use futures::stream::{self, StreamExt, TryStreamExt};
use std::path::{Path, PathBuf};

use deacon_core::config::DevContainerConfig;
use deacon_core::feature_ref::{
    GithubReleaseFeatureRef, RemoteFeatureSource, canonicalize_user_feature_id,
    classify_remote_feature_id,
};
use deacon_core::features::{
    FeatureDependencyResolver, OptionsForm, ResolvedFeature, canonical_feature_id,
    options_from_json, parse_feature_metadata, resolve_local_feature_dir,
};
use deacon_core::oci::{FeatureFetcher, FeatureRef, HttpClient};
use deacon_core::registry_parser::parse_registry_reference;
use tracing::debug;

/// How many Feature fetches run at once. Fetches are network-bound (a manifest
/// GET and a layer GET each), so overlapping them is where the time goes; the
/// bound keeps a configuration with dozens of Features from opening dozens of
/// registry connections at once. Shared by `up`/`build` staging and by every
/// resolution pass here and in `read-configuration`.
pub(crate) const FEATURE_FETCH_CONCURRENCY: usize = 8;

/// Resolve several `(id, value)` Feature references with [`resolve_one_feature`],
/// at most [`FEATURE_FETCH_CONCURRENCY`] at a time, returning them in INPUT order.
///
/// Concurrency changes only when the network work happens, never the result:
/// the outcomes come back in input order and the first error in that order is
/// the one returned, which is the error the one-at-a-time loop reported. The
/// fetcher is safe to share (see `up`'s `fetch_features_concurrently`).
pub(crate) async fn resolve_features_concurrently<'a, C, I>(
    entries: I,
    config_dir: &Path,
    workspace_root: &Path,
    fetcher: &FeatureFetcher<C>,
) -> Result<Vec<ResolvedFeature>>
where
    C: HttpClient,
    I: IntoIterator<Item = (&'a str, &'a serde_json::Value)>,
{
    stream::iter(entries)
        .map(|(feature_id, feature_value)| {
            resolve_one_feature(
                feature_id,
                feature_value,
                config_dir,
                workspace_root,
                fetcher,
            )
        })
        .buffered(FEATURE_FETCH_CONCURRENCY)
        .try_collect()
        .await
}

/// Resolve a single feature reference (local `./`, `../`, or OCI) plus its
/// option value into a `ResolvedFeature`. Shared by the declared-feature loop
/// and the transitive-`dependsOn` closure in [`resolve_features_ordered`], and
/// reused by `read-configuration` to resolve its own `dependsOn` closure.
///
/// An absolute path is still classified as local so that
/// `resolve_local_feature_dir` rejects it with the spec citation and the
/// migration (#495), rather than an OCI parse failure.
pub(crate) async fn resolve_one_feature<C: HttpClient>(
    feature_id: &str,
    feature_value: &serde_json::Value,
    config_dir: &Path,
    workspace_root: &Path,
    fetcher: &FeatureFetcher<C>,
) -> Result<ResolvedFeature> {
    let is_local = feature_id.starts_with("./")
        || feature_id.starts_with("../")
        || feature_id.starts_with('/');

    let (canonical_id, source_string, metadata) = if is_local {
        let canonical_path = resolve_local_feature_dir(feature_id, config_dir, workspace_root)?;
        let metadata_path = canonical_path.join("devcontainer-feature.json");
        if !metadata_path.exists() {
            anyhow::bail!(
                "Local feature at '{}' is missing devcontainer-feature.json (resolved from '{}' relative to {})",
                canonical_path.display(),
                feature_id,
                config_dir.display()
            );
        }
        let metadata = parse_feature_metadata(&metadata_path).map_err(|e| {
            anyhow::anyhow!(
                "Failed to parse local feature metadata at '{}': {}",
                metadata_path.display(),
                e
            )
        })?;
        // #1027: the folder name must match the id, and the folder must hold install.sh.
        deacon_core::feature_strict::check_local_feature_layout(
            feature_id,
            &canonical_path,
            &metadata,
            fetcher.strictness(),
        )?;
        let canonical_id = format!("local:{}", canonical_path.display());
        (canonical_id, feature_id.to_string(), metadata)
    } else if let RemoteFeatureSource::DirectTarball(tarball) =
        classify_remote_feature_id(feature_id)?
    {
        // A direct tarball (#992). The reference's dependency pass downloads it
        // (`containerFeaturesOrder.ts` reads its metadata), so this does too, by
        // URL, unpinned — resolution here is not pinned by the lockfile (see below).
        let downloaded = fetcher
            .fetch_direct_tarball(&tarball, None)
            .await
            .with_context(|| format!("Failed to fetch feature '{}'", feature_id))?;
        (
            direct_tarball_install_key(&tarball),
            feature_id.to_string(),
            downloaded.metadata,
        )
    } else if let RemoteFeatureSource::GithubRelease(release) =
        classify_remote_feature_id(feature_id)?
    {
        // The deprecated GitHub Releases form (#1012). Classified, warned about (or
        // refused under `--strict`), and NOT downloaded: the reference's
        // dependency pass reads no metadata for it (the `Legacy` arm of
        // `containerFeaturesOrder.ts`), so `features resolve-dependencies` succeeds
        // for one whose release does not exist. `up`/`build` download it in their
        // own staging pass.
        fetcher.acknowledge_github_release(&release)?;
        (
            github_release_install_key(&release),
            feature_id.to_string(),
            // No metadata at all, as the reference has none here: no `aliases` in the
            // `resolve-dependencies` graph node, no dependencies to follow.
            deacon_core::features::FeatureMetadata::default(),
        )
    } else {
        let canonical_ref = canonicalize_user_feature_id(feature_id)?;
        let (registry_url, namespace, name, tag) = parse_registry_reference(&canonical_ref)?;
        let feature_ref = FeatureRef::new(registry_url, namespace, name, tag);
        let downloaded = fetcher
            .fetch_feature(&feature_ref)
            .await
            .with_context(|| format!("Failed to fetch feature '{}'", feature_id))?;
        // The canonical id is the TAG-BEARING reference, not the Feature's metadata id.
        // A `features` map may declare one Feature at two versions, which the spec
        // defines as two distinct Features that both install
        // (`feature-dependencies.md` §Definition: Feature Equality, §Feature authorship);
        // keying on the metadata id — `"git"` for both — collapsed them into one node of
        // the dependency graph and dropped the second (#430). The Feature's OWN id is
        // still reported from `metadata.id`; this field is the graph key.
        (
            feature_ref.reference(),
            feature_ref.reference(),
            downloaded.metadata,
        )
    };

    Ok(ResolvedFeature {
        id: canonical_id,
        source: source_string,
        options: options_from_json(feature_value),
        options_form: OptionsForm::of(feature_value),
        metadata,
    })
}

/// Process each `overrideFeatureInstallOrder` entry that names no resolved
/// Feature the way the reference does before it ignores it (#1035).
///
/// The reference turns every entry into a temporary node and runs it through
/// `processFeature` (`applyOverrideFeatureInstallOrder`,
/// `src/spec-configuration/containerFeaturesOrder.ts:322-325`), which for an OCI
/// reference fetches its manifest and for a local path only parses it. An entry
/// it cannot process fails the build with the reference's own sentence; one it
/// can process but that matches no Feature is ignored, which
/// [`FeatureDependencyResolver::resolve`] does (warning, or refusing under
/// strict mode). Local paths and the deprecated GitHub Releases form are not
/// fetched here.
pub(crate) async fn process_unmatched_override_entries<C: HttpClient>(
    resolver: &FeatureDependencyResolver,
    features: &[ResolvedFeature],
    fetcher: &FeatureFetcher<C>,
) -> Result<()> {
    for entry in resolver.unmatched_override_entries(features) {
        if entry.starts_with("./") || entry.starts_with("../") || entry.starts_with('/') {
            continue;
        }
        let could_not_process = || {
            anyhow::anyhow!(
                "Feature '{entry}' in 'overrideFeatureInstallOrder' could not be processed."
            )
        };
        match classify_remote_feature_id(&entry) {
            Ok(RemoteFeatureSource::GithubRelease(_)) => continue,
            Ok(_) => {}
            Err(_) => return Err(could_not_process()),
        }
        let canonical_ref =
            canonicalize_user_feature_id(&entry).map_err(|_| could_not_process())?;
        let (registry_url, namespace, name, tag) =
            parse_registry_reference(&canonical_ref).map_err(|_| could_not_process())?;
        let feature_ref = FeatureRef::new(registry_url, namespace, name, tag);
        fetcher.get_manifest(&feature_ref).await.map_err(|err| {
            debug!(entry = %entry, error = %err, "override entry manifest fetch failed");
            could_not_process()
        })?;
    }
    Ok(())
}

/// Install-key prefix for a deprecated GitHub Releases Feature (#1012), the
/// counterpart of `local:` for a local one. What follows it is the `features`
/// key as written, so `canonical_feature_id` reduces it to the key without its
/// `@tag` — the reference's `userFeatureIdWithoutVersion`, which is how it
/// compares two such Features.
pub(crate) const GITHUB_RELEASE_KEY_PREFIX: &str = "github-release:";

/// The install key of a GitHub Releases Feature.
pub(crate) fn github_release_install_key(release: &GithubReleaseFeatureRef) -> String {
    format!("{GITHUB_RELEASE_KEY_PREFIX}{}", release.user_feature_id)
}

/// Is `install_key` a GitHub Releases Feature's?
pub(crate) fn is_github_release_install_key(install_key: &str) -> bool {
    install_key.starts_with(GITHUB_RELEASE_KEY_PREFIX)
}

/// A placeholder [`FeatureRef`] for a GitHub Releases Feature, for the APIs that
/// key on one. Never fetched from: it names no registry.
pub(crate) fn github_release_placeholder_ref(release: &GithubReleaseFeatureRef) -> FeatureRef {
    FeatureRef::new(
        "github.com".to_string(),
        format!("{}/{}", release.owner, release.repo),
        release.id.clone(),
        release.tag.clone(),
    )
}

/// Install-key prefix for a Feature referenced by a direct `https://` tarball
/// URL (#992). What follows it is the URL as the reference serializes it, which
/// is also the lockfile's `resolved`.
pub(crate) const DIRECT_TARBALL_KEY_PREFIX: &str = "direct-tarball:";

/// The install key of a direct tarball Feature.
pub(crate) fn direct_tarball_install_key(
    tarball: &deacon_core::feature_ref::DirectTarballFeatureRef,
) -> String {
    format!("{DIRECT_TARBALL_KEY_PREFIX}{}", tarball.tarball_uri)
}

/// Is `install_key` a direct tarball Feature's? Returns the tarball URL.
pub(crate) fn direct_tarball_uri_of_install_key(install_key: &str) -> Option<&str> {
    install_key.strip_prefix(DIRECT_TARBALL_KEY_PREFIX)
}

/// A placeholder [`FeatureRef`] for a direct tarball Feature, for the APIs that
/// key on one. Never fetched from: it names no registry.
pub(crate) fn direct_tarball_placeholder_ref(
    tarball: &deacon_core::feature_ref::DirectTarballFeatureRef,
) -> FeatureRef {
    FeatureRef::new(
        "tarball".to_string(),
        "https".to_string(),
        tarball.id.clone(),
        None,
    )
}

/// Is this exact Feature — same resource AND same option set — already in the set?
///
/// `feature-dependencies.md` §(B1) skips a `dependsOn` target only "if the **exact**
/// Feature (see Feature Equality) has already been added", and §Definition: Feature
/// Equality makes the options part of that identity. So two `dependsOn` references to one
/// Feature with different options are two instances that both install (#489), while
/// identical option sets still collapse to one (measured against oracle 0.87.0).
///
/// The resource half stays the TAG-LESS name, per #430: a hard dependency is written
/// without a pin more often than not, and a user who declared that Feature at a specific
/// version has already satisfied it.
pub(crate) fn same_feature_already_resolved(
    resolved: &[ResolvedFeature],
    candidate: &ResolvedFeature,
) -> bool {
    let resource = canonical_feature_id(&candidate.id);
    let options = candidate.option_set();
    resolved
        .iter()
        .any(|f| canonical_feature_id(&f.id) == resource && f.option_set() == options)
}

/// Resolve `config.features` into install-ordered `ResolvedFeature`s.
///
/// - Local feature ids (`./`, `../`, absolute) are read from disk relative to
///   `config_dir`; OCI ids are fetched via `fetcher`.
/// - Returns an empty vec when no features are declared.
/// - **Fails fast**: any unresolvable feature (missing local path, missing
///   `devcontainer-feature.json`, OCI fetch error, dependency cycle) is
///   propagated with context rather than silently dropped.
///
/// **Not pinned by the lockfile — and that MATCHES the reference.** The install
/// path resolves Features at the digest `.devcontainer-lock.json` records (#571,
/// `up::features_build::resolve_and_stage_features`); this reader resolves by
/// tag. That asymmetry was recorded as a suspected gap when #571 landed, on the
/// premise that "the reference threads its lockfile through the same
/// `generateFeaturesConfig` for every subcommand". That premise is FALSE, and
/// the correction is measured rather than reasoned.
///
/// TRANSCRIBED from the pinned oracle's bundle (`@devcontainers/cli@0.87.0`,
/// `dist/spec-node/devContainersSpecCLI.js`). `read-configuration` (`Q5`) builds
/// its `featuresConfiguration` through a dedicated helper, `lu`, which
/// hard-codes the opt-out:
///
/// ```js
/// async function lu(A,e,t,i,r,n){ … return UQ({extensionPath:i,cacheFolder:Q,cwd:g,
///   output:s,env:C,skipFeatureAutoMapping:r,platform:I,noLockfile:!0},E,t,n)}
/// ```
///
/// and `UQ` (`generateFeaturesConfig`) is where the pin would otherwise be read:
///
/// ```js
/// let {lockfile:C} = A.noLockfile ? {lockfile:void 0} : await fI(t),
///     I = async a => await yI(A,s,n,a,C);
/// ```
///
/// So the reference does not merely *fail* to pin `read-configuration` — it
/// passes `noLockfile: true` on purpose, and resolution there is by tag.
/// `run-user-commands` (`C5`) never builds a `featuresConfig` at all: it calls
/// `Tr(IA,ZA,void 0,GA,X)` and takes Feature metadata from the container's own
/// `devcontainer.metadata` image label, which is already the pinned record of
/// what was installed. deacon reproduces that skip via `#527`
/// (`MetadataComposition::suppresses_caller_features`).
///
/// MEASURED at oracle 0.87.0 on a workspace declaring the floating
/// `ghcr.io/devcontainers/features/git:1` with a `devcontainer-lock.json`
/// pinning it to 1.3.2's digest
/// (`sha256:63c96e8a…4846014d`), the shape #571 used:
///
/// - `devcontainer outdated` reports `"current":"1.3.2"` — the lockfile is
///   well-formed, correctly keyed and recognised at that path.
/// - `devcontainer build` leaves the lockfile byte-identical at 1.3.2 — the
///   INSTALL path is pinned.
/// - `devcontainer read-configuration --include-features-configuration` reports
///   `"version":"1.3.8"` and `manifestDigest: sha256:fd75977d…` — the live tag,
///   NOT the pin. deacon reports 1.3.8 from the same workspace. Identical.
///
/// The sharpest form: on `parity/fixtures/fx-upstream-lockfile-oci-integrity`,
/// whose lockfile `integrity` is deliberately corrupt and where `build` exits 1
/// on both CLIs, `read-configuration` exits **0** on both.
///
/// Pinning this reader would therefore CREATE a divergence, not close one.
// Only reachable through `full`-gated CLI dispatch (e.g. run-user-commands), so
// it is dead code in a `--no-default-features` MVP build; tests still exercise it.
// Only reachable through `full`-gated CLI dispatch (e.g. run-user-commands), so
// it is dead code in a `--no-default-features` MVP build; tests still exercise it.
pub(crate) async fn resolve_features_ordered<C: HttpClient>(
    config: &DevContainerConfig,
    config_dir: &Path,
    workspace_root: &Path,
    fetcher: &FeatureFetcher<C>,
) -> Result<Vec<ResolvedFeature>> {
    // #916: a non-object `features` is iterated as the reference iterates it.
    let view = config.features_as_reference_iterates();
    let features_map = match view.as_ref().unwrap_or(config.features()).as_object() {
        Some(map) if !map.is_empty() => map,
        _ => return Ok(Vec::new()),
    };

    let mut resolved_features = resolve_features_concurrently(
        features_map.iter().map(|(id, value)| (id.as_str(), value)),
        config_dir,
        workspace_root,
        fetcher,
    )
    .await?;

    // Auto-install transitive `dependsOn` (hard) dependencies — parity with the
    // reference CLI and with the `up`/`build` install path, so a feature that
    // hard-`dependsOn` an undeclared one no longer errors here and the
    // dependency's contributed lifecycle hooks are aggregated. `installsAfter`
    // (soft ordering) is NOT auto-installed — that stays the resolver's job.
    // The `while idx` walk also scans features pushed by the closure (transitive
    // closure); the dedup-by-id guard terminates on cycles.
    let mut idx = 0;
    while idx < resolved_features.len() {
        let mut deps: Vec<(String, serde_json::Value)> = resolved_features[idx]
            .metadata
            .depends_on
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        deps.sort_by(|a, b| a.0.cmp(&b.0)); // deterministic despite the unordered map
        // Every dependency is resolved whether or not it dedups, so fetching them
        // together changes nothing but when the fetches happen.
        let resolved_deps = resolve_features_concurrently(
            deps.iter().map(|(key, value)| (key.as_str(), value)),
            config_dir,
            workspace_root,
            fetcher,
        )
        .await?;
        for ((dep_key, _), dep) in deps.iter().zip(resolved_deps) {
            if !same_feature_already_resolved(&resolved_features, &dep) {
                debug!(dependency = %dep_key, "Auto-installing transitive dependsOn feature");
                resolved_features.push(dep);
            }
        }
        idx += 1;
    }

    // Every `dependsOn`/`installsAfter` reference is a `features`-object reference and
    // gets the same ingress canonicalization the map keys got (#505). `dependsOn` already
    // had it via `resolve_one_feature`; this closes `installsAfter`, where an illegal bare
    // id used to look like an ordinary non-match and be silently skipped.
    deacon_core::features::validate_feature_dependency_references(&resolved_features)?;

    // #1026: each Feature's options against the options it declares. A GitHub
    // Releases Feature is not downloaded here and has no declared options to
    // check against (see `resolve_one_feature`).
    for feature in resolved_features
        .iter()
        .filter(|f| !is_github_release_install_key(&f.id))
    {
        deacon_core::feature_strict::check_feature_options(feature, fetcher.strictness())?;
    }

    // Apply dependency / install-order resolution (honors
    // overrideFeatureInstallOrder). Propagate cycle/ordering errors.
    let resolver = FeatureDependencyResolver::new(config.override_feature_install_order.clone());
    process_unmatched_override_entries(&resolver, &resolved_features, fetcher).await?;
    let plan = resolver
        .resolve(&resolved_features)
        .context("Failed to resolve feature installation order")?;

    Ok(plan.features)
}

/// Name prefix of the per-user directory that holds every workspace's Feature
/// staging tree: `${TMPDIR}/deacon-features-<user>` on Unix.
const FEATURE_STAGING_PREFIX: &str = "deacon-features";

/// Root of the host tree `up`/`build` stage feature content into, deterministic
/// in the user and the workspace hash:
/// `${TMPDIR}/deacon-features-<user>/<workspace_hash>`.
///
/// The per-user parent is what keeps this safe (#850). The staged content is
/// executed as root by the Feature install stage, and the temp dir is shared
/// by every account: a name derived from the workspace hash alone collided
/// between two users building the same path, and another user could
/// pre-create it or plant a symlink and put content into the build.
/// [`create_feature_staging_root`] refuses a parent that is not the current
/// user's own private directory.
///
/// Deriving the path does NOT create it. `read-configuration` builds nothing and
/// must be able to report where a build *would* stage without leaving a
/// directory behind; the staging pass creates the tree itself.
pub(crate) fn feature_staging_root(workspace_hash: &str) -> PathBuf {
    deacon_core::state::user_scoped_temp_dir(FEATURE_STAGING_PREFIX).join(workspace_hash)
}

/// Create [`feature_staging_root`] for writing: the per-user parent is created
/// `0700` (or refused if it is a symlink, not a directory, owned by another
/// user, or writable by others, exactly as the state directory is, #841), and
/// the workspace directory is created inside it.
pub(crate) async fn create_feature_staging_root(
    workspace_hash: &str,
) -> std::result::Result<PathBuf, deacon_core::errors::DeaconError> {
    let root = feature_staging_root(workspace_hash);
    let task_root = root.clone();
    tokio::task::spawn_blocking(move || create_staging_root_at(&task_root))
        .await
        .map_err(|e| {
            deacon_core::errors::DeaconError::Runtime(format!(
                "Feature staging directory task failed: {e}"
            ))
        })??;
    Ok(root)
}

/// [`create_feature_staging_root`]'s body against an explicit path, so the
/// refusals are testable without touching the real temp dir.
fn create_staging_root_at(
    root: &Path,
) -> std::result::Result<(), deacon_core::errors::DeaconError> {
    let parent = root.parent().ok_or_else(|| {
        deacon_core::errors::DeaconError::Runtime(format!(
            "Feature staging directory {} has no parent",
            root.display()
        ))
    })?;
    deacon_core::state::ensure_private_temp_dir(parent)?;
    std::fs::create_dir_all(root).map_err(|source| deacon_core::errors::StateError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// The folder that directly contains the staged per-feature directories
/// (`<id>_<install index>`), which is what the reference CLI reports as
/// `featuresConfiguration.dstFolder`.
pub(crate) fn feature_staging_dst_folder(workspace_hash: &str) -> PathBuf {
    feature_staging_root(workspace_hash).join("features")
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::oci::default_fetcher;

    /// The config directory of a workspace laid out the way the spec requires:
    /// local Features live under `<workspace>/.devcontainer/`, which is also the
    /// containment root `resolve_local_feature_dir` enforces (#488).
    fn config_dir_of(workspace: &Path) -> PathBuf {
        workspace.join(".devcontainer")
    }

    /// #1035 variant C: an override entry naming an OCI Feature that cannot be
    /// fetched fails with the reference's sentence; a local entry is not fetched
    /// (the reference only parses it) and is left for the resolver to ignore.
    #[tokio::test]
    async fn an_unfetchable_override_entry_could_not_be_processed() {
        let fetcher =
            deacon_core::oci::FeatureFetcher::new(deacon_core::oci::MockHttpClient::new()).unwrap();
        let resolver = FeatureDependencyResolver::new(Some(vec!["./notthere".to_string()]));
        process_unmatched_override_entries(&resolver, &[], &fetcher)
            .await
            .expect("a local entry is not fetched");

        let resolver = FeatureDependencyResolver::new(Some(vec![
            "ghcr.io/devcontainers/features/not-here".to_string(),
        ]));
        let err = process_unmatched_override_entries(&resolver, &[], &fetcher)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Feature 'ghcr.io/devcontainers/features/not-here' in \
             'overrideFeatureInstallOrder' could not be processed."
        );
    }

    /// #1026: options are checked against the declaring Feature's metadata —
    /// including the options a `dependsOn` entry injects into its dependency.
    /// Default mode resolves; strict mode names the Feature and the option.
    #[tokio::test]
    async fn feature_options_are_checked_including_depends_on_injections() {
        let dir = tempfile::tempdir().unwrap();
        let base = config_dir_of(dir.path()).join("base");
        let app = config_dir_of(dir.path()).join("app");
        for d in [&base, &app] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
        }
        std::fs::write(
            base.join("devcontainer-feature.json"),
            r#"{ "id": "base", "version": "1.0.0", "name": "Base",
                 "options": { "channel": { "type": "string", "enum": ["stable"] } } }"#,
        )
        .unwrap();
        std::fs::write(
            app.join("devcontainer-feature.json"),
            r#"{ "id": "app", "version": "1.0.0", "name": "App",
                 "dependsOn": { "./base": { "channel": "nightly" } } }"#,
        )
        .unwrap();
        let config: DevContainerConfig =
            serde_json::from_value(serde_json::json!({ "features": { "./app": {} } })).unwrap();

        let fetcher = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Reference);
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("default mode tolerates the invalid option");
        assert_eq!(resolved.len(), 2);

        let strict = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Strict);
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &strict)
                .await
                .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Feature './base': option `channel`: \"nightly\" is not one of \"stable\" \
             (rejected because strict mode is on: --strict / DEACON_STRICT)"
        );
    }

    /// #1027: a local Feature whose folder is named otherwise than its `id`, or
    /// that has no `install.sh`, resolves in default mode and is refused under
    /// strict mode — for a declared Feature and for a local `dependsOn` target.
    #[tokio::test]
    async fn local_feature_layout_is_checked_for_declared_and_dependency_features() {
        let dir = tempfile::tempdir().unwrap();
        let tool = config_dir_of(dir.path()).join("my-tool");
        let base = config_dir_of(dir.path()).join("base");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(tool.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
        std::fs::write(
            tool.join("devcontainer-feature.json"),
            r#"{ "id": "my-tool", "version": "1.0.0", "name": "Tool",
                 "dependsOn": { "./base": {} } }"#,
        )
        .unwrap();
        // The dependency has no install.sh.
        std::fs::write(
            base.join("devcontainer-feature.json"),
            r#"{ "id": "base", "version": "1.0.0", "name": "Base" }"#,
        )
        .unwrap();
        let config: DevContainerConfig =
            serde_json::from_value(serde_json::json!({ "features": { "./my-tool": {} } })).unwrap();

        let reference = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Reference);
        let strict = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Strict);
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &reference)
                .await
                .expect("default mode tolerates the missing install.sh");
        assert_eq!(resolved.len(), 2);
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &strict)
                .await
                .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("Local Feature './base': the folder has no install.sh"),
            "{err}"
        );

        // A declared Feature whose id disagrees with its folder.
        std::fs::write(base.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
        std::fs::write(
            tool.join("devcontainer-feature.json"),
            r#"{ "id": "mytool", "version": "1.0.0", "name": "Tool" }"#,
        )
        .unwrap();
        resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &reference)
            .await
            .expect("default mode tolerates the id mismatch");
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &strict)
                .await
                .unwrap_err();
        assert!(
            err.to_string().starts_with(
                "Local Feature './my-tool': its folder is named 'my-tool' but \
                 devcontainer-feature.json declares id 'mytool'"
            ),
            "{err}"
        );
    }

    #[tokio::test]
    async fn resolves_local_feature_with_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let feat = config_dir_of(dir.path()).join("features/hi");
        std::fs::create_dir_all(&feat).unwrap();
        std::fs::write(
            feat.join("devcontainer-feature.json"),
            r#"{ "id": "hi", "version": "1.0.0", "name": "Hi",
                 "postCreateCommand": "echo hi" }"#,
        )
        .unwrap();
        std::fs::write(feat.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();

        let config: DevContainerConfig =
            serde_json::from_value(serde_json::json!({ "features": { "./features/hi": {} } }))
                .unwrap();

        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("local feature resolves without network");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].metadata.name.as_deref(), Some("Hi"));
        assert!(resolved[0].metadata.post_create_command.is_some());
    }

    /// A GitHub Releases id is classified and reported as written, and not
    /// downloaded — the reference's dependency pass reads no metadata for it — so
    /// this resolves with no network at all (#1012). `--strict` refuses it.
    #[tokio::test]
    async fn a_github_releases_feature_resolves_without_a_download() {
        let dir = tempfile::tempdir().unwrap();
        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "features": { "codspace/myfeatures/helloworld@v0.0.8": { "greeting": "howdy" } }
        }))
        .unwrap();

        let fetcher = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Reference);
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("a GitHub Releases id resolves without network");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].source, "codspace/myfeatures/helloworld@v0.0.8");
        assert_eq!(
            resolved[0].id,
            "github-release:codspace/myfeatures/helloworld@v0.0.8"
        );
        assert!(is_github_release_install_key(&resolved[0].id));
        assert!(resolved[0].metadata.id.is_empty(), "nothing downloaded");

        let strict = default_fetcher()
            .unwrap()
            .with_strictness(deacon_core::strict::Strictness::Strict);
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &strict)
                .await
                .unwrap_err();
        assert!(
            format!("{err:#}").contains("devcontainer-features.md:53"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn auto_installs_transitive_depends_on() {
        // Local feature "app" hard-dependsOn local feature "lib"; only "app" is
        // declared. The reference auto-installs "lib" — so must we, and "lib"
        // must order before "app" (dependency edge).
        let dir = tempfile::tempdir().unwrap();
        let feats = config_dir_of(dir.path()).join("features");
        for (name, body) in [
            (
                "lib",
                r#"{ "id": "lib", "version": "1.0.0", "name": "Lib", "postCreateCommand": "echo lib" }"#,
            ),
            (
                "app",
                r#"{ "id": "app", "version": "1.0.0", "name": "App", "dependsOn": { "./features/lib": {} } }"#,
            ),
        ] {
            let d = feats.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("devcontainer-feature.json"), body).unwrap();
            std::fs::write(d.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
        }

        // Declare ONLY app.
        let config: DevContainerConfig =
            serde_json::from_value(serde_json::json!({ "features": { "./features/app": {} } }))
                .unwrap();
        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("transitive dependsOn resolves");

        let names: Vec<&str> = resolved
            .iter()
            .filter_map(|f| f.metadata.name.as_deref())
            .collect();
        assert!(
            names.contains(&"Lib"),
            "auto-installed dep missing: {names:?}"
        );
        assert!(
            names.contains(&"App"),
            "declared feature missing: {names:?}"
        );
        // Dependency installs before the dependent.
        let pos = |n: &str| names.iter().position(|x| *x == n).unwrap();
        assert!(
            pos("Lib") < pos("App"),
            "dep must order before dependent: {names:?}"
        );
    }

    /// Write a tree of local Features under `<dir>/.devcontainer/<name>`.
    fn write_local_features(dir: &Path, features: &[(&str, &str)]) {
        for (name, body) in features {
            let d = dir.join(".devcontainer").join(name);
            std::fs::create_dir_all(&d).expect("create feature dir");
            std::fs::write(d.join("devcontainer-feature.json"), body).expect("write metadata");
            std::fs::write(d.join("install.sh"), "#!/bin/sh\ntrue\n").expect("write install.sh");
        }
    }

    /// `(userFeatureId, option set)` for each node of the resolved plan — the same two
    /// columns the reference's `featuresConfiguration.featureSets` reports.
    fn plan_shape(features: &[ResolvedFeature]) -> Vec<String> {
        features
            .iter()
            .map(|f| format!("{} {}", f.source, f.option_set()))
            .collect()
    }

    /// #489 — the reference's own `dependsOn/local-with-options` e2e fixture: `./b` is
    /// requested with five different option sets and must yield five nodes, one per set.
    ///
    /// MEASURED at oracle 0.87.0 (`read-configuration --include-features-configuration`
    /// over `parity/fixtures/fx-upstream-dependson-local-with-options`): nine nodes,
    /// `b_0`…`b_4` then `./d`, `./e`, `./c`, `./a`. Before the fix deacon produced five,
    /// with a single `./b` carrying the CONFIGURATION's options — so the four dependents
    /// that asked for `./b` with their own options silently received someone else's.
    #[tokio::test]
    async fn depends_on_yields_one_instance_per_requested_option_set() {
        let dir = tempfile::tempdir().unwrap();
        write_local_features(
            dir.path(),
            &[
                (
                    "a",
                    r#"{ "id": "a", "version": "0.0.1",
                         "dependsOn": { "./b": { "optA": "a", "optB": "a" }, "./c": {} } }"#,
                ),
                ("b", r#"{ "id": "b", "version": "0.0.1" }"#),
                (
                    "c",
                    r#"{ "id": "c", "version": "0.0.1",
                         "dependsOn": { "./b": { "optA": "b", "optB": "a" }, "./d": {}, "./e": {} } }"#,
                ),
                (
                    "d",
                    r#"{ "id": "d", "version": "0.0.1",
                         "dependsOn": { "./b": { "optA": "b", "optB": "b" } } }"#,
                ),
                (
                    "e",
                    r#"{ "id": "e", "version": "0.0.1", "dependsOn": { "./b": {} } }"#,
                ),
            ],
        );

        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "features": { "./a": { "optA": "a", "optB": "b" }, "./b": { "optA": "a", "optB": "b" } }
        }))
        .unwrap();

        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("local dependsOn closure resolves");

        assert_eq!(
            plan_shape(&resolved),
            vec![
                "./b {}",
                "./b {optA=a,optB=a}",
                "./b {optA=a,optB=b}",
                "./b {optA=b,optB=a}",
                "./b {optA=b,optB=b}",
                "./d {}",
                "./e {}",
                "./c {}",
                "./a {optA=a,optB=b}",
            ],
            "nine nodes, five of them `./b` — one per distinct option set requested \
             (measured at oracle 0.87.0)"
        );
    }

    /// #1006 — a Feature declared as `false` and depended on with `{}` is TWO instances:
    /// the reference keys instances on the value as authored and compares two values of
    /// different JSON types as different (`optionsCompareTo`). `false` is not a request
    /// to skip the Feature either; both instances install. MEASURED at oracle 0.93.0
    /// (`features resolve-dependencies`, `read-configuration
    /// --include-features-configuration` and `build`) on this layout: `./lib false`,
    /// `./lib {}`, `./app {}`. Before the fix deacon collapsed the two `./lib`s into one.
    #[tokio::test]
    async fn a_declared_false_and_a_depends_on_empty_object_are_two_instances() {
        let dir = tempfile::tempdir().unwrap();
        write_local_features(
            dir.path(),
            &[
                (
                    "app",
                    r#"{ "id": "app", "version": "1.0.0", "dependsOn": { "./lib": {} } }"#,
                ),
                ("lib", r#"{ "id": "lib", "version": "1.0.0" }"#),
            ],
        );

        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "features": { "./lib": false, "./app": {} }
        }))
        .unwrap();

        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("resolves");

        assert_eq!(
            plan_shape(&resolved),
            vec!["./lib false", "./lib {}", "./app {}"],
            "`false` sorts before `{{}}` (the reference orders by `typeof` name)"
        );
        // A bare `true` is a third type again, and a string a fourth.
        for (value, shape) in [
            (serde_json::json!(true), "./lib true"),
            (serde_json::json!("1.2"), "./lib \"1.2\""),
        ] {
            let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
                "features": { "./lib": value, "./app": {} }
            }))
            .unwrap();
            let resolved =
                resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                    .await
                    .expect("resolves");
            assert_eq!(resolved.len(), 3, "{value}: {:?}", plan_shape(&resolved));
            assert!(plan_shape(&resolved).contains(&shape.to_string()));
        }
    }

    /// The other half of the equality rule: IDENTICAL option sets are the same Feature and
    /// still collapse to one node. Measured at oracle 0.87.0 on the same shape — two
    /// nodes, not three.
    #[tokio::test]
    async fn depends_on_with_identical_options_still_dedups() {
        let dir = tempfile::tempdir().unwrap();
        write_local_features(
            dir.path(),
            &[
                (
                    "a",
                    r#"{ "id": "a", "version": "0.0.1",
                         "dependsOn": { "./b": { "optA": "a", "optB": "b" } } }"#,
                ),
                ("b", r#"{ "id": "b", "version": "0.0.1" }"#),
            ],
        );

        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "features": { "./a": {}, "./b": { "optA": "a", "optB": "b" } }
        }))
        .unwrap();

        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("identical option sets resolve");

        assert_eq!(
            plan_shape(&resolved),
            vec!["./b {optA=a,optB=b}", "./a {}"],
            "a `dependsOn` asking for the option set already declared is the SAME Feature"
        );
    }

    /// #430's rule survives #489: an unpinned hard dependency is satisfied by the user's
    /// pinned declaration when the options agree, rather than double-installing.
    #[tokio::test]
    async fn depends_on_auto_install_still_dedups_against_the_user_declaration() {
        let dir = tempfile::tempdir().unwrap();
        write_local_features(
            dir.path(),
            &[
                (
                    "app",
                    r#"{ "id": "app", "version": "0.0.1", "dependsOn": { "./lib": {} } }"#,
                ),
                ("lib", r#"{ "id": "lib", "version": "0.0.1" }"#),
            ],
        );

        let config: DevContainerConfig = serde_json::from_value(serde_json::json!({
            "features": { "./app": {}, "./lib": {} }
        }))
        .unwrap();

        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect("declared dependency resolves");

        assert_eq!(
            plan_shape(&resolved),
            vec!["./lib {}", "./app {}"],
            "the user's own declaration satisfies the hard dependency — no second copy"
        );
    }

    #[tokio::test]
    async fn no_features_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let config = DevContainerConfig::default();
        let fetcher = default_fetcher().unwrap();
        let resolved =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .unwrap();
        assert!(resolved.is_empty());
    }

    #[tokio::test]
    async fn missing_local_feature_fails_fast() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(config_dir_of(dir.path())).unwrap();
        let config: DevContainerConfig =
            serde_json::from_value(serde_json::json!({ "features": { "./features/nope": {} } }))
                .unwrap();
        let fetcher = default_fetcher().unwrap();
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect_err("missing local feature must error");
        assert!(
            err.to_string().contains("not accessible") || err.to_string().contains("nope"),
            "unexpected error: {err}"
        );
    }

    /// #488: `devcontainer-features-distribution.md` §Locally Referenced
    /// Features requires a local Feature to live under `.devcontainer/`. A
    /// Feature that exists but sits outside it must be REJECTED, not resolved —
    /// deacon used to resolve it happily where the reference CLI exits 1.
    #[tokio::test]
    async fn local_feature_outside_devcontainer_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        // The Feature is real and parseable — only its LOCATION is illegal.
        let feat = dir.path().join("local-features/hi");
        std::fs::create_dir_all(&feat).unwrap();
        std::fs::write(
            feat.join("devcontainer-feature.json"),
            r#"{ "id": "hi", "version": "1.0.0", "name": "Hi" }"#,
        )
        .unwrap();
        std::fs::create_dir_all(config_dir_of(dir.path())).unwrap();

        let config: DevContainerConfig = serde_json::from_value(
            serde_json::json!({ "features": { "../local-features/hi": {} } }),
        )
        .unwrap();
        let fetcher = default_fetcher().unwrap();
        let err =
            resolve_features_ordered(&config, &config_dir_of(dir.path()), dir.path(), &fetcher)
                .await
                .expect_err("a local Feature outside .devcontainer/ must be rejected");
        assert!(
            err.to_string()
                .contains("must be a child of the .devcontainer/ folder"),
            "unexpected error: {err}"
        );
    }

    /// #850: the staging root is scoped to the user, not just the workspace —
    /// two accounts building the same path must not share one tree.
    #[test]
    fn the_staging_root_sits_in_a_per_user_directory() {
        let root = feature_staging_root("abc123");
        assert_eq!(root.file_name().and_then(|n| n.to_str()), Some("abc123"));
        let parent = root.parent().expect("a per-user parent");
        assert_eq!(parent.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(
            parent,
            deacon_core::state::user_scoped_temp_dir(FEATURE_STAGING_PREFIX)
        );
        #[cfg(unix)]
        {
            let name = parent.file_name().and_then(|n| n.to_str()).unwrap();
            assert!(
                name.starts_with("deacon-features-") && name != "deacon-features-",
                "the Unix staging parent must name the user, got {name}"
            );
        }
        assert_eq!(
            feature_staging_dst_folder("abc123"),
            root.join("features"),
            "read-configuration's dstFolder must stay under the same root"
        );
    }

    #[cfg(unix)]
    mod private_staging_root {
        use super::super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        fn refusal(err: deacon_core::errors::DeaconError) -> String {
            match err {
                deacon_core::errors::DeaconError::State(
                    deacon_core::errors::StateError::UnsafeStateDir { reason, .. },
                ) => reason,
                other => panic!("expected an unsafe-directory refusal, got {other:?}"),
            }
        }

        #[test]
        fn a_missing_parent_is_created_owner_only() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("deacon-features-me").join("abc123");
            create_staging_root_at(&root).unwrap();
            let parent = std::fs::symlink_metadata(root.parent().unwrap()).unwrap();
            assert!(parent.is_dir());
            assert_eq!(parent.mode() & 0o077, 0, "mode {:o}", parent.mode() & 0o777);
            assert!(root.is_dir());
            // Reused by the next build of the same workspace.
            create_staging_root_at(&root).unwrap();
        }

        #[test]
        fn a_symlinked_parent_is_refused_not_followed() {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("planted");
            std::fs::create_dir(&target).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
            let parent = tmp.path().join("deacon-features-me");
            std::os::unix::fs::symlink(&target, &parent).unwrap();
            let reason = refusal(create_staging_root_at(&parent.join("abc123")).unwrap_err());
            assert!(reason.contains("symbolic link"), "{reason}");
            assert!(
                !target.join("abc123").exists(),
                "nothing may be staged through the planted link"
            );
        }

        #[test]
        fn a_parent_writable_by_others_is_refused() {
            let tmp = tempfile::tempdir().unwrap();
            let parent = tmp.path().join("deacon-features-me");
            std::fs::create_dir(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
            let reason = refusal(create_staging_root_at(&parent.join("abc123")).unwrap_err());
            assert!(reason.contains("writable by other users"), "{reason}");
            assert!(!parent.join("abc123").exists());
        }

        #[test]
        fn a_parent_that_is_a_file_is_refused() {
            let tmp = tempfile::tempdir().unwrap();
            let parent = tmp.path().join("deacon-features-me");
            std::fs::write(&parent, "not a directory").unwrap();
            let reason = refusal(create_staging_root_at(&parent.join("abc123")).unwrap_err());
            assert!(reason.contains("not a directory"), "{reason}");
        }

        /// A parent another account pre-created is refused. Running as root the
        /// test hands its own directory to `nobody`; otherwise it cannot, and
        /// uses `/`, which root owns, as the foreign parent instead.
        #[test]
        fn a_parent_owned_by_another_user_is_refused() {
            let tmp = tempfile::tempdir().unwrap();
            let mine = tmp.path().join("deacon-features-me");
            std::fs::create_dir(&mine).unwrap();
            std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o700)).unwrap();
            let parent = match std::os::unix::fs::chown(&mine, Some(65534), Some(65534)) {
                Ok(()) => mine,
                Err(_) => std::path::PathBuf::from("/"),
            };
            let root = parent.join("deacon-850-staging-test");
            let reason = refusal(create_staging_root_at(&root).unwrap_err());
            assert!(reason.contains("owned by uid"), "{reason}");
            assert!(!root.exists());
        }
    }
}

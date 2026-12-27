// Outdated subcommand implementation (Phase 3 MVP)
// This implements configuration discovery, feature extraction (preserving order),
// computing wanted/current/latest using core helpers, and rendering a text table.

use anyhow::{Context, Result};
use deacon_core::config::{ConfigLoader, DiscoveryResult};
use deacon_core::errors::{ConfigError, DeaconError};
use deacon_core::lockfile as core_lockfile;
use deacon_core::outdated as core_outdated;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

use crate::cli::OutputFormat;
use crate::commands::shared::stdout_document::write_stdout_document;

/// Arguments for the outdated subcommand.
///
/// These arguments control how the outdated feature check is performed
/// and how results are presented to the user.
#[derive(Debug, Clone)]
pub struct OutdatedArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    /// Path to the workspace folder containing the dev container configuration.
    /// If empty, the current working directory will be used.
    pub workspace_folder: String,
    /// Explicit path to configuration file (overrides auto-discovery).
    pub config: Option<PathBuf>,
    /// Override configuration file path (REPLACE base, #285).
    pub override_config: Option<PathBuf>,
    /// Settings-sourced merge fragments from the selected profile, deep-overlaid
    /// on the base (017). Empty ⇒ today's behavior.
    pub settings_merge_paths: Vec<PathBuf>,
    /// CLI `--merge-config` fragments, the highest-precedence merge layer.
    pub cli_merge_paths: Vec<PathBuf>,
    /// Output format for the results (text or JSON).
    pub output: OutputFormat,
    /// If true, the command will exit with code 2 when outdated features are detected.
    /// This is useful for CI/CD pipelines to gate on outdated dependencies.
    pub fail_on_outdated: bool,
}

/// Error type used to signal an intended exit code for outdated CI gating
#[derive(Debug)]
pub struct OutdatedExitCode(pub i32);

impl std::fmt::Display for OutdatedExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Exit with code {} due to outdated features", self.0)
    }
}

impl std::error::Error for OutdatedExitCode {}

/// Executes the outdated subcommand to check for outdated dev container features.
///
/// This function discovers the dev container configuration, extracts features,
/// queries registries for the latest stable versions, and outputs the results
/// in the specified format (text or JSON).
///
/// # Arguments
///
/// * `args` - Configuration for the outdated check, including workspace path,
///   output format, and whether to fail on outdated features.
///
/// # Returns
///
/// Returns `Ok(())` on success, or an error if:
/// - The workspace path cannot be canonicalized
/// - Configuration discovery fails
/// - Configuration parsing fails
/// - Output format is invalid
/// - `fail_on_outdated` is true and outdated features are detected
///
/// # Examples
///
/// ```no_run
/// use deacon::commands::outdated::{run, OutdatedArgs};
/// use deacon::cli::OutputFormat;
/// use deacon_core::strict::Strictness;
///
/// # async fn example() -> anyhow::Result<()> {
/// let args = OutdatedArgs {
///     workspace_folder: ".".to_string(),
///     config: None,
///     override_config: None,
///     settings_merge_paths: Vec::new(),
///     cli_merge_paths: Vec::new(),
///     output: OutputFormat::Text,
///     fail_on_outdated: false,
///     strictness: deacon_core::strict::Strictness::default(),
/// };
///
/// run(args).await?;
/// # Ok(())
/// # }
/// ```
pub async fn run(args: OutdatedArgs) -> Result<()> {
    info!("outdated subcommand invoked");

    // Resolve workspace folder path
    let workspace_folder = if args.workspace_folder.is_empty() {
        std::env::current_dir()?.canonicalize()?
    } else {
        PathBuf::from(&args.workspace_folder)
            .canonicalize()
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to canonicalize workspace path '{}': {}",
                    args.workspace_folder,
                    e
                )
            })?
    };

    // Load the effective configuration. With no merge fragments this is
    // byte-for-byte today's behavior (FR-024): `--override-config` > `--config`
    // > discovery, resolved and loaded as a single config. When settings/profile
    // `mergeConfig` or CLI `--merge-config` contribute fragments, deep-overlay
    // them onto that base so the precedence ladder holds (base ⊕ settings/profile
    // ⊕ `--merge-config`). `base_config_path` anchors the lockfile lookup.
    let (config, base_config_path) =
        if args.settings_merge_paths.is_empty() && args.cli_merge_paths.is_empty() {
            let config_location = resolve_config_path(&workspace_folder, &args).await?;
            let config = load_config(&config_location, args.strictness).await?;
            let base = config_location.path().to_path_buf();
            (config, base)
        } else {
            load_config_with_merge_fragments(&workspace_folder, &args).await?
        };

    // Extract features map preserving declaration order
    let features_map_opt = config.features().as_object();
    if features_map_opt.is_none() || features_map_opt.unwrap().is_empty() {
        // No features: print header and exit 0 (T016)
        if matches!(args.output, OutputFormat::Json) {
            // Empty JSON result with map shape: { features: {} }
            use serde::Serialize;
            use std::collections::BTreeMap;

            #[derive(Serialize)]
            struct JsonEmptyResult {
                features: BTreeMap<String, serde_json::Value>,
            }

            let empty = JsonEmptyResult {
                features: BTreeMap::new(),
            };

            write_json_report(&empty)?;
            return Ok(());
        } else {
            write_stdout_document(TABLE_HEADER).context("Failed to write the outdated table")?;
            return Ok(());
        }
    }
    let features_map = features_map_opt.unwrap();

    // Read the lockfile the way the reference reads it for `outdated` (#916): for
    // the `version` of each entry, nothing else. Absent or empty is no lockfile.
    // Unreadable, not JSON, or JSON with no `features` fails the run in either mode,
    // as it does in the reference (measured at 0.93.0: exit 1, nothing on stdout).
    //
    // A document that parses but fails deacon's schema check — a `resolved` that is
    // not a digest reference, a missing `integrity` — is where the two modes part.
    // The reference never makes that check and reports from the file's versions with
    // exit 0, so the default does too, saying once on stderr what it ignored. Under
    // `--strict` it fails the run, as it did unconditionally before (#406): the
    // lockfile supplies `current`, and the validator's message is precise.
    let lockfile_path = core_lockfile::get_lockfile_path(&base_config_path);
    let read_failure = || {
        format!(
            "Failed to read lockfile at '{}'. \
             The file may be corrupted or contain invalid JSON. \
             Remove it to report versions from the configuration alone, \
             or run `deacon upgrade` to regenerate it.",
            lockfile_path.display()
        )
    };
    let lenient = core_lockfile::read_lockfile_versions(&lockfile_path)
        .await
        .with_context(read_failure)?;
    let locked_versions = match lenient {
        None => None,
        Some(core_lockfile::LenientLockfile {
            versions,
            invalid: None,
        }) => Some(versions),
        Some(core_lockfile::LenientLockfile {
            versions,
            invalid: Some(problem),
        }) => {
            let tolerated = args.strictness.tolerate(format!(
                "ignoring what is invalid in '{}' and reporting `current` from its `version` \
                 fields, as the reference does: {problem}",
                lockfile_path.display()
            ));
            if tolerated.is_err() {
                return Err(anyhow::Error::new(problem).context(read_failure()));
            }
            Some(versions)
        }
    };

    // Prepare results vector
    let mut results: Vec<core_outdated::FeatureVersionInfo> = Vec::new();

    // Collect declared refs preserving declaration order, filtering out non-OCI refs
    // Per spec §9 and §14: Invalid/legacy feature identifiers (local paths, unknown schemes)
    // are skipped, not errors. Outdated focuses on versionable OCI identifiers.
    let mut declared_refs: Vec<String> = Vec::new();
    for (feature_key, _feature_value) in features_map.iter() {
        // Skip non-OCI feature refs (local paths, direct URLs, etc.)
        if !core_outdated::is_oci_feature_ref(feature_key) {
            debug!(feature = %feature_key, "Skipping non-OCI feature reference");
            continue;
        }
        declared_refs.push(feature_key.clone());
    }

    // Bounded parallel fetching of the published tag list, with timeout and deterministic
    // ordering. The list serves BOTH `latest` (its first element) and `wanted` (the
    // highest entry satisfying the declared pin), so resolving ranges costs no extra
    // request — the tags were already being fetched for `latest` alone (#407).
    let concurrency_limit = std::env::var("DEACON_OUTDATED_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(6usize);
    let semaphore = Arc::new(Semaphore::new(concurrency_limit));

    let mut handles = Vec::new();
    for dr in declared_refs.iter() {
        let sem = semaphore.clone();
        let dr_clone = dr.clone();
        // A digest reference with nothing locked takes its version from the pinned
        // manifest (#936), under exactly the condition the reference fetches it.
        let fetch_pinned =
            core_outdated::needs_pinned_manifest_version(dr, locked_versions.as_ref());
        let handle = tokio::spawn(async move {
            // Acquire permit
            let _permit = match sem.acquire().await {
                Ok(permit) => permit,
                Err(_) => {
                    // Semaphore closed (extremely rare); nothing is known for this feature
                    return RegistryLookup::default();
                }
            };

            // Per-request timeout (sensible default)
            let timeout_secs = std::env::var("DEACON_OUTDATED_FETCH_TIMEOUT_SECONDS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(5);
            let timeout_dur = Duration::from_secs(timeout_secs);

            // Number of retries for transient failures (default: 2 attempts)
            let max_retries = std::env::var("DEACON_OUTDATED_FETCH_RETRIES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(2usize);

            let mut attempt: usize = 0;
            loop {
                attempt += 1;
                // Use core helper; enforce timeout per attempt
                let attempt_result = tokio::time::timeout(timeout_dur, async {
                    let tags = core_outdated::fetch_stable_tags_descending(&dr_clone).await;
                    let pinned = if fetch_pinned {
                        core_outdated::fetch_pinned_manifest_version(&dr_clone).await
                    } else {
                        None
                    };
                    RegistryLookup { tags, pinned }
                })
                .await;

                match attempt_result {
                    Ok(lookup) => {
                        // Either Some or None returned by fetcher; treat as final
                        break lookup;
                    }
                    Err(_) => {
                        // Timeout during fetch
                        let canonical = core_outdated::canonical_feature_id(&dr_clone);
                        debug!(feature = %canonical, attempt, "Timeout fetching published tags (attempt {})", attempt);

                        if attempt >= max_retries {
                            // Give up after max retries
                            break RegistryLookup::default();
                        }

                        // Exponential backoff (seconds) capped to 8s
                        let backoff = std::cmp::min(2u64.pow(attempt as u32), 8);
                        tokio::time::sleep(Duration::from_secs(backoff)).await;
                        continue;
                    }
                }
            }
        });
        handles.push(handle);
    }

    // Await handles in order to preserve deterministic output ordering
    let mut lookups: Vec<RegistryLookup> = Vec::with_capacity(handles.len());
    for h in handles {
        match h.await {
            Ok(lookup) => lookups.push(lookup),
            Err(e) => {
                debug!(error = ?e, "Task join error when fetching published tags");
                lookups.push(RegistryLookup::default());
            }
        }
    }

    // Build results preserving original declaration order
    for (i, declared_ref) in declared_refs.iter().enumerate() {
        let declared_ref = declared_ref.as_str();
        // `wanted` is the newest published version satisfying the declared pin, not the
        // pin's literal text (#407 divergence 2); an untagged pin is `latest` (#935), and
        // a digest pin is the locked version, else the pinned manifest's (#936).
        // `current` is the locked version, else `wanted`.
        let lookup = lookups.get(i);
        let tags: &[String] = lookup.and_then(|l| l.tags.as_deref()).unwrap_or(&[]);
        let pinned = lookup.and_then(|l| l.pinned.as_deref());
        let (current, wanted) = core_outdated::resolve_report_versions(
            declared_ref,
            locked_versions.as_ref(),
            tags,
            pinned,
        );
        let latest = tags.first().cloned();

        let wanted_major = core_outdated::wanted_major(&wanted);
        let latest_major = core_outdated::latest_major(&latest);

        results.push(core_outdated::FeatureVersionInfo {
            // The DECLARED reference, tag and all (#407). Reporting the
            // CANONICAL untagged id collapsed two Features declared at
            // different tags into one row and silently dropped the other.
            // The lockfile is keyed the same way, by the declared reference
            // `upgrade` wrote the entry under (#922), so `current` above is
            // looked up by it too.
            id: declared_ref.to_string(),
            current: current.clone(),
            wanted: wanted.clone(),
            latest: latest.clone(),
            wanted_major,
            latest_major,
        });
    }

    // If JSON output requested, serialize to stdout and return appropriate exit code
    if matches!(args.output, OutputFormat::Json) {
        // Build a serializable version as a map keyed by canonical id
        // Use serde_json::Map to preserve declaration order (requires preserve_order feature)
        use serde::Serialize;

        #[derive(Serialize)]
        struct JsonFeatureFields {
            current: Option<String>,
            wanted: Option<String>,
            #[serde(rename = "wantedMajor")]
            wanted_major: Option<String>,
            latest: Option<String>,
            #[serde(rename = "latestMajor")]
            latest_major: Option<String>,
        }

        #[derive(Serialize)]
        struct JsonResultMap {
            features: serde_json::Map<String, serde_json::Value>,
        }

        let mut map = serde_json::Map::new();
        for f in &results {
            let fields = JsonFeatureFields {
                current: f.current.clone(),
                wanted: f.wanted.clone(),
                wanted_major: f.wanted_major.clone(),
                latest: f.latest.clone(),
                latest_major: f.latest_major.clone(),
            };
            // Convert to Value to insert into Map
            let value = serde_json::to_value(fields)?;
            map.insert(f.id.clone(), value);
        }
        let jr = JsonResultMap { features: map };

        write_json_report(&jr)?;

        // Evaluate outdated condition if fail_on_outdated
        if args.fail_on_outdated {
            use deacon_core::semver_utils::compare_versions;
            let mut any_outdated = false;
            for f in &results {
                if let (Some(current), Some(wanted)) = (f.current.as_ref(), f.wanted.as_ref()) {
                    if compare_versions(current, wanted) == std::cmp::Ordering::Less {
                        any_outdated = true;
                        break;
                    }
                }
                if let (Some(wanted), Some(latest)) = (f.wanted.as_ref(), f.latest.as_ref()) {
                    if compare_versions(wanted, latest) == std::cmp::Ordering::Less {
                        any_outdated = true;
                        break;
                    }
                }
            }

            if any_outdated {
                std::process::exit(2);
            }
        }

        return Ok(());
    }

    // Render text table to stdout (T014) - logs use tracing (stderr)
    write_text_table(&mut std::io::stdout().lock(), &results)
        .context("Failed to write the outdated table")?;

    // Check for outdated features if fail_on_outdated is set
    if args.fail_on_outdated {
        use deacon_core::semver_utils::compare_versions;
        let mut any_outdated = false;
        for f in &results {
            if let (Some(current), Some(wanted)) = (f.current.as_ref(), f.wanted.as_ref()) {
                if compare_versions(current, wanted) == std::cmp::Ordering::Less {
                    any_outdated = true;
                    break;
                }
            }
            if let (Some(wanted), Some(latest)) = (f.wanted.as_ref(), f.latest.as_ref()) {
                if compare_versions(wanted, latest) == std::cmp::Ordering::Less {
                    any_outdated = true;
                    break;
                }
            }
        }

        if any_outdated {
            std::process::exit(2);
        }
    }

    Ok(())
}

/// What the registry told `outdated` about one declared reference.
#[derive(Debug, Default)]
struct RegistryLookup {
    /// Published stable tags, highest first.
    tags: Option<Vec<String>>,
    /// The Feature version a digest-pinned reference's manifest declares, fetched only
    /// when nothing is locked for it.
    pinned: Option<String>,
}

/// Write the JSON report as ONE newline-terminated document on stdout (the output
/// contract every JSON mode keeps): pretty on a terminal, compact otherwise. It used to
/// be streamed with `serde_json::to_writer`, which writes no trailing newline (#935).
fn write_json_report(report: &impl serde::Serialize) -> Result<()> {
    let document = if std::io::stdout().is_terminal() {
        serde_json::to_string_pretty(report)?
    } else {
        serde_json::to_string(report)?
    };
    write_stdout_document(&document).context("Failed to write the outdated report")
}

/// Header row of the text table.
const TABLE_HEADER: &str = "Feature | Current | Wanted | Latest";

/// Write the text table (header plus one row per feature) to `out`.
fn write_text_table(
    out: &mut impl Write,
    results: &[core_outdated::FeatureVersionInfo],
) -> std::io::Result<()> {
    writeln!(out, "{TABLE_HEADER}")?;
    for f in results {
        writeln!(
            out,
            "{} | {} | {} | {}",
            f.id,
            f.current.as_deref().unwrap_or("-"),
            f.wanted.as_deref().unwrap_or("-"),
            f.latest.as_deref().unwrap_or("-")
        )?;
    }
    out.flush()
}

/// Resolves the configuration path using explicit flags or auto-discovery.
///
/// Precedence order (per spec §2, §4):
/// 1. `--override-config` (highest precedence)
/// 2. `--config` (explicit path)
/// 3. Auto-discovery in workspace folder
async fn resolve_config_path(
    workspace_folder: &Path,
    args: &OutdatedArgs,
) -> Result<deacon_core::config::ConfigLocation> {
    // Highest precedence: --override-config
    if let Some(override_path) = &args.override_config {
        debug!("Using override config path: {}", override_path.display());
        return Ok(deacon_core::config::ConfigLocation::new(
            override_path.clone(),
        ));
    }

    // Second precedence: --config
    if let Some(config_path) = &args.config {
        debug!("Using explicit config path: {}", config_path.display());
        return Ok(deacon_core::config::ConfigLocation::new(
            config_path.clone(),
        ));
    }

    // Fallback: auto-discovery
    debug!(
        "Auto-discovering config in workspace: {}",
        workspace_folder.display()
    );
    match ConfigLoader::discover_config(workspace_folder).await {
        Ok(DiscoveryResult::Single(path)) => Ok(deacon_core::config::ConfigLocation::new(path)),
        Ok(DiscoveryResult::Multiple(paths)) => {
            let display_paths: Vec<String> = paths
                .iter()
                .map(|p| {
                    p.strip_prefix(workspace_folder)
                        .unwrap_or(p)
                        .to_string_lossy()
                        .to_string()
                })
                .collect();
            Err(DeaconError::Config(ConfigError::MultipleConfigs {
                paths: display_paths,
            })
            .into())
        }
        Ok(DiscoveryResult::None(_)) => {
            warn!(
                error = "no config found",
                "Configuration not found for workspace"
            );
            anyhow::bail!("Dev container config (...) not found.")
        }
        Err(e) => {
            warn!(error = ?e, "Configuration not found for workspace");
            anyhow::bail!("Dev container config (...) not found.")
        }
    }
}

/// Loads the configuration file from the resolved location.
///
/// Per spec §4 (lines 60-86), this must resolve the complete extends chain
/// and apply variable substitution to obtain the effective configuration.
///
/// Returns appropriate error messages per spec §2, §9.
async fn load_config(
    config_location: &deacon_core::config::ConfigLocation,
    strictness: deacon_core::strict::Strictness,
) -> Result<deacon_core::config::DevContainerConfig> {
    match ConfigLoader::load_with_extends(config_location.path(), strictness).await {
        Ok(cfg) => Ok(cfg),
        Err(e) => match e {
            DeaconError::Config(ConfigError::NotFound { path }) => {
                anyhow::bail!("Dev container config ({}) not found.", path)
            }
            _ => Err(e.into()),
        },
    }
}

/// Load the configuration deep-overlaying the settings/profile `mergeConfig`
/// and CLI `--merge-config` fragments (017, #285). The base is
/// `--override-config` > `--config` > the discovered project config (REPLACE
/// semantics — `--override-config` no longer competes on the merge chain); the
/// ordered merge chain is `[settings/profile fragments…, --merge-config…]`
/// (low→high). Returns the effective config and the base path (for the lockfile
/// lookup). Only used when at least one merge fragment exists.
async fn load_config_with_merge_fragments(
    workspace_folder: &Path,
    args: &OutdatedArgs,
) -> Result<(deacon_core::config::DevContainerConfig, PathBuf)> {
    // Base: `--override-config` replaces `--config`/discovery (reference parity).
    let base = resolve_config_path(workspace_folder, args)
        .await?
        .path()
        .to_path_buf();

    // Merge chain (low→high): settings/profile fragments then CLI --merge-config.
    let mut merges: Vec<PathBuf> = args.settings_merge_paths.clone();
    merges.extend(args.cli_merge_paths.iter().cloned());

    let merge_refs: Vec<&Path> = merges.iter().map(|p| p.as_path()).collect();
    match ConfigLoader::load_with_overrides_and_substitution(
        &base,
        &merge_refs,
        None,
        workspace_folder,
        true,
        args.strictness,
    )
    .await
    {
        Ok((config, _report)) => Ok((config, base)),
        Err(DeaconError::Config(ConfigError::NotFound { path })) => {
            anyhow::bail!("Dev container config ({}) not found.", path)
        }
        Err(e) => Err(e.into()),
    }
}

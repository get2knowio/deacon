//! Run provenance: the identity and environment elements a recorded run is stamped with,
//! and the pure comparison that says whether a recording still describes the current world.
//!
//! This was `snapshot.rs`, and it carried both this and the `snapshot` ORACLE — a fourth
//! oracle type whose entire population was ONE case asserting one exit code, backed by
//! three committed files and a staleness model over eight elements. The case is now a
//! `spec-expectation` that states the claim directly, and the oracle, its `conformance/
//! snapshots/` tree and its `conformance-snapshot` refresh binary are gone.
//!
//! What survives is used by record/replay and by the report: [`Provenance`] (what a run
//! was produced by), [`compare_staleness`] (whether a recording is still current),
//! [`probe_environment`], [`current_os_arch`] and [`NORMALIZER_VERSION`] — the version
//! `normalize.rs` re-exports and stamps on every recorded verdict. `platform`/`arch` are
//! SELECTORS, never staleness signals.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The single source of truth for the normalizer version, recorded in snapshot
/// provenance and participating in staleness (FR-030). `parity-harness`'s
/// `normalize::NORMALIZER_VERSION` re-exports THIS constant so the two never drift
/// (`parity-harness` depends on `deacon-conformance`, not the reverse). Bumped in
/// lockstep with any named-normalization-rule change (022 US3 set it to `"2"`;
/// 023 T062/T063 set it to `"3"` when the blanket `prune` and `replace_hex12` rules were
/// retired in favour of the enumerated `drop_absent_optional` and `devcontainer_id_token`
/// — a rule change alters what "equal" means, so every recorded snapshot must go stale
/// and be re-reviewed rather than silently replayed against new semantics). 024 Phase 4
/// set it to `"4"`: `chan-container-state` became an observed declarative channel with
/// its own rule chain (`workspace_basename_token` + `path_token` + `null_preserving`),
/// and the non-compliant `strip_intentional_labels` drop was retired in favour of
/// emitting labels verbatim. The 024 review set it to `"5"`: `drop_absent_optional` was
/// bounded to the configuration document's top level plus `hostRequirements` /
/// `portsAttributes`, where its key list was measured — it previously walked the whole
/// document, eliding an enumerated key NAME at any depth (including inside
/// `customizations`, arbitrary user data), which is the unbounded reach FR-029 forbids.
/// 024 US5 (T123) set it to `"6"`, the de-suppression pass: `drop_noise_env` moved out of
/// CAPTURE into the since-retired state comparison (so `chan-container-state` now carries
/// `PATH`, `HOME` and the rest, which FR-050 requires be compared); the irreconcilable
/// `HOSTNAME` is rewritten by the new `container_hostname_token` instead of deleted;
/// `drop_absent_optional` was narrowed to deacon's `configuration` block so an authored
/// null, an authored empty and an omission stop being the same observation (FR-055); and
/// the previously UNREGISTERED `compose_project_prefix` and `user_default_root` rules
/// joined the registry. The observers also gained derived fields (`envMap`,
/// `pathSegments`, `mountSources`, `labelNamespaces`, `userSpec`,
/// `composeProjectResources`, `nullEmptyOmitted`), which change what a recorded snapshot
/// contains. #398 set it to `"7"`: `drop_absent_optional` no longer applies to the
/// `configuration` block at all. deacon now omits the properties the author did not
/// write, so the compensation had nothing left to compensate — and worse, once both CLIs
/// emit an authored `"capAdd": []`, a deacon-side-only drop reports that agreement as a
/// divergence. The rule survives only on `mergedConfiguration`, where the reference still
/// synthesizes computed empties deacon omits. #439 set it to `"8"`: the new
/// `feature_staging_dir_token` rewrites each side's Feature staging directory — the
/// per-run path that appears as `featuresConfiguration.dstFolder` and as the prefix of
/// every `cachePath` — to one token, so the two sides' staging locations stop being
/// compared while their PRESENCE still is. #916 set it to `"9"`: `drop_absent_optional`
/// is deleted, its `mergedConfiguration` half retired now that deacon emits the computed
/// properties the reference synthesizes there, so an empty value on that block is
/// compared rather than elided. #938 set it to `"10"`: `devcontainer_id_token` gives each
/// DISTINCT id value in a document its own token (`<ID>`, `<ID2>`, …), so two fields
/// carrying different ids no longer compare equal to two carrying the same one. #1080 set
/// it to `"11"`: `compose_override_file_token` rewrites the persisted Compose override
/// files named in `com.docker.compose.project.config_files` — a per-side folder and a
/// per-run clock reading — to one token per KIND, so the two sides' file sets compare.
pub const NORMALIZER_VERSION: &str = "11";

/// The `provenance.json` record — the FR-017 identity/environment elements (data-model
/// §7, contract snapshot-provenance.md). Thirteen fields: twelve identity/environment
/// elements plus the informational `capturedAt`. The captured observables (the
/// thirteenth FR-017 element) live in the sibling `raw.json`/`normalized.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provenance {
    /// Pinned `@devcontainers/cli` version (verified via `oracle.rs` at record time).
    pub oracle_version: String,
    /// Pinned spec/source revision (e.g. `c95ffeed`).
    pub source_revision: String,
    /// The case hash over behavior-affecting inputs (`case_hash`).
    pub case_hash: String,
    /// The combined fixture hash.
    pub fixture_hash: String,
    /// The complete argv actually executed, with temp paths tokenized (`<WORKSPACE>`).
    pub argv: Vec<String>,
    /// OS selector (e.g. `linux`, `macos`). NOT a staleness field.
    pub platform: String,
    /// Architecture selector (e.g. `x86_64`, `aarch64`). NOT a staleness field.
    pub arch: String,
    /// Node version the oracle ran under (informational; NOT a staleness field — see
    /// [`Provenance::staleness_fields`]).
    pub node_version: String,
    /// Docker engine version (informational; NOT a staleness field).
    pub docker_version: String,
    /// Compose version (informational; NOT a staleness field).
    pub compose_version: String,
    /// image ref → digest for every pinned image the operations used.
    pub image_digests: IndexMap<String, String>,
    /// The `NORMALIZER_VERSION` the evidence was normalized under.
    pub normalizer_version: String,
    /// Provenance timestamp — informational; NOT one of the FR-017 thirteen and NOT a
    /// staleness field (contract snapshot-provenance.md).
    pub captured_at: String,
}

impl Provenance {
    /// The staleness fields, in comparison order, as `(name, recorded)` pairs — the ONLY
    /// fields [`compare_staleness`] compares. These are the *inputs* that determine the
    /// recorded evidence: the case/fixture hashes, the reference (`oracleVersion`) and spec
    /// (`sourceRevision`) pins, the pinned `imageDigests`, and the `normalizerVersion`.
    ///
    /// `nodeVersion`/`dockerVersion`/`composeVersion` are recorded in provenance for
    /// reproducibility but are DELIBERATELY NOT staleness signals. The reference CLI's
    /// output is independent of the host Node runtime, and any Docker/Compose-version
    /// effect on recorded evidence surfaces as a real evidence *divergence* on replay — not
    /// a false stale. Gating staleness on host tool versions would make every committed
    /// snapshot stale on every machine but the recorder's, defeating cross-machine CI
    /// replay (SC-003) — e.g. a snapshot recorded under Node 22 would falsely fail the
    /// parity lane's Node 20. Like `argv`/`platform`/`arch`/`capturedAt`, they are
    /// informational selectors, not staleness signals.
    fn staleness_fields(&self) -> Vec<(&'static str, String)> {
        vec![
            ("caseHash", self.case_hash.clone()),
            ("fixtureHash", self.fixture_hash.clone()),
            ("oracleVersion", self.oracle_version.clone()),
            ("sourceRevision", self.source_revision.clone()),
            ("imageDigests", canonical_digests(&self.image_digests)),
            ("normalizerVersion", self.normalizer_version.clone()),
        ]
    }
}

/// A deterministic string form of the image-digest map for staleness comparison
/// (key-sorted so ordering never falsely triggers staleness).
fn canonical_digests(digests: &IndexMap<String, String>) -> String {
    let mut pairs: Vec<(&String, &String)> = digests.iter().collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// The result of a staleness comparison (FR-020).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staleness {
    /// Every staleness field matches — the snapshot is fresh.
    Fresh,
    /// A staleness field drifted; `field` names the FIRST mismatch (recorded vs current).
    Stale {
        /// The camelCase name of the first drifted field.
        field: String,
        /// The recorded value.
        recorded: String,
        /// The current (recomputed/probed) value.
        current: String,
    },
}

/// Pure staleness comparison (FR-020, D5): compare `recorded` provenance to a `current`
/// provenance (recomputed input-derived fields), returning [`Staleness::Fresh`] or the
/// FIRST drifted field. Only the input-derived staleness fields are compared (see
/// [`Provenance::staleness_fields`]) — `argv`/`platform`/`arch`/`capturedAt` and the host
/// tool versions (`nodeVersion`/`dockerVersion`/`composeVersion`) never trigger staleness.
/// Total and hermetic.
pub fn compare_staleness(recorded: &Provenance, current: &Provenance) -> Staleness {
    let recorded_fields = recorded.staleness_fields();
    let current_fields = current.staleness_fields();
    for ((name, rec), (_, cur)) in recorded_fields.into_iter().zip(current_fields) {
        if rec != cur {
            return Staleness::Stale {
                field: name.to_string(),
                recorded: rec,
                current: cur,
            };
        }
    }
    Staleness::Fresh
}

/// The current platform selector, `"<os>-<arch>"` (e.g. `linux-x86_64`), from the build
/// target. Both the record key and the recorded `platform`/`arch` derive from this.
pub fn current_os_arch() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The probed host environment versions used to build a `current` provenance for
/// staleness (and recorded verbatim at refresh). Each is `None` when its tool is absent
/// — the caller must NOT invent a value (constitution IV: no fabricated provenance).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnvProbe {
    /// `node --version`, `v`-stripped (e.g. `22.23.1`).
    pub node_version: Option<String>,
    /// `docker version` server version (e.g. `29.6.2`).
    pub docker_version: Option<String>,
    /// `docker compose version --short` (e.g. `2.40.3`).
    pub compose_version: Option<String>,
}

/// Probe the host for Node / Docker / Compose versions via subprocesses. Best-effort:
/// an absent or failing tool yields `None` for that field (never a fabricated value).
/// The SINGLE probe implementation, shared by `snapshot check` (comparison) and the
/// reviewed refresh (recording) so the two record/compare identical formats.
pub fn probe_environment() -> EnvProbe {
    EnvProbe {
        node_version: run_version(&["node", "--version"])
            .map(|s| s.strip_prefix('v').unwrap_or(&s).to_string()),
        docker_version: run_version(&["docker", "version", "--format", "{{.Server.Version}}"]),
        compose_version: run_version(&["docker", "compose", "version", "--short"]),
    }
}

/// Run `argv` and return the trimmed first non-empty stdout line, or `None` on any
/// failure (missing binary, non-zero exit, empty output).
fn run_version(argv: &[&str]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// The currently pinned oracle version, read from `parity/oracle.json`
/// (the source of truth for the `oracleVersion` staleness field). `None` if the pin file
/// is absent/malformed.
pub fn current_oracle_version_pin() -> Option<String> {
    let path = crate::parity_root().join("oracle.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    doc.get("version")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provenance() -> Provenance {
        Provenance {
            oracle_version: "0.87.0".to_string(),
            source_revision: "113500f4".to_string(),
            case_hash: "aaaa".to_string(),
            fixture_hash: "bbbb".to_string(),
            argv: vec!["read-configuration".to_string()],
            platform: "linux".to_string(),
            arch: "x86_64".to_string(),
            node_version: "22.23.1".to_string(),
            docker_version: "29.6.2".to_string(),
            compose_version: "2.40.3".to_string(),
            image_digests: IndexMap::new(),
            normalizer_version: NORMALIZER_VERSION.to_string(),
            captured_at: "2026-07-24T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn fresh_when_all_staleness_fields_match() {
        assert_eq!(
            compare_staleness(&provenance(), &provenance()),
            Staleness::Fresh
        );
    }

    #[test]
    fn each_staleness_field_drift_is_named() {
        type Mutate = fn(&mut Provenance);
        let cases: &[(&str, Mutate)] = &[
            ("caseHash", |p| p.case_hash = "x".to_string()),
            ("fixtureHash", |p| p.fixture_hash = "x".to_string()),
            ("oracleVersion", |p| p.oracle_version = "9.9.9".to_string()),
            ("sourceRevision", |p| {
                p.source_revision = "deadbeef".to_string()
            }),
            ("imageDigests", |p| {
                p.image_digests
                    .insert("img".to_string(), "sha256:x".to_string());
            }),
            ("normalizerVersion", |p| {
                p.normalizer_version = "99".to_string()
            }),
        ];
        for (field, mutate) in cases {
            let recorded = provenance();
            let mut current = provenance();
            mutate(&mut current);
            match compare_staleness(&recorded, &current) {
                Staleness::Stale { field: got, .. } => {
                    assert_eq!(&got, field, "drift in {field} must be named")
                }
                Staleness::Fresh => panic!("drift in {field} must be stale"),
            }
        }
    }

    #[test]
    fn selectors_and_host_versions_do_not_trigger_staleness() {
        // capturedAt/platform/arch/argv are selectors/informational; the host tool
        // versions (node/docker/compose) are informational too (a snapshot recorded under
        // Node 22 must NOT be stale on a Node 20 replay — cross-machine CI replay, SC-003).
        for mutate in [
            (|p: &mut Provenance| p.captured_at = "2099-01-01T00:00:00Z".to_string())
                as fn(&mut Provenance),
            |p: &mut Provenance| p.platform = "macos".to_string(),
            |p: &mut Provenance| p.arch = "aarch64".to_string(),
            |p: &mut Provenance| p.argv = vec!["different".to_string()],
            |p: &mut Provenance| p.node_version = "20.0.0".to_string(),
            |p: &mut Provenance| p.docker_version = "27.0.0".to_string(),
            |p: &mut Provenance| p.compose_version = "2.29.0".to_string(),
        ] {
            let recorded = provenance();
            let mut current = provenance();
            mutate(&mut current);
            assert_eq!(
                compare_staleness(&recorded, &current),
                Staleness::Fresh,
                "capturedAt/platform/arch/argv/node/docker/compose are not staleness signals"
            );
        }
    }

    #[test]
    fn first_mismatch_wins() {
        let recorded = provenance();
        let mut current = provenance();
        current.fixture_hash = "x".to_string(); // 2nd staleness field
        current.normalizer_version = "9".to_string(); // later staleness field
        match compare_staleness(&recorded, &current) {
            Staleness::Stale { field, .. } => assert_eq!(field, "fixtureHash", "first mismatch"),
            Staleness::Fresh => panic!("must be stale"),
        }
    }

    #[test]
    fn image_digest_order_does_not_trigger_staleness() {
        let mut recorded = provenance();
        recorded
            .image_digests
            .insert("a".to_string(), "1".to_string());
        recorded
            .image_digests
            .insert("b".to_string(), "2".to_string());
        let mut current = provenance();
        current
            .image_digests
            .insert("b".to_string(), "2".to_string());
        current
            .image_digests
            .insert("a".to_string(), "1".to_string());
        assert_eq!(compare_staleness(&recorded, &current), Staleness::Fresh);
    }
}

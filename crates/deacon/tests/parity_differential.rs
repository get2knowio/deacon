//! The DIFFERENTIAL parity lane: every `live-differential` case, run against the
//! verified pinned reference CLI.
//!
//! This is the lane that answers "does deacon behave like the CLI?" by running BOTH and
//! diffing. It needs the pinned oracle installed, so it runs ONLY under
//! `cargo nextest run --profile parity` (nightly). Its two siblings need no oracle and
//! gate pull requests instead: `parity_hermetic` (declared expectations, no Docker) and
//! `parity_docker` (declared expectations, Docker-backed).
//!
//! There is no opt-in env gate and no silent skip: a missing or mismatched oracle, absent
//! Docker, a missing fixture, or a normalization failure FAILS with a cause-specific
//! message (constitution IV).
//!
//! **One driver function per `resourceGroup`.** All four groups appear here, because
//! whether a case needs the reference is independent of whether it needs a daemon — 67 of
//! its cases are config-only and 49 are Docker-backed. Adding a case with an existing
//! group is a pure data edit (SC-013).
//!
//! **Two bounds, doing different jobs.** Each case is bounded at five minutes inside the
//! shared runner (FR-077b), so a wedged case is named and the rest of the group still runs.
//! The Docker tier as a whole is bounded at thirty minutes (FR-077a) and asserted HERE,
//! explicitly, from its own measurements — not delegated to nextest's `slow-timeout`, which
//! would report only "the binary was slow" and name nothing to fix.

use std::path::PathBuf;
use std::sync::Arc;

use parity_harness::load::Registry;
use parity_harness::model::ResourceGroup;
use parity_harness::parity_root;

use parity_harness::driver::{self, DriverConfig, Lane, TIER_BUDGET};
use parity_harness::oracle::Oracle;
use parity_harness::prereq;
use parity_harness::{HarnessError, report_root, workspace_root};

/// This binary's name — the fragment key, the registry entry, and the tier-timing key.
const BINARY: &str = "parity_differential";

/// Fail the test with the error's cause-specific `Display` message (never `Debug`) so an
/// oracle/prereq/normalization failure reads as its remedy.
fn ff<T>(r: Result<T, HarnessError>) -> T {
    r.unwrap_or_else(|e| panic!("{e}"))
}

/// Drive one resource group's differential cases, then assert the Docker tier budget.
///
/// A group with no cases is NOT a silent skip: it still writes its fragment (which is what
/// proves the binary ran) and says so on stderr. The prerequisites are still required and
/// still checked — "no case today" must not quietly become "no oracle needed".
async fn drive(group: ResourceGroup) {
    // Prerequisites first, both fail-loud: an absent daemon or a mismatched oracle must
    // fail this lane, never skip it to a green. Docker is required only where the group
    // needs it; the oracle is required unconditionally, because that is what this lane IS.
    if driver::needs_docker(group) {
        ff(prereq::require_docker().await);
    }
    let oracle = ff(Oracle::acquire().await);
    let root = workspace_root();

    let registry = Registry::load(&parity_root())
        .unwrap_or_else(|e| panic!("the parity case set must load: {e}"));
    let cases = driver::cases_in_lane_and_group(&registry.cases, Lane::Differential, group);
    if cases.is_empty() {
        eprintln!(
            "note: no differential case declares resourceGroup `{}` yet",
            driver::group_slug(group)
        );
    }

    let cfg = Arc::new(DriverConfig {
        binary: BINARY.to_string(),
        deacon_path: PathBuf::from(env!("CARGO_BIN_EXE_deacon")),
        oracle: Some(oracle),
        fixtures_root: root.join("parity").join("fixtures"),
        report_root: report_root(),
    });

    let run = ff(driver::drive_group(Arc::clone(&cfg), cases, group).await);
    ff(driver::emit(&run));

    if driver::needs_docker(group) {
        // Record THIS group's wall clock before asserting, so the assertion below folds in
        // a complete picture of whatever has finished so far.
        ff(driver::record_timing(&cfg, &run).await);
        assert_tier_within_budget(&cfg);
    }

    assert!(
        run.failures.is_empty(),
        "differential divergence(s) in resource group `{}`:\n{}",
        driver::group_slug(group),
        run.failures.join("\n"),
    );
}

/// FR-077a / research Decision 10: the Docker tier's own measured wall clock must stay
/// within [`TIER_BUDGET`], and exceeding it fails with the NUMBER and the SLOWEST CASES.
///
/// The tier spans this binary's driver functions, which nextest runs as sibling processes.
/// Each records its group's span into a per-run artifact tree, and the fold below takes
/// `max(finished) - min(started)` across every artifact present — the true tier wall clock,
/// not the sum (which would over-count concurrent groups). A process that runs before its
/// siblings sees a partial fold, which can only UNDER-report; the last to finish sees the
/// whole tier. So the tier can never pass by measuring less than happened, and the run fails
/// in at least one test when the budget is genuinely blown.
fn assert_tier_within_budget(cfg: &DriverConfig) {
    let summary = ff(driver::tier_summary(&cfg.report_root, &cfg.binary));
    eprintln!(
        "docker conformance tier: {:?} elapsed across group(s) [{}], budget {:?}",
        summary.elapsed,
        summary.groups.join(", "),
        TIER_BUDGET
    );
    if let Some(violation) = driver::budget_violation(&summary, TIER_BUDGET) {
        panic!("{violation}");
    }
}

/// Resource group `none` — the config-only differential cases (`read-configuration`,
/// `doctor`, `build --output` and friends). The bulk of the lane.
#[tokio::test]
async fn differential_group_none() {
    drive(ResourceGroup::None).await;
}

/// Resource group `fs-heavy` — significant filesystem work, no Docker.
#[tokio::test]
async fn differential_group_fs_heavy() {
    drive(ResourceGroup::FsHeavy).await;
}

/// Resource group `docker-shared` — safe concurrent daemon use.
///
/// Every Docker case runs in its own isolated external temp workspace, so its
/// `devcontainer.local_folder` label (and therefore its container/network/volume names) is
/// unique; four cases run at a time without colliding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn differential_group_docker_shared() {
    drive(ResourceGroup::DockerShared).await;
}

/// Resource group `docker-exclusive` — exclusive daemon access, driven serially.
///
/// A case lands here when it manipulates state the daemon shares across containers, so its
/// driver runs one case at a time even though the tier as a whole is concurrent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn differential_group_docker_exclusive() {
    drive(ResourceGroup::DockerExclusive).await;
}

// ---------------------------------------------------------------------------------
// The container-backed error-path tier (024 US4, T096/T098/T099)
// ---------------------------------------------------------------------------------

/// The registry's error-path cases, id-sorted.
fn error_path_cases() -> Vec<parity_harness::model::TestCase> {
    let registry = Registry::load(&parity_root())
        .unwrap_or_else(|e| panic!("the parity case set must load: {e}"));
    let mut cases: Vec<_> = registry
        .cases
        .iter()
        .filter(|c| c.error_path_tier)
        .cloned()
        .collect();
    cases.sort_by(|a, b| a.id.cmp(&b.id));
    assert!(
        !cases.is_empty(),
        "the error-path tier is empty; SC-007 requires a case for each later-stage failure \
         point"
    );
    cases
}

/// A `DriverConfig` for the tier tests below, with prerequisites already checked.
async fn tier_config(report_root: &std::path::Path) -> Arc<DriverConfig> {
    ff(prereq::require_docker().await);
    let oracle = ff(Oracle::acquire().await);
    let root = workspace_root();
    Arc::new(DriverConfig {
        binary: BINARY.to_string(),
        deacon_path: PathBuf::from(env!("CARGO_BIN_EXE_deacon")),
        oracle: Some(oracle),
        fixtures_root: root.join("parity").join("fixtures"),
        report_root: report_root.to_path_buf(),
    })
}

/// T096 (US4 scenario 1, FR-042): an error-path case records the failing STAGE and each
/// side's outcome, and reaches a definite verdict.
///
/// This is the tier's whole claim, and it is the one thing a green run does not by itself
/// establish. A case that never got past configuration read agrees too; so does one whose
/// declared later stage was never reached. What is asserted is therefore not "it passed"
/// but "the evidence says which stage, and what each side did there":
///
/// - the verdict is `agree` or `allowed-difference` — a definite verdict, never absent;
/// - the exit-code detail names the DECLARED stage, not a coarser inference of it;
/// - the operation that declared the failure really did fail on deacon's side (a declared
///   stage nothing reached would otherwise be a claim the run silently contradicts);
/// - for a differential, the REFERENCE's outcome is recorded too, so a divergence is a
///   statement about two observed behaviours rather than about one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_error_path_case_records_the_failing_stage_and_each_sides_outcome() {
    use parity_harness::evidence::Outcome;
    use parity_harness::model::{CHAN_EXIT_CODE, OracleType};

    let reports = tempfile::tempdir().expect("tempdir");
    let cfg = tier_config(reports.path()).await;
    let cases = error_path_cases();

    for case in &cases {
        let verdict = ff(parity_harness::runner::run_case(case, &cfg.run_config()).await);
        assert!(
            matches!(verdict.overall, Outcome::Agree | Outcome::AllowedDifference),
            "{}: reached `{}` — the tier's cases are characterized, so an uncharacterized \
             outcome means the later stage stopped behaving as recorded",
            case.id,
            verdict.overall.as_str()
        );

        for (op_id, declared) in case.later_stage_failure_phases() {
            // `ChannelVerdict` carries no operation id, and a case may declare the same
            // channel on several operations (the teardown case observes `chan-exit-code`
            // three times). The verdicts are produced in `case.expected` order, so the
            // DECLARING operation's verdict is found by resolving each expectation's target
            // — matching on channel alone would silently read a different operation's.
            let position = case
                .expected
                .iter()
                .position(|exp| {
                    exp.channel == CHAN_EXIT_CODE
                        && match &exp.operation {
                            Some(id) => id == op_id,
                            None => case.operations.last().map(|o| o.id.as_str()) == Some(op_id),
                        }
                })
                .unwrap_or_else(|| {
                    panic!(
                        "{}: operation {op_id:?} declares `{}` but no exit-code expectation \
                         observes it",
                        case.id,
                        declared.as_str()
                    )
                });
            let exit = verdict.channels.get(position).unwrap_or_else(|| {
                panic!(
                    "{}: expected {} channel verdicts, got {}",
                    case.id,
                    case.expected.len(),
                    verdict.channels.len()
                )
            });
            let detail = exit.detail.as_ref().unwrap_or_else(|| {
                panic!(
                    "{}: the exit-code verdict for operation {op_id:?} carries no detail",
                    case.id
                )
            });

            assert_eq!(
                detail.get("failurePhase").and_then(|v| v.as_str()),
                Some(declared.as_str()),
                "{}: operation {op_id:?} declares `{}` but the verdict records {:?}; the \
                 recorded stage must be the reviewed one (FR-042)",
                case.id,
                declared.as_str(),
                detail.get("failurePhase")
            );

            let sides = detail
                .get("sides")
                .unwrap_or_else(|| panic!("{}: verdict records no per-side outcome", case.id));
            assert_eq!(
                sides.pointer("/deacon/failed").and_then(|v| v.as_bool()),
                Some(true),
                "{}: declares a failure at `{}` that deacon's run did not produce — the \
                 stage is recorded and nothing reached it: {sides}",
                case.id,
                declared.as_str()
            );
            if case.oracle_type == Some(OracleType::LiveDifferential) {
                assert!(
                    sides
                        .get("reference")
                        .is_some_and(|r| r.get("failed").is_some()),
                    "{}: is a differential but records no outcome for the reference side, so \
                     its verdict states a disagreement without saying what the other side \
                     did (FR-042): {sides}",
                    case.id
                );
            }
        }
    }
}

/// T098 (US4 scenario 3, FR-045): every container, network, volume, image and temp directory is
/// reclaimed — on success AND on the failing runs the tier is made of.
///
/// An error-path case fails partway BY CONSTRUCTION, which is exactly the run where cleanup
/// is skipped: the teardown step never happens because the step before it did not finish.
/// `docker_channels.rs` proves the RAII guard fires on an unwind in isolation; what is
/// checked here is the property in situ, over the real tier.
///
/// **Measured by attribution, not by a global count.** The obvious check — total containers
/// before vs after — is wrong here for a reason worth recording: nextest's `parity` group
/// runs two test functions at a time, so a sibling driver is creating and destroying
/// resources throughout this window, and a global count reports its churn as this tier's
/// leak (and could hide a real leak behind its cleanup).
///
/// **Attribution is by the tier's OWN workspaces, not by "a workspace that no longer
/// exists"** (#1070). Every resource this tier can leak is named for, or labelled with, the
/// isolated workspace its case ran in: a container's `devcontainer.local_folder` label, a
/// Compose resource's `<project>_…` name (the project is the workspace basename), and the
/// harness's own `dcr-<pid>-<seq>-…` names. The harness records every workspace it creates
/// ([`parity_harness::workspace::workspaces_created`]); nextest runs each test in its own
/// process, so the slice appended during this test's window is exactly this tier's
/// workspaces and no sibling's. The guard matches against that set. An earlier version asked
/// instead whether a resource's workspace still existed on disk, which a sibling satisfies
/// TRANSIENTLY mid-teardown (its temp directory goes a beat before its Compose network), and
/// patched the race with a 10-second grace window (#442) that CI load outlasted (#1070). No
/// window is needed now: `run_case` awaits its own reclamation, so once the loop below
/// returns, anything still carrying one of these names is this tier's and will never be
/// removed by anyone.
///
/// **The temp directory is deliberately not measured here.** It is covered where its
/// removal is observed directly: `workspace.rs::tempdir_is_removed_on_drop` (the guard
/// removes it on drop) and `docker_channels.rs::cleanup_runs_on_unwind_drop` (the drop
/// happens on an unwind, which is the failing-run case this tier is made of). What is
/// asserted here is the Docker residue, the half that survives the process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_error_path_tier_reclaims_every_resource_it_creates() {
    let reports = tempfile::tempdir().expect("tempdir");
    let cfg = tier_config(reports.path()).await;
    let cases = error_path_cases();

    let harness_named_before = harness_named_resources();
    let first_workspace = parity_harness::workspace::workspaces_created().len();
    for case in &cases {
        // The verdict is T096's subject; here only the side effects matter, so a failure to
        // run is still surfaced (fail-loud) but the outcome itself is not re-asserted.
        let _ = ff(parity_harness::runner::run_case(case, &cfg.run_config()).await);
    }
    let own =
        TierWorkspaces::new(&parity_harness::workspace::workspaces_created()[first_workspace..]);
    assert!(
        !own.basenames.is_empty(),
        "the error-path tier created no isolated workspace, so there is nothing to attribute \
         a leak to and this guard would pass vacuously"
    );

    let after = residual_snapshot(&own);
    let leaked_named: std::collections::BTreeSet<String> = harness_named_resources()
        .difference(&harness_named_before)
        .cloned()
        .collect();

    assert!(
        after.containers.is_empty(),
        "the tier left container(s) behind, each labelled with one of its own isolated \
         workspaces: {:?}. A case that fails partway must still reclaim what it created \
         (FR-045)",
        after.containers
    );

    assert!(
        leaked_named.is_empty(),
        "the tier left harness-named network(s)/volume(s) behind: {leaked_named:?}"
    );

    assert!(
        after.compose.is_empty(),
        "the tier left Compose network(s)/volume(s) behind, each named for one of its own \
         isolated workspaces: {:?}. These outlive both `deacon down` (which computes a \
         different project name) and the container label sweep (only containers carry \
         `devcontainer.local_folder`), and they accumulate until the daemon answers a compose \
         `up` with \"all predefined address pools have been fully subnetted\" — a leak that \
         surfaces as a flake in an unrelated case",
        after.compose
    );

    assert!(
        after.images.is_empty(),
        "the tier left image(s) behind, each named for one of its own isolated workspaces: \
         {:?}. Both CLIs name what they build for the WORKSPACE (`vsc-<folder>-<sha256>…`, \
         Compose's `<project>-<service>`), so nothing but the harness can reclaim them",
        after.images
    );
}

/// The cases [`image_building_cases_reclaim_every_image_either_side_builds`] drives: one per
/// way a CLI names an image it builds for a workspace. The error-path tier above builds
/// almost nothing (its cases fail before a build, or run a pulled image as root), so its
/// image assertion alone would pass whether or not images were reclaimed.
const IMAGE_BUILDING_CASES: &[&str] = &[
    // A Dockerfile config whose non-root user is remapped: `vsc-<folder>-<sha256>-uid`.
    "case-up-upstream-remote-user-uid-remap",
    // An image config with a local Feature: the reference's `vsc-…-features` and deacon's
    // `deacon-devcontainer-features:<workspaceHash>`.
    "case-up-feature-single-differential",
    // A Compose `build:` service: `<project>-<service>`, and the remap on top of it.
    "case-up-compose-image-metadata-differential",
    // `build` with Features over a Dockerfile.
    "case-build-dockerfile-feature-differential",
];

/// Every image either side builds for a case's workspace is reclaimed with the workspace.
///
/// Measured before this guard existed: one development daemon held ~540 reference-built
/// `vsc-deacon-conf-…` images and ~100 Compose-built `deacon-conf-…_devcontainer-<service>`
/// images, about 10 GB, every one named for a workspace that no longer existed — because
/// the harness reclaimed each case's containers, networks and volumes, and the images only
/// when the case itself had named the tag. Attributed the same way as the error-path tier's
/// guard (by this test's OWN workspaces), so a sibling test building concurrently is neither
/// blamed nor able to hide a leak. Verdicts are not this test's subject.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn image_building_cases_reclaim_every_image_either_side_builds() {
    let reports = tempfile::tempdir().expect("tempdir");
    let cfg = tier_config(reports.path()).await;
    let registry = Registry::load(&parity_root())
        .unwrap_or_else(|e| panic!("the parity case set must load: {e}"));

    let first_workspace = parity_harness::workspace::workspaces_created().len();
    for id in IMAGE_BUILDING_CASES {
        let case = registry
            .cases
            .iter()
            .find(|c| c.id == *id)
            .unwrap_or_else(|| panic!("image-building case `{id}` is not in the registry"));
        let _ = ff(parity_harness::runner::run_case(case, &cfg.run_config()).await);
    }
    let own =
        TierWorkspaces::new(&parity_harness::workspace::workspaces_created()[first_workspace..]);
    assert!(
        !own.basenames.is_empty(),
        "the image-building cases created no isolated workspace, so this guard would pass \
         vacuously"
    );

    let after = residual_snapshot(&own);
    assert!(
        after.images.is_empty(),
        "image(s) built for this test's own workspaces survived their cases: {:?}",
        after.images
    );
    assert!(
        after.containers.is_empty() && after.compose.is_empty(),
        "the image-building cases left containers {:?} / Compose resources {:?} behind",
        after.containers,
        after.compose
    );
}

/// T099 (US4 scenario 4, FR-045): two concurrent cases observe none of each other's
/// resources.
///
/// Driven by running the SAME case twice at once, which is the strongest form of the
/// question: identical fixture, identical configuration, therefore identical container
/// identity — UNLESS each run's isolated workspace really does make it different. The case
/// chosen creates a container and then tears it down, so a collision is not merely
/// theoretical: two runs sharing a `devcontainer.local_folder` label would have one run's
/// `down` remove the other's container, and the other's teardown assertions would then be
/// reporting on a container it never created.
///
/// Both runs must reach the same definite verdict they reach alone. A weaker check — that
/// the workspaces differ — would pass on a harness that computed distinct paths and then
/// labelled both containers identically anyway.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_error_path_cases_observe_none_of_each_others_resources() {
    use parity_harness::evidence::Outcome;

    let reports = tempfile::tempdir().expect("tempdir");
    let cfg = tier_config(reports.path()).await;
    let case = error_path_cases()
        .into_iter()
        .find(|c| {
            c.operations
                .iter()
                .any(|op| op.subcommand == "up" && op.expect_failure_phase.is_none())
        })
        .expect(
            "the tier needs a case whose `up` SUCCEEDS, or a collision could not manifest as \
             a shared container in the first place",
        );

    let a = {
        let (cfg, case) = (Arc::clone(&cfg), case.clone());
        tokio::spawn(
            async move { parity_harness::runner::run_case(&case, &cfg.run_config()).await },
        )
    };
    let b = {
        let (cfg, case) = (Arc::clone(&cfg), case.clone());
        tokio::spawn(
            async move { parity_harness::runner::run_case(&case, &cfg.run_config()).await },
        )
    };
    let a = ff(a.await.expect("concurrent case A completed"));
    let b = ff(b.await.expect("concurrent case B completed"));

    for (label, verdict) in [("A", &a), ("B", &b)] {
        assert!(
            matches!(verdict.overall, Outcome::Agree | Outcome::AllowedDifference),
            "concurrent run {label} of `{}` reached `{}`; run alone it does not, so the two \
             runs saw each other's resources",
            case.id,
            verdict.overall.as_str()
        );
    }
    assert_eq!(
        a.overall, b.overall,
        "two concurrent runs of `{}` disagreed with each other, which they can only do by \
         sharing something",
        case.id
    );
}

/// The isolated workspaces one tier created, as the two spellings its Docker resources carry.
struct TierWorkspaces {
    /// Workspace basenames, lowercased: the Compose project name a workspace yields, and the
    /// leaf of a `devcontainer.local_folder` label. `DockerWorkspace::new` already names the
    /// workspace in lowercase (#442); the fold keeps the comparison correct if it ever stops.
    basenames: std::collections::BTreeSet<String>,
    /// The workspace paths as the harness created them, and so as it passed them to
    /// `--workspace-folder`: what deacon's `org.deacon.localFolder` image label records.
    paths: Vec<PathBuf>,
}

impl TierWorkspaces {
    fn new(paths: &[PathBuf]) -> TierWorkspaces {
        TierWorkspaces {
            basenames: paths
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .collect(),
            paths: paths.to_vec(),
        }
    }

    /// Whether `folder` (a `devcontainer.local_folder` label) names one of these workspaces.
    /// Compared by leaf, which survives any spelling of the directory above it.
    fn owns_folder(&self, folder: &str) -> bool {
        std::path::Path::new(folder.trim())
            .file_name()
            .is_some_and(|n| {
                self.basenames
                    .contains(&n.to_string_lossy().to_ascii_lowercase())
            })
    }

    /// Whether a network/volume name belongs to a Compose project rooted in one of these
    /// workspaces. Compose names every resource `<project>_<resource>` and both CLIs derive
    /// the project from the workspace DIRECTORY, so the leading segment is its basename.
    fn owns_compose_resource(&self, name: &str) -> bool {
        name.split_once('_')
            .is_some_and(|(head, _)| self.basenames.contains(&head.to_ascii_lowercase()))
    }

    /// Whether an image repository is named for one of these workspaces: the reference's
    /// `vsc-<basename>-<sha256>…` and Compose's `<basename>_devcontainer-<service>` both
    /// carry the basename as a whole `-`/`_`-delimited run of segments.
    fn owns_image(&self, repository: &str) -> bool {
        let repository = repository.to_ascii_lowercase();
        let segments: Vec<&str> = repository.split(['-', '_', '/']).collect();
        self.basenames.iter().any(|basename| {
            let wanted: Vec<&str> = basename.split(['-', '_']).collect();
            segments
                .windows(wanted.len())
                .any(|w| w == wanted.as_slice())
        })
    }
}

/// What the daemon holds that is attributable to ONE tier's workspaces, for T098.
struct Residual {
    /// Containers whose `devcontainer.local_folder` label names one of the tier's workspaces.
    containers: std::collections::BTreeSet<String>,
    /// Networks and volumes a COMPOSE project rooted in one of the tier's workspaces created.
    /// These are invisible to [`harness_named_resources`] (the harness did not name them) and
    /// to the container sweep (only containers carry `devcontainer.local_folder`), which is
    /// how 28 of them accumulated before anything noticed.
    compose: std::collections::BTreeSet<String>,
    /// Images named for one of the tier's workspaces — what either CLI built for it.
    images: std::collections::BTreeSet<String>,
}

/// The prefix `DockerWorkspace::resource_name` gives every network/volume it names, for THIS
/// process (`dcr-<pid>-<seq>-…`) — a sibling test runs in another process under nextest.
fn harness_resource_prefix() -> String {
    format!("dcr-{}-", std::process::id())
}

fn residual_snapshot(own: &TierWorkspaces) -> Residual {
    let mut containers = std::collections::BTreeSet::new();
    for line in docker_lines(&[
        "ps",
        "-a",
        "--no-trunc",
        "--format",
        "{{.ID}}\t{{.Label \"devcontainer.local_folder\"}}",
    ]) {
        let Some((id, folder)) = line.split_once('\t') else {
            continue;
        };
        if own.owns_folder(folder) {
            containers.insert(format!("{} ({})", &id[..12.min(id.len())], folder.trim()));
        }
    }

    let mut compose = std::collections::BTreeSet::new();
    for (kind, name) in network_and_volume_names() {
        if own.owns_compose_resource(&name) {
            compose.insert(format!("{kind}:{name}"));
        }
    }

    let mut images: std::collections::BTreeSet<String> =
        docker_lines(&["images", "-a", "--format", "{{.Repository}}:{{.Tag}}"])
            .into_iter()
            .filter(|reference| {
                reference
                    .rsplit_once(':')
                    .is_some_and(|(repository, _)| own.owns_image(repository))
            })
            .collect();
    // What deacon built for a workspace under a name that does not carry it —
    // `deacon-build:<hash>`, keyed on the configuration or the image's own ID — is found by
    // the `org.deacon.localFolder` label deacon stamps on everything it builds.
    let label = parity_harness::workspace::DEACON_IMAGE_LOCAL_FOLDER_LABEL;
    for path in &own.paths {
        let folder = path.to_string_lossy();
        for line in docker_lines(&[
            "images",
            "-a",
            "--no-trunc",
            "--filter",
            &format!("label={label}={folder}"),
            "--format",
            "{{.ID}}\t{{.Repository}}:{{.Tag}}",
        ]) {
            images.insert(format!("{line} ({label}={folder})"));
        }
    }

    Residual {
        containers,
        compose,
        images,
    }
}

/// Networks and volumes named by this process's `DockerWorkspace::resource_name`.
fn harness_named_resources() -> std::collections::BTreeSet<String> {
    let prefix = harness_resource_prefix();
    network_and_volume_names()
        .into_iter()
        .filter(|(_, name)| name.starts_with(&prefix))
        .map(|(kind, name)| format!("{kind}:{name}"))
        .collect()
}

/// Every network and volume on the daemon, as `(kind, name)`.
fn network_and_volume_names() -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (kind, args) in [
        ("network", ["network", "ls", "--format", "{{.Name}}"]),
        ("volume", ["volume", "ls", "--format", "{{.Name}}"]),
    ] {
        out.extend(docker_lines(&args).into_iter().map(|name| (kind, name)));
    }
    out
}

/// The non-empty lines `docker <args>` printed. A probe that cannot run FAILS the test: an
/// empty listing is what a clean daemon looks like, so a swallowed probe failure would be
/// read as "nothing leaked".
fn docker_lines(args: &[&str]) -> Vec<String> {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("`docker {}` could not run: {e}", args.join(" ")));
    assert!(
        out.status.success(),
        "`docker {}` failed ({}): {}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------------
// T112 (US5 acceptance scenario 3): both lifecycle-hook FORMS are observed distinctly.
// ---------------------------------------------------------------------------------

/// A lifecycle hook declared as an ARRAY (`["sh","-c",…]`, an argv) and one declared as an
/// OBJECT (`{"first": …, "second": …}`, named commands) are two different spellings that a
/// CLI can implement independently — and an implementation that ran only the first named
/// command of an object hook, or that treated the argv array as a sequence of shell
/// commands, would still exit 0.
///
/// So the assertion is not "the cases pass". It is that the two forms produced DISTINCT,
/// non-empty observations that could not have come from the other form: the array case wrote
/// exactly the one file its argv writes, and the object case wrote BOTH of its files, each
/// with its own command's output. Running the two cases in one test is what makes them
/// comparable — a form observed in isolation cannot show that it was distinguished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_lifecycle_hook_forms_are_observed_distinctly() {
    let report_root = report_root().join("us5-lifecycle-forms");
    let cfg = tier_config(&report_root).await;

    let registry = Registry::load(&parity_root())
        .unwrap_or_else(|e| panic!("the parity case set must load: {e}"));
    let cases: Vec<_> = registry
        .cases
        .iter()
        .filter(|c| {
            c.id == "case-up-lifecycle-array-form" || c.id == "case-up-lifecycle-object-form"
        })
        .cloned()
        .collect();
    assert_eq!(
        cases.len(),
        2,
        "both lifecycle-form cases must exist; FR-047 needs the array form AND the object \
         form, and one without the other proves neither was distinguished"
    );

    let run = ff(driver::drive_group(Arc::clone(&cfg), cases, ResourceGroup::DockerShared).await);
    assert!(
        run.failures.is_empty(),
        "both lifecycle forms must be observed as declared: {}",
        run.failures.join("\n")
    );

    // Live agreement is necessary but not sufficient: it says each case matched its own
    // declaration, not that the two declarations describe DIFFERENT observations. That part
    // is structural, and it is checked against the records the runner just executed.
    let asserted_files = |case_id: &str| -> std::collections::BTreeMap<String, String> {
        let case = registry
            .cases
            .iter()
            .find(|c| c.id == case_id)
            .unwrap_or_else(|| panic!("{case_id} is in the registry"));
        case.expected
            .iter()
            .filter(|e| e.channel == "chan-file-content")
            .filter_map(|e| e.assertion.as_ref())
            .filter_map(|a| a.get("jsonSubset"))
            .filter_map(|s| s.as_object())
            .flat_map(|o| o.iter())
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    };

    let array = asserted_files("case-up-lifecycle-array-form");
    let object = asserted_files("case-up-lifecycle-object-form");

    assert_eq!(
        array.get("lifecycle-array.txt").map(String::as_str),
        Some("array-form\n"),
        "the array form is observed by the one file its argv writes: {array:?}"
    );
    assert_eq!(
        object.get("lifecycle-object-first.txt").map(String::as_str),
        Some("object-first\n"),
        "the object form is observed by its FIRST named command's file: {object:?}"
    );
    assert_eq!(
        object
            .get("lifecycle-object-second.txt")
            .map(String::as_str),
        Some("object-second\n"),
        "…and its SECOND — an implementation that stopped after one command would pass \
         every exit-code assertion, so both files must be observed: {object:?}"
    );

    // Distinct, not merely both present: neither form's observation overlaps the other's,
    // so a green run cannot be a green run of the same thing twice.
    assert!(
        array.keys().all(|k| !object.contains_key(k)),
        "the two forms must be told apart by their observations, not by the case id alone: \
         array={array:?} object={object:?}"
    );
}

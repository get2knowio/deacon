//! Per-channel observers for the declarative conformance runner (research D7, contract
//! observer-channel.md, 022-conformance-runner).
//!
//! One module per observable channel, each implementing the small [`ChannelObserver`]
//! contract. The runner invokes ONLY the observers a case's `expected`/`fsAllowlist`
//! declares, so a pure `read-configuration` CLI case pays nothing for Docker
//! inspection (research D7). Filesystem capture is allowlist-scoped, never a full-tree
//! diff (clarify Q1).
//!
//! MODULE STATUS: the contract ([`ChannelObserver`] + [`RunContext`]) is defined here,
//! and the CLI-process observer (`cli_process`, covering exit-code / stdout / stderr /
//! structured-output) is implemented for User Story 1. The remaining observers land per
//! user story: `filesystem` in US3 (T044), and `image` / `container_graph` /
//! `injected_process` / `temporal` in US5 (T053–T056) — those submodules are still
//! scaffolding.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::model::{
    CHAN_EXIT_CODE, CHAN_FILE_CONTENT, CHAN_FILESYSTEM, CHAN_STDERR, CHAN_STDOUT,
    CHAN_STRUCTURED_OUTPUT, FailurePhase, Operation,
};

use crate::HarnessError;
use crate::evidence::RawChannelEvidence;

pub mod cli_process;
pub mod container_graph;
pub mod container_state;
pub mod derived;
pub mod filesystem;
pub mod image;
pub mod injected_process;
pub mod temporal;

/// The process-level result of running one operation's CLI invocation, captured once by
/// the runner and read by the CLI-process observer(s) for that operation.
///
/// Holding the outcome on the [`RunContext`] (rather than having each observer re-run
/// the command) means the operation runs exactly once and every declared channel
/// observes the SAME invocation — the model the Docker channels also follow (they
/// inspect state left behind by the single run).
#[derive(Debug, Clone)]
pub struct ProcessOutcome {
    /// Exit code, or `None` when terminated by signal.
    pub exit_code: Option<i32>,
    /// Whether the process exited successfully (status 0).
    pub success: bool,
    /// Verbatim stdout bytes.
    pub stdout: Vec<u8>,
    /// Verbatim stderr bytes.
    pub stderr: Vec<u8>,
    /// The inferred failure phase, present ONLY when the operation failed (FR-009,
    /// closed set §8). `None` on success.
    pub failure_phase: Option<FailurePhase>,
}

/// What the runner hands each observer for a capture: the workspace the case ran in,
/// (once a container exists) its id for the Docker-backed channels, and the per-op
/// process outcomes captured by the runner.
///
/// This grows as the Docker observers land (a container runtime handle, probed env) —
/// always via additive fields so existing observers keep compiling.
#[derive(Debug, Clone)]
pub struct RunContext {
    /// The workspace the case's operations ran against (US5 makes this an isolated
    /// external temp dir; US1 config-only cases run against the committed fixture dir).
    pub workspace: PathBuf,
    /// Which implementation produced this evidence.
    ///
    /// Carried so the normalizer can apply a rule to the SIDE whose behavior it
    /// compensates rather than to both (024 US5, T123): the since-deleted
    /// `drop_absent_optional` (#916) compensated for deacon's unconditional serialization
    /// of modeled optionals, and applying it to the reference as well erased the
    /// reference's faithful null/empty/omitted distinction — the one FR-055 requires be
    /// preserved.
    pub side: crate::exec::Side,
    /// The container id, once the case has brought one up. `None` for pure CLI-process
    /// cases that never create a container.
    pub container_id: Option<String>,
    /// The full `docker inspect` object for [`RunContext::container_id`], captured ONCE by
    /// the runner (off the async executor via `spawn_blocking`) after the container exists.
    /// The Docker channel observers read THIS instead of each spawning their own
    /// `docker inspect` — so a case pays a single inspect, and no observer blocks the async
    /// executor (finding #4). `None` when no container exists / it was removed.
    pub container_inspect: Option<serde_json::Value>,
    /// The full `docker inspect` object for the IMAGE a `build` operation produced,
    /// captured once by the runner from the tag the case passed as `--image-name
    /// ${IMAGE_TAG}`.
    ///
    /// Separate from [`RunContext::container_inspect`] because a `build` leaves an image
    /// and no container: the container probe finds nothing, and folding the two into one
    /// field would make "no container" and "no image" indistinguishable at the observer.
    /// `None` when the case ran no build (or the build failed).
    pub image_inspect: Option<serde_json::Value>,
    /// The tag the runner assigned this run's `${IMAGE_TAG}`, when the case used one.
    ///
    /// Carried so the normalizer can rewrite it to `<IMAGE_TAG>` (`image_tag_token`): the
    /// tag is unique per case run and per side, so a reported `imageName` is otherwise
    /// different by construction on every run and on both sides.
    pub image_tag: Option<String>,
    /// The case-local registry's host (`localhost:<port>`), when the case declares one
    /// (#882).
    ///
    /// Carried so the normalizer can rewrite it to `<REGISTRY>`: the port is ephemeral, so
    /// a Feature id the CLI echoes back (`localhost:41234/feat/marker:1` in a metadata
    /// label, a lockfile key, a log line) would otherwise differ on every run. Both sides of
    /// a differential share ONE port, so this is run-to-run stability, not a mask over a
    /// side-to-side difference.
    pub registry_host: Option<String>,
    /// The case's `fsAllowlist` — the path/glob allowlist the filesystem observer is
    /// scoped to (clarify Q1: allowlist-scoped, never a full-tree diff). Empty for cases
    /// with no filesystem expectation.
    pub fs_allowlist: Vec<String>,
    /// The AUTHORED configuration property names, read from the workspace ONCE at context
    /// construction — i.e. before any operation runs.
    ///
    /// Same rationale as [`RunContext::container_inspect`]: an observer must not perform
    /// its own filesystem reads on every capture. Beyond the repeated I/O (up to three
    /// file opens per operation, per side, per case), reading at OBSERVE time reads the
    /// workspace at the wrong moment — an operation that rewrites the configuration
    /// (`templates apply`, or a `workspace-file` injected regression) would change the
    /// authored set out from under the document being classified, and deacon's and the
    /// reference's temp workspaces would be read at different instants.
    pub authored_properties: std::collections::BTreeSet<String>,
    /// How many containers the workspace label matched after the final `up`, and how many
    /// of them were running. Captured by the runner from the same two `docker ps` probes
    /// that decide which container the Docker channels observe, so no observer pays for it.
    ///
    /// This is what lets a case ASSERT that one `up` leaves one live container rather than
    /// assume it (#371): deacon recreates on a changed configuration and, until that fix,
    /// left the superseded container running, so a workspace accrued one live container
    /// per configuration edit and nothing in the suite could see it. `None` for cases that
    /// never brought a container up.
    pub workspace_containers: Option<WorkspaceContainerCensus>,
    /// Per-operation process outcomes, keyed by `Operation::id`, populated by the runner
    /// before observers run.
    outcomes: HashMap<String, ProcessOutcome>,
    /// Per-operation container snapshots (the container id + temporal state AT that op's
    /// boundary), keyed by `Operation::id`. Populated by the runner after each Docker op
    /// so the invariant/metamorphic oracle can compare state ACROSS operations (US6).
    op_snapshots: HashMap<String, OpSnapshot>,
}

/// How many containers a workspace has, and how many are live.
///
/// Deliberately a COUNT and not the id set: ids are random hex and differ on every run and
/// between the two sides, so they could never be compared; the count is the property the
/// invariant is actually about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceContainerCensus {
    /// Containers matching the workspace label in ANY state. After a deacon recreate this
    /// is >1: the superseded generation is stopped, not removed, so it stays inspectable
    /// and recoverable with `docker start`.
    pub total: usize,
    /// How many of them are running. The invariant #371 establishes is that this is 1
    /// after any successful single-container `up`, however many generations preceded it.
    pub running: usize,
}

/// The container state captured at one operation's boundary (US6 metamorphic evaluation).
#[derive(Debug, Clone, PartialEq)]
pub struct OpSnapshot {
    /// The primary container id observed after this op (`None` = no container / removed).
    /// This is the first of [`OpSnapshot::container_ids`] — kept for callers that need a
    /// single id.
    pub container_id: Option<String>,
    /// EVERY container id matching this op's workspace label at its boundary, sorted. The
    /// metamorphic oracle needs the full SET, not just one: a non-idempotent op that left a
    /// SECOND container behind has `len > 1`, and observing a single id would mask exactly
    /// the failure the idempotence relationship exists to catch (finding #3).
    pub container_ids: Vec<String>,
    /// The `chan-temporal` evidence value at this op's boundary (status/running/restart).
    pub temporal: serde_json::Value,
}

impl RunContext {
    /// A context for a container-less run rooted at `workspace`, attributed to
    /// [`crate::exec::Side::Deacon`] (the side every unit test and every
    /// spec-expectation run observes). Use [`RunContext::for_side`] for the reference.
    pub fn new(workspace: PathBuf) -> RunContext {
        RunContext::for_side(workspace, crate::exec::Side::Deacon)
    }

    /// A context for a run rooted at `workspace` and produced by `side`.
    ///
    /// Snapshots the authored configuration property names HERE, before any operation
    /// runs — see [`RunContext::authored_properties`].
    pub fn for_side(workspace: PathBuf, side: crate::exec::Side) -> RunContext {
        let authored_properties = crate::observe::derived::authored_properties(&workspace);
        RunContext {
            workspace,
            side,
            container_id: None,
            container_inspect: None,
            image_inspect: None,
            image_tag: None,
            registry_host: None,
            fs_allowlist: Vec::new(),
            authored_properties,
            workspace_containers: None,
            outcomes: HashMap::new(),
            op_snapshots: HashMap::new(),
        }
    }

    /// Record an operation's process outcome (runner-side, before observers run).
    pub fn record_outcome(&mut self, op_id: impl Into<String>, outcome: ProcessOutcome) {
        self.outcomes.insert(op_id.into(), outcome);
    }

    /// The process outcome captured for `op_id`, if the operation ran.
    pub fn outcome(&self, op_id: &str) -> Option<&ProcessOutcome> {
        self.outcomes.get(op_id)
    }

    /// Every captured process outcome, mutably, in a DETERMINISTIC (op-id-sorted) order.
    ///
    /// Exists for one caller: the injected-regression harness
    /// ([`crate::inject`]), which perturbs the RAW captured artifact in the gap between
    /// capture and observation (024 US6). Nothing on the ordinary path mutates a captured
    /// outcome — evidence is recorded once and read, never rewritten — and the injector
    /// itself is gated on a process-level capability the ordinary drivers never take out.
    ///
    /// The sort is not cosmetic: a `HashMap` iteration order would make a perturbation's
    /// application order vary run to run, and FR-069 requires the same inputs to produce
    /// the same classification.
    pub fn outcomes_mut(&mut self) -> impl Iterator<Item = &mut ProcessOutcome> {
        // Collect the `(key, &mut value)` pairs and sort them, rather than sorting the keys
        // and indexing back into the map — the borrow checker will not let a key list index
        // a map it is also lending out mutably, and this form needs no second lookup.
        let mut pairs: Vec<(&String, &mut ProcessOutcome)> = self.outcomes.iter_mut().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        pairs.into_iter().map(|(_, outcome)| outcome)
    }

    /// Record the container snapshot at an operation's boundary (runner-side, US6).
    pub fn record_op_snapshot(&mut self, op_id: impl Into<String>, snapshot: OpSnapshot) {
        self.op_snapshots.insert(op_id.into(), snapshot);
    }

    /// The container snapshot captured at `op_id`'s boundary, if any (US6).
    pub fn op_snapshot(&self, op_id: &str) -> Option<&OpSnapshot> {
        self.op_snapshots.get(op_id)
    }
}

/// The contract every channel observer implements (contract observer-channel.md).
///
/// An observer captures its one channel's evidence for a single operation. It returns
/// [`RawChannelEvidence`] with `present:false` when the channel could not be observed
/// for this op (distinct from a captured-but-empty value, FR-018), or a cause-specific
/// [`HarnessError`] when capture itself faults (never a silent skip, constitution IV).
pub trait ChannelObserver {
    /// The channel id this observer captures (`chan-…`), matching `channels.json`.
    fn channel(&self) -> &'static str;

    /// Capture this channel's evidence for `op` under `ctx`.
    fn capture(&self, ctx: &RunContext, op: &Operation)
    -> Result<RawChannelEvidence, HarnessError>;
}

/// Resolve the observer for a declared channel, or `None` when no observer for that
/// channel exists yet (the runner turns `None` into a fail-loud error — a case must
/// never declare a channel the harness cannot observe, constitution IV).
///
/// US1 wires the four CLI-process channels; US3 the filesystem channels; US5 the four
/// Docker channels.
pub fn observer_for(channel: &str) -> Option<Box<dyn ChannelObserver>> {
    use crate::model::{
        CHAN_CONTAINER_STATE, CHAN_IMAGE, CHAN_INJECTED_PROCESS, CHAN_PROCESS_GRAPH, CHAN_TEMPORAL,
    };
    match channel {
        CHAN_EXIT_CODE | CHAN_STDOUT | CHAN_STDERR | CHAN_STRUCTURED_OUTPUT => {
            cli_process::CliProcessObserver::for_channel(channel)
                .map(|o| Box::new(o) as Box<dyn ChannelObserver>)
        }
        CHAN_FILESYSTEM | CHAN_FILE_CONTENT => filesystem::FilesystemObserver::for_channel(channel)
            .map(|o| Box::new(o) as Box<dyn ChannelObserver>),
        CHAN_IMAGE => Some(Box::new(image::ImageObserver)),
        CHAN_PROCESS_GRAPH => Some(Box::new(container_graph::ContainerGraphObserver)),
        CHAN_INJECTED_PROCESS => Some(Box::new(injected_process::InjectedProcessObserver)),
        CHAN_TEMPORAL => Some(Box::new(temporal::TemporalObserver)),
        CHAN_CONTAINER_STATE => Some(Box::new(container_state::ContainerStateObserver)),
        _ => None,
    }
}

/// Evidence for a channel that could NOT be observed for this op (no container, or the
/// container is gone) — `present:false`, distinct from a captured-empty value (FR-018).
pub(crate) fn not_captured(channel: &'static str, op_id: &str) -> RawChannelEvidence {
    RawChannelEvidence {
        channel: channel.to_string(),
        operation: op_id.to_string(),
        present: false,
        value: serde_json::Value::Null,
    }
}

/// Run `docker inspect <id>` and return the first result object, `None` when the object
/// does not exist (container/image removed — a legitimate not-captured state), or a
/// fail-loud [`HarnessError::DockerUnavailable`] when `docker` itself cannot run.
///
/// This is a BLOCKING call. Async callers (the runner) must invoke it via
/// `tokio::task::spawn_blocking` so it never blocks the executor (finding #4); the
/// one-shot refresh / `snapshot check` CLIs and the `Drop` cleanup guard call it directly
/// (non-concurrent, like `Drop`). Observers never call it — they read the pre-fetched
/// [`RunContext::container_inspect`].
pub fn docker_inspect(id: &str) -> Result<Option<serde_json::Value>, HarnessError> {
    let output = std::process::Command::new("docker")
        .args(["inspect", id])
        .output()
        .map_err(|e| HarnessError::DockerUnavailable {
            cause: format!("could not run `docker inspect {id}`: {e}"),
        })?;
    if !output.status.success() {
        // Non-zero for "No such object" — treat as not-present, not a harness fault.
        return Ok(None);
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| HarnessError::DockerUnavailable {
            cause: format!("`docker inspect {id}` returned non-JSON: {e}"),
        })?;
    Ok(parsed.as_array().and_then(|a| a.first()).cloned())
}

/// Parse a Docker `Env` array of `"KEY=VALUE"` strings into a `{ key: value }` object
/// (shared by the image + injected-process observers).
pub(crate) fn env_array_to_object(env: &serde_json::Value) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    if let Some(items) = env.as_array() {
        for item in items {
            if let Some(s) = item.as_str() {
                let (k, v) = s.split_once('=').unwrap_or((s, ""));
                map.insert(k.to_string(), serde_json::Value::String(v.to_string()));
            }
        }
    }
    serde_json::Value::Object(map)
}

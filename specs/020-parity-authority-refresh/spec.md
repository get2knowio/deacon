# Feature Specification: Parity Authority Refresh and Runtime Correctness

**Feature Branch**: `cursor/020-parity-authority-refresh-d3d3`

**Created**: 2026-12-12

**Status**: Draft

**Input**: User description: "Use existing simple differential harness and SPEC_STATUS.md/ALLOWLIST.json; do not rebuild retired conformance layers. Verify oracle.json (0.89.0 at review) versus Dec 7 drift report 0.92.0 and current spec pin c95ffeed; inspect upstream changes, explicitly choose pinned reference and spec revisions, rebaseline on actual oracle and compare changed outputs case-by-case. Distinguish spec-conformant difference, intentional choice, extension and bug. Fix stale header references (0.87.0); never hand-edit measured expectations or use broad waivers. Bound #480 fixture mining to supported consumer behavior, prioritizing real artifacts/state/command execution over parse-only scenarios, mark omitted authoring/platform cases. Reassess template --omit-paths, inline cache, platform env variables, feature_set_digest and timeout note against source; fix scope-critical gaps or justify deferral. Test #799 on v0.5.0 packaged artifact: OrbStack/nondefault context, explicit builder, remote daemon, buildx-less paths; release already includes #606 fix, avoid recreating. Diagnose #723 intermittent Podman conmon exec and #785 removal race with repeated isolated and full-suite runs, record hypotheses and data; no global retry or test weakening. Verify concurrent up/down/rebuild, signals/exit status, lifecycle cancellation/timeouts, Compose profiles/service command and identity, lockfiles/frozen mode, Git worktrees and cleanup. Test interruption and ensure never remove unrelated containers, mounts, volumes or user files."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 03; readiness tasks 06–09, 11). Repo: get2knowio/deacon. Dependencies: batch 01 (`018-release-baseline`); align configuration/lifecycle ownership with batch 02 (`019-workspace-trust-secrets`). Existing anchors: #791, #480, #799, #723, #785, #30; `docs/PARITY.md`.

## Clarifications

### Session 2026-12-12 (auto-accept)

- Q: Should the oracle pin move from `0.89.0` to npm `latest` (`0.92.0` at Dec 7 drift report), stay at `0.89.0`, or choose another intermediate? → A: **Inspect the upstream changelog/diff from the pinned version to current latest, then make an explicit recorded pin decision.** Default recommendation: **bump to the current npm `latest` only when the changelog review finds no release-blocking unknown surface**, then rebaseline every diverging live-differential case against the installed oracle. If the review finds a release-critical regression risk that cannot be adjudicated in this batch, keep `0.89.0`, document why, and leave #791 open with the decision. Spec pin `c95ffeed` stays unless document sha256 drift requires a measured re-pin.
- Q: How large is the #480 fixture-mining batch for this spec? → A: **One bounded consumer-facing mining pass** (target on the order of tens of cases, not hundreds): prioritize fixtures that exercise artifacts, container state, or command execution; skip feature-authoring and unsupported-platform cases with an explicit omission list. No harness machinery growth.
- Q: For #723 / #785, what counts as done if stress cannot reproduce? → A: **Credible non-reproduction under recorded stress is acceptable** when isolated + full-suite repeated runs (with commands, counts, environments) fail to reproduce and no product defect is evidenced. Do **not** add global retries or weaken assertions. If a product-side root cause is found, add a wild-bug parity/scenario case **before** the fix. Test-only flake mitigations that hide signal are out of scope.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Refresh and adjudicate parity authorities (Priority: P1)

A maintainer responsible for announcement readiness opens the weekly pinned-authorities drift report (#791): the reference CLI pin is behind npm latest while the containers.dev spec pin matches HEAD. They need an explicit, recorded choice of which oracle and spec revisions Deacon compares against, a green parity run on that choice, every newly diverging case classified (spec-conformant difference, intentional choice, deacon extension, or bug), and documentation/ledger headers that no longer claim a stale oracle version.

**Why this priority**: Parity is the announcement's behavioral authority. Stale pins and unadjudicated drift make every other correctness claim untrustworthy.

**Independent Test**: After the pin decision lands, run the project's hermetic/registry/docker parity gates plus a live differential (or nightly-equivalent) against the chosen installed oracle; `parity/oracle.json`, `parity/SPEC_STATUS.md`, `parity/ALLOWLIST.json`, and readiness ledger rows for tasks 06–09 agree on the same versions; zero unexplained divergences remain.

**Acceptance Scenarios**:

1. **Given** current `parity/oracle.json` and issue #791's drift reading, **When** maintainers inspect upstream changes since the pin, **Then** the chosen reference CLI version and spec commit are written down with rationale (bump, hold, or alternate) before any case expectation changes.
2. **Given** a pin bump (if chosen), **When** live-differential cases are rebaselined, **Then** each changed output is compared case-by-case against the actual installed oracle — measured, never hand-edited from memory — and classified into the standard parity categories.
3. **Given** documentation and harness fixtures still mentioning an older oracle (e.g. `0.87.0` headers), **When** the refresh lands, **Then** user-facing and ledger-facing version claims match the active pin (test literals that intentionally encode historical pins may remain if labeled as such).
4. **Given** the existing differential harness, `SPEC_STATUS.md`, and `ALLOWLIST.json`, **When** this work proceeds, **Then** no retired conformance / certification machinery is rebuilt; tolerances stay narrow and justification-backed.
5. **Given** scope-critical open nonconformances uncovered by the rebaseline, **When** the batch completes, **Then** each is fixed or the supported consumer scope is explicitly narrowed with ledger evidence — not papered over with a broad waiver.

---

### User Story 2 - Bound upstream fixture mining to consumer behavior (Priority: P2)

Parity maintainers want more scenarios drawn from the reference CLI's own e2e fixtures (#480), but only where Deacon's consumer-only scope applies. They need a reproducible audit that prefers real build/up/exec/state outcomes over parse-only echoes, and a published list of omitted authoring or platform-only cases.

**Why this priority**: Mining expands coverage against blind spots, but unbounded import creates noise and out-of-scope pressure.

**Independent Test**: A written mining report lists harvested fixture IDs, included cases (with `parity/cases` / fixture paths), and omitted cases with reasons; new cases are data-only and pass (or are correctly red/open-nonconformance) under the active oracle pin.

**Acceptance Scenarios**:

1. **Given** the oracle pin's matching upstream tag, **When** fixtures are harvested, **Then** the harvest is taken from that tag (not an unrelated `main`), and attribution is preserved.
2. **Given** candidate fixtures, **When** triage runs, **Then** feature-authoring / publish / unsupported-platform cases are omitted with reasons, and duplicates of existing `parity/fixtures` coverage are skipped.
3. **Given** included fixtures, **When** cases are authored, **Then** priority goes to scenarios that assert artifacts, container state, or command execution results rather than configuration parse-only outputs.
4. **Given** the suite design, **When** cases land, **Then** they are declarative data edits only — no new runner capabilities invented to chase a fixture.

---

### User Story 3 - Close or defer scope-critical consumer gaps against source (Priority: P2)

Release planners need a measured reassessment of known consumer gaps called out in the roadmap: `templates apply --omit-paths`, BuildKit inline-cache hints, buildx platform environment variables, `feature_set_digest`, and timeout-related notes. Each gap is either fixed because it is announcement-critical or explicitly deferred with evidence.

**Why this priority**: These are the remaining "looks unfinished to a reference-CLI user" surfaces in the consumer CLI; silence is not an adjudication.

**Independent Test**: For each named gap, the readiness ledger row records: source-of-truth behavior checked, decision (fix / defer / out of scope), commands run, and link to code or issue.

**Acceptance Scenarios**:

1. **Given** each named gap, **When** maintainers compare Deacon behavior to the pinned reference (and spec where normative), **Then** the comparison cites exact source or measured CLI output.
2. **Given** a gap judged scope-critical for announcement, **When** the batch completes, **Then** the gap is fixed with tests, or the supported surface is narrowed in user-facing docs with ledger evidence.
3. **Given** a gap judged non-critical, **When** deferred, **Then** the deferral names why, the residual risk, and the follow-up vehicle (issue or later batch) — without inventing a tolerance that pretends parity.

---

### User Story 4 - Prove packaged-binary Docker-context correctness (Priority: P1)

A user on OrbStack (or any non-default Docker context), an explicit builder, a remote daemon, or a buildx-less host runs the **packaged** `v0.5.0` binary and needs `up`/`build` to succeed on Feature-using configs. Main already carries the relevant fixes (#606 and later buildx-less work); this story verifies the shipped artifact and records which environments were NOT RUN.

**Why this priority**: Announcement users install packages, not `main`. #799 tracks a released-binary failure mode that must not be rediscovered after announcement.

**Independent Test**: Run the recorded regression matrix against the `v0.5.0` packaged binary (and, where needed, a build from the candidate branch for "fixed on main" confirmation); each cell is pass/fail/NOT-RUN with commands.

**Acceptance Scenarios**:

1. **Given** the `v0.5.0` GitHub Release asset for the test platform, **When** `up`/`build` runs under a non-default Docker context (OrbStack or equivalent), **Then** the outcome is recorded; if it fails with the historical builder-context error, the ledger states that main is fixed and release is still owed — without re-implementing #606.
2. **Given** an explicit builder selection, remote docker host, and buildx-absent/`--buildkit never` paths, **When** the same scenarios run, **Then** each path's result is evidenced (or NOT-RUN with missing hardware/access named).
3. **Given** verification completes, **When** results are written to the readiness ledger (task 11 / related gates), **Then** exact commands, environments, and artifact versions are present — never inferred from a green parity nightly alone.

---

### User Story 5 - Diagnose runtime flakes without masking them (Priority: P1)

CI owners see intermittent Podman `conmon` exec failures (#723) and occasional `down --all` removal races (#785). They need repeated isolated and full-suite evidence, updated hypotheses, and either a root-cause fix (with a scenario added first) or a documented non-reproduction — never a global retry or loosened assertion that hides the signal.

**Why this priority**: Flaky teardown and exec destroy trust in the Podman lane and in lifecycle safety claims.

**Independent Test**: Published stress log with N isolated runs and M full-suite runs per issue; outcome is fixed-with-scenario, or non-reproducing-with-data; test filters and retry policies remain unweakened.

**Acceptance Scenarios**:

1. **Given** #723, **When** stress runs execute on a Podman-capable environment, **Then** results record whether the `conmon bytes ""` failure reproduced, under what concurrency, and which prior hypotheses remain refuted.
2. **Given** #785, **When** `down --all` removal races are stressed, **Then** either the product treats concurrent daemon auto-removal as success after confirmed absence, or the test fixture stops inducing the race **without** reducing assertion strength on unrelated guarantees — decision recorded with data.
3. **Given** any confirmed product defect, **When** a fix is prepared, **Then** a wild-bug scenario/case exists before the fix lands.
4. **Given** this batch's test changes, **When** reviewed, **Then** there is no new global retry wrapper and no assertion deletion whose only purpose is to silence the flake.

---

### User Story 6 - Verify lifecycle safety under concurrency and interruption (Priority: P2)

A power user runs concurrent `up` / `down` / rebuild flows, hits Ctrl-C, uses Compose profiles and custom service commands, relies on lockfiles/frozen mode, and works inside Git worktrees. They need correct signals/exit status, honored cancellation/timeouts, stable identity, and cleanup that never removes unrelated containers, mounts, volumes, or user files.

**Why this priority**: Announcement readiness requires operational safety, not only happy-path parity rows.

**Independent Test**: Targeted docker/podman integration and smoke coverage (existing plus any new scenarios) demonstrates the listed properties; cleanup tests fail if foreign resources disappear.

**Acceptance Scenarios**:

1. **Given** concurrent lifecycle operations on distinct workspaces, **When** they interleave, **Then** each command's exit status and signal handling remain correct and containers are not cross-linked by identity mistake.
2. **Given** interruption or timeout during lifecycle hooks, **When** the command ends, **Then** cancellation is observable (non-zero or documented exit) and partial work does not delete unrelated Docker resources or host user files.
3. **Given** Compose profiles, service command overrides, and identity labels, **When** `up`/`exec`/`down` run, **Then** the targeted service and project scope match configuration.
4. **Given** lockfile / frozen mode and Git worktree workspaces, **When** configure/build/up paths run, **Then** resolution and cleanup honor those layouts without writing outside the intended trees.
5. **Given** a teardown of workspace A, **When** workspace B's containers/volumes/mounts exist, **Then** B's resources remain untouched.

---

### Edge Cases

- Oracle bump surfaces hundreds of divergences — adjudicate by area; do not bulk-allowlist; stop and record if volume exceeds what this batch can honestly classify.
- Spec pin document sha256 drifts on a non-normative file only — do not treat as behavioral authority change without reading the delta.
- OrbStack / remote daemon / buildx-less hardware unavailable in the agent environment — mark NOT-RUN, do not invent pass.
- #723 never reproduces under stress — close the loop with evidence in the ledger/issue; leave monitoring hooks intact.
- Packaged `v0.5.0` fails a context matrix cell that `main` passes — record release gap; do not silently claim the package is fixed.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Maintainers MUST be able to record an explicit parity oracle and spec-pin decision (version/commit + rationale) derived from inspecting upstream drift (#791), without rebuilding retired conformance layers.
- **FR-002**: After any oracle pin change, the project MUST rebaseline live-differential expectations against the **installed** oracle output, classifying each difference as spec-conformant, intentional choice, extension, or bug.
- **FR-003**: User-facing and ledger-facing parity documentation MUST state the active oracle/spec pins consistently; stale contradictory headers (e.g. lingering `0.87.0` claims for the active comparison) MUST be corrected.
- **FR-004**: Allowlist / tolerance updates MUST remain case-specific and justified; broad or unexplained waivers are forbidden.
- **FR-005**: Scope-critical open nonconformances discovered or confirmed in this batch MUST be fixed or the supported consumer scope MUST be explicitly narrowed with ledger evidence.
- **FR-006**: Upstream fixture mining (#480) MUST be bounded to supported consumer behavior, prefer execution/state/artifact assertions, and publish an omission list for authoring/platform cases.
- **FR-007**: New parity coverage MUST be declarative data (cases/fixtures/status rows) unless a genuine product bug fix requires code.
- **FR-008**: The named consumer gaps (`templates apply --omit-paths`, inline-cache hints, platform env variables, `feature_set_digest`, timeout notes) MUST each receive a source-checked fix-or-defer decision in the readiness ledger.
- **FR-009**: Packaged-binary Docker context / builder / remote / buildx-less regressions tracked by #799 MUST be executed or marked NOT-RUN with environment reasons; fixes already on `main` MUST NOT be reimplemented as new work.
- **FR-010**: #723 and #785 MUST be stressed with repeated isolated and full-suite runs; results and hypotheses MUST be recorded; global retries and assertion-weakening workarounds are forbidden.
- **FR-011**: Confirmed wild bugs MUST gain a scenario/case before the product fix lands.
- **FR-012**: Lifecycle operations MUST preserve correct signal/exit behavior under concurrency, cancellation, and timeout, and MUST NOT remove unrelated containers, mounts, volumes, or user files.
- **FR-013**: Compose profiles, service command overrides, identity, lockfiles/frozen mode, and Git worktree layouts in scope MUST keep working under the verification matrix for this batch.
- **FR-014**: Readiness ledger rows for tasks 06–09 and 11 (and linked gates) MUST be updated in place with exact refs, commands, environments, and pass/fail/skip/NOT-RUN results.
- **FR-015**: This batch MUST NOT tag, publish, or contact users without owner approval.

### Key Entities

- **Parity pin set**: Oracle package/version (`parity/oracle.json`) and spec commit/document hashes (`parity/spec/...`); the authority under comparison.
- **Behavior row**: An entry in `parity/SPEC_STATUS.md` / case records describing observed Deacon vs reference vs spec posture.
- **Allowlist entry**: A narrow, justified tolerance for a documented intentional difference.
- **Mining report**: Harvested / included / omitted upstream fixtures with reasons.
- **Evidence row**: A readiness ledger cell tying a task/gate to measured commands and outcomes.
- **Runtime flake dossier**: Stress commands, reproduction counts, hypotheses, and disposition for #723 / #785.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: Pinned and live parity runs used for this candidate complete with every observed difference measured and adjudicated (no unexplained red cases left silent).
- **SC-002**: `parity/oracle.json`, `SPEC_STATUS.md` summary/header claims, and readiness ledger pin fields name the same active oracle/spec revisions.
- **SC-003**: The #480 mining pass produces a reproducible inclusion/omission report and lands only in-scope consumer cases.
- **SC-004**: Each of the five named consumer gaps has a ledger decision (fixed with test evidence, or deferred/narrowed with rationale).
- **SC-005**: The #799 packaged-binary matrix has a recorded result per cell (pass/fail/NOT-RUN); no cell is silently assumed from `main` CI alone.
- **SC-006**: #723 and #785 each have a stress dossier; disposition is either fix-with-preceding-scenario or evidenced non-reproduction — without new global retries or weakened assertions.
- **SC-007**: Lifecycle safety checks for concurrency, interruption, and foreign-resource preservation pass on real Docker and (where available) Podman environments, or are NOT-RUN with named blockers.
- **SC-008**: No release tag, publish, or user outreach is performed by this batch.

## Assumptions

- The existing differential parity harness (`crates/parity-harness`, `parity/cases`, lanes in nextest) remains the sole behavioral comparison system; retired conformance crates stay deleted.
- Batch 01 ledger at `docs/readiness/LEDGER.md` is the shared evidence authority; this batch updates rows in place.
- Batch 02 trust/secrets work does not redefine parity pins; coordinate only where lifecycle/config ownership overlaps.
- Consumer-only scope still excludes feature authoring (test/info/plan/package/publish).
- Agent environments may lack OrbStack, remote daemons, or Windows Podman; NOT-RUN is valid evidence when named.
- Latest stable packaged artifact for #799 verification is `v0.5.0` (prompt supersedes older issue text that named `0.4.0`).
- `make test-nextest` / targeted nextest profiles and full-workspace fmt/clippy/MSRV/`cargo deny` remain the quality gates; parity live lane may require the pinned oracle install.

## Dependencies

- `018-release-baseline` — readiness ledger, dependency CI green, release-process hooks.
- `019-workspace-trust-secrets` — host lifecycle trust and secrets boundaries; do not regress those contracts while touching lifecycle/teardown.
- GitHub anchors: #791 (pin drift), #480 (fixture mining), #799 (context regression), #723 (Podman conmon), #785 (removal race), #30 (Podman gaps tracker).
- Docs: `docs/PARITY.md`, `parity/SPEC_STATUS.md`, `parity/ALLOWLIST.json`, `docs/ROADMAP_TO_1.0.md` (gap list, not evidence).

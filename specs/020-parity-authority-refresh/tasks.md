# Tasks: Parity Authority Refresh and Runtime Correctness

**Input**: Design documents from `/specs/020-parity-authority-refresh/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Required wherever FRs demand measured verification (constitution + acceptance criteria).

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel
- **[Story]**: US1…US6 mapping

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/020-parity-authority-refresh-d3d3` tracks `origin/main` @ current tip; ensure `.specify/feature.json` → `specs/020-parity-authority-refresh`
- [X] T002 [P] Inventory current pins: read `parity/oracle.json`, `parity/SPEC_STATUS.md` header, `parity/spec/*/manifest.json`, run `./scripts/parity/check-pinned-authorities.sh`; note npm latest
- [X] T003 [P] Baseline quality: `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `make test-nextest-fast` — record pre-existing failures

## Phase 2: Foundational (blocking)

- [X] T004 Write pin-decision draft skeleton at `specs/020-parity-authority-refresh/contracts/pin-decision.md` (fill after changelog inspect)
- [X] T005 [P] Map changelog `devcontainers/cli` `v0.89.0...v0.92.0` (and any newer latest) into research notes under `specs/020-parity-authority-refresh/research.md` Decision 1 amendment
- [X] T006 Fix stale active-pin claims: update `parity/SPEC_STATUS.md` comparison header (and any ledger/docs that assert the **active** oracle) to match `parity/oracle.json` — do not rewrite historical canary notes that intentionally cite older measurements unless misleading as current

**Checkpoint**: Pins and docs agree on what "current" means before rebaseline work.

## Phase 3: US1 — Parity authority refresh (P1) — MVP

**Goal**: Explicit pin decision + green adjudicated parity on candidate.  
**Independent test**: Pin contract filled; hermetic(+registry/docker as available) green; live differential run or NOT-RUN with reason; every new divergence classified.

- [X] T007 [US1] Finalize `PinDecision` (`contracts/pin-decision.md`): bump vs hold; update `parity/oracle.json` if bumping
- [X] T008 [US1] If bumped: install `@devcontainers/cli@oracle_to`; run `cargo nextest run --profile parity` (or document NOT-RUN); capture diverging case ids
- [X] T009 [US1] Rebaseline/adjudicate each diverging case against installed oracle — update `parity/cases/**`, `parity/SPEC_STATUS.md`, `parity/ALLOWLIST.json` only with measured/justified changes (`data-model.md` BehaviorAdjudication)
- [X] T010 [US1] Fix or narrow scope-critical open nonconformances discovered; file issues for residuals (no duplicates of #791/#480/…)
- [X] T011 [US1] Update ledger task **06** and gate **G02** in `docs/readiness/LEDGER.md` with commands/results
- [X] T012 [US1] Close or comment #791 per decision (update-in-place bot issue: comment + close only if pins re-examined to satisfaction)

## Phase 4: US2 — Bounded fixture mining (P2)

**Goal**: Consumer-facing #480 batch with omission list.  
**Independent test**: `contracts/mining-report.md` instance complete; new cases data-only and lane-green or correctly red.

- [X] T013 [US2] Harvest fixture list from oracle-matching upstream tag; draft inclusion/omission triage
- [X] T014 [US2] Vendor included fixtures under `parity/fixtures/fx-upstream-*/` with attribution; author `parity/cases/*.json` entries preferring artifact/state/exec assertions
- [X] T015 [US2] Publish mining report completing `contracts/mining-report.md` schema; update ledger task **07**
- [X] T016 [P] [US2] Comment on #480 with report summary / remaining work (do not close unless batch fully satisfies issue intent)

## Phase 5: US3 — Named consumer gaps (P2)

**Goal**: Fix-or-defer `--omit-paths`, inline-cache, platform env, `feature_set_digest`, timeout notes.  
**Independent test**: Each `GapDisposition` recorded; fixed items have tests.

- [X] T017 [P] [US3] Source-check reference `templates apply --omit-paths`; implement in `crates/deacon/src/commands/templates.rs` (+ tests) **or** defer with issue + ledger
- [X] T018 [P] [US3] Source-check inline-cache hints + buildx platform env (`crates/core/src/build/**`); fix scope-critical or defer
- [X] T019 [US3] Implement or correctly omit `feature_set_digest` in `crates/deacon/src/commands/build/mod.rs` per measured reference JSON; remove stale TODO; tests in `integration_build` / unit
- [X] T020 [P] [US3] Align timeout documentation/notes with actual env knobs; no flake-hiding timeout inflation
- [X] T021 [US3] Record all five dispositions in ledger (task 06/07 notes or adjacent rows) and `research.md`

## Phase 6: US4 — Packaged binary context matrix (P1)

**Goal**: #799 evidence on `v0.5.0` artifact.  
**Independent test**: Matrix cells pass/fail/NOT-RUN in ledger task **08**.

- [X] T022 [US4] Download `v0.5.0` packaged asset for available platform; record checksum/version
- [X] T023 [US4] Run non-default Docker context / OrbStack cell (or NOT-RUN)
- [X] T024 [P] [US4] Run explicit builder, remote daemon, buildx-less/`--buildkit never` cells (or NOT-RUN each)
- [X] T025 [US4] If package fails and `main`/candidate passes, document release gap without reimplementing #606; update #799
- [X] T026 [US4] Update ledger task **08** (+ G05 notes as appropriate)

## Phase 7: US5 — Flake diagnosis (P1)

**Goal**: #723/#785 dossiers; fix-with-scenario or evidenced non-reproduction.  
**Independent test**: `contracts/flake-dossier.md` filled twice; no global retry.

- [X] T027 [US5] Stress #723 per quickstart; fill dossier; keep failure diagnostics
- [X] T028 [US5] Stress #785; decide product (`run_removal` absence-as-success) vs fixture (`smoke_down.rs` drop `--rm`); add scenario before product fix
- [X] T029 [US5] Implement chosen fixes + tests; update #723/#785; ledger task **09**
- [X] T030 [US5] Explicitly verify no suite-wide retry helpers or assertion deletions were introduced for these flakes

## Phase 8: US6 — Lifecycle safety (P2)

**Goal**: Concurrency, signals/cancellation, Compose identity/profiles, lockfile/worktree, foreign-resource preservation.  
**Independent test**: Targeted docker/smoke tests green or NOT-RUN; ledger task **11**.

- [X] T031 [P] [US6] Audit/extend concurrent up/down/rebuild tests for identity isolation (`crates/deacon/tests/**`)
- [X] T032 [P] [US6] Verify interruption/cancellation/timeout exit behavior; add coverage if gap
- [X] T033 [P] [US6] Verify Compose profiles + service command override + identity still covered; extend if thin
- [X] T034 [P] [US6] Verify lockfile/frozen mode + git worktree paths; extend if thin
- [X] T035 [US6] Add/confirm cleanup test that foreign containers/volumes/mounts/user files survive teardown
- [X] T036 [US6] Update ledger task **11** and G03/G04 notes as applicable

## Phase 9: Polish & cross-cutting

- [X] T037 [P] Sync `docs/ROADMAP_TO_1.0.md` gap bullets that this batch closed (omit-paths / digest / etc.) without treating roadmap as evidence
- [X] T038 Update Notion Spec URL to final branch/PR path if needed; ensure BWA 03 remains Submitted
- [X] T039 Full workspace gate: fmt + clippy `--all-features` + `make test-nextest-fast`; run targeted docker/parity touched by this PR
- [X] T040 [P] Write run report under agent store `internal/020-speckit-next-report.md` with commands, counts, NOT-RUN cells, deferred issues
- [X] T041 Confirm no tag/publish/user contact performed

## Dependencies

- Phase 1 → 2 → 3 (US1) before relying on pin for mining (US2)
- US3 can proceed after T006 in parallel with US1 rebaseline once pin direction known
- US4/US5/US6 parallel after Phase 2
- Phase 9 after all stories claimed done

## Parallel examples

```bash
# After T007 pin direction known:
# Agent A: T008–T011 rebaseline
# Agent B: T013–T015 mining
# Agent C: T017–T019 gaps
# Agent D: T022–T026 packaged matrix
# Agent E: T027–T029 flakes
# Agent F: T031–T035 lifecycle
```

## MVP

Ship US1 (T007–T012) + ledger 06/G02: without an adjudicated pin, later stories lack authority.

## Deferred Work

- [ ] T042 [Deferral] Packaged-binary cells for environments absent here (OrbStack, non-default context, explicit builder, remote daemon, buildx-less, Windows Podman) (research.md Decision 5)
  - **Decision**: Decision 5 — evidence matrix on the `v0.5.0` asset; NOT-RUN when the environment is missing
  - **Rationale**: not run in that environment: no Docker, no OrbStack, no remote daemon, no buildx in the batch VM (ledger task 08)
  - **Acceptance**: each #799 cell recorded pass/fail against a packaged release binary with its digest on ledger task 08 / `docs/readiness/PLATFORM_MATRIX.md`

- [ ] T043 [Deferral] buildx platform env vars when resolving the base image and user (research.md Decision 4 amendment, `platform-env`)
  - **Decision**: Decision 4 amendment — `platform-env` deferred; the other four named gaps were fixed or narrowed
  - **Rationale**: the reference fills `globalBuildxPlatformArgs` from daemon `buildPlatformInfo`/`targetPlatformInfo`; filling it from `std::env::consts` would be wrong on Docker Desktop, and no daemon was available to measure a wiring
  - **Acceptance**: [#812](https://github.com/get2knowio/deacon/issues/812) closed by a change that passes daemon-reported platform args into `Dockerfile::base_image`, with a test that a `FROM --platform=$BUILDPLATFORM`-style Dockerfile resolves the right base

- [ ] T044 [Deferral] Full #480 mining beyond the bounded batch (research.md Decision 3)
  - **Decision**: Decision 3 — one bounded consumer-facing batch; omissions listed in `contracts/mining-report.md`
  - **Rationale**: the batch harvested the 23 unmined files at oracle tag v0.92.0 and included 1 file / 2 cases; the rest are authoring, platform, duplicate, needs-capability or reference-internal (ledger task 07)
  - **Acceptance**: every remaining reference e2e file dispositioned (case added or omission reason) in the mining report, and [#480](https://github.com/get2knowio/deacon/issues/480) closed or its remaining list updated

- [X] T045 [Deferral] Release cut so the #799 fix reaches a packaged binary (research.md Decision 8)
  - **Decision**: Decision 8 — tagging/publishing is out of scope for this batch
  - **Rationale**: owner approval is required for any tag or release (`publish_authorized=false`)
  - **Acceptance**: an owner-approved release that contains the fix, the #799 matrix re-run on that package (T042), then [#799](https://github.com/get2knowio/deacon/issues/799) closed
  - **Resolved 2026-12-14** (audit [#829](https://github.com/get2knowio/deacon/issues/829)): no new release was needed. `v0.5.0` (published 2026-11-28) already contains #606 (`489e0a9`), #787 (`30e634c`) and #789 (`81e731d`) — GitHub compare shows the tag ahead of each. The packaged `v0.5.0` gnu binary passed `up` with a local Feature under `DOCKER_CONTEXT` set to a non-default context (ledger task 08). The other #799 cells stay with T042

Non-critical gap deferrals go to tracked issues (T043 → #812), never inline TODOs in production code.

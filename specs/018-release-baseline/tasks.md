---
description: "Task list for 018-release-baseline"
---

# Tasks: Release Baseline and Immediate Dependency Remediation

**Input**: Design documents from `/specs/018-release-baseline/`
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Verification commands are acceptance criteria (FR-009 / SC-001–002). No new nextest binary required unless remediation unexpectedly breaks existing tests.

**Organization**: US1 = clear deny on main; US2 = v0.5.0 exposure + patch recommendation + support policy; US3 = readiness ledger + 13/14 planning.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies on incomplete tasks)
- **[Story]**: US1, US2, US3

## Path Conventions

Repo root: `Cargo.lock`, `deny.toml`, `SECURITY.md`, `CHANGELOG.md`, `.github/workflows/`, `docs/readiness/`, `specs/018-release-baseline/`.

---

## Phase 1: Setup (Shared Infrastructure)

**Purpose**: Confirm tooling and freeze baseline facts already captured in research.md

- [X] T001 Confirm `cargo-deny` is installed and re-run `cargo deny check` at HEAD; save summary into `specs/018-release-baseline/research.md` if versions drifted since draft
- [X] T002 [P] Confirm `.specify/feature.json` points at `specs/018-release-baseline` and branch is `cursor/018-release-baseline-cdb2`
- [X] T003 [P] Create `docs/readiness/` directory if missing (ledger file created in US3)

---

## Phase 2: Foundational (Blocking Prerequisites)

**Purpose**: Confirm deny.toml posture and that no ignore shortcuts will be used

**⚠️ CRITICAL**: US1 remediation must not weaken the gate.

- [X] T004 Verify `deny.toml` keeps `[advisories] yanked = "deny"` and has no ignore entries for RUSTSEC-2026-0649/0650/0659 or the yanked serde/pin-project-lite versions; document confirmation in `specs/018-release-baseline/research.md`
- [X] T005 [P] Record pre-remediation locked versions for `serde_json`, `serde`, `serde_core`, `serde_derive`, `pin-project-lite` from `Cargo.lock` into research.md Decision 2 table (confirm still accurate)

**Checkpoint**: Gate posture frozen; remediations can proceed.

---

## Phase 3: User Story 1 - Clear the active dependency CI failure (Priority: P1) 🎯 MVP

**Goal**: Green `cargo deny check` via supported lockfile upgrades; fmt/clippy/MSRV/fast tests green; release verify gains deny.

**Independent Test**: `cargo deny check` exit 0; fmt + clippy `--all-features -D warnings` + MSRV locked check + `make test-nextest-fast` pass; `deny.toml` unchanged re ignores.

### Verification for User Story 1

- [X] T006 [US1] Run `cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite` and commit resulting `Cargo.lock` only (no unrelated package churn if avoidable)
- [X] T007 [US1] Run `cargo deny check` and confirm advisories + yanked are clean for the inventoried findings (`contracts/dependency-gate.md`)
- [X] T008 [US1] Run `cargo fmt --all && cargo fmt --all -- --check` and `cargo clippy --all-targets --all-features -- -D warnings`
- [X] T009 [US1] Run MSRV check with Rust 1.95: `cargo check --workspace --all-targets --all-features --locked` (install toolchain if needed)
- [X] T010 [US1] Run `make test-nextest-fast`; record pass/fail in research or ledger evidence notes
- [X] T011 [US1] Add `cargo deny check` step to `.github/workflows/release.yml` job `verify` (install via `taiki-e/install-action@v2` with `tool: cargo-deny`, mirroring `ci.yml`)
- [X] T012 [US1] Add Unreleased CHANGELOG note in `CHANGELOG.md` describing dependency remediation (no fake version tag section)

**Checkpoint**: US1 independently green — main remediation ready.

---

## Phase 4: User Story 2 - Published Latest exposure + patch recommendation (Priority: P1)

**Goal**: Document `v0.5.0` applicability, GO recommendation for `v0.5.1` without publishing, reconcile `SECURITY.md`.

**Independent Test**: Written assessment exists; `SECURITY.md` support table unambiguous for Latest `0.x`; no tag created.

- [X] T013 [P] [US2] Compare `git show v0.5.0:Cargo.lock` package versions for the five crates vs remediated `Cargo.lock`; write applicability section in `specs/018-release-baseline/research.md` (or append measured confirmation)
- [X] T014 [US2] Write PatchRecommendation (GO `v0.5.1`, publish_authorized=false) into `docs/readiness/LEDGER.md` baseline/patch section per `data-model.md` PatchRecommendation fields
- [X] T015 [US2] Update `SECURITY.md` Supported versions table: Latest published `0.x` supported for urgent security fixes; older non-Latest `0.x` unsupported; keep `main` and future `1.0.x`
- [X] T016 [US2] Confirm working tree / scripts create **no** `git tag` and perform **no** GitHub Release publish

**Checkpoint**: Exposure assessed; policy reconciled; no publish.

---

## Phase 5: User Story 3 - Readiness baseline ledger (Priority: P2)

**Goal**: Seed `docs/readiness/LEDGER.md` with all 38 tasks + G01–G12; planning depth for 13–14; update task 01/G01 evidence after US1.

**Independent Test**: Every ID present with status; G01/01 cite remediation evidence; 13–14 have planning text per `contracts/readiness-ledger.md`.

- [X] T017 [US3] Create `docs/readiness/LEDGER.md` with Baseline snapshot (SHA, tag, CI run URL, measured date) and complete tables for tasks 01–38 and gates G01–G12 using statuses from vision (`not-started` default)
- [X] T018 [P] [US3] Fill task 01 and gate G01 rows with remediation evidence (commit SHA once known, commands, environment, `pass`) per LedgerRow schema in `data-model.md`
- [X] T019 [P] [US3] Write task 13 planning content: release-commit gate checklist mapping existing `ci.yml`/`release.yml` coverage vs gaps
- [X] T020 [P] [US3] Write task 14 planning content: stable consumer CLI contract surface + RC qualification requirements (coordinate note for batches 03/04/06)
- [X] T021 [US3] Record platform matrix hypotheses as hypotheses (not verified) in the ledger baseline section
- [X] T022 [US3] List completed specs `004`–`017` (plan.md present) as design history in the ledger baseline — not as gate verification

**Checkpoint**: Ledger is the shared authority for later batches.

---

## Phase 6: Polish & Cross-Cutting Concerns

- [X] T023 [P] Ensure `specs/018-release-baseline/quickstart.md` matches the commands actually run
- [X] T024 Run `make test-nextest` (full parallel suite) once after all code/lock/workflow changes; record outcome
- [X] T025 Run `make release-check` if time/resources allow; otherwise record as NOT-RUN with reason in ledger
- [X] T026 Mark all completed checkboxes in this `tasks.md` as `[X]` only for work actually done
- [X] T027 Do not file duplicate GitHub issues for known vision tasks; if a follow-up issue is truly new, record number in ledger Limitations

---

## Dependencies & Execution Order

### Phase Dependencies

- **Setup**: immediate
- **Foundational**: after Setup; blocks weakening the deny gate
- **US1**: after Foundational (MVP)
- **US2**: can start docs in parallel with US1 after Foundational; patch recommendation should cite post-remediation versions (after T006)
- **US3**: ledger skeleton can start in parallel; G01/01 evidence after US1 verification
- **Polish**: after desired stories complete

### Parallel Opportunities

- T002/T003 with T001
- T005 with T004
- T013 can draft from pre-remediation comparison while T006 runs
- T018–T020 parallel once ledger file exists
- T023 parallel with T024

### MVP

US1 alone delivers the urgent security CI fix. US2/US3 complete the batch acceptance criteria.

---

## Deferred Work

- [X] T028 [Deferral] Staged-release redesign (draft releases, atomic asset publish, no checksum clobber, Pages/tap coordination) per research.md Decision 7 and vision tasks 12 / batch 04
  - **Decision**: Decision 7 — this batch only adds the minimal `cargo deny` release-verify hook
  - **Rationale**: Full release-integrity plumbing is owned by batch 04; landing it here would expand scope past G01 remediation
  - **Acceptance**: `release.yml` stages draft → complete assets/SBOMs/attestations → publish; no clobber of published assets; coordinated Pages/tap updates
  - **Delivered** by spec `021-release-integrity` ([#815](https://github.com/get2knowio/deacon/pull/815), merge `7f411c8`): `release.yml` runs `create-release` (draft) → `build` / `checksums` / `provenance` → `validate-release` → `promote-release`, uploads go through `scripts/release/upload-immutable.sh`, and `deploy-pages` needs `promote-release`. The Homebrew formula is prepared, not merged (ledger task 23). A live draft → promote of a new tag is NOT RUN (owner-gated; spec 021 T039)

- [ ] T029 [Deferral] Add MSRV locked check and clippy `--all-features` to `release.yml` `verify` (plan.md Phase C / Decision 7 residual)
  - **Decision**: Decision 7 deferred the non-deny verify gaps; `ci.yml` already covers MSRV and full-features clippy on PRs
  - **Rationale**: Minimal deny hook was the batch-01 acceptance criterion; aligning release verify with CI lint/MSRV is batch 04 / task 13 execution
  - **Acceptance**: `release.yml` `verify` runs the same MSRV `--locked` check and `clippy --all-targets --all-features -- -D warnings` as the PR CI lint/MSRV jobs

## Notes

- Parent session owns git commit/push/PR after implement agent finishes.
- Never publish/tag/contact users.
- Deferred work → tracked issues or ledger `deferred` rows / this Deferred Work section with owner approval — never silent TODOs in production code.

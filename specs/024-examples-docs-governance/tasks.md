---
description: "Task list for 024-examples-docs-governance"
---

# Tasks: Examples, Documentation and Repository Governance

**Input**: Design documents from `/specs/024-examples-docs-governance/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Spec demands hermetic pin/inventory guards; canaries against candidate binary when Docker present (else LEDGER NOT-RUN). Constitution requires nextest + fmt/clippy on any Rust.

**Organization**: US1 examples/canaries; US2 doc pins; US3 migration+CLI reference; US4 Hangar governance; US5 tracked-content audit; polish/LEDGER.

## Format: `[ID] [P?] [Story] Description`

---

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/024-examples-docs-governance-9556` and `.specify/feature.json` → `specs/024-examples-docs-governance`
- [X] T002 [P] Update CLAUDE.md Recent Changes / SPECKIT pointer for `024-examples-docs-governance`
- [X] T003 [P] Snapshot baseline: `make test-nextest-fast` (record pass/fail counts) before changes

---

## Phase 2: Foundational

- [X] T004 Produce full example inventory table (all `examples/<area>/<name>`) with `exec.sh` presence and initial disposition draft → `docs/readiness/EXAMPLE_INVENTORY.md` (`data-model.md` ExampleInventoryRow; `contracts/example-inventory.md`)
- [X] T005 [P] Measure authoritative pins: Cargo.toml version/MSRV/edition, `parity/oracle.json`, latest stable GH release tag; record in `contracts/doc-pins.md` checklist notes
- [X] T006 [P] Build candidate binary `cargo build --release -p deacon`; record path + commit for canaries

**Checkpoint**: Inventory + pins known; candidate binary ready.

---

## Phase 3: User Story 1 — Advertised examples are runnable canaries (P1)

**Goal**: No marketed example without self-cleaning `exec.sh`; CANARY_STATUS updated for candidate binary.  
**Independent test**: Inventory shows zero advertised-without-exec; sample canaries clean up.

- [X] T007 [US1] Finalize dispositions for the 24 missing-`exec.sh` examples (complete vs keep-unadvertised vs remove) in `docs/readiness/EXAMPLE_INVENTORY.md` with rationales
- [X] T008 [P] [US1] Implement `exec.sh` for high-value complete-disposition examples (consumer command demos), cloning cleanup patterns from `examples/build/basic-dockerfile/exec.sh`
- [X] T009 [P] [US1] Demote/unadvertise incomplete examples: update area aggregators (`examples/*/exec.sh`) and indexes so they are not marketed
- [X] T010 [US1] Align README ↔ `exec.sh` for any completed or edited examples; pin image tags; handle `stopContainer` cleanup
- [X] T011 [US1] Run representative + all advertised canaries with `DEACON_BIN=…/target/release/deacon`; update `examples/CANARY_STATUS.md` (pass/fixture/product-bug/not-run)
- [X] T012 [P] [US1] Draft Paul close-note for [#74](https://github.com/get2knowio/deacon/issues/74) based on evidence (do not `gh issue close`)

**Checkpoint**: Task 27 evidence collectable.

---

## Phase 4: User Story 2 — Public docs match authoritative pins (P1)

**Goal**: README/Pages/CLAUDE/ROADMAP/parity/SECURITY support claims match pins; historical Notion preserved with pointer.  
**Independent test**: Drift grep finds no `MSRV-1.82` or `deacon-v0.2.0-`.

- [X] T013 [US2] Fix `README.md`: MSRV badge 1.95; versioned `v0.5.0` (or current stable) download URLs; remove “only pre-release” callout; update `DEACON_VERSION` example; link SUPPORT_TIERS / PLATFORM_MATRIX
- [X] T014 [P] [US2] Fix `scripts/pages/index.html` stale RC / version claims
- [X] T015 [P] [US2] Align current-oracle wording in `CLAUDE.md` / `docs/PARITY.md` (and dated ROADMAP notes) with `parity/oracle.json` `0.92.0` where they claim currency
- [X] T016 [P] [US2] Ensure SECURITY support policy links/tiers do not contradict SUPPORT_TIERS; Notion historical pointer documented in README or `docs/readiness/`
- [X] T017 [US2] Add hermetic drift guard (nextest: `crates/deacon/tests/docs_hygiene.rs`) failing on forbidden stale pins per `contracts/doc-pins.md`

**Checkpoint**: Task 28 closable with drift guard green.

---

## Phase 5: User Story 3 — Migration and command reference (P1)

**Goal**: `docs/MIGRATION.md` + Clap-derived `docs/CLI_REFERENCE.md`.  
**Independent test**: Fresh-reader links resolve; reference contains core command headings.

- [X] T018 [US3] Write `docs/MIGRATION.md` per `contracts/migration-guide.md`; link from `README.md`
- [X] T019 [US3] Implement `scripts/docs/generate-cli-reference.sh` (or Rust helper) using clap `CommandFactory`; generate `docs/CLI_REFERENCE.md`
- [X] T020 [P] [US3] Hand-written precedence + extension-limitations sections in CLI reference (CLI/env/profile/settings)
- [X] T021 [P] [US3] Hermetic check that `docs/CLI_REFERENCE.md` exists and lists core commands; document `make docs-cli-reference` if added
- [X] T022 [P] [US3] Link migration + CLI reference + support matrix from README Quick Start / Docs area

**Checkpoint**: Tasks 29–30 artifacts present.

---

## Phase 6: User Story 4 — Hangar governance evidence (P2)

**Goal**: `docs/readiness/GOVERNANCE.md` with honest pass/fail/NOT-RUN.  
**Independent test**: Each control has evidence; 403 → NOT-RUN.

- [X] T023 [US4] Attempt branch/tag protection checks; record NOT-RUN on 403 in `docs/readiness/GOVERNANCE.md`
- [X] T024 [P] [US4] Inventory Actions `uses:` pin status (SHA vs tag); list remediation debt; pin only if low-risk approved in research Decision 7
- [X] T025 [P] [US4] Verify Dependabot / cargo-deny / CodeQL / CONTRIBUTING / SECURITY disclosure evidence rows
- [X] T026 [P] [US4] Review workflow `permissions:` for least privilege; note exceptions

**Checkpoint**: Task 31 governance half recorded.

---

## Phase 7: User Story 5 — Tracked-content audit (P2)

**Goal**: Audit report; safe untrack; private notify notes for confirmed secrets.  
**Independent test**: Findings table complete; no history rewrite; no secret values in PR.

- [X] T027 [US5] Audit tracked `.devcontainer-state/` and `.maverick/**`; classify per `contracts/tracked-content-audit.md` → `docs/readiness/TRACKED_CONTENT_AUDIT.md`
- [X] T028 [P] [US5] Untrack/remove unnecessary clean clutter via normal commits if safe (markers already gitignored)
- [X] T029 [US5] For any confirmed-secret: write private owner-notify note for Paul/coordinator (no public secret dump); do not rotate or rewrite history
- [X] T030 [P] [US5] Scan for other tracked credential-like paths; record suspicious vs clean

**Checkpoint**: Task 31 audit half recorded.

---

## Phase 8: Polish & LEDGER

- [X] T031 Update `docs/readiness/LEDGER.md` rows 27–31 and G11 with commands/environments/results (NOT-RUN where applicable)
- [X] T032 [P] Run `cargo fmt --all && cargo clippy --all-targets --all-features -- -D warnings` if Rust touched
- [X] T033 Run `make test-nextest-fast`; record counts vs baseline
- [X] T034 [P] File follow-up issues only for real product bugs / deferred governance pins — no duplicates; leave close notes for Paul
- [X] T035 Ensure no tag/publish performed; PR body states hold

---

## Dependencies

- Phase 1–2 before all stories.
- US2 (doc pins) can parallel US1 after T005–T006.
- US3 after US2 pin authority is stable (links to SUPPORT_TIERS).
- US4 / US5 parallel after Phase 2.
- Phase 8 after stories.

## Parallel examples

- T008 ∥ T009 (different example dirs / aggregators)
- T014 ∥ T015 ∥ T016 (different doc files)
- T023–T026 governance checks mostly parallel
- T027–T030 audit parallel with care on shared report file

## Implementation strategy

1. Inventory + pins + candidate binary first.
2. Doc pin fixes (high user impact, low risk) early.
3. Complete/demote examples; run canaries honestly.
4. Migration + CLI reference.
5. Governance + tracked audit.
6. LEDGER + quality gates; open PR; no tag.

## Deferred Work

- [ ] T036 [Deferral] Full product-site expansion (task 35 / batch 08) (research.md Decision 6)
  - **Decision**: Decision 6 — fix stale version/RC claims in `scripts/pages/index.html` only
  - **Rationale**: site expansion is task 35, owned by batch 08 (spec out of scope)
  - **Acceptance**: ledger task 35 executed (release-specific install, compatibility, migration and docs pages) and gate G11 re-measured

- [ ] T037 [Deferral] SHA-pin every GitHub Action (research.md Decision 7)
  - **Decision**: Decision 7 — inventory the tag pins as debt; no mass rewrite in this batch
  - **Rationale**: recorded as `fail` in `docs/readiness/GOVERNANCE.md` (88 `uses:` references, 0 SHA pins); `dtolnay/rust-toolchain@1.95` is the MSRV pin and is handled separately
  - **Acceptance**: every third-party `uses:` pinned to a 40-character SHA with its tag in a comment, Dependabot still updating them, and the GOVERNANCE.md row re-measured

- [ ] T038 [Deferral] History rewrite / secret rotation (owner only) (research.md Decision 8)
  - **Decision**: Decision 8 — untrack clutter with `git rm --cached`; no `filter-repo`; confirmed secrets go to the owner privately
  - **Rationale**: the audit found no confirmed secret (`docs/readiness/TRACKED_CONTENT_AUDIT.md`); rewriting public history is an owner decision
  - **Acceptance**: only if a secret is confirmed: owner-run rotation and, if the owner chooses, a history rewrite, recorded in TRACKED_CONTENT_AUDIT.md

- [ ] T039 [Deferral] Closing GitHub issues (research.md Decision 9)
  - **Decision**: Decision 9 — draft evidence comments; the agent does not close issues
  - **Rationale**: the agent token could not close issues (403); owner action
  - **Acceptance**: #74 commented with the CANARY_STATUS evidence and closed or kept open by the owner; reconciliation of #791, #785, #723, #799, #480, #198, #186, #189–#194 tracked on [#829](https://github.com/get2knowio/deacon/issues/829)

- [ ] T040 [Deferral] Packaged release-archive canary matrix (research.md Decision 2)
  - **Decision**: Decision 2 — canaries run on `target/release/deacon`; packaged `v0.5.0` runs optional, NOT-RUN if skipped
  - **Rationale**: not run in that environment for most Docker canaries (see ledger task 27)
  - **Acceptance**: the Docker canaries re-run on a packaged release archive, with the archive digest recorded in `examples/CANARY_STATUS.md` and ledger task 27

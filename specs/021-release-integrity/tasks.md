---
description: "Task list for 021-release-integrity"
---

# Tasks: Release Integrity, Signing and Distribution

**Input**: Design documents from `/specs/021-release-integrity/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Hermetic installer positive/negative tests; workflow structure assertions; ledger evidence; brew/attest NOT-RUN when unavailable.

**Organization**: US1–US2 release pipeline; US3 shell installer; US4 signing honesty; US5 Homebrew/PowerShell/WinGet-Scoop eval.

## Format: `[ID] [P?] [Story] Description`

---

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/021-release-integrity-ef08` and `.specify/feature.json` → `specs/021-release-integrity`
- [X] T002 [P] Inventory current `release.yml` job outputs/asset names vs `data-model.md` ExpectedAssetInventory; note any `.sha256` vs aggregate-only drift in research.md
- [X] T003 [P] Measure whether `v0.5.0` has GitHub attestations (`gh attestation list` / release assets); record in `contracts/signing-decision.md`

---

## Phase 2: Foundational

- [X] T004 Add hermetic test harness directory `scripts/tests/install/` (or equivalent) with fixture archives + SHA256SUMS helpers reusable by shell and pwsh tests
- [X] T005 [P] Add workflow-structure assertion script/test that will encode draft/promote/provenance/pages invariants (initially may expect current failing state until US1 lands)

**Checkpoint**: Test scaffolding exists.

---

## Phase 3: User Story 1 — Incomplete releases cannot become Latest (P1)

**Goal**: Draft→validate→promote; Pages after promote; RC never Latest.  
**Independent test**: Structure assertions + documented job graph; simulated incomplete inventory fails validate.

- [X] T006 [US1] Refactor `.github/workflows/release.yml` `create-release` to create **draft** releases (keep prerelease flag for `*-*`)
- [X] T007 [US1] Add `validate-release` job asserting ExpectedAssetInventory completeness after checksums + provenance
- [X] T008 [US1] Add `promote-release` job that undrafts only after validate passes
- [X] T009 [US1] Point `deploy-pages` `needs` at `promote-release` (not `create-release` alone)
- [X] T010 [US1] Update workflow-structure tests for draft/validate/promote/pages edges
- [X] T011 [P] [US1] Document RC/Latest isolation in `contracts/release-promotion.md` if implementer discovers API subtleties

**Checkpoint**: Incomplete path cannot promote; Pages gated.

---

## Phase 4: User Story 2 — Published bytes immutable; reruns safe (P1)

**Goal**: Fail-closed provenance; no divergent published clobber; full checksum set required.  
**Independent test**: Provenance has no soft-skip; checksum job fails on missing inputs; immutability helper/docs tested.

- [X] T012 [US2] Make provenance job fail closed on download/attest failure (remove warn-and-`exit 0`)
- [X] T013 [US2] Require expected per-target checksum artifact count before assembling/uploading `SHA256SUMS`
- [X] T014 [US2] Implement published-asset immutability: skip/no-op on identical digest; fail on divergent digest (no blind `--clobber` on published)
- [X] T015 [US2] Extend structure/unit tests for provenance fail-closed + checksum completeness + immutability rules

**Checkpoint**: G07 integrity properties encoded in workflow.

---

## Phase 5: User Story 3 — Installers fail closed (P1)

**Goal**: Harden `install.sh` per `contracts/installer-verification.md`.  
**Independent test**: Hermetic negative/positive bash tests.

- [X] T016 [US3] Change `verify_checksum` to **error** when no checksum tool (remove skip warning path)
- [X] T017 [US3] Exact basename match for SHA256SUMS lines; reject ambiguous/partial matches
- [X] T018 [US3] Safe extract (reject `..` / absolute members); atomic binary replace; preserve previous binary on failure
- [X] T019 [US3] Wire attestation policy env knobs (`DEACON_REQUIRE_ATTESTATION`) per contract
- [X] T020 [US3] Hermetic tests: missing tool, mismatch, bad basename, path traversal, preserve-on-failure, version channel selection (stable/pin/prerelease) with fixtures
- [X] T021 [P] [US3] Update `scripts/pages/index.html` / README install docs for new env knobs and fail-closed checksum behavior

**Checkpoint**: Task 04 installer evidence ready.

---

## Phase 6: User Story 4 — Honest platform trust (P1)

**Goal**: Remove quarantine bypass; complete signing decision; verify attestations when possible.  
**Independent test**: `rg` shows no quarantine strip; decision record filled; attest measure or NOT RUN.

- [X] T022 [US4] Remove `strip_quarantine` and all call sites from `scripts/install.sh`
- [X] T023 [US4] Complete `contracts/signing-decision.md` + user-facing SECURITY.md/README unsigned policy section
- [X] T024 [US4] Attempt `gh attestation verify` on available release artifact; record pass or NOT RUN with cause
- [X] T025 [P] [US4] Note ad-hoc macOS codesign in release.yml as non-identity in docs if still present

**Checkpoint**: Task 05 evidence; no Gatekeeper bypass.

---

## Phase 7: User Story 5 — Homebrew + PowerShell (P2)

**Goal**: Tap formula prepared; `install.ps1` shipped; WinGet/Scoop evaluated.  
**Independent test**: Formula file + pwsh hermetic tests; eval doc; no unauthorized publish.

- [X] T026 [US5] Add `scripts/install.ps1` with verification/safe-path parity to shell installer
- [X] T027 [US5] Hermetic PowerShell tests (or bash-driven fixtures documenting pwsh NOT RUN on Linux-only CI)
- [X] T028 [US5] Author `Formula/deacon.rb` content and open/prep PR against `get2knowio/homebrew-tap` **without merge**; mirror formula text under `specs/021-release-integrity/contracts/` if cross-repo blocked
- [X] T029 [P] [US5] Complete WinGet/Scoop evaluation in `contracts/distribution-channels.md`
- [X] T030 [P] [US5] Link Pages/README to PowerShell installer when ready (no claim of WinGet availability)

**Checkpoint**: Tasks 23–24 deliverables without unauthorized publish.

---

## Phase 8: Ledger & quality gate

- [X] T031 Update `docs/readiness/LEDGER.md` rows for tasks 04, 05, 12, 23, 24 and gates G07, G08 with refs/commands/outcomes/NOT RUN
- [X] T032 [P] CHANGELOG Unreleased notes for installer/release-integrity changes
- [X] T033 `cargo fmt --all && cargo fmt --all -- --check`
- [X] T034 `cargo clippy --all-targets --all-features -- -D warnings`
- [X] T035 `make test-nextest-fast` (and any new install-script test target); record pre-existing failures separately
- [X] T036 Confirm **no tag, no release publish, no tap merge, no WinGet/Scoop submit** performed

---

## Dependencies

- Phase 2 before US test tasks.
- US1 + US2 can proceed in parallel after T002 inventory (same file `release.yml` — coordinate or serialize edits).
- US3 depends on T004 fixtures; US4 after/with US3 quarantine removal.
- US5 installer.ps1 can parallel US3 after contract freeze; Homebrew after digest strategy known (may use v0.5.0 measured hashes).
- Phase 8 last.

## Parallel examples

- T002 ∥ T003  
- T016–T019 sequential within install.sh; T021 docs ∥ T020 tests after functions land  
- T026 ∥ T028 ∥ T029 after US3 contract stable  

## Implementation strategy

MVP = US1+US2+US3+US4 (G07/G08 core). US5 completes distribution channels without blocking integrity PR if tap PR is external — still required before closing tasks.md checkboxes.

## Deferred Work

- [ ] T037 [Deferral] Apple notarization / Windows Authenticode CI wiring — blocked on owner credentials (research.md Decision 7)
  - **Decision**: Decision 7 — document, do not fake: no Developer ID or Authenticode secrets in this batch; unsigned policy with checksums + attestations
  - **Rationale**: no credentials were available; purchasing or storing them needs owner approval (spec.md clarification)
  - **Acceptance**: the owner answers the decisions in `contracts/signing-decision.md`; `release.yml` signs on the macOS / Windows legs **before** packaging, checksums, SBOM and attestation; notarization / Authenticode verified on a native machine and recorded on ledger task 05; SECURITY.md and README updated in the same change

- [ ] T038 [Deferral] WinGet/Scoop submission — owner approval (research.md Decision 9)
  - **Decision**: Decision 9 — evaluate only; `scripts/install.ps1` is the native Windows route
  - **Rationale**: no submission without owner approval (spec.md clarification); evaluation is in `contracts/distribution-channels.md`
  - **Acceptance**: owner approval recorded, then a manifest PR naming a promoted release's URL and SHA256, linked from ledger task 24

- [ ] T039 [Deferral] Actual production tag/promote of a new version — owner approval (`publish_authorized=false`) (research.md Decision 2)
  - **Decision**: Decision 2 — draft → validate → promote; this batch hardened the pipeline and did not run it on a new tag
  - **Rationale**: no tag, release or user contact without explicit owner approval (ledger Rules)
  - **Acceptance**: an owner-approved tag runs `create-release` (draft) → `validate-release` → `promote-release` with all eight archives, checksums, SBOMs and attestations; the run is cited on ledger task 12 and gate G07

- [ ] T040 [Deferral] Full native macOS `brew test` / Windows SmartScreen UX capture — NOT RUN without hardware (research.md Decisions 8 and 10)
  - **Decision**: Decision 8 (formula prepared, tap PR not merged without approval) and Decision 10 (hermetic tests; native runs only where the hardware exists)
  - **Rationale**: not run in that environment: Linux x86_64 only, no Homebrew, no macOS or Windows desktop (ledger tasks 05, 23)
  - **Acceptance**: `brew install` / `brew test` / upgrade / rollback on macOS recorded on ledger task 23; Gatekeeper and SmartScreen first-run behavior captured on ledger task 05. The PowerShell installer's hermetic tests already run on `windows-latest` under pwsh 7 (CI job 151112887454 on #815); Windows PowerShell 5.1 and a real install are still NOT RUN

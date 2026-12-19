---
description: "Task list for 022-cross-platform-qualification"
---

# Tasks: Cross-Platform and Downstream Qualification

**Input**: Design documents from `/specs/022-cross-platform-qualification/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Scenario runs on available Docker/Podman; doc/structure sanity; LEDGER honesty; Remo inspection via API or local clone; `make test-nextest-fast` before handoff.

**Organization**: US1 matrix; US2 primary scenarios; US3 support tiers; US4 extended surfaces; US5 Remo.

## Format: `[ID] [P?] [Story] Description`

---

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/022-cross-platform-qualification-7de1` and `.specify/feature.json` → `specs/022-cross-platform-qualification`
- [X] T002 [P] Inventory CI lanes (`ci.yml` test/test-podman, `windows-podman-smoke.yml`, release 8 targets) into research notes if any drift since research.md — drift recorded: #773 is closed; no Colima step; Remo templates omit `--trust-workspace-persist`
- [X] T003 [P] Resolve packaged binary availability: download `v0.5.0` linux x86_64 gnu (and musl if useful); record digests for matrix — gnu archive `5c43a38d…` binary `e6eb8eaf…`; musl archive `bcd93552…` binary `19a41cd7…`

---

## Phase 2: Foundational

- [X] T004 Create `docs/readiness/PLATFORM_MATRIX.md` skeleton per `contracts/qualification-matrix.md` (rules + empty primary/secondary grids)
- [X] T005 [P] Create `docs/readiness/SUPPORT_TIERS.md` skeleton per `contracts/support-tiers.md`
- [X] T006 [P] Create `docs/readiness/REMO_DOWNSTREAM.md` skeleton per `contracts/remo-downstream.md`
- [X] T007 Add `scripts/qualify/run-shapes.sh` (image, Dockerfile+Features, Compose+Features) with cleanup + metadata printout — missing runtime exits 2 with JSON `NOT-RUN`; a Podman socket gap with no failed command is also exit 2 `NOT-RUN` (not a product fail); `down --remove` because plain `down` only stops

**Checkpoint**: Docs/scripts scaffolding exists.

---

## Phase 3: User Story 1 — Dated qualification matrix (P1)

**Goal**: Every primary cell has pass/fail/NOT-RUN; distribution ≠ runtime.  
**Independent test**: Matrix file review; no empty primary cells.

- [X] T008 [US1] Fill distribution-target table (8 assets) with known digests or NOT-RUN — two inner binaries hashed locally; six archives from `SHA256SUMS` (matched GitHub asset digests), inner binary NOT-RUN
- [X] T009 [US1] Fill primary runtime×config rows with initial CI citations and NOT-RUN placeholders for unavailable hosts
- [X] T010 [US1] Document WSL2-vs-Windows-native as distinct cells
- [X] T011 [P] [US1] Record Windows Podman preview + #773 / #774 assessment in limitations section — both issues are closed; lane stays preview (#773 was not open)

**Checkpoint**: Task 10 matrix structure complete.

---

## Phase 4: User Story 2 — Primary packaged-binary scenarios (P1)

**Goal**: Linux Docker + Podman shapes executed and recorded; Podman limitations verified.  
**Independent test**: Script/commands + matrix cell updates.

- [X] T012 [US2] Run image / Dockerfile+Features / Compose+Features on Linux Docker with packaged binary (or NOT-RUN with cause); update matrix — NOT-RUN, exit 2, cause: no `docker` on PATH
- [X] T013 [US2] Run same shapes on Linux rootless Podman (socket prerequisite documented); update matrix — NOT-RUN, exit 2, cause: no `podman` on PATH; socket prerequisite documented
- [X] T014 [US2] Verify Podman BuildKit-flag early refusal + `--gpu detect` limitation; cite in matrix/limitations — product + hermetic tests cited; live daemon NOT-RUN (counts from `make test-nextest-fast`)
- [X] T015 [P] [US2] Cite macOS/Windows CI and/or mark NOT-RUN for packaged-binary native cells lacking hardware here
- [X] T016 [P] [US2] Attempt OrbStack/non-default context check for #799 against available binary; record pass/fail/NOT-RUN — NOT-RUN (no Docker context, no OrbStack). #799 left open. Source removal of `--builder default` is not a pass.

**Checkpoint**: Task 26 core shapes evidenced on available primaries.

---

## Phase 5: User Story 3 — Support tiers match evidence (P1)

**Goal**: Published tiers + README honesty.  
**Independent test**: Diff README claims vs SUPPORT_TIERS/matrix.

- [X] T017 [US3] Complete `SUPPORT_TIERS.md` from matrix evidence — allowed tiers are unverified or preview; nothing called supported
- [X] T018 [US3] Align README Podman/Windows/support wording with tiers (fix contradictions that invent support; link to readiness docs) — Podman "Supported" removed; Windows Podman called preview; Colima claim removed
- [X] T019 [P] [US3] Ensure Windows Podman and Podman GPU are not described as fully supported in updated docs

**Checkpoint**: Task 25 publication ready.

---

## Phase 6: User Story 4 — Extended surfaces (P2)

**Goal**: Extended columns filled with pass or NOT-RUN.  
**Independent test**: Matrix extended section complete.

- [X] T020 [US4] Record custom builder / non-default context / remote daemon / private registry / export-push / lifecycle-cleanup cells (NOT-RUN with cause when unavailable)
- [X] T021 [P] [US4] Note Unix TCP-only forwarding limitation explicitly in matrix/tiers

**Checkpoint**: Task 26 breadth recorded.

---

## Phase 7: User Story 5 — Remo downstream (P2)

**Goal**: Remo pin/surfaces recorded; no launch coupling.  
**Independent test**: REMO_DOWNSTREAM.md + LEDGER task 33.

- [X] T022 [US5] Fill Remo pin, flags, and surface checklist from get2knowio/remo (spec 026 + deacon role) — pin `0.5.0` musl at `55f8233`; live flag list differs from the role comment (`--trust-workspace-persist` not passed)
- [X] T023 [US5] Attempt feasible Remo-side verification (clone/unit tests or documented blocker); no Remo publish/announce — blocker: no Remo host and no container runtime. Digest and `up`/`exec` help checked on the pinned musl binary. Remo not cloned, not modified, not announced.
- [X] T024 [P] [US5] State separate-PR policy and #793 non-ownership in REMO_DOWNSTREAM.md

**Checkpoint**: Task 33 closed or honestly blocked.

---

## Phase 8: Ledger + quality gate

- [X] T025 Update `docs/readiness/LEDGER.md` rows for tasks 10, 25, 26, 33 and gate G05 with commands/environments/results — status `in-review`; runtime result `NOT-RUN`; task 25 result is publication honesty only
- [X] T026 [P] Add `specs/022-cross-platform-qualification/checklists/requirements.md` covering FRs/SCs — statuses filled
- [X] T027 Run `cargo fmt --all -- --check` and `cargo clippy --all-targets --all-features -- -D warnings` if Rust changed; else note N/A — N/A, no Rust changes
- [X] T028 Run `make test-nextest-fast` and record counts — 3842 passed, 28 skipped, exit 0 (34.8s nextest, 140s wall). Includes `buildkit_only_flags_fail_fast_on_podman_without_building` and `test_detect_gpu_capability_podman_is_unavailable_not_error`.
- [X] T029 Confirm no tag/publish/Remo announcement performed — none

---

## Deferred Work

- [ ] T030 [Deferral] Native macOS Intel / Windows ARM64 / SELinux host packaged-binary passes when hardware available (research.md R2, R3)
  - **Decision**: R3 — only a packaged release binary qualifies a cell; R2 places these platforms in the secondary / limited tiers
  - **Rationale**: not run in that environment: Ubuntu 24.04.5 x86_64 with no macOS Intel, Windows ARM64 or SELinux host (ledger tasks 10, 26)
  - **Acceptance**: matrix cells flip from NOT-RUN to pass/fail with digests

- [ ] T031 [Deferral] Full Remo provision/attach/resume e2e on a real host (research.md R4)
  - **Decision**: R4 — Remo spec `026-deacon-default-runtime` is the authority; Deacon records a downstream note and verifies flags against the pin
  - **Rationale**: not run in that environment: no Remo host, no docker, no podman (ledger task 33)
  - **Acceptance**: REMO_DOWNSTREAM surfaces marked pass with host evidence; separate Remo PR if pin bump needed

- [ ] T032 [Deferral] Windows Podman full support (research.md R5)
  - **Decision**: R5 — `windows-podman-smoke.yml` is non-required preview evidence; the #773/#774 closures do not make Windows Podman supported
  - **Rationale**: the lane is cargo-built, image-only and non-required; remaining gaps live on #30
  - **Acceptance**: required lane + remaining product gaps on #30, or an explicit owner deferral. #773 is closed (PR #781, in `v0.5.0`); that closure is not full support. The smoke workflow stays non-required.

- [ ] T033 [Deferral] Linux x86_64 rootless Podman packaged-binary cells (`linux-x64-podman-*`) (research.md R3)
  - **Decision**: R3 — only a packaged release binary run through `scripts/qualify/run-shapes.sh` qualifies a cell
  - **Rationale**: not run in that environment: no `podman` on either measurement host; the required `test-podman` CI lane is cargo-built and cannot fill a cell
  - **Acceptance**: the cell's row in `docs/readiness/PLATFORM_MATRIX.md` "Deferred primary cells" is met (packaged binary, `SHA256SUMS` match by basename, exit 0 with all three shapes `pass`, versions and cleanup recorded) and the cells flip from NOT-RUN with digests

- [ ] T034 [Deferral] macOS ARM64 Docker Desktop packaged-binary cells (`macos-arm64-docker-*`) (research.md R3)
  - **Decision**: R3 — only a packaged release binary run through `scripts/qualify/run-shapes.sh` qualifies a cell
  - **Rationale**: not run in that environment: no macOS ARM64 host; `macos-15` CI runs dev-fast only and starts no Docker
  - **Acceptance**: the cell's row in `docs/readiness/PLATFORM_MATRIX.md` "Deferred primary cells" is met (packaged binary, `SHA256SUMS` match by basename, exit 0 with all three shapes `pass`, versions and cleanup recorded) and the cells flip from NOT-RUN with digests

- [ ] T035 [Deferral] macOS ARM64 OrbStack packaged-binary cells (`macos-arm64-orbstack-*`) (research.md R3)
  - **Decision**: R3 — only a packaged release binary run through `scripts/qualify/run-shapes.sh` qualifies a cell
  - **Rationale**: not run in that environment: no OrbStack host; the non-default-context run on 2026-12-14 (#799) used the local engine, not OrbStack
  - **Acceptance**: the cell's row in `docs/readiness/PLATFORM_MATRIX.md` "Deferred primary cells" is met (packaged binary, `SHA256SUMS` match by basename, exit 0 with all three shapes `pass`, versions and cleanup recorded) and the cells flip from NOT-RUN with digests

- [ ] T036 [Deferral] Windows x86_64 native Docker packaged-binary cells (`windows-x64-docker-*`) (research.md R3)
  - **Decision**: R3 — only a packaged release binary run through `scripts/qualify/run-shapes.sh` qualifies a cell
  - **Rationale**: not run in that environment: no Windows host with Docker; `run-shapes.sh` is bash, so a native run also needs a PowerShell or Git-Bash driver for `deacon.exe`
  - **Acceptance**: the cell's row in `docs/readiness/PLATFORM_MATRIX.md` "Deferred primary cells" is met (packaged binary, `SHA256SUMS` match by basename, exit 0 with all three shapes `pass`, versions and cleanup recorded) and the cells flip from NOT-RUN with digests

- [ ] T037 [Deferral] WSL2 Linux-binary cells (`wsl2-linux-binary-*`) (research.md R3)
  - **Decision**: R3 — only a packaged release binary run through `scripts/qualify/run-shapes.sh` qualifies a cell
  - **Rationale**: not run in that environment: no WSL2 distro; the Windows Podman nightly runs a Windows cargo binary, not the Linux binary inside WSL2
  - **Acceptance**: the cell's row in `docs/readiness/PLATFORM_MATRIX.md` "Deferred primary cells" is met (packaged binary, `SHA256SUMS` match by basename, exit 0 with all three shapes `pass`, versions and cleanup recorded) and the cells flip from NOT-RUN with digests

## Dependencies (story order)

- Setup → Foundational → US1 → US2 → US3 (tiers need US2 evidence) → US4 ∥ US5 → Ledger/quality

## Parallel opportunities

- T002/T003; T005/T006; T011; T015/T016; T019; T021; T024; T026 while sequential scenario runs proceed

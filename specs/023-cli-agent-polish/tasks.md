---
description: "Task list for 023-cli-agent-polish"
---

# Tasks: CLI, Agent Experience and Operational Polish

**Input**: Design documents from `/specs/023-cli-agent-polish/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Spec FRs demand test-backed verification for JSON contracts, settings, forwarder gaps, cleanup ownership, doctor probes/redaction. Use hermetic tests always; Docker when available; LEDGER NOT-RUN when not.

**Organization**: US1 automation contracts; US2 settings; US3 forwarder reconcile; US4 clean; US5 doctor; polish/LEDGER.

## Format: `[ID] [P?] [Story] Description`

---

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/023-cli-agent-polish-40a2` and `.specify/feature.json` → `specs/023-cli-agent-polish`
- [X] T002 [P] Wire CLAUDE.md / agent context pointer if the plan-update script expects a SPECKIT feature marker for 023
- [X] T003 [P] Snapshot baseline: `make test-nextest-fast` (record pass/fail counts) before behavior changes

---

## Phase 2: Foundational

- [X] T004 Finalize `contracts/automation-output.md` matrix against live `--help` / code (fill any TBD rows)
- [X] T005 [P] Add `Settings::save` (+ flock) in `crates/core/src/settings.rs`; update module docs; unit tests for atomic write + preserve `extra` (`data-model.md` SettingsDocument)
- [X] T006 [P] Sketch cleanup ownership helpers module plan in core (cache path listing, forwarder stale entries, lifecycle marker paths) — implement stubs only if needed before US4

**Checkpoint**: Settings can be written from core; contracts accurate.

---

## Phase 3: User Story 1 — Headless automation contracts (P1)

**Goal**: JSON-on-failure / stream separation / headless trust+browser policy evidenced.  
**Independent test**: No-TTY scripts parse JSON failures; browser suppressed under CI.

- [X] T007 [P] [US1] Hermetic/CLI tests: invalid config + JSON stdout for `read-configuration` and/or `run-user-commands` (`crates/deacon/tests/`)
- [X] T008 [P] [US1] Hermetic/CLI tests: trust denied under `DEACON_NO_PROMPT=1` yields JSON failure for `up` (or documented path) without stdout log pollution
- [X] T009 [US1] Add `down --output json` outcome per `contracts/automation-output.md`; test success/failure shapes
- [X] T010 [US1] Document/verify `exec` exit/signal propagation remains non-JSON; add/adjust test if gap
- [X] T011 [US1] Fix any discovered JSON-on-failure gaps for `build`/`doctor` when JSON selected
- [X] T012 [P] [US1] Browser/no-TTY suppression unit or integration assertion (`crates/core/src/browser.rs` / forwarder spawn path)

**Checkpoint**: Tasks 15–16 evidence collectable; G10 inventory usable.

---

## Phase 4: User Story 2 — Settings CLI (P1)

**Goal**: `deacon settings get|set|list|reset` per `contracts/settings-cli.md`.  
**Independent test**: Temp user-data round-trip; unknown key fails; concurrent writers leave valid JSON.

- [X] T013 [US2] Clap `Commands::Settings` + `crates/deacon/src/commands/settings.rs` wired in `cli.rs` / `commands/mod.rs`
- [X] T014 [US2] Implement get/set/list/reset with validation for `hostCa`, `browser`, `mergeConfig`, `defaultProfile`
- [X] T015 [P] [US2] Integration tests `crates/deacon/tests/integration_settings.rs` (round-trip, reject, `--user-data-folder`, no workspace write)
- [X] T016 [P] [US2] Concurrency test: parallel set leaves valid JSON
- [X] T017 [US2] Close or comment [#198](https://github.com/get2knowio/deacon/issues/198) with PR evidence when shipped (parent may file/close — record intent; do not duplicate issues)

**Checkpoint**: Task 17 closable with tests green.

---

## Phase 5: User Story 3 — Forwarder reliability reconcile (P1)

**Goal**: Unix TCP loopback evidenced; #189–#194 disposed without scope creep.  
**Independent test**: nextest auto-forward suite + issue table in research/LEDGER.

- [X] T018 [US3] Audit `integration_auto_forward.rs` vs FR-009; add missing cases only (stale PID, interrupt cleanup, headless browser) 
- [X] T019 [P] [US3] Confirm loopback-only bind in tests/registry; document
- [X] T020 [US3] Write dispositions for #186,#189–#194 into `research.md` + LEDGER notes; comment on GitHub issues (no implement Windows/UDP/LAN/multiplex/#194 surfaces)
- [X] T021 [P] [US3] If `openBrowser` headless gap remains, fix narrowly and close/narrow #193

**Checkpoint**: Task 19 reconcile complete.

---

## Phase 6: User Story 4 — Safe clean (P2)

**Goal**: `deacon clean` inspect/dry-run/owned delete.  
**Independent test**: Planted cache/marker removed; foreign file refused.

- [X] T022 [US4] Implement `crates/deacon/src/commands/clean.rs` + clap per `contracts/state-cleanup.md`
- [X] T023 [US4] Ownership classification + dry-run default behavior
- [X] T024 [P] [US4] Tests `integration_clean.rs` (dry-run, delete owned, refuse foreign); configure `.config/nextest.toml` all profiles if new binary
- [X] T025 [P] [US4] Document side effects vs `down` / replace in contract or README snippet

**Checkpoint**: Task 21 closable.

---

## Phase 7: User Story 5 — Doctor probes (P2)

**Goal**: Runtime/context/socket/BuildKit/Compose probes + redacted bundle.  
**Independent test**: `doctor --json` fields; bundle redaction test.

- [X] T026 [US5] Extend `crates/core/src/doctor.rs` probes per `contracts/doctor-probes.md`
- [X] T027 [P] [US5] Tests for probe skip/pass shapes and bundle redaction with synthetic secret
- [X] T028 [P] [US5] Ensure selected `--runtime` appears in doctor output

**Checkpoint**: Task 22 closable.

---

## Phase 8: Polish

- [X] T029 Update `docs/readiness/LEDGER.md` rows 15–17, 19, 21–22 + G10 with evidence / NOT-RUN
- [X] T030 [P] SECURITY.md note if settings/clean surfaces need boundary callouts
- [X] T031 Run `cargo fmt --all`, `cargo clippy --all-targets --all-features -- -D warnings`, `make test-nextest-fast`
- [X] T032 [P] Validate `quickstart.md` commands against built binary
- [X] T033 File gh issues only for genuine deferrals discovered mid-implement (not duplicates of #189–#194)

## Deferred Work

- [ ] T034 [Deferral] Windows auto-forward detach (#189) — out of scope unless approved (research.md Decision 5)
  - **Decision**: Decision 5 — #189 deferred and kept open
  - **Rationale**: the forwarder is Unix-only (README "Limits (v1)"); Windows detach was out of scope for this batch and NOT-RUN
  - **Acceptance**: `up --auto-forward` on Windows detaches and reaps its forwarder, with a `windows-latest` test; [#189](https://github.com/get2knowio/deacon/issues/189) closed

- [ ] T035 [Deferral] Multiplex relay (#190), LAN bind (#191), UDP (#192), #194 surfaces (research.md Decision 5)
  - **Decision**: Decision 5 — each deferred and kept open; no new forwarder surface in 023
  - **Rationale**: the batch prompt deferred UDP / LAN / multiplex / Windows unless approved; host listeners stay loopback-only (`host_listener_binds_loopback_only`) and TCP-only
  - **Acceptance**: per issue, a design accepted by the owner (a security review first for #191's non-loopback bind) and tests for the new surface; until then the issues stay open

- [ ] T036 [Deferral] Task 14 formal 1.0 stability promises / RC — batch 09; consume automation-output.md later (research.md Decision 1)
  - **Decision**: Decision 1 — `contracts/automation-output.md` is an inventory, not a 1.0 promise; task 14 is not claimed
  - **Rationale**: task 14 belongs to batch 01 (plan) / 09 (execution); G10 needed a concrete inventory now
  - **Acceptance**: ledger task 14 executed: the promise covers commands, flags, JSON, exit codes, config and state, cites `automation-output.md`, and an RC is qualified with owner approval

- [ ] T037 [Deferral] Nested `settings set profiles.*` editor (research.md Decision 3)
  - **Decision**: Decision 3 — `get`/`set`/`reset` cover `hostCa`, `browser`, `mergeConfig`, `defaultProfile`; nested `profiles.<name>.*` is deferred
  - **Rationale**: `list` already shows profiles; the batch kept to the keys #198 named; `set profiles…` fails with `NestedProfilesDeferred` and tells the user to edit the file
  - **Acceptance**: `deacon settings set profiles.<name>.<key> <value>` validates and writes under the same lock + atomic rename, with `integration_settings` coverage, and the `NestedProfilesDeferred` error removed

---

## Dependencies

- Setup → Foundational → US1/US2 can parallelize after T005; US3 independent; US4 after ownership helpers; US5 independent of US2; Polish last.
- Do not commit/push from implement agent — parent owns git.

## Parallel opportunities

- T007/T008/T012; T015/T016; T019/T021; T024/T025; T027/T028; T030/T032

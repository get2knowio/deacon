---
description: "Task list for 019-workspace-trust-secrets"
---

# Tasks: Workspace Trust, Secrets and Security Boundaries

**Input**: Design documents from `/specs/019-workspace-trust-secrets/`  
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/, quickstart.md

**Tests**: Required per FR/SC — extend `integration_trust`, secrets redaction, host-CA binaries; unit tests in `trust.rs`.

**Organization**: US1 trust enforcement/docs; US2 list/revoke; US3 secrets; US4 CA qualification; US5 SECURITY/ledger.

## Format: `[ID] [P?] [Story] Description`

---

## Phase 1: Setup

- [X] T001 Confirm branch `cursor/019-workspace-trust-secrets-cdb2` and `.specify/feature.json` → `specs/019-workspace-trust-secrets`
- [X] T002 [P] Skim explore reports under `/cursor/stores/bc-01a26af7-f861-7579-9f0d-bfe6dd12587e/internal/{workspace-trust-audit,secrets-redaction-surfaces,trust-boundaries-host-ca-tls}.md`

---

## Phase 2: Foundational (trust store core)

- [X] T003 Add `TrustStore::remove` / `revoke_trusted_workspace` in `crates/core/src/trust.rs` with unit tests (hit/miss, corrupt store)
- [X] T004 Make `save_trust_store` concurrency-safe: advisory flock + unique temp name; unit test for atomicity retained; add concurrent-writer test if feasible
- [X] T005 [P] Fix stale `AlwaysAllow` “default” doc comment in `trust.rs`

**Checkpoint**: Core can revoke and save safely.

---

## Phase 3: User Story 2 - Inspect/revoke CLI (P1) 🎯

- [X] T006 Add `deacon trust` subcommand module (`list`, `revoke`, optional `check`) wired in `cli.rs` / command dispatch; honor `--user-data-folder` and JSON output conventions
- [X] T007 Integration tests: list empty/non-empty; revoke then deny on `up` initializeCommand; revoke missing → non-zero; use temp user-data folder
- [X] T008 [P] Configure nextest overrides for any new test binary across profiles if introduced (prefer extending `integration_trust`)

**Checkpoint**: Ledger task 18 implementable evidence exists.

---

## Phase 4: User Story 1 - Host-hook enforcement hardening (P1)

- [X] T009 [P] Extend `integration_trust` (or sibling): symlink workspace repoint does not keep trust for new target; document FR-020a + `DEACON_NO_PROMPT` interaction
- [X] T010 [P] Add `DEACON_NO_PROMPT` to doctor env snapshot; report trust-store path + entry count (read-only)
- [X] T011 [P] README: fix trust store path to `~/.deacon/trusted_workspaces.json`; clarify dotfiles install is in-container
- [X] T012 Audit call sites — confirm no ungated host-shell from workspace config; record result in research.md (no new bypass)

---

## Phase 5: User Story 3 - Secrets non-leakage (P1)

- [X] T013 Verify secrets-file values hit global redaction registry on `up`; fix if `SecretsCollection` private registry leaves a gap
- [X] T014 Extend `integration_up_secrets_redaction` (or add canary): synthetic token absent from stderr + stdout JSON; intentional in-container visibility still OK
- [X] T015 [P] Spot-check build-secret / registry env registration; add test or document NOT RUN with reason in ledger task 03

---

## Phase 6: User Story 4 - CA / registry qualification (P2)

- [X] T016 Run `integration_host_ca_runtime` + `integration_host_ca_build`; record evidence in ledger task 20
- [X] T017 [P] Confirm workspace cannot enable host CA (existing adversarial test); add absolute-path note or cheap validation if missing
- [X] T018 [P] Document OCI tar path-traversal residual or add minimal guard if low-risk; no TLS weakening

---

## Phase 7: User Story 5 - Docs & ledger (P2)

- [X] T019 Update `SECURITY.md`: list/revoke; consent≠sandbox; accurate dotfiles; store path; doctor visibility
- [X] T020 Update `docs/readiness/LEDGER.md` rows 02, 03, 18, 20 with status + evidence (or NOT RUN)
- [X] T021 [P] CHANGELOG Unreleased security/notes for trust CLI + doc corrections

---

## Phase 8: Quality gate

- [X] T022 `cargo fmt --all && cargo fmt --all -- --check`
- [X] T023 `cargo clippy --all-targets --all-features -- -D warnings`
- [X] T024 `make test-nextest-fast`
- [X] T025 Targeted: `cargo nextest run -E 'binary(=integration_trust) or binary(=integration_up_secrets_redaction) or binary(=integration_host_ca_runtime) or binary(=integration_host_ca_build)'` (skip/note if no Docker)
- [X] T026 Mark all completed tasks `[X]`; note deviations in research.md

## Deferred Work

- [ ] T027 [Deferral] Interactive trust prompt (`Prompt` policy) — out of scope; remains deny-equivalent
- [ ] T028 [Deferral] Full MITM disposable-proxy e2e / Docker credential helper implementation — NOT RUN unless environment already supports; track under task 20
- [ ] T029 [Deferral] Defense-in-depth trust check inside `execute_host_lifecycle_phase` — optional follow-up

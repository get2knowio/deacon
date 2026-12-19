# Implementation Plan: Workspace Trust, Secrets and Security Boundaries

**Branch**: `cursor/019-workspace-trust-secrets-cdb2` | **Date**: 2026-12-12 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/019-workspace-trust-secrets/spec.md`

## Summary

Close readiness tasks 02/03/18/20: harden and document host-hook trust (inspect/revoke + concurrency), prove synthetic secrets do not leak on host disclosure surfaces, qualify host-CA/registry boundaries with disposable fixtures or NOT RUN evidence, and align `SECURITY.md` / doctor / README with actual behavior (consent ≠ sandbox; in-container dotfiles; correct trust-store path).

## Technical Context

**Language/Version**: Rust Edition 2024, MSRV 1.95  
**Primary Dependencies**: clap, tokio, serde_json, tracing, fs2 (Unix flock), existing `trust` / `redaction` / `host_ca` modules  
**Storage**: `{user_data_folder}/trusted_workspaces.json` (default `~/.deacon/`)  
**Testing**: cargo-nextest (`make test-nextest-fast`, `binary(=integration_trust)`, host-CA and secrets redaction binaries)  
**Target Platform**: Linux CI primary; trust CLI must compile on macOS/Windows  
**Project Type**: CLI (consumer Dev Containers)  
**Constraints**: No unsafe; no silent fallbacks; no TLS weaken; no tag/publish; stdout JSON contract preserved  
**Scale/Scope**: Trust CLI + store locking; secrets canaries; doc/ledger; CA qualification evidence — not a new runtime subsystem

## Constitution Check

- Spec-parity / fail-fast: trust deny and CA invalid-bundle remain fail-closed.  
- Consumer-only: `trust` list/revoke is operator tooling for a deacon-specific store (allowed; not feature authoring).  
- Panic-free async: use tokio + existing atomic write patterns; flock via `fs2` as elsewhere.  
- Tests: all FR-backed behaviors get automated tests or ledger NOT RUN.  
- Flag-backed env: `DEACON_NO_PROMPT` stays env-only (no new flag); doctor lists it.

## Project Structure

### Documentation (this feature)

```text
specs/019-workspace-trust-secrets/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── trust-cli.md
│   └── secrets-nonleak.md
├── checklists/
└── tasks.md
```

### Source (touched)

```text
crates/core/src/trust.rs          # remove/revoke, flock, unique temp
crates/core/src/doctor.rs         # DEACON_NO_PROMPT + trust store summary
crates/deacon/src/cli.rs          # Trust subcommand
crates/deacon/src/commands/trust.rs  # NEW list/revoke[/check]
crates/deacon/tests/integration_trust.rs  # extend
crates/deacon/tests/integration_up_secrets_redaction.rs  # extend canaries
SECURITY.md, README.md
docs/readiness/LEDGER.md          # tasks 02,03,18,20
```

## Phase 0 — Research

See [research.md](./research.md). Anchors verified via explores (trust / secrets / CA).

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| `deacon trust` subcommand | Explicit inspect/revoke UX | Doctor-only mutate (wrong layer) |
| flock + unique temp | Concurrent persist/revoke | Hope races are rare |
| Doc corrections | Prevent false security assumptions | Leave README/SECURITY drift |

## Implementation Strategy

1. Core trust: `remove`, locked save, unique temp; unit tests.  
2. CLI `trust list|revoke|check`; integration tests with temp user-data.  
3. Doctor + README/SECURITY updates (consent≠sandbox, store path, dotfiles).  
4. Secrets canary extensions; fix registration gaps if found.  
5. CA qualification: run existing host-CA tests; add cheap adversarial/docs; ledger evidence.  
6. Update ledger rows 02/03/18/20; fmt/clippy/fast + targeted docker tests.

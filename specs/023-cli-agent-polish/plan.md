# Implementation Plan: CLI, Agent Experience and Operational Polish

**Branch**: `cursor/023-cli-agent-polish-40a2` | **Date**: 2026-12-13 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/023-cli-agent-polish/spec.md`

## Summary

Close readiness tasks **15–17, 19, 21–22** (gate **G10** evidence): inventory and harden headless JSON/output/exit/trust/browser contracts; ship `deacon settings get|set|list|reset` (#198); reconcile Unix TCP auto-forward reliability vs #186/#189–#194 without implementing deferred transports; add safe inspect/cleanup for deacon-owned state; deepen doctor probes (runtime/context/socket/BuildKit/Compose) with redacted bundles. **No tag/publish without owner approval.** Task **14** (formal 1.0 stability promises) is **not** closed here — only the automation contract inventory it will later absorb.

## Technical Context

**Language/Version**: Rust edition 2024, MSRV 1.95 (`unsafe_code = "deny"`)  
**Primary Dependencies**: clap, serde/serde_json, tokio, tracing, thiserror/anyhow, fs2 (locks), existing `settings` / `port_forward` / `doctor` / `trust` / `io::Output`  
**Storage**: `{user_data_folder}/settings.json`, forwarder registry/markers, OCI/feature disk cache, `.devcontainer-state` markers (workspace opt-in cleanup only)  
**Testing**: Hermetic unit + CLI integration (`assert_cmd`); Docker shared/exclusive for forwarder/cleanup where needed; `make test-nextest-fast` gate; docker suite when daemon present else LEDGER NOT-RUN  
**Target Platform**: Primary Unix + Docker/Podman for forwarder/doctor; Windows compile + settings/doctor hermetic only (no Windows forwarder)  
**Project Type**: Consumer CLI polish (new settings + cleanup subcommands; contract docs; doctor/forwarder hardening)  
**Constraints**: Spec-parity; no silent fallbacks; stdout JSON contract; machine-owner boundary; defer UDP/LAN/multiplex/Windows forwarder; no tag/publish  
**Scale/Scope**: ~1 new commands module family (`settings`, `clean`/`state`); doctor probe extensions; contract markdown; LEDGER updates; targeted forwarder test gaps

## Constitution Check

- Fail fast: unknown settings keys, invalid values, foreign cleanup targets → clear errors.  
- Spec-parity / wild bugs → parity cases before behavioral fixes.  
- Consumer-only: settings and cleanup are machine-owner consumer surfaces.  
- Keep build green: fmt + clippy `-D warnings` + nextest after changes.  
- No silent fallbacks: doctor probes skip with named cause, never invent pass.  
- Workspace trust: cleanup/settings must not introduce host-shell-from-workspace exec.

## Project Structure

### Documentation (this feature)

```text
specs/023-cli-agent-polish/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── automation-output.md
│   ├── settings-cli.md
│   ├── state-cleanup.md
│   └── doctor-probes.md
├── checklists/
└── tasks.md
```

### Source (likely touched)

```text
crates/core/src/settings.rs          # atomic save + validation API
crates/core/src/doctor.rs            # context/socket/BuildKit/Compose probes
crates/core/src/port_forward/        # only if reliability gaps found
crates/core/src/cache/               # inspect helpers for cleanup
crates/core/src/state.rs             # marker listing for cleanup
crates/deacon/src/cli.rs             # Settings + Clean (or State) subcommands; down --output
crates/deacon/src/commands/settings.rs
crates/deacon/src/commands/clean.rs  # name finalized in research (clean vs state)
crates/deacon/src/commands/down.rs   # optional JSON outcome
crates/deacon/tests/                 # settings, clean, doctor, headless JSON, forwarder gaps
docs/readiness/LEDGER.md             # tasks 15–17, 19, 21–22; G10
docs/ or README snippets             # point at automation contract
SECURITY.md                          # cleanup + settings boundary notes if needed
.config/nextest.toml                 # new test binaries in all profiles
```

## Phase 0 — Research

See [research.md](./research.md).

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| Contract inventory doc | Tasks 15–16 / G10 without closing task 14 | Ad-hoc README paragraph |
| Settings write path in core | Shared with future tools; atomic+lock | CLI-only ad-hoc writes |
| Dedicated cleanup command | Task 21; dry-run + ownership | Document-only `rm` recipes |
| Doctor BuildKit/Compose probes | Task 22; actionable skips | Dump raw `docker info` only |
| Forwarder reconcile-not-expand | Prompt deferrals #189–192/#194 | Implementing all open issues |

## Implementation Strategy

1. **Contracts + inventory (US1 / tasks 15–16)**: Author `contracts/automation-output.md`; fix any JSON-on-failure gaps; add headless CLI tests; optional `down --output json`.  
2. **Settings CLI (US2 / task 17)**: Core `save` + clap `settings` subcommands; tests for round-trip, reject, concurrency, user-data-only.  
3. **Forwarder reconcile (US3 / task 19)**: Gap-test suite; issue dispositions; no UDP/LAN/Windows/multiplex.  
4. **Cleanup (US4 / task 21)**: Inspect + dry-run + owned delete; document vs `down` markers.  
5. **Doctor (US5 / task 22)**: Probes + redaction; JSON fields.  
6. **LEDGER + quality**: Update rows; `cargo fmt` / clippy / `make test-nextest-fast` (+ docker when available).

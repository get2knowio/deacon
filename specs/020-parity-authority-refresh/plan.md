# Implementation Plan: Parity Authority Refresh and Runtime Correctness

**Branch**: `cursor/020-parity-authority-refresh-d3d3` | **Date**: 2026-12-12 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/020-parity-authority-refresh/spec.md`

## Summary

Close readiness tasks **06–09 and 11** (and feed gates **G02–G04 / G05 partial**): deliberately refresh or hold the parity oracle/spec pins with measured rebaseline; bound #480 consumer fixture mining; source-check and fix-or-defer named consumer gaps; evidence the packaged `v0.5.0` Docker-context matrix (#799); diagnose #723/#785 without masking; verify lifecycle concurrency/interruption/cleanup safety — all on the existing differential harness (no retired conformance rebuild). Update `docs/readiness/LEDGER.md` in place. No tag/publish.

## Technical Context

**Language/Version**: Rust Edition 2024, MSRV 1.95  
**Primary Dependencies**: existing `parity-harness`, nextest lanes, Docker/Podman CLIs, `@devcontainers/cli` oracle pin, clap/serde/tokio product surface  
**Storage**: `parity/oracle.json`, `parity/SPEC_STATUS.md`, `parity/ALLOWLIST.json`, `parity/cases/`, `parity/fixtures/`, `docs/readiness/LEDGER.md`  
**Testing**: `make test-nextest-fast`; targeted `cargo nextest run -E 'binary(=parity_*)'` / docker / smoke; live `--profile parity` when oracle installed; packaged-binary matrix commands  
**Target Platform**: Linux CI primary; OrbStack/macOS/remote context cells may be NOT-RUN  
**Project Type**: CLI (consumer Dev Containers) + declarative parity data  
**Constraints**: No unsafe; no silent fallbacks; no broad waivers; no hand-edited measured expectations; no global retries; no tag/publish; stdout JSON contract preserved; consumer-only scope  
**Scale/Scope**: Pin decision + rebaseline; bounded mining (tens of cases); selective gap fixes; flake dossiers; lifecycle safety evidence — not a new subsystem

## Constitution Check

- Spec-parity as source of truth: pin bumps rebaseline against installed oracle; classifications follow `docs/PARITY.md`.  
- Fail fast / no silent fallbacks: builder/context and Podman limitations stay explicit.  
- Consumer-only: mining skips feature authoring; `--omit-paths` is consumer `templates apply`.  
- Panic-free / tests mandatory: FR-backed fixes get tests or ledger NOT-RUN.  
- Keep build green: fmt + clippy `-D warnings` + nextest after changes.  
- Wild bug → scenario before fix.

## Project Structure

### Documentation (this feature)

```text
specs/020-parity-authority-refresh/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── pin-decision.md
│   ├── mining-report.md
│   └── flake-dossier.md
├── checklists/
└── tasks.md
```

### Source (likely touched)

```text
parity/oracle.json
parity/SPEC_STATUS.md
parity/ALLOWLIST.json
parity/cases/*.json
parity/fixtures/fx-upstream-*/          # mining inclusions
docs/readiness/LEDGER.md                # tasks 06–09, 11; G02+
docs/PARITY.md / docs/ROADMAP_TO_1.0.md  # stale pin wording as needed
crates/parity-harness/**                # only if pin plumbing requires
crates/deacon/src/commands/templates.rs # --omit-paths if in-scope fix
crates/deacon/src/commands/build/mod.rs # feature_set_digest
crates/core/src/build/buildkit.rs       # builder/context; inline-cache / platform env
crates/core/src/docker.rs               # run_removal (#785)
crates/deacon/tests/smoke_down.rs
crates/deacon/tests/smoke_compose_override_command.rs
```

## Phase 0 — Research

See [research.md](./research.md). Explore agents map pin enforcement, removal retries, BuildKit builder selection, and flake test fixtures.

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| Explicit pin decision artifact | #791 must not silently float | Auto-bump to latest |
| Case-by-case rebaseline | Prevent fabricated expectations | Bulk allowlist |
| Bounded mining report | #480 without harness growth | Import all upstream e2e |
| Flake dossiers | #723/#785 without masking | Global retry / skip |
| Packaged-binary matrix | #799 is release-artifact risk | Assume main CI covers packages |

## Implementation Strategy

1. **Pins (task 06 / G02)**: Inspect `0.89.0…0.92.0` changelog; decide bump vs hold; update `oracle.json` if bumping; fix `SPEC_STATUS.md` header claiming `0.87.0`; run parity lanes; adjudicate divergences into SPEC_STATUS/ALLOWLIST.  
2. **Mining (task 07)**: Harvest from oracle-matching tag; triage consumer execution/state cases; land data-only batch + omission list contract.  
3. **Gaps (task 06/07 adjacent)**: Source-check `--omit-paths`, inline-cache, platform env, `feature_set_digest`, timeout notes → implement scope-critical or defer with ledger.  
4. **Packaged matrix (task 08)**: Download `v0.5.0` asset; run context/builder/remote/buildx-less cells; record NOT-RUN where env missing; do not reimplement #606.  
5. **Flakes (task 09)**: Stress #723/#785; fix product or fixture with preceding scenario; never weaken assertions globally.  
6. **Lifecycle safety (task 11)**: Concurrent up/down/rebuild, signals, cancellation, Compose profiles/identity, lockfile/worktree, foreign-resource preservation — extend tests as needed.  
7. **Ledger + quality**: Update rows 06–09, 11 and G02/G03/G04 notes; `cargo fmt` / clippy / `make test-nextest-fast` + targeted docker/parity.

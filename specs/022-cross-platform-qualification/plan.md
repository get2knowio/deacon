# Implementation Plan: Cross-Platform and Downstream Qualification

**Branch**: `cursor/022-cross-platform-qualification-7de1` | **Date**: 2026-12-13 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/022-cross-platform-qualification/spec.md`

## Summary

Close readiness tasks **10, 25–26, 33** (gate **G05**): publish a dated qualification matrix (distribution targets ≠ runtime cells), run/record primary config shapes on available runtimes with packaged-binary digests where possible, publish support tiers that match evidence, assess Windows Podman/#773/#774 without over-claiming, and record Remo downstream results or blockers against pin `0.5.0`. **No tag/publish/Remo announcement without owner approval.**

## Technical Context

**Language/Version**: Markdown evidence docs; Bash qualification helpers; existing Rust CLI (fixes only if qualification finds product defects)  
**Primary Dependencies**: packaged release assets (`v0.5.0`+), Docker/Podman on host, CI workflows (`ci.yml`, `windows-podman-smoke.yml`), Remo `specs/026-deacon-default-runtime` + `ansible/roles/deacon` pin, `docs/readiness/LEDGER.md`  
**Storage**: `docs/readiness/` matrix + support tiers; LEDGER in-place updates; optional `scripts/qualify/` helpers and fixtures  
**Testing**: Representative `up`/`build`/`exec`/`down` scenarios (image, Dockerfile+Features, Compose+Features); hermetic doc/structure checks where useful; `make test-nextest-fast` for repo gate; native macOS/Windows/OrbStack/SELinux/Remo e2e → NOT-RUN when unavailable  
**Target Platform**: Primary evidence on Linux x86_64 Docker + rootless Podman in this environment; cite CI for other OS; secondary cells labeled  
**Project Type**: Release qualification / evidence engineering (not a new CLI subcommand)  
**Constraints**: Cross-compile ≠ native pass; cargo-only ≠ packaged qualification; no silent support claims; wild bugs → parity cases before fixes; no tag/publish; stdout/unsafe/constitution invariants unchanged  
**Scale/Scope**: Docs + scripts + ledger + README tier honesty; Remo inspection in-repo via GitHub API; product code only for verified gaps

## Constitution Check

- Fail fast / no silent fallbacks: unsupported Podman BuildKit shapes remain refused; matrix must not invent pass.  
- Spec-parity / evidence: new failures become cases before fixes; SPEC_STATUS only when behavior changes.  
- Consumer-only: qualification of consumer CLI + downstream Remo consumer.  
- Keep build green: fmt/clippy/nextest on any Rust touch; scripts clean up resources.  
- No tag/publish / no Remo announcement without approval.

## Project Structure

### Documentation (this feature)

```text
specs/022-cross-platform-qualification/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── qualification-matrix.md
│   ├── support-tiers.md
│   └── remo-downstream.md
├── checklists/
└── tasks.md
```

### Source (likely touched)

```text
docs/readiness/PLATFORM_MATRIX.md     # dated cells
docs/readiness/SUPPORT_TIERS.md       # published tiers matching evidence
docs/readiness/LEDGER.md              # tasks 10, 25, 26, 33; G05
docs/readiness/REMO_DOWNSTREAM.md     # pin + surfaces + blocker/result
README.md                             # align support claims with tiers
scripts/qualify/                      # optional scenario runner + metadata dump
examples/ or fixtures/                # minimal shapes if not reusing examples/*
# Product only if a verified gap blocks primary claims:
# crates/core/... (prefer scenario + fix)
```

## Phase 0 — Research

See [research.md](./research.md).

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| Separate distribution vs runtime axes | Prompt + task 25; eight archives ≠ support | One flat "platforms" table |
| Digest-keyed cells | Gate G05 / task 10 honesty | "CI green" as qualification |
| NOT-RUN vocabulary | Missing hardware must not become pass | Skip rows / omit secondary |
| Remo record without Remo PR | Task 33; no launch coupling | Embed full Remo e2e in Deacon CI |
| Support tiers doc + README sync | Prevent docs inventing support | Matrix-only (users won't find it) |

## Implementation Strategy

1. **Matrix skeleton (task 10)**: Author `PLATFORM_MATRIX.md` with distribution rows + runtime×config grid; seed CI citations and NOT-RUN causes.  
2. **Primary qualification (task 26)**: On available Linux Docker/Podman, run image / Dockerfile+Features / Compose+Features with packaged binary when downloadable; record digests/versions; verify Podman BuildKit refuse + GPU limitation.  
3. **Support tiers (task 25)**: `SUPPORT_TIERS.md` + README alignment; Windows Podman = preview. #773 and #774 are both closed; that closure is not full support.  
4. **Extended surfaces**: Record custom context/builder/remote/registry/lifecycle as pass or NOT-RUN.  
5. **Remo (task 33)**: Document pin `0.5.0` musl, flags from role, surfaces; run Remo tests only if feasible else NOT-RUN blocker.  
6. **LEDGER + quality**: Update rows; `make test-nextest-fast`; no tag/publish.

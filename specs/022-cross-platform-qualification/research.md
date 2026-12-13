# Research: Cross-Platform and Downstream Qualification

**Date**: 2026-12-13 | **Base**: `main` @ `7f411c8` (spec 021 merged)

## Decisions

### R1 — Matrix location and schema

**Decision**: `docs/readiness/PLATFORM_MATRIX.md` is the human-readable authority for cells; LEDGER tasks 10/25/26/33/G05 summarize status and point at the matrix. Schema follows [contracts/qualification-matrix.md](./contracts/qualification-matrix.md).

**Rationale**: LEDGER is already the shared 38-task authority; a dedicated matrix avoids overcrowding LEDGER while remaining discoverable under readiness/.

**Alternatives rejected**: Only LEDGER tables (unreadable at cell density); new top-level `docs/compatibility.md` without readiness link (splits authorities).

### R2 — Primary vs secondary tiers

**Decision**: Primary = Linux x86_64 Docker Engine; Linux x86_64 rootless Podman; macOS ARM64 Docker Desktop and/or OrbStack; Windows x86_64 native Docker + distinct WSL2 cell. Secondary/limited/preview/unverified = Linux ARM64, macOS Intel, Windows ARM64, macOS Podman, Windows Podman.

**Rationale**: Matches vision Scope and Support decisions and auto-accepted clarifications.

### R3 — Packaged binary preference

**Decision**: Prefer `v0.5.0` (or later complete/draft) asset digests for qualifying passes. Cargo builds may be recorded as non-qualifying evidence. This environment: download linux gnu/musl x86_64 assets when network allows.

**Rationale**: Spec FR-004 / prompt ("use release binaries not just cargo builds").

### R4 — Remo pin and scope

**Decision**: Remo `ansible/roles/deacon/defaults/main.yml` pins `deacon_version: "0.5.0"` (musl). Spec `026-deacon-default-runtime` is the existing Remo authority — Deacon records a downstream note, does not duplicate that spec. Full Remo provision e2e is NOT-RUN without a Remo host; document flags verified against the pin and any Deacon-side blockers (e.g. #799 OrbStack context for tools that reset context).

**Rationale**: Task 33 + "no Remo announcement coupling."

### R5 — Windows Podman / #773 / #774

**Decision**: Cite `windows-podman-smoke.yml` as non-required preview evidence. #773 and #774 are both **closed** (`COMPLETED`, 2026-11-01, PRs #781 and #786). #781 is an ancestor of `v0.5.0` (Job Object via `process-wrap`). That closure does not make Windows Podman supported: the lane stays non-required, cargo-built, and image-only.

**Rationale**: `gh issue view` on 2026-12-13. An earlier draft of this decision said #773 was still open; that note was stale. Full support stays off the table until a required lane and the remaining gaps on #30 say otherwise.

### R6 — Product code changes

**Decision**: Default to documentation/scripts/ledger. Change Rust only for verified qualification blockers that violate already-claimed primary support; every wild bug becomes a parity/scenario case first.

**Rationale**: Constitution + batch scope (qualification, not feature train).

## Measured anchors (2026-12-13)

| Anchor | Finding |
|--------|---------|
| CI `test` matrix | ubuntu + macos-15 + windows-latest (cargo/nextest; not packaged binary) |
| CI `test-podman` | required rootless Podman on ubuntu |
| `windows-podman-smoke.yml` | nightly/non-required; pin podman-cli 6.1.4 |
| README Podman | Draft text said "Supported" and "Windows + Podman is not yet verified in CI". This batch removes the support claim, calls Windows Podman preview, and points at `SUPPORT_TIERS.md`. |
| Remo pin | `0.5.0` musl; flags `up --workspace-folder --trust-workspace-persist --remove-existing-container --build-no-cache`, `exec --workspace-folder` |
| #799 | OrbStack/non-default context: fixed on main, unreleased vs 0.4.0; verify on 0.5.0/main during qualification |
| Spec 021 | Release integrity landed; packaged assets path exists for digests |

## Open questions resolved by clarifications

All NEEDS CLARIFICATION from specify resolved in spec Clarifications session 2026-12-13 (matrix path, tiers, packaged binary, Remo depth, config shapes).

## Analyze remediations (2026-12-13)

- Agent implement VM has **no Docker/Podman** on PATH: primary scenario tasks MUST record `NOT-RUN` with that cause and cite required CI lanes (`test`, `test-podman`) / release digests rather than inventing local passes.
- FR/SC coverage mapped in `checklists/requirements.md`; no missing FR without a task.
- README still mentions Windows Podman "not yet verified in CI" while `windows-podman-smoke.yml` exists — T018 must reconcile to Preview, not full support.

## Implement measurements (2026-12-13, T002 drift)

Checked against `main` `7f411c8` and tag `v0.5.0` while writing the matrix. Research anchors above that still hold are not repeated.

| Item | Measured | Drift from the research note |
|------|----------|------------------------------|
| #773 | **Closed** `COMPLETED` 2026-11-01 by PR #781 (`ab5f627`), ancestor of `v0.5.0` | The note said #773 was open. The Job Object fix shipped. Windows Podman stays preview because the lane is non-required and cargo-built, not because #773 is open. |
| #774 | Closed by PR #786, as the note said | No drift. |
| CI `test` / `test-podman` | [run 49126687594](https://github.com/get2knowio/deacon/actions/runs/49126687594) on `7f411c8` completed `success`, including Test (MVP integration), Test (Podman), and dev-fast on ubuntu, macos-15, and windows. Previous success [run 49113762584](https://github.com/get2knowio/deacon/actions/runs/49113762584) at `707af2f`. | README's "macOS uses Colima" is false: `ci.yml` has no Colima step. dev-fast does not start Docker. Cargo success is non-qualifying. |
| Windows Podman smoke | Latest success [run 49030745567](https://github.com/get2knowio/deacon/actions/runs/49030745567) at `2063642`, not current `main` | Still non-required, cargo debug, image only. |
| `v0.5.0` gnu / musl x64 | Archive digests match `SHA256SUMS` and the GitHub asset digest. Inner binary digests recorded in `PLATFORM_MATRIX.md`. | No drift. Other six archives cited from `SHA256SUMS` without a local re-download. |
| Remo pin | Still `0.5.0` musl at `55f8233`. x86_64 archive hash matches the download. | Templates no longer pass `--trust-workspace-persist` (spec 035). The role comment still lists it. |

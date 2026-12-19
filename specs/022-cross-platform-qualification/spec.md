# Feature Specification: Cross-Platform and Downstream Qualification

**Feature Branch**: `cursor/022-cross-platform-qualification-7de1`

**Created**: 2026-12-13

**Status**: Draft

**Input**: User description: "Build dated release qualification matrix keyed by exact binary digest, host OS/version/architecture, Docker Engine/Desktop/OrbStack/Podman/Buildah version, context/socket, configuration shape and supported status. Cover eight distributed targets separately from runtime-supported combinations; test native Linux GNU/musl x64/ARM64, macOS Apple Silicon/Intel and Windows x64/ARM64 where hardware is available; distinguish WSL2 Linux binary from Windows-native execution. Prioritize Linux Docker + rootless Podman (SELinux and socket), macOS ARM64 Docker/OrbStack and Windows-native Docker/WSL2; qualify other variants or label limited/preview/unverified. Existing Windows Podman nightly passes smoke but is non-required; expand evidence and assess historical #773/#774 without claiming full support. Exercise image reference, Dockerfile+Features, Compose+Features, config/metadata/env/UID/workspace mounts, private registry, custom builder, remote daemon, build export/push restrictions and lifecycle/cleanup; unsupported Podman BuildKit flags fail early, GPU limitation and TCP-only Unix forwarding explicit. Use release binaries not just cargo builds; real hardware or representative VM/runtime, cross-compile alone not native qualification. Use existing Remo spec, inspect current get2knowio/remo integration and pinned Deacon version, verify provisioning/attach/resume/rebuild/agent exec/nested runtime/cleanup, safe trust handling; coordinate changes through separate PR if needed and owner authorizes. No dependency on Remo announcement or new microVM capabilities."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 05; readiness tasks 10, 25–26, 33; gate G05). Repo: get2knowio/deacon (coordinate get2knowio/remo as needed). Dependencies: batches 01–04 for final native/runtime evidence; matrix design may start after 01. Anchors: [#30](https://github.com/get2knowio/deacon/issues/30), [#799](https://github.com/get2knowio/deacon/issues/799), [#723](https://github.com/get2knowio/deacon/issues/723), [#793](https://github.com/get2knowio/deacon/issues/793), [#773](https://github.com/get2knowio/deacon/issues/773), [#774](https://github.com/get2knowio/deacon/issues/774); Remo default-runtime Notion page; `docs/readiness/LEDGER.md`; CI `test` / `test-podman` / `windows-podman-smoke`; eight release targets in `release.yml`.

## Clarifications

### Session 2026-12-13 (auto-accept)

- Q: Where does the qualification matrix live, and how is it dated? → A: **Checked-in under `docs/readiness/`** as a first-class matrix document (plus LEDGER row updates). Each cell records date (America/Nassau or ISO date), commit/tag, **exact binary digest** (or `cargo`/`NOT-RUN` with cause), host OS/arch, runtime product+version, context/socket notes, config shape, and result `pass`/`fail`/`skip`/`NOT-RUN`. Cross-compile without native/runtime execution never upgrades a cell to `pass`.
- Q: What are the primary vs secondary support tiers for launch claims? → A: **Primary (must have native/runtime evidence or explicit blocker):** Linux x86_64 Docker Engine; Linux x86_64 rootless Podman (API socket for Compose; SELinux where applicable); macOS ARM64 Docker Desktop and/or OrbStack; Windows x86_64 native Docker Desktop and WSL2 (Linux binary under WSL2 treated as a distinct cell from Windows-native). **Secondary / limited / preview / unverified:** Linux ARM64; macOS Intel; Windows ARM64; macOS Podman; Windows Podman (nightly smoke exists, non-required — expand evidence, assess #773/#774, do **not** claim full support). Eight **distribution** targets remain separate from **runtime-qualified** combinations.
- Q: Must every matrix cell use a packaged release binary? → A: **Primary cells SHOULD use a packaged release (or draft-release) binary with recorded digest** when assets exist (`v0.5.0` or a later complete/draft candidate). Where no suitable packaged binary is available for that OS/arch, record `NOT-RUN` or run cargo-built binary only as **non-qualifying evidence** clearly labeled — cargo alone does not close task 10 / G05 for that cell.
- Q: How deep is Remo integration in this batch without Remo launch coupling? → A: **Inspect get2knowio/remo** (existing specs/docs/pinned Deacon version) and record provisioning/attach/resume/rebuild/agent-exec/nested-runtime/cleanup/trust results or a named blocker. Coordinate product changes only via a **separate PR** if needed and owner-authorized. Do **not** invent a duplicate Remo qualification spec inside Deacon, depend on Remo announcement, or require new microVM/Docker Sandbox lifecycle ownership (#793 stays docs/detection-only unless already deferred).
- Q: Which configuration shapes are mandatory for primary runtimes? → A: At minimum exercise and record: **image reference**; **Dockerfile + Features**; **Compose + Features**; plus representative checks for workspace mounts, remoteEnv/containerEnv/UID, metadata/`read-configuration`, private-registry auth failure modes where credentials allow (else NOT-RUN), custom Buildx builder / non-default context (#799), remote daemon if available (else NOT-RUN), build export/push restrictions, lifecycle/cleanup. Unsupported Podman BuildKit flags MUST fail early (already product behavior — verify and cite); Podman GPU and Unix TCP-only forwarding MUST remain explicitly labeled limitations.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Dated qualification matrix with honest cells (Priority: P1)

A release owner opens the readiness matrix and sees every advertised host × architecture × runtime × configuration combination with a dated result, binary digest (or explicit cargo/NOT-RUN label), environment versions, and support tier. Untested and unsupported cells are labeled — never implied by the existence of a cross-compiled archive.

**Why this priority**: Vision task 10 / gate G05. False support claims are launch blockers.

**Independent Test**: Matrix document + LEDGER rows for task 10 / G05 list every primary cell and every distribution target; empty or cargo-only cells are not marked `pass`.

**Acceptance Scenarios**:

1. **Given** the eight release distribution targets, **When** the matrix is read, **Then** each target appears as a distribution row separate from runtime-qualified combinations.
2. **Given** a primary Linux Docker cell, **When** evidence exists, **Then** it cites binary digest (or NOT-RUN cause), host OS/arch, Docker version, and at least one config shape result.
3. **Given** only a cross-compiled Windows ARM64 archive with no native run, **When** the matrix is read, **Then** that runtime cell is `NOT-RUN` or `unverified`, not `pass`.
4. **Given** WSL2, **When** recorded, **Then** Linux-binary-under-WSL2 is a distinct cell from Windows-native Docker execution.
5. **Given** missing hardware (e.g. macOS Intel runner unavailable), **When** the batch ends, **Then** the cell is `NOT-RUN` with cause — not skipped silently and not marked pass.

---

### User Story 2 - Primary runtime scenarios pass on packaged binaries (Priority: P1)

On primary platforms, a maintainer (or CI) runs representative Dev Container scenarios with a packaged deacon binary: image-only, Dockerfile+Features, Compose+Features, including mounts/env/lifecycle cleanup. Failures are filed as scenarios or ledger fails; successes update the matrix with digests and versions.

**Why this priority**: Tasks 10 and 26. Cargo-only green CI does not qualify advertised packaged support.

**Independent Test**: Documented commands (script or checklist) produce pass/fail/NOT-RUN artifacts for primary cells; LEDGER task 26 updated.

**Acceptance Scenarios**:

1. **Given** Linux x86_64 + Docker Engine + packaged binary, **When** image / Dockerfile+Features / Compose+Features scenarios run, **Then** each has pass/fail recorded with digest and Docker version.
2. **Given** Linux x86_64 + rootless Podman (API socket up), **When** the same shapes run, **Then** results are recorded; Compose failure without socket is documented as prerequisite, not product pass.
3. **Given** Podman + BuildKit-only flags (`--output type=oci`, multi-platform `--platform`, typed `--cache-to`), **When** `deacon build` runs, **Then** it fails early with a named limitation (verify existing behavior; no silent success).
4. **Given** `--gpu detect` under Podman, **When** probed, **Then** GPU is reported unavailable / limited — no new full-support claim.
5. **Given** macOS ARM64 Docker or OrbStack available, **When** primary scenarios run against packaged binary, **Then** results update the matrix; if unavailable here, `NOT-RUN` with cause.
6. **Given** Windows-native Docker and/or WSL2 available, **When** smoke/scenarios run, **Then** results distinguish native vs WSL2 cells.

---

### User Story 3 - Published support tiers match evidence (Priority: P1)

A prospective user reads README (or a dedicated compatibility doc linked from README) and sees support tiers — primary / limited / preview / unverified — that match the matrix. Limitations (Podman GPU, Podman BuildKit refusals, Compose socket, TCP-only Unix forwarding, Windows Podman non-required) are explicit. No claim is based solely on cross-compilation or a non-required nightly.

**Why this priority**: Task 25. Marketing/docs must not outrun evidence.

**Independent Test**: Diff README/support doc against matrix tiers; Windows Podman and GPU status are truthful; stale v0.2.0 download table or contradictory Podman claims are fixed or flagged for batch 07 if purely editorial and out of scope — prefer fixing contradictions that would invent support.

**Acceptance Scenarios**:

1. **Given** support tiers published, **When** compared to matrix primary cells, **Then** every "supported" claim has pass evidence or is downgraded.
2. **Given** Windows Podman nightly smoke, **When** docs are read, **Then** status is preview/limited/unverified — not full support — and #773/#774 assessment is summarized in the matrix or LEDGER.
3. **Given** Podman GPU and BuildKit limitations, **When** docs/matrix are read, **Then** both are explicit.
4. **Given** OrbStack / non-default Docker context (#799), **When** qualified or not, **Then** the cell states pass against current main/packaged binary or NOT-RUN / fixed-unreleased honestly.

---

### User Story 4 - Extended runtime surfaces recorded (Priority: P2)

Maintainers record results (or NOT-RUN) for private registry, custom builder, remote daemon, build export/push restrictions, and lifecycle/cleanup on at least one primary runtime. Secondary platforms are labeled when untested.

**Why this priority**: Task 26 breadth beyond the three core config shapes; missing access stays NOT-RUN.

**Independent Test**: Matrix columns or subsection for these surfaces; each primary runtime has entries.

**Acceptance Scenarios**:

1. **Given** a custom Buildx builder or non-default context, **When** tested on a primary host, **Then** pass/fail/NOT-RUN is recorded with versions.
2. **Given** no private registry credentials, **When** the batch ends, **Then** private-registry cells are `NOT-RUN` with cause (not pass).
3. **Given** remote daemon unavailable, **When** the batch ends, **Then** remote-daemon cell is `NOT-RUN` with cause.
4. **Given** lifecycle/cleanup scenarios, **When** run, **Then** unrelated resources/user data are not removed; failures become ledger fails or new parity cases before product "fixes" that invent behavior.

---

### User Story 5 - Remo downstream check without launch coupling (Priority: P2)

A Deacon maintainer inspects get2knowio/remo's pinned Deacon version and existing runtime-default integration expectations, runs or records provisioning/attach/resume/rebuild/agent-exec/nested-runtime/cleanup/trust results, and files blockers or a separate authorized PR — without tying Deacon 1.0 announcement to Remo's.

**Why this priority**: Task 33. Downstream must not be ignored or over-coupled.

**Independent Test**: LEDGER task 33 cites Remo ref, Deacon pin, commands/environment, and pass/fail/NOT-RUN/blocker; no duplicate Remo spec directory in deacon; no Remo announcement dependency.

**Acceptance Scenarios**:

1. **Given** access to get2knowio/remo, **When** inspection completes, **Then** pinned Deacon version and integration surfaces are recorded in the ledger/matrix notes.
2. **Given** Remo tests can run, **When** executed against the pinned/candidate Deacon, **Then** results update task 33.
3. **Given** Remo access or credentials are missing, **When** the batch ends, **Then** task 33 is `NOT-RUN` or `in-progress` with an explicit blocker — not silent pass.
4. **Given** a Deacon change is required for Remo, **When** contemplated, **Then** it is a separate PR only with owner authorization (this batch may note the need without merging Remo).
5. **Given** Docker Sandbox nesting (#793), **When** scoped, **Then** this batch does not take sandbox lifecycle ownership; doc/detection-only unless already deferred remains deferred.

---

### Edge Cases

- CI cargo builds on `windows-latest` / `macos-15` are evidence of **compile + unit/integration**, not packaged-binary qualification unless the packaged binary is what was executed.
- musl vs gnu Linux binaries are distinct distribution targets; qualify the runtime host separately from which libc binary was used.
- SELinux hosts may be unavailable in GitHub-hosted runners — record NOT-RUN rather than inventing SELinux pass.
- Windows Podman smoke green does not close full Windows+Podman support (#30, #773, #774).
- Concurrent suite flakes (#723) are recorded as reliability evidence, not "platform unsupported."
- No tag, publish, Remo announcement, or user contact without owner approval.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: The project MUST maintain a dated qualification matrix under `docs/readiness/` covering distribution targets and runtime×config cells with digest, environment, result, and support tier.
- **FR-002**: Distribution (eight release targets) MUST be tracked separately from runtime-supported combinations.
- **FR-003**: Native or representative VM/runtime execution MUST be required for any `pass` that backs a support claim; cross-compilation alone MUST NOT qualify a cell.
- **FR-004**: Primary cells SHOULD record packaged-binary digests when assets exist; cargo-only runs MUST be labeled non-qualifying for support claims.
- **FR-005**: WSL2 Linux-binary execution MUST be a distinct matrix cell from Windows-native execution.
- **FR-006**: Primary scenarios MUST include image reference, Dockerfile+Features, and Compose+Features on each primary runtime that is available; missing hardware → NOT-RUN.
- **FR-007**: Extended surfaces (private registry, custom builder, remote daemon, export/push restrictions, lifecycle/cleanup, non-default context/OrbStack) MUST appear in the matrix with pass/fail/skip/NOT-RUN.
- **FR-008**: Podman unsupported BuildKit flags MUST fail early (verify); Podman GPU and Unix TCP-only forwarding MUST be explicitly labeled limitations in matrix/docs.
- **FR-009**: Windows Podman MUST be assessed (nightly smoke + #773/#774) without claiming full support.
- **FR-010**: Published support tiers (README and/or linked compatibility doc) MUST match matrix evidence; contradictions that invent support MUST be fixed in this batch.
- **FR-011**: Readiness LEDGER rows for tasks 10, 25, 26, 33 and gate G05 MUST be updated with refs, commands, environments, and honest outcomes.
- **FR-012**: Remo integration MUST be inspected and results or blockers recorded without duplicating a Remo spec, without Remo announcement coupling, and without new microVM ownership.
- **FR-013**: Product/code fixes discovered during qualification MUST follow repo rules (wild bug → scenario before fix; no silent fallbacks; stdout contract preserved); out-of-scope Remo changes need a separate authorized PR.
- **FR-014**: This batch MUST NOT create tags, publish releases, contact external users, or announce Remo/Deacon launch without explicit owner approval.
- **FR-015**: Qualification helper scripts (if added) MUST be deterministic, clean up resources they create, and record environment metadata suitable for ledger paste.

### Key Entities

- **Qualification Cell**: One dated row/cell keyed by binary digest (or cargo/NOT-RUN), host OS/version/arch, runtime product/version, context/socket, config shape, result, and support tier.
- **Support Tier**: `primary` | `limited` | `preview` | `unverified` (and explicit `unsupported` where product refuses a shape).
- **Distribution Target**: One of the eight release triples (OS × arch × libc/ABI) producing a packaged archive.
- **Config Shape**: image | dockerfile+features | compose+features | extended surfaces (registry, builder, remote, export, lifecycle).
- **Downstream Remo Record**: Pinned Deacon version, surfaces tested, outcome or blocker, link to Remo evidence — not a second product launch plan.
- **Evidence Artifact**: Command, environment, sanitized log pointer, commit/tag, pass/fail/skip/NOT-RUN.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: 100% of primary matrix cells have either a dated pass/fail with environment+digest or an explicit NOT-RUN cause — zero silent empties.
- **SC-002**: Every "supported" claim in published tiers maps to at least one qualifying pass cell (packaged binary preferred) or is removed/downgraded before merge.
- **SC-003**: Windows Podman and Podman GPU are not described as fully supported anywhere this batch updates.
- **SC-004**: Task 26 core shapes (image, Dockerfile+Features, Compose+Features) have recorded outcomes on every available primary runtime in this environment.
- **SC-005**: Task 33 has a Remo inspection result or named blocker in the LEDGER — never an unmarked blank.
- **SC-006**: LEDGER tasks 10, 25, 26, 33 and G05 cite commit/PR, command, environment, and outcome vocabulary consistently with batch 01 schema.
- **SC-007**: No unauthorized tag, publish, or external announcement occurred during this batch.

## Assumptions

- Batches 01–04 have landed enough integrity/trust/parity/release-hardening that qualification evidence is meaningful; residual NOT-RUNs from those batches do not block starting the matrix.
- This agent environment may lack macOS, Windows, OrbStack, SELinux, private registry, and Remo credentials — absent surfaces are NOT-RUN, and scripts/docs still land so humans/CI can fill cells.
- Existing required CI (`test`, `test-podman`) and non-required `windows-podman-smoke` remain evidence sources to cite, not automatic full-support claims.
- get2knowio/remo is the downstream consumer to inspect; if the repo is inaccessible, record blocker rather than inventing integration results.
- Docker Sandbox nesting (#793) stays out of product ownership for this batch.
- Editorial README fixes that only correct version URL staleness may be included when they prevent false support/install claims; broad docs sweep remains batch 07.
- Owner approval remains required before any tag, public release promotion, Remo announcement, or user contact.

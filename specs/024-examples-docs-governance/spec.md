# Feature Specification: Examples, Documentation and Repository Governance

**Feature Branch**: `cursor/024-examples-docs-governance-9556`

**Created**: 2026-12-13

**Status**: Draft

**Input**: User description: "Inventory every current examples/<area>/<name> directory; Oct roadmap counted 24/115 without exec.sh, broad canary sweep July is stale for final release. Complete or remove unfinished examples only after documenting rationale, ensure README and exec.sh match, pinned fixtures, safe cleanup (including stopped containers if shutdownAction stopContainer), no tracked workspace artifacts beyond expected lockfile. Run representative plus all advertised canaries with candidate binary and update CANARY_STATUS.md date/commit/results, distinguish fixture defect, product bug and not run. Reconcile README, CLAUDE.md, Pages, ROADMAP_TO_1.0.md, parity docs, security support policy and Notion: stable release exists, versioned asset URLs not /latest with hardcoded v0.2.0, MSRV 1.95/edition 2024, actual oracle pin, supported Podman/Windows smoke status, release notes and residual gaps. Use authoritative metadata to prevent drift. Produce migration from reference CLI (reuse config, flags, identity, lockfile, trust, CI, intentional differences, fallback), supported-platform matrix and generated Clap command reference where practical, profile/env/merge precedence, CLI extension limitations. Run Hangar governance checks: branch/tag protection, review, required checks, least permissions, SHA-pinned actions, dependency scanning, contribution, disclosure, support. Audit tracked .devcontainer-state, .maverick checkpoints/runs, coverage/test artifacts/history for secrets or unnecessary content, distinguish actual finding from suspicion; privately notify owner and rotate confirmed exposures via authorized process; no destructive history rewrite without approval. Preserve historical Notion assessment with pointer to new plan."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 07; readiness tasks 27–31; gate G11 docs portion). Repo: get2knowio/deacon. Dependencies: batch 01 to draft; final verification after 02–06. Anchors: [#74](https://github.com/get2knowio/deacon/issues/74); [`docs/ROADMAP_TO_1.0.md`](../../docs/ROADMAP_TO_1.0.md); [`examples/CANARY_STATUS.md`](../../examples/CANARY_STATUS.md); [`docs/readiness/LEDGER.md`](../../docs/readiness/LEDGER.md); [`docs/readiness/SUPPORT_TIERS.md`](../../docs/readiness/SUPPORT_TIERS.md); [`docs/readiness/PLATFORM_MATRIX.md`](../../docs/readiness/PLATFORM_MATRIX.md).

## Clarifications

### Session 2026-12-13 (auto-accept)

- Q: Must every one of the 24 `exec.sh`-less example directories gain a canary in this batch? → A: **No.** Inventory all 115 `examples/<area>/<name>` directories. For each missing `exec.sh`: either (1) add a self-cleaning `exec.sh` aligned with its README and advertise it, or (2) demote/remove from marketing (README index / area aggregators / CANARY ledger) with a one-line rationale in the inventory table. Prefer completing high-value consumer paths; document removals rather than leaving half-advertised fixtures. Do not invent product features solely to make a canary green.
- Q: What binary must canaries run against for launch evidence? → A: The **candidate tree binary** built from this branch (`cargo build --release` / path recorded in CANARY_STATUS and LEDGER). Packaged GitHub Release assets may be NOT-RUN if the environment lacks them; say so. Do not claim "release binary verified" without that exact artifact.
- Q: How are canary outcomes classified? → A: Exactly four dispositions in CANARY_STATUS: **pass** (✅), **fixture defect** (⚠️ fixture — example wrong, not deacon), **product bug** (✗ — file or link issue; wild bugs become parity cases before fix when in scope), **not run** (❓ / 🚫 deferred with reason). Never coerce skip into pass.
- Q: How are version/support facts sourced so docs stop drifting? → A: Derive from **authoritative metadata only**: `crates/deacon/Cargo.toml` version, `Cargo.toml` workspace `rust-version`/`edition`, `parity/oracle.json`, `docs/readiness/SUPPORT_TIERS.md` + `PLATFORM_MATRIX.md`, and the latest non-prerelease GitHub Release tag. Prefer versioned asset URLs for the current stable tag over `/latest` + hardcoded old version. Scripts or CI checks that fail on mismatch are preferred over prose-only sync.
- Q: What may the governance / secret audit do without owner approval? → A: Record findings (file paths, classification: confirmed secret / suspicious / unnecessary tracked content / clean). **Privately notify the owner** of confirmed exposures. **Do not** force-push, `git filter-repo`, rewrite history, rotate credentials, change branch-protection settings the token cannot read/write, tag, publish, or contact external users. Hangar checks that return 403 are recorded as NOT-RUN with the access limitation — not invented as pass.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Advertised examples are runnable canaries (Priority: P1)

A new contributor or release engineer opens `examples/`, follows only advertised paths, and every marketed example has a matching README + self-cleaning `exec.sh` with pinned fixtures. Incomplete examples are not marketed. Running representative and all advertised canaries against the candidate binary updates `CANARY_STATUS.md` with date, commit, and disposition (pass / fixture / product bug / not run). Cleanup includes containers stopped via `shutdownAction: stopContainer`, and no unexpected workspace artifacts remain tracked beyond an expected lockfile.

**Why this priority**: Vision task 27 / #74; false green marketing blocks G11 honesty.

**Independent Test**: Inventory table accounts for all 115 examples; every advertised row has `exec.sh`; spot-check cleanup leaves no orphan containers/networks with the case prefix; CANARY_STATUS rows updated for the run.

**Acceptance Scenarios**:

1. **Given** the example tree, **When** inventory completes, **Then** every `examples/<area>/<name>` is listed with `exec.sh` present/absent and advertise/complete/remove disposition.
2. **Given** an advertised example, **When** its `exec.sh` runs against the candidate binary, **Then** resources it created are cleaned (including stopped containers when applicable) and README scenarios match the script.
3. **Given** a canary failure, **When** the ledger is updated, **Then** the row uses the correct disposition (fixture vs product bug vs not run) and does not mark pass.
4. **Given** incomplete examples chosen for removal from marketing, **When** docs/indexes are updated, **Then** they are no longer presented as runnable without a canary.

---

### User Story 2 - Public docs match authoritative pins (Priority: P1)

An unfamiliar developer installs Deacon from README/Pages, sees MSRV 1.95 / edition 2024, current stable release asset URLs (not hardcoded `v0.2.0` behind `/latest`), the actual oracle pin (`parity/oracle.json`), and support wording that matches `SUPPORT_TIERS.md` / `PLATFORM_MATRIX.md` (including Podman and Windows smoke honesty). ROADMAP, CLAUDE.md, parity docs, SECURITY support policy, and Notion pointers no longer contradict the tree. Historical readiness Notion content remains, with a pointer that the new plan is authoritative.

**Why this priority**: Task 28; stale install URLs and badges actively harm adopters.

**Independent Test**: Grep/assert scripts fail if README asset version ≠ latest stable tag or MSRV badge ≠ `rust-version`; SUPPORT wording does not claim Primary support without matrix evidence; oracle version in docs matches `parity/oracle.json` where it claims "current pin".

**Acceptance Scenarios**:

1. **Given** README install tables, **When** compared to the latest non-prerelease release tag, **Then** download URLs use that version (or an equivalent derived mechanism) and do not hardcode `v0.2.0`.
2. **Given** README badges and toolchain docs, **When** compared to workspace Cargo metadata, **Then** MSRV shows 1.95 and edition 2024 where stated.
3. **Given** support claims for Podman/Windows, **When** compared to SUPPORT_TIERS / PLATFORM_MATRIX, **Then** wording matches Allowed-now tiers (Preview / Unverified / Unsupported) without inventing Primary support.
4. **Given** the historical Notion readiness assessment, **When** docs or Notion are updated, **Then** it remains available with an explicit pointer that the BWA plan + LEDGER are authoritative.

---

### User Story 3 - Migration and command reference for switchers (Priority: P1)

A developer migrating from `@devcontainers/cli` finds a guide covering: reuse of existing `devcontainer.json`, flag mapping, workspace identity labels, lockfiles, workspace trust, CI/headless notes, intentional differences, and how to fall back to the reference CLI. A supported-platform matrix is linked. A Clap-generated command reference (where practical) covers flags, env-backed options, profile/env/merge precedence, and extension limitations (deacon-only commands, consumer-only scope).

**Why this priority**: Tasks 29–30; gate G11 migration honesty.

**Independent Test**: Fresh-reader checklist: follow migration doc without prior Deacon knowledge; command reference builds from the same clap definitions the binary uses; precedence section matches 016/017/023 behavior.

**Acceptance Scenarios**:

1. **Given** a reference-CLI user with an existing config, **When** they follow the migration guide, **Then** they know which commands/flags map, which Deacon extensions exist, and how trust/CI differ.
2. **Given** the command reference generation step, **When** it runs in CI or a documented make target, **Then** the published reference matches `--help` for shipped subcommands (or the doc explicitly lists generation gaps).
3. **Given** profile / `--merge-config` / env / CLI layering, **When** the precedence section is read, **Then** it matches shipped behavior and does not invent new merge rules.

---

### User Story 4 - Hangar governance evidence recorded (Priority: P2)

A maintainer reviews Hangar-style governance: branch/tag protection, required reviews/checks, least-privilege workflow permissions, SHA-pinned Actions, dependency scanning (`cargo deny` / Dependabot / CodeQL as present), CONTRIBUTING, SECURITY disclosure, and support policy. Evidence is recorded in the readiness ledger (pass / fail / NOT-RUN with access limits). No unapproved publication or history rewrite occurs.

**Why this priority**: Task 31 governance half; launch hygiene without overclaiming access the agent lacks.

**Independent Test**: Checklist document with each control, evidence command/URL, and result; 403/missing admin rights → NOT-RUN, not pass.

**Acceptance Scenarios**:

1. **Given** each Hangar control, **When** the audit runs, **Then** LEDGER or a governance evidence file records status with exact refs.
2. **Given** Actions uses that are not SHA-pinned, **When** the audit completes, **Then** they are listed with remediation recommendation (pin or justify).
3. **Given** insufficient token rights for branch protection API, **When** that check is attempted, **Then** the row is NOT-RUN with the 403 cause — not marked verified.

---

### User Story 5 - Tracked-content secret and clutter audit (Priority: P2)

A security-conscious maintainer gets an audit of tracked `.devcontainer-state/`, `.maverick/` checkpoints/runs, coverage/test artifacts, and similar paths: each item classified as confirmed secret, suspicious, unnecessary tracked content, or clean. Confirmed exposures are privately notified to the owner for rotation via authorized process. No destructive history rewrite runs without approval. Suspicion is never labeled confirmed.

**Why this priority**: Task 31 audit half; public repo hygiene.

**Independent Test**: Audit report lists every examined path class with classification; no `git filter-branch` / force-push performed; owner notify note recorded for any confirmed finding.

**Acceptance Scenarios**:

1. **Given** tracked `.devcontainer-state` and `.maverick` trees, **When** audited, **Then** each notable file/class has a disposition and rationale.
2. **Given** a confirmed secret (if any), **When** the batch completes, **Then** the owner has a private notify note and no public dump of the secret value in issues/PR bodies.
3. **Given** unnecessary tracked content without secrets, **When** cleanup is in scope, **Then** it is removed on the feature branch via normal commits (not history rewrite) or deferred with owner approval if risky.

---

### Edge Cases

- Example advertised in README but `exec.sh` missing or non-executable.
- Canary passes only with `--mount-workspace-git-root false` inside this monorepo — document as environment note, not necessarily a product bug.
- `shutdownAction: stopContainer` leaves stopped containers that naive `docker rm` sweeps miss.
- Docs cite oracle `0.87.0` / `0.89.0` while `parity/oracle.json` is `0.92.0`.
- Pages site still showing old RC install instructions.
- Governance API 403 vs truly missing protections.
- `.maverick` content that looks like secrets but is synthetic / already rotated — classify carefully.
- Agent token cannot close GitHub issues — leave close notes for the owner (Paul).

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Produce a complete inventory of all `examples/<area>/<name>` directories (measured baseline: 115 names; 24 missing `exec.sh` as of this draft) with disposition complete / advertise / demote / remove.
- **FR-002**: Every **advertised** example MUST have an executable `exec.sh` that runs all README scenarios in one non-interactive pass, uses pinned image tags, and cleans containers/images/volumes/networks it created (including stopped containers when `shutdownAction` is `stopContainer`).
- **FR-003**: Incomplete examples MUST NOT remain marketed as runnable; removal or demotion MUST record rationale in the inventory (and update area aggregators / indexes).
- **FR-004**: Run representative canaries plus all advertised canaries against the candidate binary; update `examples/CANARY_STATUS.md` with date, commit, and disposition; distinguish fixture defect, product bug, and not run.
- **FR-005**: Canary / example runs MUST NOT leave unexpected tracked workspace artifacts beyond an expected feature lockfile; document any intentional exceptions.
- **FR-006**: Reconcile public docs (README, CLAUDE.md, Pages content, ROADMAP_TO_1.0.md, parity docs, SECURITY support policy) so version, MSRV, edition, oracle pin, and support claims derive from authoritative metadata (Cargo.toml, oracle.json, SUPPORT_TIERS / PLATFORM_MATRIX, latest stable release).
- **FR-007**: Replace hardcoded `v0.2.0` download URLs and incorrect MSRV `1.82` badge with current authoritative values; prefer versioned asset URLs for the current stable tag.
- **FR-008**: Preserve the historical Notion readiness assessment; add/keep a pointer that the BWA vision + `docs/readiness/LEDGER.md` are authoritative for launch priorities.
- **FR-009**: Publish a migration guide from `@devcontainers/cli` covering config reuse, flags, identity labels, lockfiles, trust, CI/headless behavior, intentional differences, and fallback to the reference CLI.
- **FR-010**: Link or embed the supported-platform matrix (`SUPPORT_TIERS` / `PLATFORM_MATRIX`) from README or migration docs without contradicting Allowed-now tiers.
- **FR-011**: Provide a Clap-derived command reference where practical (script or make target), covering shipped commands/flags, env-backed options, profile/env/merge precedence, and Deacon extension limitations; document any generation gaps.
- **FR-012**: Execute Hangar-style governance checks (branch/tag protection, review requirements, required checks, least permissions, SHA-pinned actions, dependency scanning, CONTRIBUTING, disclosure, support) and record evidence with pass/fail/NOT-RUN.
- **FR-013**: Audit tracked `.devcontainer-state`, `.maverick` checkpoints/runs, coverage/test artifacts/history for secrets or unnecessary content; classify findings; privately notify owner of confirmed exposures; no history rewrite without approval.
- **FR-014**: Update `docs/readiness/LEDGER.md` rows for tasks 27–31 (and G11 docs-related evidence) with measured commands/environments; never mark pass for NOT-RUN work.
- **FR-015**: Do not create/close duplicate issues; leave GitHub issue close notes for the owner when the agent token lacks `issues:write` (known 403).
- **FR-016**: No tag, publish, production modification, external user contact, or unapproved history rewrite.

### Key Entities

- **ExampleInventoryRow**: Path, has README, has exec.sh, advertised?, disposition, rationale, last canary result.
- **CanaryResult**: Example id, binary ref/commit, date, disposition (pass|fixture|product-bug|not-run), notes.
- **AuthoritativePin**: Source path (Cargo.toml / oracle.json / release tag / SUPPORT_TIERS) and derived public claim.
- **GovernanceControl**: Control name, evidence method, result (pass|fail|NOT-RUN), limitation.
- **TrackedContentFinding**: Path, classification (confirmed-secret|suspicious|unnecessary|clean), action (notify|remove|defer|none).

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: Inventory covers 100% of `examples/<area>/<name>` directories; zero advertised examples lack `exec.sh`.
- **SC-002**: CANARY_STATUS reflects a candidate-binary run for advertised canaries (or explicit not-run with environment reason); no skip marked as pass.
- **SC-003**: README install/MSRV/support claims match authoritative metadata; `v0.2.0` hardcoded asset URLs and MSRV `1.82` badge are gone.
- **SC-004**: Migration guide and command-reference artifacts exist and a fresh-reader checklist records no broken internal links for the paths they cite.
- **SC-005**: Governance evidence file/LEDGER rows exist for each Hangar control with honest NOT-RUN where access is missing.
- **SC-006**: Tracked-content audit report exists; any confirmed secret has an owner-notify note; no history rewrite performed in this batch.
- **SC-007**: LEDGER tasks 27–31 updated; G11 documentation subset evidence cited without claiming full launch go/no-go.

## Assumptions

- Batches 01–06 have landed enough product behavior that examples/docs can describe shipped surfaces; remaining product bugs found by canaries are filed/linked, not silently papered over.
- `docs/readiness/SUPPORT_TIERS.md` and `PLATFORM_MATRIX.md` from batch 05 remain the support authority; this batch aligns marketing docs to them rather than inventing new tiers.
- Pages content may live in the release/pages workflow tree; updates follow existing deploy paths without publishing a new release tag.
- Issue #74 may be partially stale relative to current canaries; reconcile with evidence rather than closing without owner (agent cannot close issues).
- Historical Notion pages stay; this repo's LEDGER + BWA vision are the operational authority.

## Out of Scope

- Benchmarks, positioning articles, product site expansion beyond fixing stale install/docs links (batch 08).
- External preview / go-no-go (batch 09).
- Implementing deferred product features solely to green a canary (file/link bugs instead).
- Force-push / history rewrite / credential rotation / branch-protection API changes without owner.
- Tag creation, GitHub Release publish, crates.io, or user outreach.
- Feature/template authoring commands (constitution).
- Claiming Primary support for platforms still Unverified/Preview in SUPPORT_TIERS.

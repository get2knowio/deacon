# Feature Specification: Release Baseline and Immediate Dependency Remediation

**Feature Branch**: `cursor/018-release-baseline-cdb2`

**Created**: 2026-12-12

**Status**: Draft

**Input**: User description: "Begin with a current CI and dependency inventory, not new features. At review time main was 18fe9e9, latest stable v0.5.0 (Nov 28). Dec 12 cargo deny failed on RUSTSEC-2026-0649, -0650, -0659 plus yanked pin-project-lite, serde, serde_core, serde_derive; other jobs skipped. Inspect current Cargo.lock and dependency paths, advisories and patched versions, including dev-only versus shipped binaries. Resolve through supported dependency upgrades/removal, retain MSRV 1.95 and edition 2024 unless a separately justified change is approved. Do not blanket-ignore advisories or yanks, reduce security checks or equate nightly parity success with green CI. Assess actual v0.5.0 tag dependency graph and applicability; if affected, prepare a minimal patch and advisory recommendation independently of 1.0. Do not publish without approval. Record baseline current tags/commits, CI outcomes, known issues, existing completed specs, scope, platform matrix hypotheses and 38-task/G01–G12 evidence ledger. Define stable consumer CLI contracts and RC qualification requirements in coordination with 03/04/06. Reconcile security support policy for currently distributed 0.x releases."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 01; tasks 01, 13–14 planning). Repo: get2knowio/deacon.

## Clarifications

### Session 2026-12-12 (auto-accept)

- Q: Given `SECURITY.md` currently marks `< 1.0` as unsupported while `v0.5.0` is the publicly distributed Latest release and is affected by post-tag advisories/yanks, what is the support-policy and patch posture for this batch? → A: **Document + recommend GO for a minimal lockfile patch release (`v0.5.1`) after owner approval; do not publish/tag in this batch.** Reconcile `SECURITY.md` so currently distributed Latest `0.x` is either explicitly supported for security fixes or the policy states that Latest receives urgent patches while older `0.x` remain unsupported. Record the go/no-go recommendation and exact remediation commits; leave tag creation and GitHub Security Advisory publication to the owner.
- Q: Does "planning" for tasks 13–14 mean only prose requirements, or also CI/process changes in this batch? → A: **Define the release-commit gate checklist and the stable consumer CLI contract surface in the readiness ledger and design artifacts; land only the dependency remediation and documentation/process hooks required for G01.** Do not implement the full staged-release pipeline, signing, or RC cut here — those belong to later batches (04/09). Adding `cargo deny` (and documenting MSRV) as a release-verify prerequisite is in scope when it is the minimal way to keep the remediation from regressing on the next tag.
- Q: Where does the 38-task / G01–G12 readiness ledger live? → A: **Create `docs/readiness/LEDGER.md` as the living evidence ledger** (task/gate → status, commit/tag, command/environment, pass/fail/skip, links, limitations). Seed it from this batch's measured baseline; later batches update rows in place. Spec-local notes may live under `specs/018-release-baseline/` but the ledger path is the shared authority.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Clear the active dependency CI failure (Priority: P1)

A maintainer opens the daily CI security job and finds it red because the lockfile pins known-vulnerable and yanked crates. They need a minimal, supported upgrade path that restores a green advisory/yank check without ignoring findings, without lowering security gates, and without changing the project's declared MSRV or edition.

**Why this priority**: This is the urgent, independent remediation (vision task 01 / gate G01). Nothing else in the announcement plan should proceed on a knowingly failing security check.

**Independent Test**: On the remediation commit, run the project's dependency advisory/yank gate and the standard format, lint, MSRV, and required test gates; all must pass with zero advisory ignores introduced for these findings.

**Acceptance Scenarios**:

1. **Given** `main` at the recorded baseline commit with failing advisory/yank findings, **When** the remediation is applied via supported dependency upgrades (not blanket ignores), **Then** the advisory/yank gate reports success for those findings.
2. **Given** the remediation commit, **When** full-workspace format and lint checks run with warnings denied, **Then** both pass.
3. **Given** the remediation commit, **When** the MSRV check runs against the declared minimum Rust version with a locked dependency graph, **Then** it succeeds without raising MSRV or changing edition.
4. **Given** the remediation commit, **When** the project's standard parallel test suite for this change class runs, **Then** it is green (or any pre-existing failures are recorded as baseline, not introduced by the remediation).
5. **Given** any advisory or yanked crate that cannot be cleared by a supported upgrade, **When** maintainers document the residual, **Then** the record names the ID, why an ignore is unacceptable or temporarily required, the blast radius, and the owner decision — and default posture remains "no blanket ignore."

---

### User Story 2 - Know whether the published Latest release is exposed (Priority: P1)

A release owner needs a factual answer: does the currently published Latest tag (`v0.5.0`) embed the same vulnerable or yanked dependency graph as `main`, and what is the minimal patch recommendation — independent of the 1.0 announcement timeline?

**Why this priority**: Distributed binaries and `--locked` installs from the tag are the user-facing risk. Assessing exposure and preparing a patch recommendation must not wait for 1.0.

**Independent Test**: Compare the tag's locked dependency graph to the remediated `main` graph; produce a written applicability assessment and a go/no-go patch recommendation that does not itself publish a release.

**Acceptance Scenarios**:

1. **Given** the `v0.5.0` tag, **When** its locked dependency graph is inspected against the same advisory database used for `main`, **Then** the assessment states whether each failing advisory/yank applies to that tag.
2. **Given** the tag is affected, **When** maintainers prepare the patch recommendation, **Then** it describes the minimal lockfile (and only if needed, manifest) delta, target patch version, verification commands, and explicitly states that tagging/publishing requires owner approval.
3. **Given** the published support policy, **When** the assessment is written, **Then** it reconciles whether Latest `0.x` receives security patches and updates the support table accordingly (or records an owner-approved exception).
4. **Given** this batch completes, **When** anyone reviews the artifacts, **Then** there is no new public tag, no GitHub Release publish, and no user-facing security advisory filing performed by the implementer without explicit approval.

---

### User Story 3 - Establish a measured readiness baseline ledger (Priority: P2)

Announcement planners need a single evidence ledger that maps every readiness task (01–38) and final gate (G01–G12) to status, exact refs, commands, environments, and outcomes — so later batches do not assume completion from stale roadmap prose or green parity nightlies alone.

**Why this priority**: Without a ledger, later workstreams cannot prove gates. It is planning infrastructure for tasks 13–14 and every subsequent batch, but it does not itself clear G01.

**Independent Test**: Open the ledger and verify every task ID and gate ID has a row with status and either measured evidence or an explicit NOT RUN / not-started reason; spot-check that CI success claims cite specific runs, not parity-only inferences.

**Acceptance Scenarios**:

1. **Given** the vision's 38 tasks and G01–G12 gates, **When** the ledger is created, **Then** every ID appears exactly once with status in {not started, in progress, in review, verified, deferred} (or equivalent controlled vocabulary).
2. **Given** a verified or in-progress row, **When** evidence is attached, **Then** it records commit/tag, command, environment, pass/fail/skip, and links; missing access or hardware is recorded as NOT RUN, never as pass.
3. **Given** completed specs `004`–`017` and current tags/CI, **When** the baseline section is filled, **Then** it lists measured facts (SHA, tag, CI conclusion, known open issues) rather than roadmap claims of "done."
4. **Given** stable consumer CLI contract and RC qualification topics (coordination with batches 03/04/06), **When** planning rows for tasks 13–14 are written, **Then** they define what must be true for an RC and for a release-commit gate without implementing the full release pipeline in this batch.
5. **Given** platform matrix hypotheses from the vision, **When** recorded in the ledger, **Then** they are labeled as hypotheses until native evidence exists.

---

### Edge Cases

- Advisory database advances again between remediation and merge — re-run the advisory gate on the final commit; do not merge on a stale local pass alone.
- A transitive crate offers only a major-version fix that would raise MSRV — stop, document options, and do not silently raise MSRV.
- Yanked crate has no non-yanked semver-compatible release — document residual and escalate; do not set `yanked = "warn"`.
- Nightly parity is green while the security job is red — ledger and CI interpretation must not treat parity success as overall CI green.
- `v0.5.0` was clean on publish date but advisories dated after the tag — still treat the distributed artifact as exposed once advisories exist.
- Dependabot cooldown delays automatic bumps — manual `cargo update -p …` for the affected packages remains valid remediation.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Maintainers MUST be able to obtain a current inventory of failing dependency advisories and yanked crates on `main`, including package name, locked version, advisory IDs, and whether each package is used by shipped binaries versus test-only crates.
- **FR-002**: The project MUST remediate each in-scope advisory and yank through supported dependency upgrades or removal, preserving declared MSRV `1.95` and edition `2024` unless a separately justified, owner-approved change is recorded.
- **FR-003**: The project MUST NOT introduce blanket advisory or yank ignores, MUST NOT weaken the advisory/yank gate configuration to pass, and MUST NOT treat nightly parity success as a substitute for required CI jobs.
- **FR-004**: Maintainers MUST assess the `v0.5.0` tag's locked dependency graph for the same findings and produce a written applicability and patch go/no-go recommendation independent of the 1.0 timeline.
- **FR-005**: This batch MUST NOT publish, tag, contact users, or file public advisories without explicit owner approval; preparation of patch materials is allowed.
- **FR-006**: The project MUST publish a readiness ledger that maps tasks 01–38 and gates G01–G12 to status and evidence fields, seeded with the measured December 2026 baseline (tags, commits, CI outcomes, completed specs, known issues, platform hypotheses).
- **FR-007**: The ledger (and linked design notes) MUST define the stable consumer CLI contract surface and RC qualification requirements at planning depth for tasks 13–14, coordinating with later batches for execution.
- **FR-008**: The security support policy MUST be reconciled so the status of currently distributed Latest `0.x` releases regarding security fixes is unambiguous.
- **FR-009**: After remediation, required local/CI quality gates applicable to the change (advisory/yank check, format, full-workspace lint with warnings denied, MSRV locked check, and the project's standard test target for the change) MUST pass on the remediation commit.
- **FR-010**: Exact pre/post dependency versions, lockfile delta summary, test commands/results, remaining blockers, and the patch recommendation MUST be recorded in the ledger or this spec's research artifacts.

### Key Entities

- **Advisory finding**: A named vulnerability or yank entry against a locked crate version, with fixed-version guidance when available.
- **Baseline snapshot**: Immutable measured record of commit SHA, tag, CI run conclusions, and known issues at assessment time.
- **Readiness ledger row**: One task or gate with status, evidence refs, environment, and limitations.
- **Patch recommendation**: Go/no-go decision package for a minimal post-`v0.5.0` security patch, including proposed version and verification steps, without performing the publish.
- **Support policy entry**: Version-line support status for security response (`main`, Latest `0.x`, older `0.x`, future `1.0.x`).

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: On the remediation commit, the dependency advisory/yank gate reports zero failures for the inventoried findings (0649, 0650, 0659, and the four yanked crates) without new ignore rules for those IDs.
- **SC-002**: Format, full-workspace lint (warnings denied), MSRV locked check, and the selected standard test suite complete successfully on that commit (or document only pre-existing unrelated failures).
- **SC-003**: A written `v0.5.0` exposure assessment and patch go/no-go recommendation exists, naming exact locked versions before/after and stating that publish requires owner approval.
- **SC-004**: The readiness ledger contains all 38 task rows and all 12 gate rows with non-empty status; at least G01 and task 01 reflect evidence from this batch's remediation.
- **SC-005**: Support policy text no longer contradicts the existence of a publicly distributed Latest `0.x` that may need urgent patches.
- **SC-006**: No tag, GitHub Release publish, or user notification is created by this batch's implementer.

## Assumptions

- Patched, non-yanked versions already exist on crates.io for the failing packages as of 2026-12-12 (`serde_json` ≥ 1.0.157; `serde`/`serde_core`/`serde_derive` 1.0.230; `pin-project-lite` 0.2.19) and are semver-compatible with current manifests.
- Remediation is a lockfile-first change; manifest edits are only required if a compatible release cannot be selected otherwise.
- `cargo deny check` remains the authoritative advisory/yank gate; configuration stays at `yanked = "deny"` with no ignore list entries for these findings.
- Owner approval is required before any `v0.5.1` (or similar) tag and before public advisory publication; this batch stops at recommendation + green `main` remediation PR.
- Batches 03/04/06 own deep contract finalization, staged release plumbing, and RC execution; this batch only defines planning-level requirements and ledger rows.
- Platform matrix entries remain hypotheses until native qualification evidence is attached by later batches.
- Completed specs `004`–`017` (each with `plan.md`) are treated as shipped design history for baseline inventory, not as proof that announcement gates are verified.

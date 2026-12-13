# Feature Specification: Release Integrity, Signing and Distribution

**Feature Branch**: `cursor/021-release-integrity-ef08`

**Created**: 2026-12-13

**Status**: Draft

**Input**: User description: "Harden existing release pipeline rather than replace it. Create draft or equivalent staging, build eight targets with exact tagged source/locked dependencies and toolchain provenance; package archives, per-archive and aggregate checksums, SPDX SBOMs and attestations, validate complete expected set and native smoke evidence before public promotion. Current workflow creates public release before assets, clobbers checksums on rerun, can skip provenance if download fails, and deploys Pages after creation; make these fail closed and ensure stable latest never points to incomplete/RC release. Reruns idempotent on identical assets; reject overwrite of published artifacts, use patch release for changes. Verify GitHub attestation subject/digest/repository/workflow identity; choose explicit trust root and practical verification path without mandatory heavyweight toolchains. Installer must fail if missing checksum tools or mismatches, strictly match asset basename and digest, verify provenance by documented policy, safe temp dir/archive paths, atomic binary replace, correct noninteractive behavior, preserve previous executable and PATH on failure. Test stable/latest, prerelease, pinned version, unsupported targets and rollback. Remove automatic Gatekeeper quarantine stripping; evaluate Developer ID notarization and Windows signing including maintainer credential/cost requirements; if unavailable document transparent unsigned verification rather than bypass security. Complete Homebrew tap (discover existing repo first) with verified release digest and tests; native PowerShell installer with verification and safe path behavior, evaluate WinGet/Scoop without promising acceptance. Ensure Pages and tap reference only complete qualified releases; no deployment or package submission without owner approval."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 04; readiness tasks 04–05, 12, 23–24; gates G07–G08). Repo: get2knowio/deacon. Dependencies: batch 01 (`018-release-baseline`); align artifact trust decisions with batch 02 (`019-workspace-trust-secrets`) and candidate testing with batch 05. Existing anchors: `.github/workflows/release.yml`, `scripts/install.sh`, `.github/workflows/pages.yml`, `docs/readiness/LEDGER.md`, org tap `get2knowio/homebrew-tap` (no Deacon formula yet).

## Clarifications

### Session 2026-12-13 (auto-accept)

- Q: What is the practical attestation trust root and end-user verification path? → A: **GitHub Artifact Attestations for this repository are the trust root** (subject digest + repository + workflow identity). Document verification with `gh attestation verify` (or the GitHub Attestations API) against `get2knowio/deacon`. Do **not** require end users to install cosign/Sigstore toolchains for the default path. Installer provenance checks follow the documented policy: when verification tools/network are available, verify; when policy requires verification and it cannot complete, fail closed — never silently skip.
- Q: How far does macOS Developer ID / Windows Authenticode go in this batch without owner credentials? → A: **Decide and document explicitly; do not purchase or store signing credentials in-repo.** Record credential/cost requirements and a go/no-go for notarization and Authenticode. If credentials are unavailable, ship an honest unsigned distribution policy (checksum + attestation verification) and **remove** automatic Gatekeeper quarantine stripping. Ad-hoc `codesign -s -` for local macOS usability may remain only if documented as non-identity signing (not notarization).
- Q: Where does Homebrew live, and may this batch publish a formula update automatically? → A: **Use the existing org tap `get2knowio/homebrew-tap`.** Add/complete a Deacon formula with URL + SHA256 from a complete qualified release, plus formula tests. Prepare the formula change in a PR (or documented patch) against the tap; **do not merge, bottle-publish, or point Pages/docs at an incomplete release without owner approval.**
- Q: How should incomplete / RC releases interact with GitHub "Latest" and Pages? → A: **Stable Latest must never point at an incomplete or RC release.** Stage as draft (or equivalent) until the full expected asset set + checksums + SBOMs + attestations validate; only then promote. Prerelease tags stay prerelease and never become Latest. Pages deploy of the install script that accompanies a release must depend on successful promotion of a complete release (or remain on the last complete install script), not on mere release-object creation.
- Q: WinGet / Scoop scope? → A: **Evaluate and document** (effort, review latency, signing expectations) without promising acceptance. Ship a native PowerShell installer with the same verification and safe-path invariants as the shell installer. Do not submit packages to WinGet/Scoop without owner approval.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Incomplete releases cannot become Latest (Priority: P1)

A release owner pushes a version tag. The pipeline builds all eight targets from the exact tagged source with locked dependencies, records toolchain provenance, attaches archives, per-archive checksums, aggregate `SHA256SUMS`, SPDX SBOMs, and attestations. Until that complete set is validated, the release stays draft (or equivalent non-Latest staging). A simulated partial release, failed matrix cell, missing SBOM/checksum/provenance, or tampered digest must not promote Latest and must not update Pages/tap pointers to that version.

**Why this priority**: Vision task 12 / gate G07. Public Latest pointing at incomplete assets is the highest-impact release defect named in the prompt.

**Independent Test**: Workflow dry-run / job-graph review plus a simulated incomplete asset set that fails the promotion gate; confirm draft stays unpublished as Latest and Pages job does not publish for that incomplete run.

**Acceptance Scenarios**:

1. **Given** a new version tag whose matrix has not finished, **When** the release object exists, **Then** it is draft (or otherwise not Latest) and consumers of GitHub Latest still resolve the previous complete stable release.
2. **Given** one target archive, checksum, SBOM, or attestation is missing, **When** the validation/promotion job runs, **Then** promotion fails closed and Latest is unchanged.
3. **Given** an RC / prerelease tag, **When** the pipeline completes successfully, **Then** the release is marked prerelease and never becomes Latest.
4. **Given** Pages deploy tied to a release, **When** promotion has not succeeded, **Then** Pages is not updated for that incomplete release.
5. **Given** a complete validated set, **When** promotion runs with owner-approved publish path (tag already pushed; no new tag created by this batch), **Then** all expected assets are present and Latest (for stable tags) points only at that complete release.

---

### User Story 2 - Published bytes are immutable; reruns are safe (Priority: P1)

A maintainer re-runs the release workflow for the same tag after a transient failure. Identical assets may be re-uploaded idempotently. Changing bytes for an already-published asset name is rejected; the correct remediation is a new patch release. Checksum aggregation must not clobber a published `SHA256SUMS` with a partial or divergent set.

**Why this priority**: Current workflow uses `--clobber` on uploads and can rewrite checksums on rerun — an integrity hazard once anything was public.

**Independent Test**: Documented workflow rules plus a test or dry-run asserting "same digest → allowed; different digest for same name → fail" for published releases; draft-stage reruns remain safe.

**Acceptance Scenarios**:

1. **Given** a draft release still staging, **When** a job retries uploading the same asset with the same digest, **Then** the run succeeds (idempotent).
2. **Given** a published (non-draft) release asset, **When** a rerun would upload different bytes under the same name, **Then** the upload is rejected and operators are directed to cut a patch release.
3. **Given** checksum aggregation, **When** the expected per-target checksum count is incomplete, **Then** aggregation fails closed rather than publishing a partial `SHA256SUMS`.
4. **Given** provenance generation, **When** artifact download for attestation fails, **Then** the job fails (no silent skip / warning-and-continue).

---

### User Story 3 - Installers fail closed and preserve the previous binary (Priority: P1)

A user installs or upgrades via the shell installer (and, on Windows, the native PowerShell installer). Missing checksum tools, missing/mismatched digests, basename mismatches, path traversal in archives, or provenance verification failure (when required by policy) abort without leaving a half-installed binary. On failure, the previously working executable and PATH guidance remain intact. Noninteractive installs do not hang on prompts; unsupported targets error clearly.

**Why this priority**: Vision task 04 / gate G08. Distribution trust is only as strong as the installer.

**Independent Test**: Positive and negative tests for stable/latest, prerelease, pinned version, unsupported target, checksum tool absence, digest mismatch, and failed overwrite — asserting old binary preserved.

**Acceptance Scenarios**:

1. **Given** neither `sha256sum` nor `shasum` (nor PowerShell equivalent) is available, **When** install runs, **Then** it exits non-zero with a clear error and does not install an unverified binary.
2. **Given** a checksum mismatch or wrong basename in `SHA256SUMS`, **When** install runs, **Then** it fails closed and does not replace the existing binary.
3. **Given** an existing working binary and a failed download/verify/extract, **When** the installer exits, **Then** the previous binary still runs and PATH was not corrupted.
4. **Given** noninteractive CI (`DEACON_FORCE` / no TTY), **When** overwrite is required, **Then** behavior follows documented env flags without hanging; without force when confirmation is required, it fails with guidance.
5. **Given** an unsupported OS/arch, **When** install runs, **Then** it errors before download with a supported-target message.
6. **Given** stable latest vs `--prerelease` vs `DEACON_VERSION` pin, **When** each path succeeds against complete assets, **Then** the installed version matches the selected channel.
7. **Given** archive members with unsafe paths, **When** extraction runs, **Then** the installer refuses path escape and does not write outside the temp extract dir.
8. **Given** a successful verify, **When** the binary is replaced, **Then** replacement is atomic (write temp + rename, or equivalent) on supported platforms.

---

### User Story 4 - Honest platform trust without quarantine bypass (Priority: P1)

A macOS or Windows user obtains Deacon through supported channels. The project does not silently strip Gatekeeper quarantine. Signing/notarization decisions are explicit: either credentials are used under owner control, or documentation states the unsigned verification path (checksums + attestations) and what Gatekeeper/SmartScreen will show. Ad-hoc codesign without identity is not presented as notarization.

**Why this priority**: Vision task 05. Quarantine stripping is a security bypass called out in the vision baseline.

**Independent Test**: Code search shows quarantine strip removed; ledger/docs record the signing decision and credential gaps as NOT RUN / deferred with owner approval rather than as pass.

**Acceptance Scenarios**:

1. **Given** the shell installer on macOS, **When** a binary is installed, **Then** it does not call `xattr -d com.apple.quarantine` (or equivalent automatic bypass).
2. **Given** Developer ID notarization credentials are unavailable, **When** maintainers read the decision record, **Then** it states unsigned policy, verification steps, and that notarization is owner-gated — not "done."
3. **Given** Windows Authenticode credentials are unavailable, **When** maintainers read the decision record, **Then** SmartScreen/unsigned expectations are documented without fake signing claims.
4. **Given** attestation artifacts from a test or draft release, **When** verification runs with the documented tool against repo identity, **Then** subject digest and workflow identity match (or the gap is recorded NOT RUN with cause).

---

### User Story 5 - Homebrew and PowerShell distribution paths (Priority: P2)

A macOS user can install from the org Homebrew tap once a complete qualified release exists; the formula pins URL and digest and has a basic test. A Windows user can install via a native PowerShell script with the same verification invariants. WinGet/Scoop are evaluated in writing without submission unless the owner approves.

**Why this priority**: Vision tasks 23–24. Completes distribution beyond curl|bash without blocking P1 integrity work.

**Independent Test**: Formula lint/test where brew is available (else NOT RUN); PowerShell installer tests on a Windows runner or documented NOT RUN; evaluation doc for WinGet/Scoop checked in.

**Acceptance Scenarios**:

1. **Given** `get2knowio/homebrew-tap`, **When** this batch completes, **Then** a Deacon formula exists (in a tap PR or ready patch) referencing a complete release digest — or the ledger records blocked-on-approval if no complete release may be referenced yet.
2. **Given** the formula, **When** `brew test` / audit runs in an available macOS environment, **Then** it passes or the result is NOT RUN with hardware reason.
3. **Given** the PowerShell installer, **When** positive verify and negative mismatch cases run, **Then** they match the shell installer's fail-closed contract.
4. **Given** WinGet/Scoop evaluation, **When** read, **Then** it states recommendation, blockers (signing, review), and that no submission occurred without approval.

---

### Edge Cases

- Workflow_dispatch rebuild of an old tag verifies and builds that tag's tree (already partly addressed) but must still obey draft/immutability rules.
- Partial matrix success must not assemble or publish aggregate checksums.
- Concurrent Pages deploys from `pages.yml` (main) and release promotion share concurrency without publishing install.sh that assumes assets not yet public.
- Re-release after a bad public asset requires a new patch version; rewriting history/assets is out of scope.
- Offline install / attestation API unreachable: follow documented policy (fail closed when verification required; never skip checksums).
- Existing v0.5.0 Latest remains until a new complete stable release is promoted — this batch does not tag/publish without approval.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Release staging MUST create draft (or equivalent non-Latest) releases before public promotion; stable Latest MUST only reference complete validated releases.
- **FR-002**: The release pipeline MUST build all eight supported targets from the tagged commit with locked dependencies and record toolchain provenance for that build.
- **FR-003**: Every release MUST produce per-target archives, per-archive checksums, aggregate `SHA256SUMS`, SPDX SBOMs, and build attestations for the expected subject set before promotion.
- **FR-004**: A validation gate MUST verify the complete expected asset set (names + digests + SBOM presence + attestation subjects) before promotion; incomplete sets fail closed.
- **FR-005**: Provenance/attestation generation MUST fail the job if subjects cannot be downloaded or attested; silent skip is forbidden.
- **FR-006**: Uploads to a published release MUST reject divergent bytes for an existing asset name; identical-digest reruns may be idempotent; operators MUST be directed to patch releases for changes.
- **FR-007**: Prerelease tags MUST be marked prerelease and MUST NOT become GitHub Latest.
- **FR-008**: Pages deployment associated with a release MUST depend on successful promotion of a complete release (or leave prior Pages content unchanged), not on create-release alone.
- **FR-009**: The shell installer MUST require a working checksum tool, MUST match asset basename exactly when selecting digests, MUST fail on mismatch/malformed checksums, and MUST NOT install on verification failure.
- **FR-010**: Installers MUST use safe temporary directories, refuse archive path escape, and replace the binary atomically where the platform allows; on failure they MUST preserve the previous executable.
- **FR-011**: Installers MUST document and implement noninteractive behavior (`DEACON_FORCE`, version pin, prerelease flag) without hanging when no TTY is present.
- **FR-012**: Installers MUST verify provenance according to the documented policy tied to the GitHub Attestations trust root for `get2knowio/deacon`.
- **FR-013**: Automatic macOS Gatekeeper quarantine stripping MUST be removed from installers and related scripts.
- **FR-014**: Maintainers MUST record an explicit signing/notarization decision covering Developer ID and Windows Authenticode, including credential/cost requirements and unsigned fallback documentation when credentials are unavailable.
- **FR-015**: Attestation verification MUST be demonstrated on test or draft artifacts (or recorded NOT RUN with environment cause); verification checks subject digest, repository, and workflow identity.
- **FR-016**: The org Homebrew tap MUST gain a Deacon formula (URL + SHA256 + test) prepared for a complete qualified release; merge/publish requires owner approval.
- **FR-017**: A native PowerShell installer MUST ship with verification and safe-path behavior parity to the shell installer.
- **FR-018**: WinGet and Scoop MUST be evaluated in a checked-in decision record without package submission unless the owner approves.
- **FR-019**: Readiness ledger rows for tasks 04, 05, 12, 23, 24 and gates G07–G08 MUST be updated with refs, commands, environments, and pass/fail/skip/NOT RUN — never invent pass for unrun native smoke.
- **FR-020**: This batch MUST NOT create tags, publish releases, merge tap publishes, or contact package registries without explicit owner approval.

### Key Entities

- **Release Candidate Bundle**: The complete set of eight target archives, checksums, SBOMs, toolchain provenance note, and attestations for one version tag.
- **Promotion Gate**: The validation that must pass before draft → published Latest (stable) or published prerelease.
- **Trust Root**: GitHub Artifact Attestations bound to repository `get2knowio/deacon` and the releasing workflow identity.
- **Install Channel**: Shell installer, PowerShell installer, Homebrew formula (and evaluated-but-unsubmitted WinGet/Scoop).
- **Signing Decision Record**: Durable doc of notarization/Authenticode status, credentials required, and honest unsigned policy.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: A simulated incomplete release (missing any one required asset class) fails promotion in 100% of test runs and leaves Latest unchanged.
- **SC-002**: Checksum tool absence and digest mismatch each produce installer non-zero exit with no binary replacement in 100% of negative tests.
- **SC-003**: Failed upgrade leaves the previous binary executable (version check still succeeds) in 100% of rollback/failure tests.
- **SC-004**: Zero installer code paths strip Gatekeeper quarantine after this batch.
- **SC-005**: Attestation verification against repository identity succeeds on available test artifacts, or every gap is explicitly NOT RUN with cause in the ledger.
- **SC-006**: Ledger rows for tasks 04–05, 12, 23–24 and G07–G08 each cite commit/PR, command, environment, and outcome; no silent pass for native-only evidence.
- **SC-007**: Homebrew formula and PowerShell installer artifacts exist in reviewable form; no unauthorized publish/submission occurred.

## Assumptions

- Owner approval remains required before any tag, public non-draft publish, tap merge that serves users, Pages cutover for a new major install contract, or WinGet/Scoop submission.
- Eight targets already defined in `release.yml` remain the expected set unless the ledger records an explicit matrix change.
- Existing `get2knowio/homebrew-tap` is the correct tap (discovered; no Deacon formula present at start of batch).
- Batch 01 dependency remediation is on `main`; this batch hardens pipeline/installers rather than replacing the release system with cargo-dist or a new product.
- Native macOS notarization hardware and paid certificates may be unavailable in CI; absence is NOT RUN / deferred with documentation, not a fabricated pass.
- Aligning "what counts as trusted artifact metadata" with batch 02 means documenting attestation/checksum as distribution trust, distinct from workspace-trust host-hook consent.
- Candidate binary testing beyond installer smoke remains coordinated with batch 05; this batch records native smoke gaps honestly.

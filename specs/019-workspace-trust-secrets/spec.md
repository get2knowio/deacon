# Feature Specification: Workspace Trust, Secrets and Security Boundaries

**Feature Branch**: `cursor/019-workspace-trust-secrets-cdb2`

**Created**: 2026-12-12

**Status**: Draft

**Input**: User description: "Review crates/core/src/trust.rs, lifecycle, configuration/substitution/extends, dotfiles, secrets/redaction, OCI/TLS and host CA handling, CLI entry paths and doctor. Enumerate host execution and machine-owner trust boundaries for Docker and Podman. Verify host hooks cannot bypass explicit trust through merge/override, extends, profiles, symlinks, path aliases, container adoption or alternative command invocations. Add inspect/revoke workflow for persisted trust, atomic concurrency-safe writes and explicit scope; avoid broad auto-trust, preserve intentional CI flags. Test registry credentials, lifecycle secrets, build secrets, environment values and synthetic canaries for absence from logs (including verbose), machine JSON, metadata, lockfiles, generated build context and diagnostic archives; distinguish intended secret use in container from accidental host disclosure. Audit safe extraction, path traversal and command argument handling. Qualify corporate proxy and private registry auth, native root store, explicit host CA bundle and automatic discovery, nonroot/unsupported distro fallback and failure handling. Workspace cannot select CA path, browser executable or machine profile; no TLS verification weakening. Review auto-forward browser policy and trust boundaries jointly with 06. Document that trusted configuration can intentionally use privileged runtime settings, mounts and third-party Features; host hook consent is not isolation or a hostile-repo sandbox."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 02; readiness tasks 02–03, 18, 20). Repo: get2knowio/deacon. Dependencies: batch 01 (`018-release-baseline`); coordinate config/lifecycle and diagnostics contracts with batches 03 and 06. Existing anchors: `SECURITY.md`, `specs/016-host-ca-injection`, `specs/017-user-profiles`, `crates/core/src/trust.rs`, `crates/core/src/redaction.rs`.

## Clarifications

### Session 2026-12-12 (auto-accept)

- Q: Is a new top-level `deacon trust` subcommand required, or may inspect/revoke ride existing surfaces? → A: **Add a focused `deacon trust` consumer subcommand family** (`list` / `revoke` at minimum; `check` optional for scripting) that reads/writes the same `{user_data_folder}/trusted_workspaces.json` store as `--trust-workspace-persist`. Do not invent a second store. Doctor may *report* trust-store presence/path/count but is not a substitute for revoke.
- Q: How far must corporate-proxy / authenticated-registry qualification go without production credentials? → A: **Hermetic + disposable fixtures only.** Ship integration tests that use disposable self-signed CAs / local registry credentials (or documented NOT RUN rows when the environment lacks Docker). Do not contact production registries, do not embed real credentials, and do not weaken TLS verification to make tests pass.
- Q: What is in-scope for "secrets do not leak" vs intentional in-container use? → A: **Host disclosure surfaces are in scope** (tracing/logs including verbose, stdout JSON results, doctor/diagnostic archives, lockfiles, image/container metadata labels, generated build context left on the host). Intentional delivery of secrets *into* the container for lifecycle/build (BuildKit secrets, remoteEnv from secrets files) remains allowed and must stay functional; tests MUST distinguish those paths from host leakage.
- Q: Does host-hook consent imply sandboxing of privileged mounts/Features? → A: **No.** Document explicitly in `SECURITY.md` (and ledger evidence) that trusting a workspace authorizes host-hook execution only; it is **not** isolation against hostile mounts, `capAdd`, privileged Features, or third-party `install.sh`. Those remain the developer's responsibility once the workspace is trusted.
- Q: Coordinate with batch 06 on browser auto-open? → A: **Reaffirm the existing machine-owner-only browser policy in this batch's docs/tests** (workspace may request `openBrowser`, never choose the binary). Deeper UX polish for browser/auto-forward stays with batch 06; this batch only guards the trust boundary and records the joint contract in the ledger.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Host hooks never run without explicit trust (Priority: P1)

A developer clones an untrusted repository and runs `deacon up` (or any other entry that would execute host-side shell from workspace-resident config). Without `--trust-workspace`, `--trust-workspace-persist`, or a prior allowlist entry, deacon refuses before any host hook runs. CI with `DEACON_NO_PROMPT=1` fails closed. Persist, one-shot, and allowlist hit/miss behave as documented. Bypass attempts via extends/override/profiles/symlinks/path aliases/alternate subcommands do not skip the gate.

**Why this priority**: Vision task 02 / readiness P0. Hostile-repo host execution is the core threat model for this batch.

**Independent Test**: Integration suite covering deny-by-default, one-shot, persist-then-reuse, `DEACON_NO_PROMPT` fail-closed, and at least one bypass attempt per documented attack class (extends overlay, symlink workspace path, profile-selected config) — host marker files must not appear on deny paths.

**Acceptance Scenarios**:

1. **Given** an untrusted workspace with `initializeCommand` writing a host marker, **When** `deacon up` runs with no trust flags and an empty allowlist, **Then** the command fails with `WorkspaceUntrusted` (or equivalent), the marker is absent, and the error names the workspace plus opt-in instructions.
2. **Given** the same workspace, **When** `--trust-workspace` is passed, **Then** the host hook runs for this invocation and the allowlist is unchanged.
3. **Given** the same workspace, **When** `--trust-workspace-persist` is passed, **Then** the hook runs and a later invocation without flags succeeds because the canonical path is in the store.
4. **Given** `DEACON_NO_PROMPT=1` and an untrusted workspace, **When** any host-hook path is taken, **Then** deacon fails closed even if a future interactive prompt policy exists.
5. **Given** trust would be required, **When** the hostile content arrives via `extends` / `--override-config` / user profiles / symlinked workspace roots, **Then** the gate still evaluates the canonical workspace identity and refuses without explicit trust.
6. **Given** a new host-side exec site added in this batch (if any), **When** reviewed, **Then** it goes through `resolve_policy` → `check_workspace_trust` → `decision_to_result` with an appropriate `HostTrustSource`.

---

### User Story 2 - Inspect and revoke persisted trust (Priority: P1)

A developer (or IT admin) needs to see which workspaces are persisted as trusted and remove one without hand-editing JSON. Concurrent writers must not corrupt the store. Scope of each entry is the canonicalized workspace path already used by the gate — no broad “trust everything” API.

**Why this priority**: Vision task 18. Persist without revoke/inspect is an incomplete consent story.

**Independent Test**: CLI (`deacon trust list` / `deacon trust revoke <path>`) against a temp `--user-data-folder`; concurrent write test (or unit-level atomicity proof) leaves a valid store.

**Acceptance Scenarios**:

1. **Given** a trust store with one or more entries, **When** `deacon trust list` runs, **Then** it prints each canonical path (and last-trusted timestamp) without executing host hooks.
2. **Given** a listed entry, **When** `deacon trust revoke` targets that workspace (path spelling may differ but canonicalize must match), **Then** a subsequent host-hook invocation without flags is denied.
3. **Given** revoke of an unknown path, **When** executed, **Then** deacon reports a clear non-zero outcome without corrupting the store.
4. **Given** two concurrent persist/revoke writers, **When** both finish, **Then** the on-disk JSON is well-formed (atomic replace; no torn reads) — matching the existing write-temp-then-rename invariant, extended with locking if races are demonstrated.
5. **Given** doctor output, **When** inspected, **Then** it may mention trust-store path/count for diagnostics but cannot silently add trust.

---

### User Story 3 - Synthetic secrets never appear on host disclosure surfaces (Priority: P1)

A maintainer runs lifecycle/build/registry flows that intentionally consume secrets inside the container or BuildKit. Those secret values must not appear in host logs (including verbose), machine JSON results, metadata labels, lockfiles, generated build context left on the host, or diagnostic archives — unless `--no-redact` is explicitly set for debugging.

**Why this priority**: Vision task 03 / readiness P0.

**Independent Test**: Canary tests inject a unique synthetic token into each secret channel and assert absence from the named host surfaces; intentional in-container visibility is asserted separately where applicable.

**Acceptance Scenarios**:

1. **Given** a synthetic secret via lifecycle/secrets-file / remoteEnv path, **When** `up`/`exec`/`run-user-commands` complete with redaction enabled, **Then** the token is absent from stderr logs and stdout JSON.
2. **Given** a synthetic registry credential or build secret, **When** the flow completes, **Then** the token is absent from generated Dockerfiles/build context artifacts retained on the host, lockfiles, and container/image labels emitted by deacon.
3. **Given** doctor / diagnostic archive generation (if present), **When** run after a secrets-bearing session, **Then** the archive/logs do not contain the synthetic token.
4. **Given** `--no-redact`, **When** the same flows run, **Then** behavior matches the documented debug escape hatch (tests may cover enablement wiring without requiring secret print assertions in CI logs).
5. **Given** intentional in-container use, **When** a lifecycle command reads the secret inside the container, **Then** it succeeds — proving redaction did not break delivery.

---

### User Story 4 - Corporate CA and private registry qualification (Priority: P2)

On a corporate-style fixture (disposable CA + optional local authenticated registry), deacon's always-on host trust store and opt-in injection behave as specified in `016`: machine-owner activation only; invalid explicit bundle fails clearly; unsupported distro/non-root degrades with warnings + env vars; workspace cannot select CA path, browser binary, or machine profile; TLS verification is never weakened to “succeed.”

**Why this priority**: Vision task 20. Builds on shipped 016; this batch qualifies and closes gaps with evidence in the readiness ledger.

**Independent Test**: Existing + new host-CA integration tests with disposable PEMs; negative test that workspace-sourced CA settings are ignored; invalid cert → clear failure.

**Acceptance Scenarios**:

1. **Given** disposable corporate CA material and injection enabled via flag/env/settings only, **When** build/runtime injection runs, **Then** success paths match 016 contracts and ledger task 20 records the command/environment evidence.
2. **Given** an invalid or non-PEM explicit bundle path, **When** injection is requested, **Then** deacon fails fast naming the path (no silent skip).
3. **Given** workspace `devcontainer.json` (or extends) attempting to set CA path / browser / profile for trust, **When** resolved, **Then** those workspace values do not control machine-owner trust surfaces.
4. **Given** authenticated registry fixture credentials (disposable), **When** a pull/install runs, **Then** auth succeeds without embedding credentials in host disclosure surfaces (ties to US3).
5. **Given** missing Docker/Podman or missing fixture support, **When** evidence cannot be collected, **Then** the ledger row is NOT RUN with reason — never recorded as pass.

---

### User Story 5 - Threat model docs match behavior (Priority: P2)

Security reviewers and reporters need `SECURITY.md` (and related operator docs) to describe the actual trust, secrets, CA, and browser boundaries — including that host-hook consent is not a hostile-repo sandbox — with disclosure instructions unchanged in spirit and no unreviewed high-impact gaps in the supported consumer scope.

**Why this priority**: Acceptance criterion for the batch; prevents doc/behavior drift after code changes.

**Independent Test**: Diff `SECURITY.md` against implemented CLI/help and integration tests; readiness ledger tasks 02/03/18/20 cite the doc sections.

**Acceptance Scenarios**:

1. **Given** inspect/revoke CLI, **When** `SECURITY.md` is updated, **Then** it documents list/revoke and the atomic store invariants.
2. **Given** the consent-vs-sandbox distinction, **When** a reader opens `SECURITY.md`, **Then** they see an explicit statement that trusted workspaces may still apply privileged mounts/Features by design.
3. **Given** redaction and CA sections, **When** compared to code, **Then** no contradictory “always redact” / “workspace may set CA” claims remain.
4. **Given** this batch's PR, **When** reviewed for security scope, **Then** high-impact findings in supported consumer scope are fixed or explicitly deferred with owner-visible rationale — not silently dropped.

---

### Edge Cases

- Workspace path spelling differs (`/var` vs `/private/var`, symlink, non-canonical user input) — trust identity always uses `canonicalize_workspace` (symlink-resolving) for both record and compare; revoke accepts user spelling and canonicalizes before match.
- Empty or corrupt `trusted_workspaces.json` — fail safe (deny / clear error); never treat corrupt store as allow-all.
- Persist + `DEACON_NO_PROMPT=1` together — flags win for AlwaysAllow persist path per existing `resolve_policy` order; document and test.
- Secret shorter than redaction minimum / overlapping tokens — follow existing `SecretRegistry` rules; do not invent weaker matching to silence tests.
- Podman vs Docker — trust gate is host-side and runtime-agnostic; CA injection degradations may differ by runtime and must be documented when observed.
- Path traversal in feature/template extraction — audit and add regression tests if gaps found; fail closed on escape attempts.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Every host-side execution of workspace-sourced shell MUST pass `check_workspace_trust` under the policy from `resolve_policy` (global flags + `DEACON_NO_PROMPT` + allowlist). Missing gate on a new site is a security regression.
- **FR-002**: Trust identity MUST use canonicalized workspace paths for persist, compare, list, and revoke (existing `canonicalize_workspace` semantics — resolve symlinks on purpose).
- **FR-003**: Provide `deacon trust list` and `deacon trust revoke` (names may match clap conventions) operating on `{user_data_folder}/trusted_workspaces.json` without running host hooks.
- **FR-004**: Trust store writes MUST remain atomic (temp + rename); add locking or equivalent if concurrent writers can tear the file.
- **FR-005**: Do not add broad auto-trust, trust-on-prompt-without-flag, or workspace-authored trust directives.
- **FR-006**: Synthetic secrets used in tests MUST be absent from specified host disclosure surfaces when redaction is enabled; intentional in-container delivery MUST still work.
- **FR-007**: Registry credentials, lifecycle secrets, and build secrets MUST be registered with the redaction layer at ingress when redaction is enabled.
- **FR-008**: Machine-owner-only controls remain authoritative for host CA injection and browser binary selection; workspace MUST NOT select CA path, browser executable, or machine profile for those surfaces.
- **FR-009**: Invalid CA bundle / TLS failures MUST fail clearly; no verification-weakening escape hatches.
- **FR-010**: Safe extraction and path handling for features/templates MUST reject path traversal / unsafe destinations (audit + fix gaps).
- **FR-011**: Update `SECURITY.md` and readiness ledger rows 02, 03, 18, 20 with measured evidence (or NOT RUN).
- **FR-012**: Document consent ≠ sandbox (privileged mounts/Features after trust).

### Key Entities

- **TrustStore / TrustedWorkspace**: persisted allowlist records (canonical path + timestamp).
- **WorkspaceTrustPolicy / TrustDecision**: runtime policy and allow/deny outcome.
- **SecretRegistry / RedactionConfig**: host-side redaction boundary.
- **Host CA activation**: flag / env / settings.json only (016).
- **HostTrustSource**: which workspace-resident source triggered a gated exec.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: All US1 deny/allow/persist/CI scenarios pass in `integration_trust` (and extensions) on Docker-capable CI.
- **SC-002**: `trust list` / `trust revoke` round-trip is covered by automated tests with a temp user-data folder.
- **SC-003**: At least one synthetic-secret canary per major ingress (lifecycle secrets file, and registry or build secret if reachable hermetically) asserts non-leakage on logs + JSON.
- **SC-004**: Host-CA invalid-bundle and workspace-cannot-set-CA assertions are green or ledger-NOT-RUN with reason.
- **SC-005**: `SECURITY.md` sections for trust/secrets/CA/browser match shipped behavior; ledger tasks 02/03/18/20 updated in the same PR.
- **SC-006**: `cargo fmt`, `clippy -D warnings`, MSRV, and `make test-nextest-fast` (plus targeted docker trust/secrets/CA tests) are green for the change class.

## Assumptions

- Batch 01 remediation is already on `main`; this batch does not re-litigate dependency advisories unless a new finding blocks security tests.
- Interactive trust prompts remain out of scope; default is allowlist-or-deny (existing behavior).
- Feature authoring / publishing remains out of consumer scope.
- No production credentials, no tag/publish, no user contact without approval.
- Deeper diagnostics-archive product work belonging to batch 03 is coordinated via ledger notes, not fully rebuilt here unless a leak surface is found in an existing archive path.

## Out of Scope

- Implementing full batch 06 browser/auto-forward UX beyond boundary reaffirmation.
- Softening TLS or adding workspace-controlled CA/browser settings.
- Replacing the containers.dev feature installer security model for third-party `install.sh` inside the container.
- Publishing GitHub Security Advisories or release tags.

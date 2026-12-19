# Implementation Plan: Release Baseline and Immediate Dependency Remediation

**Branch**: `cursor/018-release-baseline-cdb2` | **Date**: 2026-12-12 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/018-release-baseline/spec.md`

## Summary

Clear the Dec 2026 `cargo deny` failure on `main` (and measure the same exposure on published `v0.5.0`) via supported lockfile upgrades only — no advisory/yank ignores, no MSRV/edition change — then seed a living readiness ledger for the 38-task / G01–G12 announcement plan and reconcile `SECURITY.md` support language for Latest `0.x`. Prepare a patch go/no-go recommendation; do not tag or publish.

**Technical approach**: (1) `cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite` (or equivalent minimal package set) until `cargo deny check` is green; (2) verify with fmt, clippy `--all-features -D warnings`, MSRV `--locked`, and `make test-nextest-fast` (escalate to `make test-nextest` if anything non-dep fails); (3) add `cargo deny check` to `release.yml` `verify` so the next tag cannot skip the gate that `ci.yml` already runs; (4) create `docs/readiness/LEDGER.md` with all task/gate rows and measured baseline evidence; (5) update `SECURITY.md` so Latest distributed `0.x` has an explicit security-fix posture; (6) document the `v0.5.1` recommendation in the ledger / research without publishing.

## Technical Context

**Language/Version**: Rust, Edition 2024, MSRV 1.95 (`unsafe_code = "deny"` workspace-wide)  
**Primary Dependencies**: Existing workspace deps; remediation targets transitive/direct lock pins of `serde_json`, `serde`/`serde_core`/`serde_derive`, `pin-project-lite`. Tooling: `cargo-deny`, `cargo-nextest`, `dtolnay/rust-toolchain@1.95` for MSRV.  
**Storage**: Git-tracked docs (`docs/readiness/LEDGER.md`, `SECURITY.md`, `Cargo.lock`); no runtime storage.  
**Testing**: `cargo deny check`; `cargo fmt --all -- --check`; `cargo clippy --all-targets --all-features -- -D warnings`; MSRV `cargo check --workspace --all-targets --all-features --locked`; `make test-nextest-fast` (default gate for this change); full `make test-nextest` / `make release-check` before PR merge confidence.  
**Target Platform**: CI Ubuntu (security/MSRV) + existing multi-OS test matrix unchanged.  
**Project Type**: CLI release-engineering / security remediation (no new consumer subcommand).  
**Performance Goals**: N/A — lockfile and documentation only.  
**Constraints**: No blanket ignores; no MSRV/edition bump; no tag/publish/user contact; no unrelated refactors; do not equate parity nightly green with CI green.  
**Scale/Scope**: Small code/lock delta; medium documentation (ledger seeding + support policy + release verify hook).

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

| Principle | Assessment | Status |
|-----------|-----------|--------|
| **I. Spec-Parity** | No DevContainer behavior change; lockfile/docs/CI only. | ✅ Pass |
| **II. Consumer-Only** | Protects consumers of shipped binaries; no authoring surface. | ✅ Pass |
| **III. Build Green** | Remediation exists to restore green security CI; plan mandates fmt/clippy/deny/MSRV/nextest. | ✅ Pass |
| **IV. Fail Fast** | Keeps `yanked = "deny"`; refuses silent ignore of advisories. | ✅ Pass |
| **V. Idiomatic Rust** | No new unsafe; dependency bumps stay within declared semver ranges. | ✅ Pass |
| **VI. Output Contracts** | Unchanged. | ✅ Pass |
| **VII. Testing Completeness** | Verification commands enumerated; ledger records NOT RUN honestly. | ✅ Pass |
| **VIII. Shared Abstractions** | N/A for product code; release verify reuses existing `cargo deny` config. | ✅ Pass |

**Result**: All gates pass. No Complexity Tracking entries.

## Project Structure

### Documentation (this feature)

```text
specs/018-release-baseline/
├── plan.md
├── spec.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── dependency-gate.md
│   └── readiness-ledger.md
├── checklists/
│   └── requirements.md
└── tasks.md
```

### Source Code / repo touchpoints

```text
Cargo.lock                              # UPDATE: serde_json, serde family, pin-project-lite
deny.toml                               # VERIFY: no new ignores for these findings
SECURITY.md                             # UPDATE: Latest 0.x security support posture
docs/readiness/LEDGER.md                # NEW: 38 tasks + G01–G12 evidence ledger
.github/workflows/release.yml           # EXTEND verify: cargo deny check (+ document MSRV)
Makefile                                # OPTIONAL: document deny in release-check comments or add deny step
CHANGELOG.md                            # UPDATE Unreleased: dependency remediation note (no fake version section until tagged)
```

**Structure Decision**: Documentation-and-lockfile feature. No new crates or modules. Ledger lives under `docs/readiness/` as the cross-batch authority (clarification session).

## Implementation Phases

### Phase A — Inventory freeze (already measured in research.md)

Record baseline SHA `18fe9e9`, tag `v0.5.0`, CI run `48904886457` failure, advisory IDs, locked versions, runtime vs dev classification.

### Phase B — Lockfile remediation

1. Update the five packages to non-vulnerable / non-yanked versions.
2. Re-run `cargo deny check` until green.
3. Run fmt, clippy `--all-features`, MSRV locked check, `make test-nextest-fast`.

### Phase C — Release gate hardening (minimal)

Add `cargo deny check` to `release.yml` `verify` (install cargo-deny via existing `taiki-e/install-action` pattern from `ci.yml`). Do not redesign staged releases (batch 04).

### Phase D — Ledger + support policy + patch recommendation

1. Create `docs/readiness/LEDGER.md` with all rows; mark task 01 / G01 with this PR's evidence once green.
2. Reconcile `SECURITY.md` support table for Latest `0.x`.
3. Write patch recommendation: GO for `v0.5.1` after owner approval (same lock bump on a release branch), NO publish in this PR.

### Phase E — Analyze / implement / review gates

Per `speckit-next`: tasks → analyze auto-remediate → implement → adversarial review → PR. No tag.

## Complexity Tracking

> None. All constitution checks pass without justified violations.

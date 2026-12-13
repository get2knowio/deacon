# Implementation Plan: Release Integrity, Signing and Distribution

**Branch**: `cursor/021-release-integrity-ef08` | **Date**: 2026-12-13 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/021-release-integrity/spec.md`

## Summary

Close readiness tasks **04–05, 12, 23–24** (gates **G07–G08**): harden the existing release workflow into draft→validate→promote (fail closed on incomplete assets / provenance skip / checksum clobber), harden shell + PowerShell installers (checksum required, atomic replace, no quarantine strip, provenance policy), record signing/notarization decision, complete Homebrew formula against `get2knowio/homebrew-tap`, evaluate WinGet/Scoop without submission. Update `docs/readiness/LEDGER.md`. **No tag/publish/tap-merge without owner approval.**

## Technical Context

**Language/Version**: Bash + PowerShell installers; GitHub Actions YAML; Homebrew Ruby formula; Rust product unchanged except docs/ledger touchpoints  
**Primary Dependencies**: existing `release.yml`, `pages.yml`, `scripts/install.sh`, GitHub Artifact Attestations (`actions/attest-build-provenance`), `gh` CLI, org tap `get2knowio/homebrew-tap`  
**Storage**: GitHub Releases (draft/public), Pages `_site/install.sh`, ledger `docs/readiness/LEDGER.md`, tap Formula  
**Testing**: Hermetic installer fixture tests (bash/pwsh); workflow structure tests or documented job-graph validation; `make test-nextest-fast` for repo gates; brew/audit NOT-RUN when no macOS; attestation verify on available artifacts  
**Target Platform**: Release matrix already ships 8 targets; installer tests on Linux CI + Windows where available; macOS brew cells may be NOT-RUN  
**Project Type**: Release engineering + distribution scripts (consumer CLI packaging)  
**Constraints**: Harden not replace; no cargo-dist revival; no silent checksum/provenance skip; no quarantine bypass; no tag/publish; immutability of published bytes; stdout/product CLI contracts untouched  
**Scale/Scope**: Workflow refactor + installer hardening + docs/ledger + tap formula PR prep — not a new product subsystem

## Constitution Check

- Fail fast / no silent fallbacks: checksum + provenance must not warn-and-continue.  
- Consumer-only: distribution of the consumer CLI only.  
- Keep build green: fmt/clippy/nextest still required for any Rust/doc changes; shell tests hermetic.  
- Evidence discipline: native smoke gaps → NOT RUN in ledger.  
- No tag/publish without approval (explicit deferral / owner gate).

## Project Structure

### Documentation (this feature)

```text
specs/021-release-integrity/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── release-promotion.md
│   ├── installer-verification.md
│   ├── signing-decision.md
│   └── distribution-channels.md
├── checklists/
└── tasks.md
```

### Source (likely touched)

```text
.github/workflows/release.yml          # draft, validate, promote, fail-closed provenance, needs graph
.github/workflows/pages.yml            # coordinate with promotion / concurrency notes
scripts/install.sh                     # fail-closed checksum, atomic install, remove quarantine
scripts/install.ps1                    # new PowerShell installer
scripts/pages/index.html               # version pins / honest unsigned notes as needed
docs/readiness/LEDGER.md               # tasks 04–05, 12, 23–24; G07–G08
docs/ or SECURITY.md / README          # signing decision + verification howto
tests/ or scripts/tests/               # installer hermetic tests (location per research)
# Tap (separate repo, PR prep — not merged here without approval):
# get2knowio/homebrew-tap Formula/deacon.rb
```

## Phase 0 — Research

See [research.md](./research.md).

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| Draft→validate→promote | Prevent Latest on incomplete assets | Keep public-create-then-upload |
| Immutable published assets | Integrity after first public byte | Continue `--clobber` always |
| Attestation fail-closed | Provenance is a gate (G07) | Warn and skip on download failure |
| Honest unsigned + no quarantine strip | Task 05; no fake Gatekeeper bypass | Keep xattr strip "for UX" |
| Tap formula in org repo | Task 23; tap already exists | Create second tap / skip Homebrew |
| PS1 installer | Task 24 native Windows path | Document bash-on-Windows only |

## Implementation Strategy

1. **Release workflow (task 12 / G07)**: Stage draft; build 8 targets; assemble checksums/SBOMs; attest fail-closed; validate expected set; promote only when complete; block divergent clobber on published; fix Pages `needs` to promotion.  
2. **Shell installer (task 04 / G08)**: Require checksum tools; basename-exact digest match; safe extract; atomic replace; preserve prior binary; remove `strip_quarantine`; wire provenance policy.  
3. **PowerShell installer (task 24)**: Parity verification + safe paths; tests.  
4. **Signing decision (task 05)**: Record Developer ID / Authenticode credential+cost; unsigned verification docs.  
5. **Homebrew (task 23)**: Add `Formula/deacon.rb` patch/PR against `get2knowio/homebrew-tap`; do not merge without approval.  
6. **WinGet/Scoop (task 24 eval)**: Decision record only.  
7. **Ledger + quality**: Update rows; run fmt/clippy/fast tests; no tag/publish.

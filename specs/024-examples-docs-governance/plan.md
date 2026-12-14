# Implementation Plan: Examples, Documentation and Repository Governance

**Branch**: `cursor/024-examples-docs-governance-9556` | **Date**: 2026-12-13 | **Spec**: [spec.md](./spec.md)

**Input**: Feature specification from `/specs/024-examples-docs-governance/spec.md`

## Summary

Close readiness tasks **27–31** (docs portion of gate **G11**; migration feeds **G09**): inventory and reconcile `examples/` canaries; fix stale public docs/pins (README `v0.2.0` / MSRV `1.82` / prerelease wording / oracle / support honesty / Pages); publish migration + Clap-derived command reference; record Hangar governance evidence; audit tracked `.devcontainer-state` / `.maverick` / artifacts for secrets or clutter. **No tag/publish/history rewrite without owner approval.** Agent cannot close GitHub issues (403) — leave close notes for Paul.

## Technical Context

**Language/Version**: Markdown docs; Bash canaries; light Rust only if clap help-export or doc-drift tests need it (edition 2024, MSRV 1.95)  
**Primary Dependencies**: existing `examples/*/exec.sh` patterns, `examples/CANARY_STATUS.md`, `docs/readiness/{LEDGER,SUPPORT_TIERS,PLATFORM_MATRIX}.md`, clap `CommandFactory`, Pages (`scripts/pages/index.html`, `scripts/install.*`), GitHub metadata (where token allows)  
**Storage**: docs under `docs/` + `examples/`; readiness LEDGER in-place; optional `scripts/docs/` generators; governance/audit reports under `docs/readiness/` and/or this spec's contracts  
**Testing**: Hermetic doc-drift / inventory / link checks; canary runs against candidate `target/release/deacon` when Docker present else LEDGER NOT-RUN; `make test-nextest-fast` for any Rust; no fabricated canary pass  
**Target Platform**: Docs are cross-platform; canaries prefer Linux+Docker in this environment  
**Project Type**: Release documentation, example hygiene, and repository governance evidence (not a new product feature surface)  
**Constraints**: Authoritative pins only; no silent support claims; no history rewrite; no tag/publish; constitution canary hygiene; consumer-only scope unchanged  
**Scale/Scope**: 115 examples (24 missing `exec.sh`); README/Pages/CLAUDE/ROADMAP/parity doc sync; 2 new guides; governance checklist; tracked-content audit; LEDGER 27–31 + G11

## Constitution Check

- Fail fast / no silent fallbacks: canary dispositions honest; support tiers not upgraded without matrix evidence.  
- Spec-parity: product bugs found by canaries → issues/parity cases before behavioral fixes; do not weaken expectations.  
- Consumer-only: docs and examples stay within consumer CLI surface.  
- Keep build green: fmt/clippy/nextest on any Rust; examples cleanup must not leave orphans.  
- Examples hygiene: README ↔ `exec.sh` lockstep; pinned tags; self-cleaning.  
- No tag/publish / no history rewrite / no secret dump in public PR bodies.

## Project Structure

### Documentation (this feature)

```text
specs/024-examples-docs-governance/
├── plan.md
├── research.md
├── data-model.md
├── quickstart.md
├── contracts/
│   ├── example-inventory.md
│   ├── doc-pins.md
│   ├── migration-guide.md
│   ├── command-reference.md
│   ├── hangar-governance.md
│   └── tracked-content-audit.md
├── checklists/
└── tasks.md
```

### Source / docs (likely touched)

```text
examples/**/exec.sh                    # complete missing canaries or demote
examples/**/README.md                  # keep lockstep with exec.sh
examples/CANARY_STATUS.md              # candidate-binary results
examples/*/exec.sh                     # area aggregators
README.md                              # MSRV, install URLs, prerelease, support links
scripts/pages/index.html               # Pages landing stale RC / version claims
CLAUDE.md / docs/PARITY.md / ROADMAP   # oracle + residual gap honesty
docs/MIGRATION.md                      # new (or docs/guides/migration.md)
docs/CLI_REFERENCE.md                  # generated or partially generated
scripts/docs/generate-cli-reference.*  # clap help export if practical
docs/readiness/LEDGER.md               # tasks 27–31, G11
docs/readiness/GOVERNANCE.md           # Hangar evidence
docs/readiness/TRACKED_CONTENT_AUDIT.md
CONTRIBUTING.md / SECURITY.md          # light sync if needed
.gitignore                             # only if audit concludes tracking should stop
.maverick/ / .devcontainer-state/      # remove clutter via normal commits if safe
crates/deacon/tests/ or scripts/tests/ # hermetic pin/inventory guards
```

## Phase 0 — Research

See [research.md](./research.md).

## Phase 1 — Design

See [data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md).

## Complexity Tracking

| Item | Why needed | Simpler alternative rejected |
|------|------------|------------------------------|
| Candidate-binary canaries (not only release assets) | Spec clarification: this env may lack packaged assets; honesty > false "release verified" | Claiming v0.5.0 canaries without running that archive |
| Demote incomplete examples vs force-complete all 24 | Completing low-value / blocked fixtures invents scope | Leaving them marketed without exec.sh |
| Governance NOT-RUN on 403 | Agent token lacks admin/protection API | Inventing pass from assumed defaults |
| Private owner notify for secrets | Public issue bodies must not dump secrets | Filing public issues with raw values |

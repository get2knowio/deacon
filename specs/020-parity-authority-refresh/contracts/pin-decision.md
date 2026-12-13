# Contract: Pin Decision Record

## Purpose

Record the explicit oracle/spec pin choice for readiness task 06 / gate G02 so drift issue #791 can be closed or updated with rationale — never an implicit float to npm latest.

## Required fields

```yaml
oracle_package: "@devcontainers/cli"
oracle_from: "0.89.0"
oracle_to: "0.92.0"
spec_commit_from: "c95ffeed"
spec_commit_to: "c95ffeed"
decision: bump
rationale: |
  Changelog v0.89.0...v0.92.0 (measured 2026-12-13, npm latest 0.92.0, no newer release):
  0.90.0 fixes registry inspection of tag@digest refs and an install-script symlink,
  plus dependency bumps. 0.91.0 adds --docker-arg (additive) and includes OCI auth
  diagnostics on failed up results. 0.92.0 requires Node.js 22 (this environment has
  v22.24.0) and dependency bumps. None of that is a release-blocking unknown surface.
  Spec pin c95ffeed is still upstream HEAD; check-pinned-authorities.sh reported no
  spec-document drift. Live differential was NOT-RUN (no container runtime in this
  environment), so no existing case expectation was edited. New cases added here are
  spec-expectation omit-paths scenarios, not a rebaseline.
compare_url: "https://github.com/devcontainers/cli/compare/v0.89.0...v0.92.0"
spec_document_drift: none
measured_npm_latest: "0.92.0"
measured_at: "2026-12-13"
deacon_commit: "b1918627eaf02e3c21a516bbed4d2624b9565d9e (base; decision is in the uncommitted working tree — parent owns the commit)"
```

## Adjudication

Live differential (`cargo nextest run --profile parity`) was **NOT-RUN**. This environment has no `docker` or `podman` binary, so the pinned oracle cannot be compared on a daemon.

Hermetic lanes that do not need the oracle were run after the pin file changed (`make test-nextest-fast` baseline before the edit: 3824 passed, 28 skipped; targeted reruns of the pin test and `hermetic_group_fs_heavy` after the edit passed). No previously measured expectation was hand-edited. Newly diverging live-differential case ids: **none observed**.

## Invariants

1. `parity/oracle.json` MUST equal `oracle_to` after the decision lands.
2. `parity/SPEC_STATUS.md` comparison header MUST name `oracle_to` (not a stale older version).
3. A `bump` decision MUST be accompanied by case-by-case adjudication notes (or links) for every newly diverging live-differential case.
4. A `hold` decision MUST leave #791 open (or update in place) with the rationale; do not close drift as "fixed" if pins were not re-examined to latest.
5. Spec pin changes require per-document sha256 awareness (`scripts/parity/check-pinned-authorities.sh`); non-normative-only drift is not automatic behavioral authority change.

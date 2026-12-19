# Contract: Readiness ledger

## Path

`docs/readiness/LEDGER.md` — living authority for announcement readiness evidence.

## Required rows

- Tasks: `01` through `38` (vision IDs; not spec directory numbers)
- Gates: `G01` through `G12`

## Row schema (markdown table or equivalent sections)

Each row MUST be able to express:

| Field | Required |
|-------|----------|
| ID | yes |
| Title | yes |
| Status | yes (`not-started` \| `in-progress` \| `in-review` \| `verified` \| `deferred`) |
| Commit/tag | when status ≠ `not-started` |
| Command | when claiming verification |
| Environment | when claiming verification |
| Result | `pass` / `fail` / `skip` / `NOT-RUN` |
| Links | optional |
| Limitations | optional |
| Owner approval | when `deferred` on P0 |

## Semantics

- Parity nightly success alone MUST NOT mark CI-wide or G01 verified.
- Missing hardware/access → `NOT-RUN`, never `pass`.
- Later batches update rows in place; do not fork a second ledger.

## Planning rows for tasks 13–14 (this batch)

Must define (without implementing full release plumbing):

- **Task 13**: Release-commit gate checklist — security (`cargo deny`), cross-platform tests, runtime integration, pinned/live differential parity review, packaged artifact verification. Note which parts already exist in `ci.yml` / `release.yml` vs still open.
- **Task 14**: Stable consumer CLI contract surface — commands in consumer scope; flags/JSON/exit codes/config/state stability promises at RC; RC qualification requires owner approval before stable. Coordinate execution with batches 03/04/06.

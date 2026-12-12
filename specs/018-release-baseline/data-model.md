# Data Model: Release Baseline and Immediate Dependency Remediation

This feature does not introduce runtime product entities. The durable artifacts are documentation and lockfile records.

## Entities

### AdvisoryFinding

| Field | Type | Notes |
|-------|------|-------|
| id | string | e.g. `RUSTSEC-2026-0649` or yank marker |
| package | string | crates.io name |
| locked_version | string | version in `Cargo.lock` before remediation |
| fixed_version | string \| null | minimum fixed / non-yanked version |
| runtime | bool | true if reachable from shipped `deacon`/`deacon-core` normal deps |
| status | enum | `open` \| `remediated` \| `accepted-risk` (accepted-risk requires owner + written rationale; default unused) |

### BaselineSnapshot

| Field | Type | Notes |
|-------|------|-------|
| commit_sha | string | full SHA |
| tag | string \| null | e.g. `v0.5.0` |
| measured_at | date | ISO date in America/New_York labeling when reporting |
| ci_run_url | string \| null | failing/passing run used as evidence |
| notes | string | schedule-only jobs, skipped jobs, etc. |

### LedgerRow

| Field | Type | Notes |
|-------|------|-------|
| id | string | `01`…`38` or `G01`…`G12` |
| title | string | short name |
| priority | string \| null | P0/P1 from vision when applicable |
| status | enum | `not-started` \| `in-progress` \| `in-review` \| `verified` \| `deferred` |
| commit_or_tag | string \| null | evidence ref |
| command | string \| null | exact verification command |
| environment | string \| null | OS/runtime/CI job |
| result | enum \| null | `pass` \| `fail` \| `skip` \| `NOT-RUN` |
| links | string[] | PR/issue/CI URLs |
| limitations | string \| null | access/hardware gaps |
| owner_approval | string \| null | required when `deferred` for P0 |

### PatchRecommendation

| Field | Type | Notes |
|-------|------|-------|
| affected_tag | string | `v0.5.0` |
| proposed_version | string | `v0.5.1` |
| decision | enum | `GO` \| `NO-GO` |
| rationale | string | |
| publish_authorized | bool | always `false` until owner says otherwise |
| lock_delta_summary | string | packages and versions |

### SupportPolicyEntry

| Field | Type | Notes |
|-------|------|-------|
| version_line | string | `main`, `Latest 0.x` (until `1.0.0`), older `0.x`, any `0.x` after `1.0.0`, `1.0.x` |
| security_supported | bool | |
| notes | string | |

## Relationships

- One `BaselineSnapshot` seeds many `LedgerRow`s.
- Remediation converts each in-scope `AdvisoryFinding` from `open` → `remediated` and attaches evidence to task `01` / gate `G01`.
- `PatchRecommendation` references the same findings assessed against `v0.5.0`.
- `SupportPolicyEntry` rows are mirrored in `SECURITY.md`.

## Validation rules

- Ledger must contain exactly the vision's task IDs 01–38 and gates G01–G12.
- `verified` rows require non-empty `command` + `result`; missing runs use `NOT-RUN`, never `pass`.
- `accepted-risk` findings are out of default posture for this batch.

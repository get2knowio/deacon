# Data Model: 020 Parity Authority Refresh

## Entities

### PinDecision

| Field | Type | Notes |
|-------|------|-------|
| oracle_package | string | `@devcontainers/cli` |
| oracle_from | semver | previous pin (e.g. `0.89.0`) |
| oracle_to | semver \| same | chosen pin |
| spec_commit | git sha | e.g. `c95ffeed` |
| rationale | text | why bump/hold |
| changelog_refs | urls | compare links |
| decided_at | date | ISO date |
| decided_on_commit | git sha | deacon commit recording decision |

Persisted as: `contracts/pin-decision.md` + `parity/oracle.json` (+ SPEC_STATUS header).

### BehaviorAdjudication

| Field | Type | Notes |
|-------|------|-------|
| case_id | string | parity case id |
| before | outcome summary | optional |
| after | measured outcome | from installed oracle |
| classification | enum | conformant \| intentional \| extension \| bug \| unchanged |
| allowlist_id | string? | if intentional |
| issue | url? | if bug |

### MiningReport

| Field | Type | Notes |
|-------|------|-------|
| oracle_tag | string | harvest source tag |
| included[] | {upstream_path, case_id, fixture_path, assertion_class} | execution/state/artifact preferred |
| omitted[] | {upstream_path, reason} | authoring/platform/dupe |
| batch_size | int | bound |

### GapDisposition

| Field | Type | Notes |
|-------|------|-------|
| gap_id | enum | omit-paths \| inline-cache \| platform-env \| feature_set_digest \| timeout-notes |
| source_checked | bool | |
| disposition | enum | fixed \| deferred \| out-of-scope \| narrowed |
| evidence | command/links | |
| follow_up | issue/batch? | |

### PackagedMatrixCell

| Field | Type | Notes |
|-------|------|-------|
| artifact | string | e.g. `v0.5.0` asset name |
| cell | enum | nondefault-context \| explicit-builder \| remote-daemon \| buildx-less |
| result | enum | pass \| fail \| NOT-RUN |
| command | string | |
| environment | string | |
| notes | text | |

### FlakeDossier

| Field | Type | Notes |
|-------|------|-------|
| issue | number | 723 or 785 |
| isolated_runs | {n, pass, fail} | |
| suite_runs | {n, pass, fail} | |
| hypotheses | list | with refute/support |
| disposition | enum | fixed-with-scenario \| non-reproducing \| open-blocked |
| scenario_id | string? | if fixed |

### EvidenceRow

Existing ledger schema in `docs/readiness/LEDGER.md` / `specs/018-release-baseline/contracts/readiness-ledger.md`. This batch updates tasks **06, 07, 08, 09, 11** and related gate notes **G02–G04** (G05 partial for packaged cells).

## Relationships

- PinDecision drives BehaviorAdjudication set.  
- MiningReport inclusions become cases → BehaviorAdjudication.  
- GapDisposition and PackagedMatrixCell / FlakeDossier feed EvidenceRow updates.  
- Wild-bug Scenario precedes product fix commits.

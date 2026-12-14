# Data Model: Examples, Documentation and Repository Governance

**Feature**: `024-examples-docs-governance` | **Date**: 2026-12-13

These entities are documentation/evidence records, not runtime Rust structs (except optional clap export helpers).

## ExampleInventoryRow

| Field | Type | Notes |
|-------|------|-------|
| path | string | `examples/<area>/<name>` |
| has_readme | bool | |
| has_exec_sh | bool | |
| advertised | bool | Linked from area aggregator / README / CANARY as runnable |
| disposition | enum | `complete` \| `keep-unadvertised` \| `remove` |
| rationale | string | Required when not complete |
| last_canary | CanaryResult? | |

## CanaryResult

| Field | Type | Notes |
|-------|------|-------|
| example_id | string | `area/name` |
| binary_ref | string | path + git commit SHA |
| date | date | America/Nassau or ISO date in ledger |
| disposition | enum | `pass` \| `fixture` \| `product-bug` \| `not-run` |
| notes | string | issue links, env limitations |

## AuthoritativePin

| Field | Type | Notes |
|-------|------|-------|
| claim | string | e.g. `msrv`, `oracle`, `stable_tag` |
| source_path | string | Cargo.toml / oracle.json / SUPPORT_TIERS / release |
| source_value | string | measured |
| public_surfaces | string[] | README, Pages, CLAUDE, … |
| drift_check | string | script/test that enforces sync |

## GovernanceControl

| Field | Type | Notes |
|-------|------|-------|
| id | string | e.g. `branch-protection`, `actions-sha-pin` |
| method | string | API / file inspection / human |
| result | enum | `pass` \| `fail` \| `NOT-RUN` |
| evidence | string | URL, command, file:line |
| limitation | string | e.g. 403 |

## TrackedContentFinding

| Field | Type | Notes |
|-------|------|-------|
| path | string | repo path |
| classification | enum | `confirmed-secret` \| `suspicious` \| `unnecessary` \| `clean` |
| action | enum | `notify-owner` \| `untrack` \| `defer` \| `none` |
| notes | string | never paste secret values |

## Relationships

- Inventory rows feed CANARY_STATUS and LEDGER task 27.
- AuthoritativePin feeds doc edits (task 28) and hermetic drift guards.
- Migration + CLI reference are documents; CLI reference may be regenerated from clap Command tree.
- GovernanceControl + TrackedContentFinding feed LEDGER task 31 and G11 honesty.

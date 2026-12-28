# Data Model: Workspace Trust, Secrets and Security Boundaries

## TrustStore (persisted)

**Path**: `{user_data_root}/trusted_workspaces.json`  
**Root default**: `~/.deacon` (via `user_data_root`; **not** XDG `~/.local/share/deacon`)

```json
{
  "workspaces": [
    {
      "path": "/canonical/absolute/workspace",
      "lastTrustedAt": "2026-12-12T21:00:00Z"
    }
  ]
}
```

| Field | Type | Rules |
|-------|------|-------|
| `workspaces` | array | Declaration order preserved; upsert updates timestamp in place |
| `path` | string | Result of `canonicalize_workspace` (symlink-resolved when possible) |
| `lastTrustedAt` | RFC3339 UTC | Updated on each persist |

**Operations**: `contains`, `upsert`, **`remove` (new)** — remove by canonical path match; no-op / error if missing per CLI contract.

**Write protocol**: flock → load → mutate → write unique temp → `rename` → unlock.

## WorkspaceTrustPolicy (runtime)

| Variant | Source | Effect |
|---------|--------|--------|
| `AlwaysAllow` | `--trust-workspace` or `--trust-workspace-persist` | Gate passes; persist only if persist flag |
| `Deny` | `DEACON_NO_PROMPT=1` (without trust flags) | Always refuse |
| `Allowlist(path)` | Default | Pass iff canonical workspace in store |
| `Prompt` | Unused by `resolve_policy` | Treated as Deny |

## TrustDecision

`Trusted` | `Denied { workspace, reason }` → `DeaconError::WorkspaceUntrusted` via `decision_to_result`.

## SecretRegistry (process memory)

Exact substring (+ hash) redaction; any non-empty length, longest first (#1009); placeholder `********`. Global registry used by tracing writer when redaction enabled. Secrets-file / registry password/token / build-secret values registered at ingress.

## Host CA activation (unchanged shape)

Machine-owner only: CLI flag > `DEACON_INJECT_HOST_CA` > `settings.json` `hostCa`. Never from workspace config.

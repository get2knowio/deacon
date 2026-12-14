# Contract: `deacon clean` (task 21)

## Purpose

Inspect and optionally delete **deacon-owned** machine/workspace state without touching unrelated Docker resources or foreign files.

## CLI

```text
deacon clean [options] [--output text|json]

Options:
  --dry-run                 Report only (implied when no delete selectors)
  --user-data-folder DIR
  --workspace-folder DIR    Required for --lifecycle-markers
  --cache                   Disk feature/OCI cache under user-data
  --forwarder-state         Registry entries + stale PID markers for dead owners
  --lifecycle-markers       Clear lifecycle markers for --workspace-folder
  --all-machine             --cache + --forwarder-state
```

## Ownership rules

- Delete only paths classified owned (the `{user_data}/cache` directory, forwarder registry rows whose pid is dead, `forward_daemon_<id>.pid` markers whose pid is dead, and lifecycle markers for the named workspace).
- Current lifecycle markers live at `{user_data}/state/<workspace_hash>/` (and `prebuild/` under that). A legacy `{workspace}/.devcontainer-state/**/*.json` tree is also removed when present. Other files in that directory (and the rest of the workspace) are left alone.
- A marker or cache path that canonicalizes outside the user-data folder (or, for a legacy marker, outside the named workspace) is refused and nothing is deleted.
- A forwarder pid that is still alive is skipped, including when the pid was reused by an unrelated process.
- Never `docker volume/image/network rm` as part of clean.
- Never delete `trusted_workspaces.json` or `settings.json` (use `trust` / `settings reset`).

## Relation to `down` / `up --remove-existing-container`

| Action | Markers | Forwarder | Cache |
|--------|---------|-----------|-------|
| `down` | preserved | reap for container | untouched |
| `up --remove-existing-container` | cleared | reap old | untouched |
| `clean --lifecycle-markers` | cleared (opt-in) | n/a | n/a |
| `clean --forwarder-state` | n/a | prune stale | n/a |
| `clean --cache` | n/a | n/a | prune cache |

## Output

Text: human list of targets + action.  
JSON: `{ "dry_run": bool, "targets": [...], "deleted": [...], "skipped": [...] }`.

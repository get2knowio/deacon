# Contract: Example inventory and canaries

## Inventory

- Enumerate every `examples/<area>/<name>` directory (exclude dotdirs and non-example nesting such as `build-secrets/.devcontainer`).
- Emit a table (in `docs/readiness/` or under this spec) with: path, `exec.sh`, advertised?, disposition, rationale.
- Baseline at draft: **115** examples, **24** missing `exec.sh`.

## Advertised example rules

An example is **advertised** if linked from an area `examples/<area>/exec.sh` aggregator, root marketing docs, or listed as a runnable canary without demotion notes.

Each advertised example MUST:

1. Have executable `exec.sh` (`chmod +x`).
2. Cover every README scenario banner in one non-interactive pass.
3. Use pinned image tags (no `latest`).
4. Clean containers/images/volumes/networks it created; handle `shutdownAction: stopContainer` (remove stopped containers).
5. Clean workspace artifacts (`.devcontainer-state`, build-cache, `.deacon*`, lockfiles) on EXIT unless documenting an intentional lockfile keep.
6. Honor `DEACON_BIN` override.

## Canary ledger

Update `examples/CANARY_STATUS.md` after runs:

| Status | Meaning |
|--------|---------|
| ✅ pass | Green, including intentional error assertions |
| ⚠️ fixture | Example/environment wrong |
| ✗ fail | Product bug — link issue; consider parity case |
| ❓ / 🚫 | Not run or deferred — reason required |

Record **date + short commit** and note candidate binary (not assumed release archive).

## #74

Reconcile tracking issue [#74](https://github.com/get2knowio/deacon/issues/74) with evidence. Agent leaves close notes for Paul (no `gh issue close`).

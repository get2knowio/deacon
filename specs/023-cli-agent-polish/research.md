# Research: 023-cli-agent-polish

**Date**: 2026-12-13  
**Branch**: `cursor/023-cli-agent-polish-40a2`

## Decision 1 — Automation contract inventory location

**Decision**: Keep the authoritative matrix in `specs/023-cli-agent-polish/contracts/automation-output.md` and add a short pointer from `docs/readiness/` (LEDGER G10 / tasks 15–16 notes). Do **not** claim task 14 complete.

**Rationale**: Task 14 is batch 01/09; G10 needs a concrete inventory now. Spec-local contracts match 019/021 patterns and avoid premature “1.0 stability promise” branding.

**Alternatives considered**: Single `docs/CLI_CONTRACT.md` only (harder for speckit traceability); folding into README (too easy to stale).

## Decision 2 — JSON failure coverage gaps to close

**Decision**: Prioritize measured gaps from the seam audit:

| Command | Today | 023 action |
|---------|-------|------------|
| `up` | Always JSON success+failure | Add hermetic/headless tests; improve trust-denied field clarity if missing |
| `build` | JSON when `--output-format json` | Test failure JSON; document default text |
| `read-configuration` | Success JSON; **empty stdout on failure** (reference parity) | Restored after live-cert diverged on synthetic failure JSON |
| `run-user-commands` | Always JSON incl. failure | Headless invalid-config tests |
| `doctor` | `--json` | Keep flag; ensure failure still emits JSON when `--json` |
| `trust` | `--output json` | Already solid; cite in inventory |
| `outdated` | `--output json` | Cite; no redesign |
| `exec` | Exit-code only | Document; no JSON envelope |
| `down` | Text logs only | Add `--output json` outcome (success/error) for agents |

**Rationale**: Prompt requires parseable JSON where supported; inventing JSON for `exec` would break interactive semantics.

## Decision 3 — Settings CLI shape

**Decision**: Nested clap:

```text
deacon settings list [--output json|text]
deacon settings get <key> [--output json|text]
deacon settings set <key> <value>
deacon settings reset <key>|--all [--yes]
```

Valid top-level keys for get/set/reset of scalars: `hostCa`, `browser`, `mergeConfig`, `defaultProfile`. Profile nested mutation via `profiles.<name>.*` is **deferred** unless trivial — `list` shows profiles; `set` of whole `profiles` JSON may be rejected with guidance to edit file or follow-up issue. Prefer scalar+`mergeConfig` paths that #198 named (`hostCa` first) plus `browser` already in the file.

**Write path**: Add `Settings::save` in `crates/core/src/settings.rs` using flock + temp + rename (mirror trust store / cache index). Update module docs (remove “read-only” claim).

**Rationale**: Matches #198 and trust CLI output conventions; keeps machine-owner boundary.

## Decision 4 — Cleanup command name

**Decision**: `deacon clean` with subcommands or flags:

```text
deacon clean [--dry-run] [--user-data-folder DIR]
  --cache              # OCI/feature disk cache under user-data
  --forwarder-state    # registry + dead markers/PIDs (owned only)
  --lifecycle-markers  # requires --workspace-folder (opt-in)
  --all-machine        # cache + forwarder-state (never workspace markers alone)
```

Default with no destructive selectors: inspect/report (dry-run equivalent). Require at least one selector for deletion; `--dry-run` forces report-only.

**Rationale**: “clean” is discoverable; forces explicit ownership scopes. Avoids changing `down` marker preservation (Verified Non-Bug).

## Decision 5 — Forwarder issue dispositions (reconcile)

| Issue | Disposition |
|-------|-------------|
| #186 | Meta/epic for 015 — comment with pointer to shipped 015 + this reconcile; leave open only if a remaining in-scope ask exists. No new forwarder surface in 023. |
| #189 Windows | **Defer** — keep open; Windows detach NOT-RUN / out of scope for 023 (T034) |
| #190 multiplex | **Defer** — keep open (T035) |
| #191 LAN bind | **Defer** — keep open. Host listeners bind `127.0.0.1` only (`HOST_BIND_IP`, `host_listener_binds_loopback_only`) |
| #192 UDP | **Defer** — keep open. Detect/relay remain TCP |
| #193 openBrowser | **Narrow** — OS-default opener is suppressed when `CI` / `GITHUB_ACTIONS` / `CONTINUOUS_INTEGRATION` is set or stderr is not a TTY (`should_auto_open`). `browser: none` disables unconditionally. An explicit browser program stays an opt-in so the existing openBrowser docker test can force a fake opener. Not closed: the docker open/once cases were not re-run here (no daemon). |
| #194 surface extensions | **Defer** poll/`forward`/`exec --auto-forward` — keep open (T035) |

### Evidence recorded during implement (2026-12-13)

- Loopback bind: `crates/core/src/port_forward/mod.rs` `HOST_BIND_IP` and `registry::tests::host_listener_binds_loopback_only`.
- Headless browser: `browser::tests::auto_open_suppresses_os_default_in_ci_and_without_a_tty`. `auto_open_enabled` in `commands/up/forward.rs` calls it.
- Stale pid: `deacon clean --forwarder-state` drops dead markers and registry rows and keeps a live pid (`integration_clean::forwarder_clean_drops_dead_markers_and_keeps_live_ones`). `registry::prune` is not given a kill.
- Existing docker suite `integration_auto_forward` already covers collision, down reap, replace, declared/detected ports, and openBrowser vs notify. **NOT-RUN** in this environment: `docker info` failed (no daemon).
- Interrupt cleanup stays the existing `port_forward::reap` path used by `down` and `up --remove-existing-container`. No new signal surface.

**Rationale**: Prompt explicitly defers UDP/LAN/multiplex/Windows unless approved.

## Decision 6 — Doctor probes

**Decision**: Extend `DoctorInfo` with structured optional fields:

- `runtime`: selected binary/name (`docker`/`podman`), version string, ping ok
- `context`: `DOCKER_CONTEXT` / equivalent summary if available
- `socket` / host: from env + `docker context show` / info (skip with cause)
- `buildkit`: buildx version or `docker info` Builder; skip if unavailable
- `compose`: `docker compose version` / `podman compose` probe; skip if missing

Do not fail the whole doctor command if a probe skips — record skip reason. Bundle includes new fields under redaction.

**Rationale**: Task 22; actionable without requiring every tool present.

## Decision 7 — Testing economy

**Decision**: Hermetic tests for settings/clean/contracts always; Docker tests for forwarder gaps and doctor daemon probes when daemon exists. LEDGER marks NOT-RUN honestly in agent VMs without Docker (same discipline as 022).

## Seams verified (empirical)

- `crates/core/src/settings.rs` — load/resolve; no save; #198 deferred in module docs.  
- `crates/core/src/port_forward/*` + `integration_auto_forward.rs` — substantial 015 coverage.  
- `crates/core/src/doctor.rs` — runtime ping + env/proxy/trust; weak BuildKit/Compose/context.  
- No `clean`/`settings` CLI today (`cli.rs` Commands enum).  
- `docs/readiness/LEDGER.md` tasks 15–17, 19, 21–22 = `not-started`.

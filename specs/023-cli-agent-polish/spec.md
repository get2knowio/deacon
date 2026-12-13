# Feature Specification: CLI, Agent Experience and Operational Polish

**Feature Branch**: `cursor/023-cli-agent-polish-40a2`

**Created**: 2026-12-13

**Status**: Draft

**Input**: User description: "Treat headless automation contracts as mandatory for launch claims. Inventory commands, flags, output modes, exit status, stdout/stderr, TTY/CI behavior, lifecycle hook output, trust and browser policy. Guarantee parseable JSON where supported even on failure, no progress/diagnostics in result stream, useful machine-readable failure and documented process exit propagation, preserve interactive exec output/signal semantics. Test scripts with no stdin/TTY, invalid configuration, absent daemon, failed feature/build/pull, trust denied, signals and cancellation. Implement narrowly scoped settings get/set/list/reset or equivalent (#198) with machine-owner-only file, validation, atomic writes/concurrency and no secret echo; preserve root/profile/CLI/env precedence and base override vs merge. Verify current auto-forward features and reconcile overlapping open issues; focus Unix TCP loopback, collision/remap, selected Docker context, daemon ownership, stale marker/PID, container restart/replace/down, late-listening services, declared ports and browser open/once/no-TTY behavior; no repo-controlled executable or public bind. Defer UDP/LAN/multiplexing/Windows-native forwarding unless approved separately. Safe inspect/cleanup of machine caches, lifecycle state, forwarder registry; dry-run, explicit ownership, no deleting unrelated resources; document state and lockfile side effects. Enhance doctor for selected runtime/context, socket, BuildKit/Compose capabilities, CA/proxy and actionable troubleshooting with redacted support bundles."

**Grounding**: Notion "Before We Announce: Vision & Release Readiness" (batch 06; readiness tasks 15–17, 19, 21–22; gate G10). Repo: get2knowio/deacon. Dependencies: batch 01 to start; integrate after 02–04; coordinate 05. Anchors: [#198](https://github.com/get2knowio/deacon/issues/198), [#186](https://github.com/get2knowio/deacon/issues/186), [#189](https://github.com/get2knowio/deacon/issues/189)–[#194](https://github.com/get2knowio/deacon/issues/194); README; `docs/readiness/LEDGER.md`.

## Clarifications

### Session 2026-12-13 (auto-accept)

- Q: Which commands must emit machine-readable JSON on failure for launch automation claims? → A: **Commands that already advertise a JSON result mode** (`up` always-JSON; `build` / `outdated` / `trust` / `doctor` when JSON selected; `run-user-commands` always-JSON) MUST emit a single parseable JSON document on stdout on both success and failure of that mode, with diagnostics only on stderr. **`read-configuration` is the measured exception:** success is always JSON, but failure keeps **empty stdout** (stderr diagnostics) to match the reference CLI's structured-output channel on live differential. `exec` remains process-exit-code propagation with interactive stdio (no synthetic JSON result document). `down` gains an optional JSON outcome when `--output json` (or equivalent existing house style) is requested; default text stays human logs. Document the matrix; do not invent a second parallel schema family.
- Q: What is the settings CLI surface for #198? → A: `deacon settings get|set|list|reset` over the existing `{user_data_folder}/settings.json` keys that are already modeled (`hostCa`, `browser`, `mergeConfig`, `profiles`, `defaultProfile`). Unknown keys fail fast listing valid keys. `list` shows effective authored keys (secrets never echoed — there are none today; paths are printed as paths). `reset` clears one key or the whole file with explicit confirmation flags for whole-file. Writes are atomic + locked; never write under the workspace.
- Q: How far does forwarder work go in this batch? → A: **Reconcile and harden Unix TCP loopback** already shipped in 015: evidence + tests for collisions, restart/replace/down reap, stale PID/marker, late listeners, declared ports, browser open/once with no-TTY/CI suppression, selected Docker context/runtime. Close or annotate overlapping issues with evidence. **Defer** Windows detach (#189), multiplexing (#190), LAN bind (#191), UDP (#192), and surface extensions in #194 (configurable poll / `forward` / `exec --auto-forward`) unless separately approved — keep issues open with deferral notes, do not implement them here. `openBrowser`/`openBrowserOnce` already exist — verify headless/no-TTY policy and close or narrow #193 accordingly.
- Q: What may state cleanup delete? → A: A new machine-owner inspect/cleanup command (name in plan) may remove **only** deacon-owned artifacts under `{user_data_folder}` and explicitly scoped workspace markers the user names (or `--workspace-folder`), with `--dry-run` defaulting to report-only when destructive flags are absent. Never delete Docker volumes, images, unrelated files, or foreign registry entries. Forwarder registry/marker cleanup must match ownership (container id / workspace labels). Lifecycle markers under `.devcontainer-state` are cleared only when the user opts into workspace-scoped cleanup (document that `down` still preserves markers for resume).
- Q: Does this batch close task 14 / full 1.0 stability promises? → A: **No.** Produce the **automation contract inventory** and tests that satisfy tasks 15–16 and gate **G10** evidence. The formal 1.0 stability promise document and RC qualification remain batch 01 planning / batch 09 execution (task 14). Cross-link the inventory so task 14 can absorb it later.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Headless agent gets parseable failures (Priority: P1)

A coding agent or CI job runs Deacon without a TTY and without stdin. For every command that supports a JSON result mode, both success and failure produce exactly one JSON document on stdout; progress, diagnostics, and redacted secrets stay on stderr. Trust denial, invalid config, absent daemon, failed pull/build/feature install, and cancellation produce useful machine-readable failure fields and documented non-zero exits. Interactive `exec` still streams the process and propagates its exit code / signal semantics.

**Why this priority**: Vision tasks 15–16 and gate G10 are mandatory for automation claims.

**Independent Test**: Scripted runs with stdin closed / `CI=1` covering invalid config, missing daemon, trust denied, and a successful JSON path; assert stdout is parseable JSON (where required) and contains no log lines.

**Acceptance Scenarios**:

1. **Given** JSON mode for a supported command, **When** the command fails (invalid config, absent daemon, trust denied, build/feature/pull failure), **Then** stdout is a single JSON document with a failure outcome and stderr holds diagnostics — no progress bars or log lines on stdout.
2. **Given** `DEACON_NO_PROMPT=1` and an untrusted workspace needing a host hook, **When** `up` (or equivalent) runs, **Then** the command fails closed with a machine-readable trust denial and non-zero exit.
3. **Given** `exec` with a command that exits 42 or is terminated by a signal, **When** the process ends, **Then** Deacon propagates the documented exit status and does not wrap it in a JSON result document.
4. **Given** no TTY and `CI` set, **When** auto-forward would open a browser, **Then** no browser is launched and forwarding still succeeds.

---

### User Story 2 - Machine owner manages settings without workspace privilege (Priority: P1)

A machine owner uses `deacon settings get|set|list|reset` to inspect and change user-data settings (`hostCa`, `browser`, merge/profile keys). Invalid values are rejected. Concurrent writers do not corrupt the file. Workspace-resident files cannot escalate into machine settings. CLI/env/profile/root precedence documented for 016/017 remains unchanged.

**Why this priority**: Task 17 / #198; machine-owner boundary is launch-critical alongside trust.

**Independent Test**: Round-trip set/get/list/reset against a temp `--user-data-folder`; attempt invalid key/value; assert atomic file integrity under concurrent writers; assert no write under a workspace path.

**Acceptance Scenarios**:

1. **Given** an empty user-data folder, **When** the owner sets `browser` to `none` and lists settings, **Then** the value is persisted and shown without echoing unrelated secrets.
2. **Given** an unknown key, **When** `settings set` runs, **Then** it fails fast listing valid keys.
3. **Given** two concurrent `settings set` processes, **When** both complete, **Then** the settings file remains valid JSON (last writer wins or merge-safe under lock).
4. **Given** only a workspace `devcontainer.json`, **When** settings commands run, **Then** they touch only `{user_data_folder}/settings.json`.

---

### User Story 3 - Forwarder reliability is evidenced and issues reconciled (Priority: P1)

A developer (or CI) relies on Unix TCP loopback auto-forward: collisions remap, daemons reap on down/replace, stale markers/PIDs are cleaned, late listeners appear, declared ports bind eagerly, and browser open respects once/no-TTY policy. Overlapping GitHub issues are closed or explicitly deferred with evidence — no silent scope creep into UDP/LAN/multiplex/Windows.

**Why this priority**: Task 19; G06 partially depends on forwarding boundary honesty.

**Independent Test**: Existing and new Docker integration tests cover collision, interrupt/cleanup, loopback-only bind, and headless browser suppression; issue triage table in research/LEDGER.

**Acceptance Scenarios**:

1. **Given** two containers both serving port 3000 with `--auto-forward`, **When** both are up, **Then** host ports do not collide and both are reachable on loopback only.
2. **Given** an abrupt interrupt or `down` / `--remove-existing-container`, **When** teardown finishes, **Then** the forwarder PID/marker/registry entries for that container are gone.
3. **Given** `onAutoForward: openBrowser` in CI/no-TTY, **When** a port activates, **Then** no browser process is started.
4. **Given** issues #189–#194, **When** the batch completes, **Then** each is closed with evidence, narrowed, or left open with an explicit deferral note matching Out of Scope.

---

### User Story 4 - Safe inspect and cleanup of Deacon state (Priority: P2)

An operator inspects caches, lifecycle markers, and the forwarder registry, then optionally removes only Deacon-owned artifacts with dry-run preview. Unrelated Docker resources and foreign files are untouched. Side effects on lockfiles and markers are documented.

**Why this priority**: Task 21; prevents support nightmares and accidental data loss.

**Independent Test**: Dry-run lists only owned paths; destructive flags remove a planted marker/cache entry and refuse a planted foreign file.

**Acceptance Scenarios**:

1. **Given** planted deacon cache + forwarder registry entries, **When** inspect runs, **Then** they appear with ownership metadata.
2. **Given** dry-run (or no destructive flag), **When** cleanup is invoked, **Then** nothing is deleted and the report shows what would be removed.
3. **Given** a foreign file beside the cache, **When** cleanup runs, **Then** it is not deleted.

---

### User Story 5 - Doctor pinpoints runtime and Compose/BuildKit gaps (Priority: P2)

A user with a broken context, missing Compose plugin, or unavailable BuildKit runs `doctor` (and optional support bundle) and receives actionable, redacted diagnostics naming the selected runtime/context/socket and capability probes — without leaking secrets.

**Why this priority**: Task 22; reduces time-to-diagnosis for agents and humans.

**Independent Test**: Doctor JSON includes context/socket/BuildKit/Compose fields (or explicit skip reasons); bundle redacts synthetic secrets; deliberate missing-daemon failure is named.

**Acceptance Scenarios**:

1. **Given** a selected runtime via `--runtime` / env, **When** `doctor --json` runs, **Then** the report names that runtime, context/socket summary, and BuildKit/Compose probe results or skip causes.
2. **Given** a synthetic secret in the environment, **When** a support bundle is created, **Then** the secret does not appear in bundle contents.
3. **Given** no daemon, **When** doctor runs, **Then** the failure is actionable (not a generic panic) and JSON mode still emits a document when requested.

---

### Edge Cases

- Stdin closed / piped empty; `CI=1`; non-TTY stderr.
- Corrupt `settings.json` on get/set (fail fast, do not clobber without explicit reset).
- Forwarder registry lock held; stale PID with live unrelated process reuse risk (ownership checks).
- Workspace path vs user-data path confusion on cleanup.
- Doctor against Podman without Compose API socket.
- Cancellation mid-`up` / mid-build: partial JSON must not leave truncated stdout when JSON mode promised a document (best-effort final error document).

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: Publish and keep current an automation contract inventory (commands × JSON mode × stdout/stderr × exit codes × trust/browser/TTY behavior) under `docs/` or `specs/023-cli-agent-polish/contracts/`, cross-linked from the readiness ledger for tasks 15–16 / G10.
- **FR-002**: Every command that advertises JSON result mode MUST emit exactly one parseable JSON document on stdout for both success and failure of that mode; logs/progress/diagnostics MUST NOT appear on stdout in that mode.
- **FR-003**: Headless/CI operation MUST fail closed on trust when prompts are disabled (`DEACON_NO_PROMPT` / non-interactive policy already defined); browser auto-open MUST NOT run without an interactive TTY (and MUST honor disable settings / `CI`).
- **FR-004**: Integration or CLI tests MUST cover no-stdin/no-TTY scripts for: invalid configuration, absent daemon, trust denied, and at least one failed build/feature/pull path in JSON mode where the command supports it.
- **FR-005**: `exec` MUST preserve interactive output and documented process exit / signal propagation; it MUST NOT be forced into a JSON result envelope.
- **FR-006**: Provide `deacon settings get|set|list|reset` (or clap-equivalent nesting) operating only on `{user_data_folder}/settings.json`, honoring `--user-data-folder`.
- **FR-007**: Settings writes MUST validate keys/values, use atomic temp+rename with concurrency safety, never echo secrets, and MUST NOT write into the workspace.
- **FR-008**: Settings MUST preserve existing precedence (CLI / env / profile / root settings / defaults) for `hostCa`, `browser`, and merge-config layering; base override vs merge semantics stay as shipped in 016/017.
- **FR-009**: Verify Unix TCP loopback auto-forward for: collision/remap, daemon ownership, stale marker/PID cleanup, container restart/replace/down reap, late-listening services, declared ports, and browser open/once/no-TTY behavior; add tests only where coverage is missing.
- **FR-010**: Do NOT implement UDP, LAN/`0.0.0.0` bind, multiplexing agent, or Windows-native forwarder detach in this feature unless separately approved; reconcile #189–#194 with close/narrow/defer notes and evidence.
- **FR-011**: Provide safe inspect/cleanup for machine caches, lifecycle state markers (opt-in workspace scope), and forwarder registry with dry-run / report-first behavior and explicit ownership checks; never delete unrelated resources.
- **FR-012**: Document state and lockfile side effects of cleanup vs `down` vs `up --remove-existing-container`.
- **FR-013**: Enhance `doctor` to report selected runtime/context/socket, BuildKit and Compose capability probes (or explicit skip reasons), CA/proxy-related hints already partially present, and actionable troubleshooting text.
- **FR-014**: Support bundles MUST remain redacted under the existing redaction configuration; extend coverage if new doctor fields introduce secret-bearing surfaces.
- **FR-015**: Update `docs/readiness/LEDGER.md` rows for tasks 15–17, 19, 21–22 with measured evidence or NOT-RUN causes; do not mark pass without tests/commands run.
- **FR-016**: No tag, publish, production modification, or user contact without owner approval.

### Key Entities

- **AutomationContract**: Per-command record of output mode, streams, exit codes, trust/browser/TTY notes.
- **SettingsDocument**: Machine-owner JSON at `{user_data_folder}/settings.json`.
- **ForwarderOwnership**: Container id + PID marker + registry entries bound to loopback allocations.
- **CleanupTarget**: Classified deacon-owned path (cache, marker, registry) vs foreign.
- **DoctorProbe**: Named capability check with pass/fail/skip and human remediation hint.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: A no-TTY script can parse JSON stdout for every advertised JSON-mode failure path in FR-004 without stripping log noise.
- **SC-002**: Settings round-trip and rejection tests pass; concurrent writers leave valid JSON; zero workspace writes from settings commands.
- **SC-003**: Forwarder reliability suite covers collision, reap/cleanup, loopback-only, and headless browser suppression; #189–#194 each have a close, narrow, or defer disposition with links.
- **SC-004**: Cleanup dry-run reports owned targets only; destructive cleanup refuses foreign paths in tests.
- **SC-005**: `doctor --json` exposes runtime/context/socket and BuildKit/Compose probe fields (or skips); bundle redaction test passes with a synthetic secret.
- **SC-006**: LEDGER tasks 15–17, 19, 21–22 updated with evidence; G10 evidence cited without claiming task 14 complete.

## Assumptions

- Specs 015 (auto-forward), 016 (host CA / settings file), 017 (profiles), and 019 (trust inspect/revoke) remain the behavioral baselines; this feature layers CLI/ops polish rather than replacing them.
- Docker integration tests may be NOT-RUN in environments without a daemon; hermetic tests still gate the PR; LEDGER records honesty.
- Task 14 (formal 1.0 stability promises / RC) is out of this batch's completion criteria but consumes the contract inventory later.
- Consumer-only scope unchanged: no feature authoring commands.

## Out of Scope

- UDP forwarding, LAN/`0.0.0.0` bind, multiplexed in-container relay agent, Windows-native auto-forward detach/signaling (unless separately approved).
- Standalone `deacon forward` / `exec --auto-forward` / configurable poll interval (#194) unless approved.
- Full 1.0 stability promise ratification and RC tag/publish (tasks 13–14 execution / batch 09).
- Examples inventory, docs site, benchmarks, Remo announcement (other batches).
- TUI, clipboard, reverse CDP plumbing, and other vision explicit deferrals.
- Changing `down`'s default marker-preservation behavior except via explicit opt-in cleanup.

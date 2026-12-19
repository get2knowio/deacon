# Research: Workspace Trust, Secrets and Security Boundaries

**Date**: 2026-12-12 (America/New_York)  
**Branch**: `cursor/019-workspace-trust-secrets-cdb2`  
**Explores**: `internal/workspace-trust-audit.md`, `internal/secrets-redaction-surfaces.md`, `internal/trust-boundaries-host-ca-tls.md`

## Decision 1 — Trust inspect/revoke CLI shape

**Decision**: Add `deacon trust list` and `deacon trust revoke <path>` (plus optional `deacon trust check` for scripting) as a new consumer subcommand group. Core gains `TrustStore::remove` / `revoke_trusted_workspace`. Same store path `{user_data_folder}/trusted_workspaces.json`.

**Rationale**: Spec FR-003; ledger task 18. Doctor stays diagnostic-only (path/count), not a mutate surface.

**Alternatives considered**: Doctor-only inspect (rejected — no revoke); hand-edit JSON (rejected — operator UX / race-prone).

## Decision 2 — Concurrency for trust store writes

**Decision**: Mirror port-forward / cache patterns: advisory `fs2` flock around read-modify-write, and unique temp filenames (not a fixed `.trusted_workspaces.json.tmp`) before rename.

**Rationale**: Current `save_trust_store` is crash-atomic but not multi-writer safe (audit §1, §7).

**Alternatives considered**: Ignore races (rejected — persist+revoke under parallel CI/agent use); SQLite (rejected — overkill for a small allowlist).

## Decision 3 — Dotfiles host-trust docs vs code

**Decision**: Correct docs to state production dotfiles install runs **in-container** via `execute_dotfiles_in_container`. Keep library `HostTrustSource::WorkspaceSourced` for any future host-side path; do not invent a host-dotfiles exec path in this batch.

**Rationale**: Audit shows CLI never sets `WorkspaceSourced`; SECURITY/README overstate a host gate.

## Decision 4 — Secrets non-leakage scope

**Decision**: Extend/strengthen canaries for `--secrets-file` and registry credentials on host logs + stdout JSON. Fix clear registration gaps from explore:

1. Register Docker `~/.docker/config.json` auth passwords/tokens into the **global** redaction registry when loaded (`oci/auth.rs`) — today only `DEACON_REGISTRY_*` env creds are reliably registered.
2. Verify `up` merges secrets-file values into the global registry (not only `SecretsCollection`'s private registry).
3. `--remote-env` CLI values are **not** auto-treated as secrets (spec-aligned); document that. Secrets-file-sourced values remain registered.
4. Avoid debug dumps of full `docker exec -e KEY=<secret>` argv on host logs.
5. Un-ignore or replace cheap `#[ignore]` non-leakage tests; keep intentional in-container delivery working.

Build-secret / metadata / lockfile surfaces: audit and add assertions where deacon writes them.

**Rationale**: Explore `secrets-redaction-surfaces.md`; ledger task 03. `--no-redact` remains explicit debug escape.

**Alternatives considered**: Treat all `remoteEnv` as secrets by default (rejected — containers.dev does not require it; register secrets-file / build-secret / registry env+docker-config paths first).

## Decision 5 — Corporate CA / registry qualification

**Decision**: Reaffirm machine-owner-only activation with tests already in `integration_host_ca_*`. Add disposable-cert negative/positive evidence where cheap; record NOT RUN for full MITM/private-registry+proxy e2e if environment lacks fixtures. **Doc-fix or residual-note** the `oci/mod.rs` credential-helper claim (helpers are not implemented). OCI tar zip-slip: cheap unpack-prefix guard if low-risk, else document residual (T018/T028). No TLS weakening.

**Rationale**: Explore `trust-boundaries-host-ca-tls.md`; 016 shipped; task 20 is qualification + evidence, not a rewrite.

## Decision 6 — Consent ≠ sandbox documentation

**Decision**: Add an explicit SECURITY.md subsection: trusting a workspace authorizes host hooks only; privileged mounts, `capAdd`, and third-party Features remain developer responsibility.

**Rationale**: Spec FR-012 / US5.

## Decision 7 — Doctor env snapshot

**Decision**: Add `DEACON_NO_PROMPT` to doctor’s env list; optionally report trust-store path and entry count (read-only).

**Rationale**: CLAUDE.md requires doctor sync with env-only knobs; audit §6.

## Decision 8 — Deferred from this batch (T027, T029)

Added 2026-12-14 so the `tasks.md` deferrals cite a decision; it records what the batch
already decided, not a new choice.

**Decision**: (a) No interactive trust prompt: the `Prompt` policy stays deny-equivalent
(T027). (b) No second trust check inside `execute_host_lifecycle_phase`; the gate stays at the
`execute_initialize_command` call site (T029).

**Rationale**: (a) spec.md Assumptions and FR-005; "Verified non-goals" below. (b) The T012
audit below found one workspace-sourced host-shell site, gated at its call site on both `up`
paths; an inner check would be defense in depth only.

## T012 audit (2026-12-12) — host-shell call sites

Re-checked production call sites against `internal/workspace-trust-audit.md`.

- The only workspace-sourced host shell on the consumer CLI is `initializeCommand`, and both the single-container and compose `up` paths call `execute_initialize_command`, which calls `enforce_host_trust` unless the effective command is an owner-authored user-data profile fragment (FR-020a).
- `build`, `set-up`, `run-user-commands`, `exec`, `down`, `read-configuration`, and `doctor` do not exec workspace-sourced host shell.
- Production dotfiles install is `execute_dotfiles_in_container`. `HostTrustSource::WorkspaceSourced` stays a library hook for a future host-side path; this batch does not add one.
- `DEACON_NO_PROMPT` is applied in `resolve_policy` only after explicit `--trust-workspace` / `--trust-workspace-persist`. FR-020a never reaches that function, so the env var does not deny an owner-authored profile hook. Both interactions are now documented on `deacon_no_prompt_env` and covered by `resolve_policy_trust_flags_beat_no_prompt` plus `trust_check_honors_allowlist_and_no_prompt`.
- No new ungated host-shell site was added in this batch.

## Deviations (T026)

- `deacon trust check` shipped with list/revoke. The contract marks it optional.
- `SecretsCollection::load_from_files` still fills only its private registry. `up` publishes into the process registry via `register_into` when redaction is enabled. `read-configuration` keeps echoing substituted secrets-file values; `integration_override_secrets_cli` asserts that, so this batch does not redact that stdout.
- `~/.docker/config.json` passwords are now registered with the global redaction registry. The function's own comment already claimed that and the code did not.
- OCI layer extraction rejects parent-directory entries and symlink targets that are absolute or contain `..`, instead of only documenting the `tar` crate's skip behavior. The existing truncated-layer test matches the substring `tar archive`, so the unpack error text keeps those words.
- Explicit host-CA bundle paths that are not absolute fail before the read.
- No new nextest binary. Coverage was added to `integration_trust`.
- T027–T029 stay deferred and unchecked.
- The first `make test-nextest-fast` failed on `a_failed_extraction_publishes_nothing` because of the error-text change above. That failure was introduced here. The final rerun, after `trust_revoke_then_up_denies_initialize_command`, was 3813 passed, 28 skipped.

## Verified non-goals (this batch)

- Interactive trust prompts (`Prompt` policy stays deny-equivalent).
- Workspace-controlled CA/browser/profile.
- TLS verification weakening.
- Tag/publish / production credentials.
- Full batch 06 browser UX.

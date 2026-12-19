# Research: 020 Parity Authority Refresh and Runtime Correctness

**Date**: 2026-12-12  
**Branch**: `cursor/020-parity-authority-refresh-d3d3`  
**Base**: `origin/main` @ `b191862` (includes spec 019)

## Decision 1 — Oracle pin: inspect then prefer current latest

**Context**: `parity/oracle.json` pins `@devcontainers/cli@0.89.0`. Issue #791 (weekly, non-gating) reports npm latest **0.92.0** (confirmed via `npm view` on 2026-12-12). Spec pin `c95ffeed` matches upstream HEAD per #791 body. `parity/SPEC_STATUS.md` header still says compared against **0.87.0** — stale vs both oracle.json and ledger.

**Decision**: Follow clarify default — inspect `v0.89.0...v0.92.0` changelog/diff; **bump to current npm latest (0.92.0) unless review finds release-blocking unknown surface that cannot be adjudicated in-batch**. Spec pin stays `c95ffeed` unless document sha256 drift is behavioral. Rebaseline every diverging live-differential against the **installed** oracle. If hold is chosen, document rationale and leave #791 open.

**Alternatives rejected**: Silent stay on 0.89.0 without inspection; auto-bump without adjudication; rebuilding retired conformance layers.

### Decision 1 amendment (2026-12-13, implement)

Inspected `CHANGELOG.md` on `devcontainers/cli` for `v0.89.0`…`v0.92.0`. npm `latest` was still **0.92.0** (`npm view @devcontainers/cli version`, and `./scripts/parity/check-pinned-authorities.sh` before the bump, exit 10). No release newer than 0.92.0.

| Version | Consumer-visible change | Adjudication |
|---------|-------------------------|--------------|
| 0.90.0 | `tag@digest` registry inspection fix ([#1311](https://github.com/devcontainers/cli/pull/1311)); install-script symlink ([#1244](https://github.com/devcontainers/cli/pull/1244)); dependency bumps | Narrow image-ref fix. Not release-blocking. Install script is not deacon's runtime. |
| 0.91.0 | `--docker-arg` ([#1304](https://github.com/devcontainers/cli/pull/1304)); OCI auth lookup diagnostics on failed `up` ([#1361](https://github.com/devcontainers/cli/pull/1361)) | Additive flag. Diagnostics extend the 0.89.0 auth-diagnostics surface. Not release-blocking. `--docker-arg` is **not** implemented in deacon; recorded as an omission in the mining report, not a silent pin hold. |
| 0.92.0 | Node.js 22 required ([#1365](https://github.com/devcontainers/cli/pull/1365)); dependency bumps | Environment requirement. Node v22.24.0 is present here. |

**Chosen pin: bump `parity/oracle.json` to 0.92.0.** Spec pin stays `c95ffeed` (`check-pinned-authorities.sh`: pinned commit is upstream HEAD, no document drift).

**Live differential: NOT-RUN.** No Docker or Podman binary in this environment. No existing case expectation was rewritten. Hermetic `fs-heavy` parity, including the new omit-paths cases, passed after the pin change.

### Decision 4 amendment (2026-12-13) — gap dispositions

| gap_id | source_checked | disposition | evidence | follow_up |
|--------|----------------|-------------|----------|-----------|
| omit-paths | yes (`templatesCLI/apply.ts`, `getBlob` in `containerCollectionsOCI.ts` at v0.92.0) | fixed | `--omit-paths` JSON array; `/*` directory prefix; unit test `test_apply_template_omit_paths`; parity `case-templates-apply-omit-paths` and its no-flag twin | none |
| inline-cache | yes (`containerFeatures.ts` pushes `--build-arg BUILDKIT_INLINE_CACHE=1` unless `isBuildxCacheToInline`) | fixed | `DockerfileGenerator::generate_build_args`; test `inline_cache_build_arg_is_omitted_when_cache_to_is_inline` | none |
| platform-env | yes (PR #1169; `imageMetadata.ts` builds `globalBuildxPlatformArgs` from daemon `buildPlatformInfo` / `targetPlatformInfo`) | deferred | `Dockerfile::base_image` still passes an empty map. Filling it from `std::env::consts` would be wrong on Docker Desktop (host OS ≠ build OS). No daemon here to measure a wiring. | [#812](https://github.com/get2knowio/deacon/issues/812) |
| feature_set_digest | yes (code search of `devcontainers/cli` for `featureSetDigest`: 0 hits) | fixed | Cache-metadata SHA-256 of the authored features object, included in `config_hash`. Public build JSON unchanged. Feature builds stay uncached because the digest does not cover `install.sh` bytes. Stale TODO removed. | none |
| timeout-notes | yes | narrowed | Knobs are `DEACON_OUTDATED_FETCH_TIMEOUT_SECONDS` (default 5s) and `DEACON_OUTDATED_FETCH_RETRIES` (default 2) in `commands/outdated.rs`; feature fetch is `FEATURE_FETCH_TIMEOUT` = 30s in `oci/fetcher.rs`; non-blocking lifecycle phases default to 300s (`container_lifecycle.rs`). No timeout was lengthened. Docs had no contradictory timeout table to rewrite; this row is the note. | none |

## Decision 2 — Rebaseline discipline

**Decision**: Per `docs/PARITY.md` / CLAUDE.md — measure first; never hand-edit expectations from memory; classify each difference (conformant / intentional / extension / bug); narrow allowlist entries only; wild bugs become cases before fixes. Hermetic/registry/docker lanes remain PR gates; live differential is nightly/`--profile parity`.

## Decision 3 — #480 mining bound

**Decision**: One consumer-facing batch (~tens of cases). Harvest from the **oracle-matching tag**. Prefer fixtures asserting artifacts/state/command execution. Omit feature-authoring and unsupported-platform cases with an explicit omission list (`contracts/mining-report.md`). Data-only — no new harness capabilities.

## Decision 4 — Named consumer gaps

| Gap | Current finding | Tentative disposition |
|-----|-----------------|------------------------|
| `templates apply --omit-paths` | Flag absent from CLI (`templates.rs`); ROADMAP open item 17 | **Implement** if reference behavior is clear and small; else defer with issue |
| BuildKit inline-cache hints | ROADMAP open; syntax directive landed #732 | Source-check reference; fix if trivial wire-up, else defer |
| buildx platform env vars | ROADMAP open | Same |
| `feature_set_digest` | Still `None` with stale TODO at `build/mod.rs` (~1769) despite Features installing | **Implement** digest of resolved feature set for JSON outcome, or omit field consistently with reference measurement |
| Timeout notes | `DEACON_OUTDATED_FETCH_TIMEOUT_SECONDS` etc.; docs may be stale | Align docs/ledger notes with actual knobs; no silent lengthening of timeouts to hide flakes |

Final disposition lands in ledger rows during implement.

## Decision 5 — #799 packaged matrix

**Context**: Issue text names 0.4.0; prompt/ledger require **v0.5.0** packaged artifact. Main already avoids pinning `--builder default` (`BuildKitOptions` only passes `--builder` when configured; #595/#606 lineage; buildx-less paths #787/#789).

**Decision**: Evidence matrix on `v0.5.0` release asset: non-default context, explicit builder, remote daemon, buildx-less/`--buildkit never`. NOT-RUN when env missing. Confirm candidate/`main` separately if package fails. Do **not** recreate #606.

## Decision 6 — #723 / #785 flakes

**#723**: Intermittent Podman `conmon bytes ""` during compose lifecycle smoke; contention and not-running hypotheses refuted; diagnostics on failure exist; never local-repro in issue history.

**#785**: `down --all` vs `--rm` auto-removal; `CliRuntime::run_removal` retries 7×1s on "already in progress"; test uses `docker run -d --rm`.

**Decision**: Stress with recorded isolated + full-suite runs. Prefer product fix that treats confirmed absence after concurrent removal as success (aligned with reference destroy-wait intent) and/or stop using `--rm` in the stale fixture **without** weakening unrelated assertions. No global retry. Scenario before product fix. Credible non-reproduction is an acceptable disposition with dossier.

## Decision 7 — Lifecycle safety (task 11)

**Decision**: Prefer extending existing smoke/integration coverage (Compose profiles already have `parity/cases/profiles.json`; identity/cleanup via label sweeps and `DockerWorkspace`) over new frameworks. Assert foreign resources survive teardown. Cancellation/timeout paths: verify exit nonzero and no cross-workspace deletion.

## Decision 8 — Out of scope

- Rebuilding conformance/certification crates  
- Feature authoring surfaces  
- Tagging/publishing/`v0.5.1` or 1.0 release  
- Broad Podman GPU / Windows Job Object work from #30 (track only unless blocking task 09)  
- Contacting users

## Verified anchors (pre-implement)

| Anchor | Location |
|--------|----------|
| Oracle pin | `parity/oracle.json` → `0.92.0` (bumped 2026-12-13; was `0.89.0`) |
| Stale header | `parity/SPEC_STATUS.md` comparison header now names `0.92.0`. Historical rows still cite the oracle they were measured against. |
| npm latest | `0.92.0` (re-measured 2026-12-13) |
| Builder opt-in | `crates/core/src/build/buildkit.rs` `BuildKitOptions.builder` |
| Removal retry | `crates/core/src/docker.rs` `run_removal` ~3003 |
| Down flake test | `crates/deacon/tests/smoke_down.rs` `test_down_all_sweeps_stale_by_local_folder` |
| Conmon flake test | `crates/deacon/tests/smoke_compose_override_command.rs` |
| feature_set_digest | `crates/deacon/src/commands/build/mod.rs` ~1769 |
| Ledger tasks | `docs/readiness/LEDGER.md` rows 06–09, 11 |

## Explore follow-up (2026-12-12)

Seam maps from parallel Explore agents (read-only):

- Parity/pins/gaps: incorporated above; also `docs/PARITY.md:31–32,326`, `oracle.rs` embedded-pin test ~290 must move with any bump; `dockerfile_utils` has `global_buildx_args` but call sites pass empty maps; `lifecycle.rs` `ExecutionContext.timeout` still a non-enforced placeholder (distinct from 300s non-blocking).
- Runtime: `/cursor/stores/bc-01a26af7-f861-7579-9f0d-bfe6dd12587e/internal/runtime-correctness/spec-020-seam-map.md` — `down.rs` already has `is_already_gone` / `stop_tolerating_teardown_race`; `smoke_down` also has `down_wins_a_race_with_a_concurrent_removal`.

# Deacon readiness ledger

Living evidence ledger for the "Before We Announce" readiness plan: 38 tasks
(`01`–`38`) and 12 final gates (`G01`–`G12`). **This file is the shared authority.**
Later batches update rows **in place**; do not fork a second ledger.

- Seeded by: spec [`018-release-baseline`](../../specs/018-release-baseline/spec.md)
  (batch 01), measured 2026-12-12.
- Schema: [`contracts/readiness-ledger.md`](../../specs/018-release-baseline/contracts/readiness-ledger.md);
  entities: [`data-model.md`](../../specs/018-release-baseline/data-model.md).
- IDs are readiness-plan identifiers, **not** spec directory numbers (`specs/0NN-*`).

## Rules

- **Status vocabulary:** `not-started` | `in-progress` | `in-review` | `verified` | `deferred`.
- **Result vocabulary:** `pass` | `fail` | `skip` | `NOT-RUN`.
- `verified` requires a non-empty command, environment and `pass` result. A test that was
  not run is `NOT-RUN`, never `pass`. Missing hardware or access is `NOT-RUN`.
- `deferred` on a P0 row requires owner approval recorded in the row.
- A green **parity nightly** (`parity.yml`) does **not** mark CI-wide status or `G01` verified.
  Parity success is one input to `G04` only.
- Roadmap prose (`docs/ROADMAP_TO_1.0.md`) and design history (specs `004`–`017`) are **not**
  gate evidence.
- No tag, GitHub Release, user contact or public advisory is made without explicit owner approval.

## Baseline snapshot (measured 2026-12-12)

| Field | Value |
|-------|-------|
| Base commit (`main`) | `18fe9e9d2cfedc780eb381e6d99c7d76b3232f63` (`build(deps): bump nix from 0.31.3 to 0.32.0 (#805)`) |
| Latest stable tag | `v0.5.0` → commit `da0e6669487de84a36ff0cf17d39b6db894dd465` (annotated tag object `42e7f88fe30e39e7e58e05d439be8e9a6222feda`), published 2026-11-28 (not a prerelease) |
| Commits on `main` since `v0.5.0` | 11 |
| Crate versions / toolchain | `deacon` and `deacon-core` `0.5.0`; MSRV `1.95`; edition `2024` |
| Failing CI run | [`CI` run 48904886457](https://github.com/get2knowio/deacon/actions/runs/48904886457) — `schedule`, conclusion `failure`, head `18fe9e9`. Only the `security` (cargo deny) job runs on `schedule`; every other CI job is `if: github.event_name != 'schedule'` and therefore **skipped**, so that run says nothing about lint/test/MSRV. |
| Preceding scheduled CI runs | 2026-12-10, 12-09, 12-08, 12-07 all `failure` at the same head SHA |
| Parity nightlies | Latest three (`parity.yml`) `success` — [2026-12-11](https://github.com/get2knowio/deacon/actions/runs/48882195172), 12-10, 12-09. **Not** evidence of CI-wide green. |
| Parity ledger (as reported by the vision, not re-measured here) | 253 recorded behaviors in `parity/SPEC_STATUS.md`; the vision reported oracle pin `0.89.0`; live `parity/oracle.json` is `0.92.0` (task 06); spec pin `c95ffeed`. |
| `deny.toml` | `advisories.version = 2`, `yanked = "deny"`, no `ignore` entries (unchanged by this batch) |
| Release workflow | `release.yml` `verify` job had no `cargo deny` / MSRV step at baseline; this batch adds `cargo deny check` |

### Known issues referenced by the plan (anchors, not re-verified here)

[#791](https://github.com/get2knowio/deacon/issues/791) (pinned authority drift, open),
[#480](https://github.com/get2knowio/deacon/issues/480) (upstream fixture mining),
[#799](https://github.com/get2knowio/deacon/issues/799) (non-default Docker contexts),
[#723](https://github.com/get2knowio/deacon/issues/723) (Podman exec flake),
[#785](https://github.com/get2knowio/deacon/issues/785) (concurrent container-removal flake on `down --all`),
[#30](https://github.com/get2knowio/deacon/issues/30) (Podman gaps),
[#74](https://github.com/get2knowio/deacon/issues/74) (example scripts blocked),
[#198](https://github.com/get2knowio/deacon/issues/198) (settings CLI),
[#186](https://github.com/get2knowio/deacon/issues/186), [#189](https://github.com/get2knowio/deacon/issues/189)–[#194](https://github.com/get2knowio/deacon/issues/194) (auto-forward).
No new GitHub issues were filed by batch 01 (no duplicates of vision tasks).

## Task 01 / G01 remediation record (dependency vulnerabilities)

Findings at baseline (identical at `main` `18fe9e9` and at `v0.5.0`; all are **runtime**
dependencies of the shipped `deacon` / `deacon-core`, none dev-only):

| Finding | Package | Locked before | Locked after | Status |
|---------|---------|---------------|--------------|--------|
| RUSTSEC-2026-0649 (`RawValue` from map skips validation) | `serde_json` | 1.0.154 | 1.0.157 | remediated |
| RUSTSEC-2026-0650 (stack overflow parsing untrusted `Value`) | `serde_json` | 1.0.154 | 1.0.157 | remediated |
| RUSTSEC-2026-0659 (non-UTF-8 error on `bool` map key) | `serde_json` | 1.0.154 | 1.0.157 | remediated |
| yanked | `serde` | 1.0.229 | 1.0.230 | remediated |
| yanked | `serde_core` | 1.0.229 | 1.0.230 | remediated |
| yanked | `serde_derive` | 1.0.229 | 1.0.230 | remediated |
| yanked | `pin-project-lite` | 0.2.17 | 0.2.19 | remediated |

- Command: `cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite`
  (lockfile only; 5 packages, 10 insertions / 10 deletions, no manifest change, no `deny.toml` change).
- No advisory ignores and no `yanked` downgrade were introduced.

Verification evidence (environment: Linux x86_64 dev VM, rustc 1.100.1 stable, cargo-deny 0.22.3;
MSRV leg rustc 1.95.0). Working tree on top of base `18fe9e9`.

**Commit SHA:** pending the squash-merge commit on `main` (PR branch tip at review time was
`9fce5f4c54e9287f695de4fe865c0d499151848a` on `cursor/018-release-baseline-cdb2`; that SHA will
not survive squash merge + branch deletion — update this field and the Task 01 / 28 / G01
Commit/tag cells to the merge commit after merge).

| Check | Command | Result |
|-------|---------|--------|
| Advisory/yank gate | `cargo deny check` | pass (`advisories ok, bans ok, licenses ok, sources ok`) |
| Format | `cargo fmt --all && cargo fmt --all -- --check` | pass |
| Lint | `cargo clippy --all-targets --all-features -- -D warnings` | pass (exit 0; pre-existing cargo manifest notes did not fail `-D warnings`) |
| MSRV locked check | `CARGO_TARGET_DIR=/tmp/msrv-target cargo +1.95 check --workspace --all-targets --all-features --locked` | pass (rustc 1.95.0) |
| Fast tests | `make test-nextest-fast` | pass — 3792 passed, 28 skipped, 44s |
| Full suite | `make test-nextest` (profile `full`, fail-fast) | fail — stopped on the timeouts below. A follow-up `cargo nextest run --profile full --no-fail-fast` ran every selected test: **4151 passed, 1 failed, 5 timed out, 34 skipped** (723s). Failures are pre-existing and unrelated to the lockfile bump (see Limitations). |
| Release gate | `make release-check` | NOT-RUN — it repeats fmt, clippy, and the same `full` nextest profile, which already failed for the reasons below |

Remaining for `verified`: run `CI` (`security`, `lint`, `msrv`, `test-*`) on the merged remediation
commit; the scheduled run must also go green after merge.

Full-suite failures on this VM (not introduced by the lockfile bump; no product code changed):

- `deacon::integration_auto_forward compose_service_port_is_forwarded` fails in isolation
  (~33s). `up --auto-forward` succeeds and the registry binds `db:5432`, but the in-container
  `nc` relay returns no bytes (`curl` to `127.0.0.1:5432` times out). Reproduced outside the
  suite against alpine 3.18. Not a serde/pin-project change.
- Five host-shell probe tests hit the `full` profile's 90s `slow-timeout` only while the
  daemon is saturated. Run alone they pass in under a second:
  `env_probe::tests::test_caching_behavior`,
  `env_probe::tests::test_different_modes_cache_separately`,
  `integration_env_probe_env_capture::test_path_capture_in_probed_environment`,
  `integration_env_probe_remote::test_remote_env_precedence_over_probed`,
  `integration_env_probe_user::test_environment_probing_error_handling`.
  `probe_environment` skips this path when `CI` is set (GitHub Actions). `dev-fast` does not
  select these tests. The 10s in-process timeout then `join`s the shell thread, so a stalled
  `bash -i` holds the test until nextest kills it.

## Patch recommendation for the published Latest release

| Field | Value |
|-------|-------|
| Affected tag | `v0.5.0` — **affected**. Its `Cargo.lock` pins the same five packages at the same versions as the baseline `main` (measured: `cargo deny check advisories` on an extracted `v0.5.0` tree fails with the same three advisories and four yanks). |
| Timeline note | The advisories (dated 2026-12-06 per research) post-date the 2026-11-28 release: the tag was clean at publish time, but the distributed binaries and `cargo install --locked` from the tag now carry the vulnerable/yanked pins. |
| Proposed version | `v0.5.1` |
| Decision | **GO** |
| Rationale | Minimal, lockfile-only, semver-compatible remediation with no behavior change; users of the Latest release have no fixed binary otherwise. Independent of the 1.0 timeline. |
| Lock delta | `serde_json` 1.0.154→1.0.157; `serde`/`serde_core`/`serde_derive` 1.0.229→1.0.230; `pin-project-lite` 0.2.17→0.2.19 |
| **publish_authorized** | **false** — tag creation, GitHub Release and any public advisory require explicit owner approval |
| Owner steps (manual) | Recreate or cherry-pick **both** the lockfile delta **and** the `release.yml` / `ci.yml` deny-gate changes (verify checkout ref + pinned `cargo-deny@0.22.3`) onto a release branch from `v0.5.0` (a lockfile-only cherry-pick would tag a tree whose `release.yml` still lacks `cargo deny check`). Bump crate versions in all four spots (see `CLAUDE.md` Release Process). Re-run the verify list above, and run `cargo deny check` by hand on the exact tagged tree before pushing the tag. Then the owner tags `v0.5.1` and decides on advisory text. |

## Security support policy reconciliation

`SECURITY.md` now reads (mirrors `SupportPolicyEntry` in `data-model.md`):

| Version line | Security supported |
|--------------|--------------------|
| `main` | yes (active development) |
| `1.0.x` | yes (once cut) |
| Latest published `0.x` (until `1.0.0`) | yes — urgent security fixes only |
| Older, non-Latest `0.x` | no — upgrade to the Latest release |
| Any `0.x` after `1.0.0` is published | no — upgrade to supported `1.0.x` |

## Platform matrix — **hypotheses, not verification**

Taken from the vision's proposed scope. This table is not evidence and does not
mark anything `pass`. Dated cells are in [PLATFORM_MATRIX.md](PLATFORM_MATRIX.md)
(measured 2026-12-13): every runtime cell is `NOT-RUN`. A cargo CI job is not a
packaged-binary pass. Native evidence stays with tasks 08, 10, 25, and 26.

| Platform / runtime | Hypothesis | Evidence today |
|--------------------|------------|----------------|
| Linux x64 + Docker | proposed **primary** | NOT-RUN on a packaged binary. Cargo integration CI is non-qualifying. See the matrix. |
| macOS ARM64 + Docker | proposed **primary** | NOT-RUN. `macos-15` dev-fast does not start Docker. See the matrix. |
| Linux rootless Podman | primary where qualified | NOT-RUN. Cargo `test-podman` is non-qualifying. See the matrix. |
| Linux ARM64 | qualify | no native run recorded — NOT-RUN |
| macOS Intel | qualify | no native run recorded — NOT-RUN |
| Windows x64 / WSL2 | qualify | CI `test-fast` on `windows-latest` (`dev-fast`, no Docker); runtime NOT-RUN |
| Windows ARM64 | qualify | no native run recorded — NOT-RUN |
| macOS Podman | separately qualify | NOT-RUN |
| Windows Podman | preview | Preview only. The nightly is cargo, image-only, and non-required. Not a pass. See the matrix. |

## Completed specs `004`–`017` — design history, not gate proof

Each has a `plan.md` under `specs/`. They record what was designed/shipped, **not** that any
announcement gate is verified.

`004-mergedconfig-metadata`, `005-compose-mount-env`, `006-align-workspace-mounts`,
`007-up-build-parity`, `008-up-lifecycle-hooks`, `009-complete-feature-support`,
`010-remove-feature-authoring`, `011-update-readme-scope`, `012-fix-lifecycle-formats`,
`013-fix-merge-rules`, `014-named-config-search`, `015-auto-forward-ports`,
`016-host-ca-injection`, `017-user-profiles`. (`018-release-baseline` is this batch.)

## Task 13 planning — release-commit gate checklist

Goal: the designated release commit is gated on **all** of the following before a tag is cut.
Execution belongs to batch 04 (release integrity) and batch 09 (qualification); this table maps
what exists today against gaps. Status of task 13 stays `not-started`.

| Gate input | Exists today | Gap |
|------------|--------------|-----|
| Security (`cargo deny`) | `ci.yml` `security` (PR/push + daily 07:00 UTC); `release.yml` `verify` **now** runs `cargo deny check` (this batch) | Daily schedule failure does not block a tag by itself; need required-check / tag-ruleset coupling (task 31) |
| MSRV 1.95 locked check | `ci.yml` `msrv` | `release.yml` `verify` has no MSRV step |
| Fmt / clippy | `ci.yml` `lint`; `release.yml` `verify` (clippy without `--all-features`) | Align release clippy flags with the CI gate (`--all-features`) |
| Cross-platform tests | `ci.yml` `test-fast` on ubuntu / macos-15 / windows (`dev-fast`) | Release `verify` runs Linux only; no Linux ARM64 / macOS Intel / Windows ARM64 native runs |
| Real runtime integration | `ci.yml` `test-integration` (Docker), `test-podman` | Not part of release `verify`; macOS/Windows runtime NOT-RUN |
| Pinned differential parity | `release.yml` `verify` runs `parity_hermetic` / `parity_registry` / `parity_docker` | — |
| Live differential parity vs oracle | `parity.yml` nightly (gates nothing) | Needs a pre-tag review against the **exact** release commit; pin reconciliation (task 06 / #791) |
| Packaged artifacts | `release.yml` `build` (8 targets, `.sha256`, SPDX SBOM), `checksums`, `provenance`, draft `create-release`, `validate-release`, `promote-release` (task 12) | Live promote of a new tag is owner-gated (`publish_authorized=false`). Provenance download failure fails the job. Native smoke of every packaged binary remains NOT RUN. |

## Task 14 planning — stable consumer CLI contract and RC qualification

**Contract surface (stability promise at 1.0)** — consumer commands only (feature/template
authoring is permanently out of scope): `up`, `down`, `exec`, `build`, `read-configuration`,
`run-user-commands`, `set-up`, `upgrade`, `outdated`, `templates apply`/`pull` where shipped,
`config substitute`, `doctor`. For each, the 1.0 promise must cover:

1. **Commands and flags** — names, aliases, env-var equivalents (`DEACON_*` via clap `env=`), precedence (flag > env > default).
2. **JSON output** — key names, presence/null semantics, ordering; stdout carries exactly one JSON document, logs and diagnostics on stderr.
3. **Exit codes** — per command and per output mode (never gated on one mode).
4. **Configuration** — `devcontainer.json` discovery, `extends`, merge/override/profile layering, unknown-field preservation.
5. **State and identity** — container identity labels, lifecycle markers, lockfile, trusted-workspace store, env-probe cache layout.
6. **Trust behavior** — workspace-trust gate semantics and `DEACON_NO_PROMPT` fail-closed behavior.

**RC qualification requirements:** `v1.0.0-rc.1` (or later RC) cut from a release commit that
passes the task 13 checklist; platform support tiers published with evidence (task 25); contract
surface above documented and covered by tests; exceptions and intentional divergences recorded in
parity data; **owner approval is required before a stable `v1.0.0`**.

**Coordination:** contract finalization with batch 03 (parity/runtime correctness), batch 04
(release integrity), batch 06 (CLI / agent experience: tasks 15–17, 19, 21–22). Status of task 14
stays `not-started`.

## Tasks 01–38

Columns: `Pri` priority from the vision; `Commit/tag`, `Command`, `Environment`, `Result` are
filled when evidence exists. Batch = workstream that owns execution.

| ID | Title | Pri | Batch | Status | Commit/tag | Command | Environment | Result | Links | Limitations / notes |
|----|-------|-----|-------|--------|------------|---------|-------------|--------|-------|---------------------|
| 01 | Remediate current dependency vulnerabilities (RUSTSEC-2026-0649/0650/0659; yanked pin-project-lite, serde, serde_core, serde_derive); assess v0.5.0 exposure and urgent patch need | P0 | 01 | in-review | pending squash-merge commit on `main` (PR tip was `9fce5f4`; see remediation record) | `cargo deny check` (+ fmt, clippy `--all-features`, MSRV locked, `make test-nextest-fast`; full suite separately) | Linux x86_64 VM, rustc 1.100.1 / 1.95.0, cargo-deny 0.22.3 | pass (deny/fmt/clippy/msrv/fast); fail (full nextest on this VM — 1 pre-existing + 5 timeouts, see record) | [CI failure](https://github.com/get2knowio/deacon/actions/runs/48904886457); [PR #810 CI green](https://github.com/get2knowio/deacon/pull/810) | `verified` pending merge commit + post-merge scheduled `security` green. Full-suite fail is pre-existing, not a dependency-gate failure. Patch decision GO `v0.5.1`, `publish_authorized=false` |
| 02 | Audit workspace trust across initializeCommand, host hooks, dotfiles, extends, overlays, profiles and every invocation path; distinguish consent from sandboxing | P0 | 02 | in-review | pending commit on `cursor/019-workspace-trust-secrets-cdb2` (parent owns git) | `make test-nextest-fast` (3813 passed, 28 skipped); `cargo nextest run -E 'binary(=integration_trust)'` (10 passed, including revoke-then-up) | Linux x86_64, rustc 1.100.1, Docker 29.1.3 | pass | `SECURITY.md` workspace-trust section; `specs/019-workspace-trust-secrets/research.md` T012 audit | Consent authorizes host `initializeCommand` only (documented; not a sandbox). Dotfiles install is in-container. FR-020a profile bypass and interactive prompt (T027) unchanged. `execute_host_lifecycle_phase` still has no inner trust check (T029). |
| 03 | Audit secrets and credentials: OCI auth, lifecycle and BuildKit secrets, metadata, logs, JSON, files, doctor bundles; negative tests with synthetic secrets | P0 | 02 | in-review | pending commit on `cursor/019-workspace-trust-secrets-cdb2` (parent owns git) | `cargo nextest run -E 'binary(=integration_up_secrets_redaction)'` (2 passed); unit `load_from_env_registers_*`, `load_from_docker_config_registers_password_for_redaction` | Linux x86_64, rustc 1.100.1, Docker 29.1.3 | pass (lifecycle host surfaces + registry env/docker-config registration). Build-secret docker binary and live private-registry e2e NOT RUN here | `crates/deacon/tests/integration_up_secrets_redaction.rs`; `crates/core/src/oci/auth.rs` | Synthetic token `topsecret_marker_9f3a2b` absent from `up` stderr and stdout JSON; same token visible inside the container. `--no-redact` still surfaces it. `read-configuration` still echoes substituted secrets-file values (existing contract). Secrets shorter than 8 characters stay unredacted. Full MITM / private-registry e2e is T028. |
| 04 | Harden installer: fail closed on missing checksum tools / malformed or mismatched digests, verify provenance, safe temp/extraction, atomic replacement, preserve previous binary on failure | P0 | 04 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | `bash scripts/tests/install/run.sh` (28 installer assertions, 14 release-script assertions, workflow structure assertion) | Linux x86_64, bash, sha256sum + shasum, no pwsh | pass (hermetic). PowerShell execution NOT RUN. Native macOS/Windows install NOT RUN | `scripts/install.sh`; `scripts/tests/install/run.sh`; `specs/021-release-integrity/contracts/installer-verification.md` | Missing checksum tool, malformed digest, ambiguous basename, `..` member, and absolute member all exit non-zero. Mismatch and the after-backup failpoint leave the previous binary runnable. `DEACON_REQUIRE_ATTESTATION=true` fails closed. |
| 05 | Qualify macOS and Windows executable trust; decide signing/notarization and honest unsigned distribution policy; remove automatic quarantine bypass | P0 | 04 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | harness quarantine grep; `gh attestation verify deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz --repo get2knowio/deacon` (exit 0) | Linux x86_64, gh 2.105.0. No macOS desktop, no Windows desktop, no signing certificates | pass for quarantine removal and v0.5.0 attestation verify. Notarization NOT RUN. Authenticode NOT RUN. Gatekeeper/SmartScreen UX NOT RUN | `specs/021-release-integrity/contracts/signing-decision.md`; `SECURITY.md` | Ad-hoc `codesign -s -` remains in `release.yml` and is documented as non-identity, not notarization. No certificates were purchased or stored. |
| 06 | Refresh pinned authorities deliberately (oracle 0.89.0 vs 0.92.0 drift report; spec `c95ffeed`); rebaseline and adjudicate each change | P0 | 03 | in-review | PR [#814](https://github.com/get2knowio/deacon/pull/814) on `cursor/020-parity-authority-refresh-d3d3` | `./scripts/parity/check-pinned-authorities.sh` (exit 10 before bump: npm latest 0.92.0, spec `c95ffeed` is HEAD); hermetic pass after pin. CI live-cert on `03e0cd8` ([run 49064555333](https://github.com/get2knowio/deacon/actions/runs/49064555333)): **75** case IDs diverged, all `ociAuthDiagnostics.authLookupBlocked{Kinds,Reasons}` missing empty arrays — product fix + pin record updated; parity.yml Node 22 | Linux x86_64, rustc 1.100.1, Node v22.24.0 | hermetic pass; live rebaseline pending post-fix live-cert | [#791](https://github.com/get2knowio/deacon/issues/791); `specs/020-parity-authority-refresh/contracts/pin-decision.md` | Pin stays 0.92.0. All 75 adjudicated follow-spec/fixed (emit empty kind/reason arrays; populate on blocked realm). #791 open until green live-cert. |
| 07 | Finish bounded consumer-side upstream fixture audit, especially real execution and artifacts; record exclusions and gaps | P0 | 03 | in-review | same working tree as task 06 | `cargo nextest run -E 'test(hermetic_group_fs_heavy)'` (includes `case-templates-apply-omit-paths` and its no-flag twin) | Linux x86_64, rustc 1.100.1, no daemon | pass for the two included artifact cases. Remainder of the 23-file harvest is omitted with reasons | [#480](https://github.com/get2knowio/deacon/issues/480); `specs/020-parity-authority-refresh/contracts/mining-report.md` | Harvested the 23 unmined `src/test/**/*.test.ts` files at oracle tag v0.92.0. Included 1 file / 2 cases (omit-paths artifact). Omitted 22 (authoring, platform, duplicate, needs-capability, or reference-internal). #480 stays open. Gap dispositions (omit-paths fixed, inline-cache fixed, feature_set_digest fixed, platform-env deferred, timeout notes narrowed) are in `research.md` Decision 4 amendment. |
| 08 | Qualify packaged binaries on nondefault Docker contexts, OrbStack, custom Buildx builders, remote daemons; verify v0.5.0 fix before closing stale issue | P0 | 03 | in-review | packaged asset `deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz` (tag `v0.5.0`); `deacon --version` → `deacon 0.5.0` | Downloaded the GitHub release asset and `sha256sum -c` (pass). Did not invoke `up`/`build`. | Linux x86_64 VM. `docker` and `podman` not installed. `DOCKER_HOST` and `DOCKER_CONTEXT` unset. No OrbStack, no remote daemon, no buildx | NOT-RUN for every matrix cell | [#799](https://github.com/get2knowio/deacon/issues/799) | Checksum `5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2`. Cells: nondefault-context NOT-RUN, explicit-builder NOT-RUN, remote-daemon NOT-RUN, buildx-less NOT-RUN. No claim that v0.5.0 fails or passes those cells. #606 was not reimplemented. #799 left open. |
| 09 | Stabilize intermittent Podman exec and concurrent-removal tests with root-cause evidence, not broad retries | P0 | 03 | in-review | same working tree as task 06 | #723 stress NOT-RUN (no podman). #785 docker stress NOT-RUN. Hermetic `removal_of_a_gone_container_succeeds_and_a_present_one_does_not` pass | Linux x86_64, rustc 1.100.1, no docker/podman | NOT-RUN for daemon stress; pass for the hermetic #785 contract | [#723](https://github.com/get2knowio/deacon/issues/723), [#785](https://github.com/get2knowio/deacon/issues/785); `specs/020-parity-authority-refresh/contracts/flake-dossier.md` | #723 left open (hypotheses already refuted in the issue; no retry added). #785: smoke fixture no longer uses `--rm`; `run_removal` still stops at 7 attempts (the reference's cap) and succeeds only when a follow-up inspect confirms the container is gone. No suite-wide retry. |
| 10 | Complete evidence-backed host/architecture/runtime/configuration matrix; native execution is not implied by cross compilation | P0 | 05 | in-review | `v0.5.0` gnu archive `5c43a38d…` / binary `e6eb8eaf…`, musl archive `bcd93552…` / binary `19a41cd7…`; tree `30d0579` | 2026-12-14: assets via `gh api …/releases/assets/<id>`, `sha256sum` matched `SHA256SUMS` by exact basename; `scripts/qualify/run-shapes.sh --runtime docker --bin <gnu>` and `--bin <musl>` (both exit 0). 2026-12-13: same script exit 2 (no runtime) | Ubuntu 24.04.5, Linux 6.18.44 x86_64, uid 0. Docker Engine 29.9.3 (containerd v2.4.2), buildx 0.39.0 (docker driver, BuildKit 0.34.2), Compose v5.7.1. No podman, macOS, Windows, WSL2, OrbStack, SELinux or remote daemon | pass for the three Linux x86_64 Docker Engine cells, `v0.5.0` gnu and musl (image, dockerfile+features, compose+features). NOT-RUN for every other primary cell (Podman, macOS Docker Desktop and OrbStack, Windows native, WSL2) | [PLATFORM_MATRIX.md](PLATFORM_MATRIX.md); [#30](https://github.com/get2knowio/deacon/issues/30); [#723](https://github.com/get2knowio/deacon/issues/723); [CI 49330109166](https://github.com/get2knowio/deacon/actions/runs/49330109166) | Pass qualifies `v0.5.0` (current Latest), not a 1.0 candidate. Each NOT-RUN primary cell carries a deferral reason and acceptance in the matrix; matching spec-022 deferral entries are pending. Podman lane reliability recorded (open #723 conmon flake; one-off `layer not known` on `main` run 49330109166). Cargo CI cited as non-qualifying. |
| 11 | Verify lifecycle, cancellation, hook timeouts, rebuild, signal/exit propagation, workspace identity and cleanup; never remove unrelated resources or user data | P0 | 03 | in-review | same working tree as task 06 | Audit of existing tests (docker execution NOT-RUN: no daemon). Named coverage: `up_lockfile_frozen.rs` (frozen lockfile), `up_compose_profiles.rs` / `integration_profiles.rs` (profiles), `integration_up_worktree_mounts.rs` (worktree), `integration_container_id_foreign.rs` (foreign container exec), `down.rs` comment + `test_down_all_sweeps_stale_by_local_folder` (sweep is by `devcontainer.local_folder`; unlabeled sidecars are not in the container sweep), `docker.rs` `resolve_exit_code_synthesizes_128_plus_signal_when_code_missing` and keepalive `trap TERM`, `up_lifecycle_recovery.rs` (interrupted run). `make test-nextest-fast` baseline 3824 passed includes these unit/hermetic tests | Linux x86_64, rustc 1.100.1, no docker/podman | pass for the hermetic/unit coverage already in the fast profile; NOT-RUN for live concurrent up/down/rebuild and foreign-volume teardown | | No new docker smoke was added that this environment cannot run. Timeouts were not lengthened (see task 07 notes). A container with no `devcontainer.local_folder` label is outside `down --all`'s container sweep (`down.rs`). |
| 12 | Stage releases as drafts; complete all eight assets plus checksums, SPDX SBOMs and attestations; validate, then publish; avoid clobbering published assets; coordinate Pages/tap | P0 | 04 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | `bash scripts/tests/install/run.sh` (includes `scripts/tests/release/test_release_scripts.sh` and `assert_workflow.py`) | Linux x86_64. No tag pushed. `gh` 2.105.0 used only to read v0.5.0 | pass (hermetic workflow graph, 8-file checksum gate, digest mismatch rejection, stable `make_latest=legacy`, prerelease `make_latest=false`). Live draft→promote NOT RUN | `.github/workflows/release.yml`; `scripts/release/`; `specs/021-release-integrity/contracts/release-promotion.md` | `create-release` uses `--draft --latest=false`. `deploy-pages` needs `promote-release`. Provenance has no warn-and-exit-0 path. `publish_authorized=false`. |
| 13 | Gate designated release commit on security, cross-platform tests, real runtime integration, pinned/live differential parity and actual packaged artifacts | P0 | 01 (plan) / 09 (exec) | not-started | | | | | | Planning content above; `release.yml` `verify` gained `cargo deny check` (this batch) |
| 14 | Define 1.0 stability promises for commands, flags, JSON, exit codes, config and state; qualify v1.0.0-rc.1 (or later RC), then stable only after owner approval | P0 | 01 (plan) / 09 (exec) | not-started | | | | | | Planning content above |
| 15 | Predictable noninteractive/CI operation: prompts, trust, output, browser behavior and exit status (mandatory for automation claims) | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | `cargo nextest run -E 'binary(=integration_automation)'` (6 passed: invalid config JSON for read-configuration, run-user-commands, build; `up` trust deny under `DEACON_NO_PROMPT=1`; `down --output json`; `exec` has no JSON envelope). Unit `auto_open_suppresses_os_default_in_ci_and_without_a_tty` | Linux x86_64, rustc 1.100.1. No docker/podman (`docker info` failed) | pass for hermetic headless JSON, trust-deny, and OS-default browser suppression. NOT-RUN: live daemon absent, openBrowser docker cases | `specs/023-cli-agent-polish/contracts/automation-output.md` | `CI` or non-TTY suppresses the OS-default opener only. An explicit `browser` program remains an opt-in (`should_auto_open`). Task 14 is not closed. |
| 16 | Stable machine-readable output, stdout/stderr separation, meaningful failures and exit codes (mandatory for automation claims) | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | same `integration_automation` run as task 15 (6 passed). `read-configuration` and `down --output json` now print one `outcome` document on failure as well as success | Linux x86_64, rustc 1.100.1. No daemon | pass for the hermetic JSON-on-failure paths. NOT-RUN: a live build/feature/pull failure against a daemon | `specs/023-cli-agent-polish/contracts/automation-output.md` | `exec` stays exit-code/signal only (`resolve_exit_code`, including `128+signal`). Inventory is not a 1.0 stability promise (task 14 stays not-started). |
| 17 | Machine-owner settings get/set/list/reset or equivalent, validated atomic writes; preserve layering, no workspace control | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | `cargo nextest run -E 'binary(=integration_settings)'` (4 passed, including parallel set). Unit `save_round_trips_and_preserves_extra`, `parallel_updates_leave_valid_json_and_both_keys`, `update_refuses_to_clobber_corrupt_file` | Linux x86_64, rustc 1.100.1 | pass | [#198](https://github.com/get2knowio/deacon/issues/198); `crates/core/src/settings.rs`; `crates/deacon/src/commands/settings.rs` | File is `{user_data}/settings.json` only. Writes use `fs2` flock plus temp and `rename`. Unknown keys and relative `hostCa`/`mergeConfig` fail. `extra` is preserved. Nested `profiles.*` set is deferred (T037). `reset --all` requires `--yes`. |
| 18 | Inspect and revoke persisted trusted workspace entries; safe concurrency and explicit consent | P1 | 02 | in-review | pending commit on `cursor/019-workspace-trust-secrets-cdb2` (parent owns git) | `cargo nextest run -p deacon --test integration_trust`; unit `concurrent_writers_leave_a_well_formed_store`, `revoke_*` | Linux x86_64, rustc 1.100.1 | pass | `deacon trust list\|revoke\|check`; `crates/core/src/trust.rs` | Store is `{user_data}/trusted_workspaces.json` (default `~/.deacon/`). Writes use advisory `fs2` flock plus a unique temp and `rename`. Revoke of a missing path is non-zero and does not rewrite the file. Corrupt store is not treated as allow-all. |
| 19 | Forwarder reliability: collisions, restart, stale daemon, interruption, loopback isolation and browser policy; reconcile implemented items | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | Unit `host_listener_binds_loopback_only`, `auto_open_suppresses_os_default_in_ci_and_without_a_tty`. Hermetic `forwarder_clean_drops_dead_markers_and_keeps_live_ones`. `cargo nextest run -E 'binary(=integration_auto_forward)'` NOT-RUN | Linux x86_64, rustc 1.100.1. `docker info` failed (no daemon) | pass for loopback bind, headless OS-default suppression, and stale-pid cleanup. NOT-RUN: the docker auto-forward suite (collision, reap, replace, openBrowser) | [#186](https://github.com/get2knowio/deacon/issues/186), [#189](https://github.com/get2knowio/deacon/issues/189)–[#194](https://github.com/get2knowio/deacon/issues/194); `specs/023-cli-agent-polish/research.md` Decision 5 | #189–#192 and #194 stay deferred. #193 narrowed (OS-default suppressed; explicit program is opt-in) and not closed because the docker cases were not re-run. #186 left open pending a comment; no new forwarder surface. |
| 20 | Corporate environment qualification: proxy, authenticated registries, host CA discovery, injected CA and failure modes; machine owner only | P1 | 02 | in-review | pending commit on `cursor/019-workspace-trust-secrets-cdb2` (parent owns git) | `cargo nextest run -E 'binary(=integration_host_ca_runtime) or binary(=integration_host_ca_build)'` (10 passed, including `workspace_config_cannot_enable_injection`); unit `explicit_bundle_relative_path_is_rejected`, `oci_layer_rejects_path_traversal` | Linux x86_64, rustc 1.100.1, Docker 29.1.3 | pass for shipped host-CA injection and machine-owner activation. NOT RUN: live MITM proxy, authenticated private-registry e2e, corporate proxy CONNECT, Docker credential helpers | `crates/deacon/tests/integration_host_ca_runtime.rs`, `integration_host_ca_build.rs` | Explicit host-CA paths must be absolute. OCI layer extract refuses `..` entries and absolute/`..` symlink targets. Credential helpers and disposable MITM remain T028. Gate G06 stays open until task 19 (batch 06) as well. |
| 21 | Safe inspection/cleanup of machine caches, lifecycle markers, forwarding registry and state; do not remove unrelated data | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | `cargo nextest run -E 'binary(=integration_clean)'` (4 passed: dry-run, owned cache delete, foreign file kept, lifecycle markers, stale vs live forwarder). Unit `symlink_cache_outside_user_data_is_refused` | Linux x86_64, rustc 1.100.1. No daemon (clean does not call one) | pass | `crates/deacon/src/commands/clean.rs`; `crates/core/src/cleanup.rs`; `specs/023-cli-agent-polish/contracts/state-cleanup.md` | Does not `docker rm` anything. Does not delete `settings.json` or `trusted_workspaces.json`. Default with no selector is a dry run. Markers live under `{user_data}/state/<hash>/` plus a legacy `.devcontainer-state` sweep. |
| 22 | Improve doctor context/socket/BuildKit/Compose diagnosis and redacted support bundles | P1 | 06 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | `cargo nextest run -E 'binary(=integration_doctor)'` (includes `doctor_json_includes_capability_probes_and_names_the_runtime` and `doctor_json_reports_the_selected_runtime_even_when_it_is_missing`). Unit `support_bundle_redacts_a_synthetic_secret`, `runtime_probe_skips_when_the_binary_is_missing_and_fails_when_the_daemon_does` | Linux x86_64, rustc 1.100.1. No docker/podman on PATH for the podman-missing case; docker probes record skip/fail rather than a fabricated pass | pass | `crates/core/src/doctor.rs`; `specs/023-cli-agent-polish/contracts/doctor-probes.md` | `doctor --json` adds a `probes` array (`runtime`, `context`, `socket`, `buildkit`, `compose`) with `pass`/`fail`/`skip`. A missing tool does not fail the command. Bundle redaction uses the caller registry; the synthetic-secret unit test asserts the token is absent from the zip. |
| 23 | Complete supported Homebrew tap/formula and version/digest updates, upgrade and rollback; test on macOS | P1 | 04 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | formula authored from v0.5.0 `SHA256SUMS`. `brew audit` / `brew test` NOT RUN | Linux x86_64. No Homebrew. Not macOS | NOT RUN for brew. Formula text is reviewable. Tap PR not opened and not merged | `specs/021-release-integrity/contracts/homebrew-deacon.rb`; `specs/021-release-integrity/contracts/distribution-channels.md` | Pins published v0.5.0 archives only. Owner must open the tap PR and must not merge it until they approve. Upgrade/rollback on macOS NOT RUN. |
| 24 | Provide native PowerShell install and evaluate WinGet/Scoop; at least one tested native Windows route | P1 | 04 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | static checks inside `bash scripts/tests/install/run.sh`. `pwsh -File scripts/tests/install/run.ps1` NOT RUN | Linux x86_64. `pwsh` not installed. No Windows runner in this session | `scripts/install.ps1` shipped. Execution NOT RUN. WinGet/Scoop evaluation recorded. No submission | `scripts/install.ps1`; `scripts/tests/install/run.ps1`; `specs/021-release-integrity/contracts/distribution-channels.md` | Native Windows route is the script, not a store package. Do not treat NOT RUN execution as a pass. |
| 25 | Publish support tiers with test evidence; distinguish distribution targets and runtime-qualified combinations, limitations and prerequisites | P1 | 05 | in-review | tree `30d0579`; packaged `v0.5.0` gnu `e6eb8eaf…` / musl `19a41cd7…` | Diff of `SUPPORT_TIERS.md` against `PLATFORM_MATRIX.md` after the 2026-12-14 `run-shapes.sh` runs (both exit 0) | Ubuntu 24.04.5, Linux 6.18.44 x86_64, uid 0. Docker Engine 29.9.3 (containerd v2.4.2), buildx 0.39.0 (docker driver, BuildKit 0.34.2), Compose v5.7.1. No podman, macOS, Windows, WSL2, OrbStack, SELinux or remote daemon | pass for Linux x86_64 + Docker Engine, tier Primary for `v0.5.0` only. NOT-RUN for every other combination (unverified, preview or unsupported as published) | [SUPPORT_TIERS.md](SUPPORT_TIERS.md); [PLATFORM_MATRIX.md](PLATFORM_MATRIX.md) | One host and one engine version. A new candidate inherits nothing until it re-runs the cells. Podman stays unverified (no packaged run; #723 open). Windows Podman preview, Podman GPU unsupported. README wording not changed here. |
| 26 | Qualify image, Dockerfile+Features, Compose+Features across supported Docker Engine/Desktop, OrbStack, rootless Podman/SELinux, remote contexts | P1 | 05 | in-review | packaged `v0.5.0` gnu `e6eb8eaf…` and musl `19a41cd7…`; script at tree `30d0579` | `scripts/qualify/run-shapes.sh --runtime docker --bin <gnu>` (2026-12-14T20:31:32Z) and `--bin <musl>` (20:32:05Z), both exit 0, `cleanup_errors` `[]`; before/after `docker ps -a`/`image ls -a`/`volume ls`/`network ls` diff | Ubuntu 24.04.5, Linux 6.18.44 x86_64, uid 0. Docker Engine 29.9.3 (containerd v2.4.2), buildx 0.39.0 (docker driver, BuildKit 0.34.2), Compose v5.7.1. No podman, macOS, Windows, WSL2, OrbStack, SELinux or remote daemon | pass on Docker Engine (all three shapes, both binaries). fail for the cleanup surface (each run left one `deacon_compose_<hash>-app:latest` image; removed by hand). NOT-RUN for Docker Desktop, OrbStack, rootless Podman, SELinux, remote contexts, custom builder | [PLATFORM_MATRIX.md](PLATFORM_MATRIX.md); [#30](https://github.com/get2knowio/deacon/issues/30); [#799](https://github.com/get2knowio/deacon/issues/799); [#723](https://github.com/get2knowio/deacon/issues/723) | `alpine:3.18` came from the local store (Docker Hub rate-limited this host; pulled via `mirror.gcr.io`). The leftover Compose image is a script gap being fixed separately. #799 stays open: no OrbStack cell. |
| 27 | Reconcile example inventory; complete or remove unfinished examples; self-cleaning canaries run on the actual release binary | P1 | 07 | in-review | `main` `30d0579` plus fixture fixes on `claude/readiness-qualification`; release-profile build SHA-256 `64528d1c…` (`deacon 0.5.0`) | Every `examples/*/*/exec.sh` (99), one at a time, `DEACON_BIN=<copied binary>`, 15-minute timeout, before/after Docker and `git status --ignored` snapshots; each fixed script re-run | Ubuntu 24.04.5, Linux 6.18.44 x86_64, uid 0. Docker Engine 29.9.3 (containerd v2.4.2), buildx 0.39.0 (docker driver, BuildKit 0.34.2), Compose v5.7.1. No podman, macOS, Windows, WSL2, OrbStack, SELinux or remote daemon. Network: `ghcr.io` manifests reachable, Feature blob host `pkg-containers.githubusercontent.com` and `dl-cdn.alpinelinux.org` refused by the proxy, Docker Hub 429 (needed images pulled via `mirror.gcr.io`) | pass for 87 canaries. fail (environment) for 10: 7 Feature-blob downloads, 2 `apk add`, 1 root-owned bind mount. NOT-RUN for 2 root-only scripts (exit 2). 0 deacon-bug failures. NOT-RUN for the packaged `v0.5.0` archive | [CANARY_STATUS.md](../../examples/CANARY_STATUS.md); [EXAMPLE_INVENTORY.md](EXAMPLE_INVENTORY.md); [#74](https://github.com/get2knowio/deacon/issues/74) | 29 fixture defects fixed (25 resource leaks, an over-broad image sweep in `build/duplicate-tags`, `cli/custom-container-name` lockstep, `up/compose-profiles`, a stale #322 assertion); 11 `exec.sh` made executable; 24 floating `devcontainers/base` tags pinned by digest-equal version tag. Binary is a cargo release build of `main`, not a published archive. New finding: `down` then `down --remove` leaves the stopped container (exit 0). #74 should stay open until the 12 env/NOT-RUN canaries run on an unrestricted non-root host. |
| 28 | Fix stale prerelease wording, hardcoded v0.2.0 latest URLs, Rust 1.82 badge vs 1.95 MSRV, oracle 0.87.0 vs actual pin, Windows Podman docs, Pages old RC, stale Notion and security policy; derive version facts | P1 | 07 | in-review | same working tree as task 27. Pins: MSRV `1.95`, edition `2024`, crate `0.5.0`, oracle `0.92.0`, stable tag `v0.5.0` (published 2026-11-28, not a prerelease) | `bash scripts/tests/doc-pins.sh` (exit 0). Unit `public_docs_do_not_advertise_retired_pins` | Ubuntu 24.04.5, rustc 1.100.1 | pass for the drift guard. Pages source updated; a Pages deploy was not run | `README.md`; `scripts/pages/index.html`; `docs/PARITY.md` already said `0.92.0`; `docs/ROADMAP_TO_1.0.md` labels `0.87.0` as historical; `SECURITY.md` links SUPPORT_TIERS | README no longer says only pre-release builds exist. Download URLs are `releases/download/v0.5.0/deacon-v0.5.0-…`. Notion was not rewritten; README points at `LEDGER.md` as the readiness record. Support wording stays Unverified. #810's earlier SECURITY table is unchanged in substance. |
| 29 | Migration guide from @devcontainers/cli: flags, config, lockfiles, identity, trust, CI, known differences and switching back | P1 | 07 | in-review | same working tree as task 27 | File review against `contracts/migration-guide.md` | Ubuntu 24.04.5. No side-by-side `devcontainer up` (no daemon) | doc present. Live config migration NOT-RUN | [MIGRATION.md](../MIGRATION.md); [SUPPORT_TIERS.md](SUPPORT_TIERS.md) | Does not claim Primary support. Does not close G09: representative configs were not executed against a daemon. |
| 30 | Generate command help/reference from Clap where practical; cover env flags, profile overlays, precedence, supported features and extensions | P1 | 07 | in-review | same working tree as task 27 | `make docs-cli-reference` (`scripts/docs/generate-cli-reference.sh`). Unit `cli_reference_lists_core_commands_and_precedence` | Ubuntu 24.04.5, rustc 1.100.1, clap 4.6 | pass. Reference contains `up`, `build`, `exec`, `down`, `read-configuration`, `doctor`, precedence, and `DEACON_LOG_LEVEL` | [CLI_REFERENCE.md](../CLI_REFERENCE.md); `crates/deacon/examples/generate_cli_reference.rs` | Precedence section is hand-written in the generator so regenerate keeps it. Not a second copy of the merge algorithm. |
| 31 | Hangar-style repository governance: protected branches/tags, CI permissions, SHA-pinned actions, disclosure, contribution; audit tracked state/artifacts and history for accidental public content | P1 | 07 | in-review | same working tree as task 27 | `gh api repos/get2knowio/deacon/branches/main/protection` (403); `gh api …/rulesets` (200, `[]`); workflow `uses:` inventory (88 tag pins, 0 SHAs); `git ls-files` of `.devcontainer-state`, `.maverick`, `.maverick-workspace.json`, `coverage/lcov.info` | Ubuntu 24.04.5, gh integration token | branch/tag protection NOT-RUN (403 / empty ruleset list is not proof). Action SHA pins fail, remediation deferred. Dependabot, cargo-deny, CodeQL, CONTRIBUTING, SECURITY disclosure pass by file inspection. Tracked clutter untracked in the index (`git rm --cached`), including `.maverick-workspace.json`; no confirmed secret | [GOVERNANCE.md](GOVERNANCE.md); [TRACKED_CONTENT_AUDIT.md](TRACKED_CONTENT_AUDIT.md) | No history rewrite. No rotation. No protection settings changed. `ci.yml`, `coverage.yml`, and `parity.yml` still have no top-level `permissions:` (recorded, not edited). |
| 32 | Reproducible benchmark against equivalent pinned upstream CLI (startup, read-configuration, exec, warm/cold up, cached build, peak memory, installed footprint); no unmeasured speed claims | P1 | 08 | not-started | | | | | | |
| 33 | Downstream Remo integration against pinned candidate using existing runtime-default spec; independent of Remo launch | P1 | 05 | in-review | Remo `55f8233abde29b8aa67c14b57dda8d9b93fedfa0`; Deacon pin `0.5.0` musl (archive `bcd93552…`, binary `19a41cd7…`) | `gh api` read of `ansible/roles/deacon/defaults/main.yml` and user_setup templates; `sha256sum` of the musl archive (matches pin); pinned binary `up --help` / `exec --help`; 2026-12-14: `scripts/qualify/run-shapes.sh --runtime docker --bin <pinned musl binary>` exit 0 | 2026-12-13: Ubuntu 24.04.5, Linux 6.12.115+ x86_64, no runtime. 2026-12-14: Linux 6.18.44 x86_64, Docker Engine 29.9.3. No Remo host either day. Remo not cloned and not modified | NOT-RUN for provision, attach/resume, rebuild, exec, nested runtime, cleanup, and trust. Pin digest matches. The pinned binary passed the three Docker shapes outside Remo | [REMO_DOWNSTREAM.md](REMO_DOWNSTREAM.md); [remo@55f8233](https://github.com/get2knowio/remo/commit/55f8233abde29b8aa67c14b57dda8d9b93fedfa0); [#793](https://github.com/get2knowio/deacon/issues/793) | No Remo announcement and no Remo PR. The shapes pass is evidence for the binary Remo installs, not for any Remo surface. Templates at HEAD do not pass `--trust-workspace-persist` (spec 035); the role comment still names that flag. #793 not taken. |
| 34 | Position as "Dev Containers, beyond the IDE": native Rust, automation, evidenced compatibility, security-conscious defaults, IDE-independent DX; consumer only, not a sandbox | P1 | 08 | not-started | | | | | | |
| 35 | Expand existing GitHub Pages site into a lightweight product site; release-specific install, compatibility, benchmarks, migration, docs | P1 | 08 | not-started | | | | | | |
| 36 | Prepare demo and seven article drafts using the actual candidate and sanitized output | P1 | 08 | not-started | | | | | | |
| 37 | Community entry point, Discussions/approved channel, issue templates, private vulnerability reporting, support and contributor process; wild bug becomes scenario | P1 | 08 | not-started | | | | | | |
| 38 | External preview with about 5–10 users across OS/runtimes and real configs, unaided install and migration; address material feedback, requalify, owner go/no-go | P1 | 09 | not-started | | | | | | |

## Final gates G01–G12

`Related tasks` is a planning aid for finding the evidence that should feed the gate; it is not
a claim that those tasks are complete.

| ID | Gate | Related tasks | Status | Commit/tag | Command | Environment | Result | Links | Limitations / notes |
|----|------|---------------|--------|------------|---------|-------------|--------|-------|---------------------|
| G01 | Dependency CI failures resolved; affected releases assessed and urgent patch decision documented | 01 | in-review | pending squash-merge commit on `main` (PR tip was `9fce5f4`) | `cargo deny check` (see remediation record) | Linux x86_64 VM, rustc 1.100.1 / 1.95.0, cargo-deny 0.22.3 | pass (deny gate + PR required CI); local full nextest fail pre-existing (see task 01) | [CI failure](https://github.com/get2knowio/deacon/actions/runs/48904886457); [PR #810](https://github.com/get2knowio/deacon/pull/810) | Assessment + decision recorded (v0.5.0 affected; GO `v0.5.1`; `publish_authorized=false`). `verified` requires post-merge `security` green. Parity nightly success is not used as evidence. |
| G02 | Reference CLI and spec pins reviewed/reconciled, with explicit rationale | 06 | in-review | PR [#814](https://github.com/get2knowio/deacon/pull/814) | `parity/oracle.json` is `0.92.0`; spec pin `c95ffeed` matches upstream HEAD. CI live-cert measured 75 `ociAuthDiagnostics` array divergences; pin record lists each case ID with follow-spec/fixed disposition; Node 22 in `parity.yml` | Linux x86_64 | pin decision + adjudication recorded; post-fix live-cert pending | [#791](https://github.com/get2knowio/deacon/issues/791); `specs/020-parity-authority-refresh/contracts/pin-decision.md` | Not `verified` until live-cert is green on the fix. #791 stays open. |
| G03 | No unresolved critical/high-impact security or correctness issues affecting supported configurations | 02, 03, 07, 09, 11 | in-review | see tasks 07, 09, 11 | Hermetic #785 contract pass; #723 NOT-RUN; lifecycle docker NOT-RUN | Linux x86_64, no daemon | NOT-RUN for daemon-backed correctness | [#723](https://github.com/get2knowio/deacon/issues/723), [#785](https://github.com/get2knowio/deacon/issues/785) | Not a claim that every critical issue is closed. #723 remains open. Platform-env wiring remains deferred. |
| G04 | Differential parity qualification passes against exact release; no unexplained or stale tolerances | 06, 07, 13 | in-review | see task 06 | Hermetic fs-heavy pass after the pin bump. CI live-cert on `03e0cd8` diverged on 75 cases (missing empty `authLookupBlocked*` arrays); product fix pending re-run | Linux x86_64 | pending post-fix live-cert | `parity/oracle.json` `0.92.0`; pin-decision.md | No tolerance was widened. Existing expectations were not edited. |
| G05 | Packaged binaries pass advertised platform/runtime qualification; untested variants clearly marked | 08, 10, 25, 26 | in-review | `v0.5.0` gnu archive `5c43a38d…` / binary `e6eb8eaf…`; musl archive `bcd93552…` / binary `19a41cd7…`; see tasks 10, 25, 26 | `scripts/qualify/run-shapes.sh --runtime docker` with each packaged binary (2026-12-14, exit 0); `sha256sum` against `SHA256SUMS` by basename; support-tier diff against the matrix | Ubuntu 24.04.5, Linux 6.18.44 x86_64, uid 0. Docker Engine 29.9.3 (containerd v2.4.2), buildx 0.39.0 (docker driver, BuildKit 0.34.2), Compose v5.7.1. No podman, macOS, Windows, WSL2, OrbStack, SELinux or remote daemon | pass for Linux x86_64 Docker Engine (`v0.5.0`, three shapes, gnu and musl). NOT-RUN for every other advertised combination | [PLATFORM_MATRIX.md](PLATFORM_MATRIX.md); [SUPPORT_TIERS.md](SUPPORT_TIERS.md); [#799](https://github.com/get2knowio/deacon/issues/799); [#723](https://github.com/get2knowio/deacon/issues/723) | Not verified: the gate needs every advertised combination, and Podman, macOS, Windows and WSL2 are NOT-RUN with recorded deferrals. The Linux Docker pass is for `v0.5.0`; a 1.0 candidate must re-run it. Cleanup surface is fail (one Compose image per run). No tag or publish. |
| G06 | Workspace trust, credential handling, CA injection and forwarding boundaries validated | 02, 03, 18, 19, 20 | not-started | | | | | | |
| G07 | Complete verifiable artifacts, SBOMs, checksums and provenance; atomic publication | 04, 05, 12 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | `bash scripts/tests/install/run.sh`; `gh attestation verify` on the v0.5.0 linux-gnu archive (exit 0) | Linux x86_64, gh 2.105.0. No new tag | hermetic pass; v0.5.0 attestation pass. Live promote of a new release NOT RUN | tasks 04, 05, 12 | Not `verified`. `publish_authorized=false`. Historical v0.5.0 already public; this batch does not republish it. |
| G08 | Supported install, upgrade and rollback paths work without silently bypassing platform protections | 04, 05, 23, 24 | in-review | pending commit on `cursor/021-release-integrity-ef08` (parent owns git) | `bash scripts/tests/install/run.sh` | Linux x86_64. pwsh NOT RUN. brew NOT RUN. No macOS/Windows desktop | hermetic installer pass, including preserve-on-failure and no quarantine strip. Native install/upgrade/rollback NOT RUN | tasks 04, 05, 23, 24 | Not `verified`. No automatic quarantine bypass remains in the installers. Homebrew and WinGet/Scoop were not published. |
| G09 | Representative existing configurations work without modification, with documented intentional differences | 07, 29 | not-started | | | | | | |
| G10 | Predictable headless JSON, exit codes, prompt and trust behavior | 14, 15, 16 | in-review | pending commit on `cursor/023-cli-agent-polish-40a2` (parent owns git) | `cargo nextest run -E 'binary(=integration_automation)'` (6 passed). Contract: `specs/023-cli-agent-polish/contracts/automation-output.md` | Linux x86_64, rustc 1.100.1. No daemon | pass for tasks 15–16 hermetic evidence. Task 14 is **not** done | tasks 15, 16 | Inventory only. Not a 1.0 stability promise and not an RC. G10 is not verified until task 14 is executed in batch 09. |
| G11 | Docs, website, compatibility report and benchmark claims accurate for the qualified release | 27, 28, 30, 32, 35 | in-review | same working tree as tasks 27–31 | `make test-nextest-fast` (3893 passed, 28 skipped; baseline before this change was 3887 passed, 28 skipped) | Ubuntu 24.04.5, rustc 1.100.1. No Docker. No Pages deploy. No benchmark | not verified. Doc pins and the migration/CLI reference exist. Tasks 32 and 35 are not started. Docker canaries and the packaged archive are NOT-RUN | tasks 27–31 | No tag and no publish. A green fast suite is not a qualified-release docs gate. |
| G12 | External preview feedback addressed, retested and explicit owner go/no-go recorded | 38 | not-started | | | | | | |

## Limitations of this baseline

- `make test-nextest` on this VM is not green. See the remediation record above: one pre-existing
  compose auto-forward failure and five host-shell probe timeouts under the `full` profile's 90s
  cap. `make test-nextest-fast` passed. `make release-check` was not run.
- Seeded from repository state, `gh` metadata and local tool runs on 2026-12-12. No live release
  binary was executed, no native hardware matrix was run, no benchmarks were taken.
- The vision's description of the parity ledger (253 behaviors, oracle pin) was not re-measured.
- Advisory contents come from the RustSec database as of cargo-deny 0.22.3's fetch on 2026-12-12;
  re-run `cargo deny check` on the final merge commit — the database moves.

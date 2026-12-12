# Research: Release Baseline and Immediate Dependency Remediation

**Date**: 2026-12-12  
**Baseline commit**: `18fe9e9d2cfedc780eb381e6d99c7d76b3232f63`  
**Latest tag**: `v0.5.0` (`da0e6669487de84a36ff0cf17d39b6db894dd465`, 2026-11-28)  
**CI failure cited**: https://github.com/get2knowio/deacon/actions/runs/48904886457 (schedule, conclusion failure; security job only on schedule)

## Decision 1 — Remediate via lockfile bumps, not ignores

**Decision**: Clear RUSTSEC-2026-0649 / 0650 / 0659 and yanked `serde`/`serde_core`/`serde_derive`/`pin-project-lite` by updating `Cargo.lock` to patched/non-yanked versions. Do not add `ignore` entries in `deny.toml`. Keep `yanked = "deny"`.

**Rationale**: Spec FR-002/FR-003 forbid blanket ignores and gate weakening. crates.io already publishes compatible fixes within declared `serde = "1.0"` / `serde_json = "1.0"` ranges.

**Alternatives considered**:
- Ignore advisories until 1.0 — rejected (security CI stays red; contradicts vision task 01).
- Major-version upgrades beyond need — rejected (unnecessary risk; MSRV pressure).

## Decision 2 — Target versions (measured 2026-12-12)

| Package | Locked (main & v0.5.0) | Target | Notes |
|---------|------------------------|--------|-------|
| `serde_json` | 1.0.154 | ≥ 1.0.157 | Fixes 0649, 0650, 0659 |
| `serde` | 1.0.229 (yanked) | 1.0.230 | Non-yanked |
| `serde_core` | 1.0.229 (yanked) | 1.0.230 | Updates with serde |
| `serde_derive` | 1.0.229 (yanked) | 1.0.230 | Updates with serde |
| `pin-project-lite` | 0.2.17 (yanked) | 0.2.19 | 0.2.14–0.2.18 yanked |

**Command**: `cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite`

## Decision 3 — Runtime exposure classification

- `serde_json`, `serde` family, `pin-project-lite` are **runtime** dependencies of shipped `deacon` / `deacon-core` (via config parsing, reqwest/futures stack). Not dev-only.
- RUSTSEC-2026-0649 (`RawValue`) — no `RawValue` usage found in deacon source; still clear via upgrade.
- RUSTSEC-2026-0650 (stack overflow on untrusted `Value`) — relevant to `devcontainer.json` / OCI JSON parsing paths.
- RUSTSEC-2026-0659 (non-UTF-8 error message on bool map key) — lower severity; still clear via upgrade.

## Decision 4 — v0.5.0 applicability and patch recommendation

**Decision**: `v0.5.0` **is affected** (same locked versions). Advisories dated 2026-12-06 post-date the 2026-11-28 release, so the tag was clean at publish time but distributed artifacts are now exposed. **Recommend GO for `v0.5.1`** (identical lockfile remediation on a release cut) after owner approval. **Do not tag/publish in this batch.**

**Rationale**: Latest GitHub Release is `v0.5.0`; `cargo install --locked` from the tag embeds `serde_json 1.0.154`. `SECURITY.md` currently marks `< 1.0` unsupported — reconcile policy (Decision 5) rather than pretending users have no Latest binary.

**Alternatives**: Wait for 1.0 — rejected by vision (urgent independent of announcement). Yank GitHub release without patch — worse UX without a fixed binary.

## Decision 5 — Support policy reconciliation

**Decision**: Update `SECURITY.md` so **Latest published `0.x` receives urgent security fixes** (supported for security response) **until `1.0.0` is published**, while older non-Latest `0.x` remain unsupported. Publishing the first stable `1.0.0` ends the `0.x` security-support window (pre-1.0 is not a long-term support line). `main` and future `1.0.x` remain supported as today.

**Rationale**: Spec clarification session; review on #810 caught that ending support only on a newer `0.x` would leave Latest `0.x` supported forever after `1.0.0` if no `0.6` ever ships.

## Decision 6 — Readiness ledger location and depth

**Decision**: Create `docs/readiness/LEDGER.md` as the living authority for tasks 01–38 and gates G01–G12. Seed baseline facts from this research; mark task 01 / G01 with remediation evidence once verified. Tasks 13–14 get planning-level contract/RC requirement rows only.

**Rationale**: Clarification session; cross-batch updates need a stable path outside ephemeral Notion pages.

## Decision 7 — Minimal release-verify deny gate

**Decision**: Add `cargo deny check` to `.github/workflows/release.yml` `verify` job (install cargo-deny like `ci.yml`, pinned). Checkout the same ref the build will use (`inputs.version` on dispatch, else the pushed tag). Optionally note deny in `make release-check` docs; full staged-release redesign, and adding MSRV + clippy `--all-features` to `release.yml` verify, are out of scope (batch 04) — see `tasks.md` Deferred Work.

**Rationale**: Spec allows the minimal hook that prevents regressing on the next tag. `release.yml` today has no deny/MSRV steps — a tag can ship while daily CI security is red.

## Decision 8 — Test economy for this change

**Decision**: Primary verification = `cargo deny check` + fmt + clippy `--all-features -D warnings` + MSRV locked check + `make test-nextest-fast`. Run `make test-nextest` / `make release-check` at implement/review gates per project profile. No new nextest binaries expected.

## Baseline inventory (measured)

- Crates version: `0.5.0` (`crates/deacon`, `crates/core`)
- MSRV: 1.95; edition: 2024
- Specs with `plan.md`: `004`–`017` (all present)
- `deny.toml`: advisories v2, `yanked = "deny"`, empty ignore list
- Roadmap `docs/ROADMAP_TO_1.0.md`: stale (claims deny-in-CI done; still mentions `v0.4.0` in places) — do not treat as evidence of gate verification
- CHANGELOG: no `[0.5.0]` section — note under Unreleased for remediation; version section waits for owner-approved tag

## Open questions resolved in clarify

See `spec.md` Clarifications session 2026-12-12 (patch posture, 13–14 planning depth, ledger path).

## Implementation measurements (2026-12-12)

### T001 / T004 / T005 — baseline re-confirmed at HEAD `18fe9e9`

- `cargo-deny` 0.22.3 installed. `cargo deny check` at HEAD: `advisories FAILED, bans ok, licenses ok, sources ok`.
  Errors: RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659 (all `serde_json`) and yanked
  `pin-project-lite`, `serde`, `serde_core`, `serde_derive`. No version drift since the Decision 2 draft.
- `deny.toml` confirmed: `[advisories] yanked = "deny"`, no `ignore` entries for any of these IDs or
  yanked crates. Not edited by this batch (`git diff -- deny.toml` empty).
- Pre-remediation locked versions (`Cargo.lock`, unchanged from Decision 2): `serde_json` 1.0.154,
  `serde` / `serde_core` / `serde_derive` 1.0.229, `pin-project-lite` 0.2.17.

### T006 / T007 — post-remediation versions

`cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite` locked exactly
five packages and nothing else (10 insertions / 10 deletions in `Cargo.lock`):

| Package | Before | After |
|---------|--------|-------|
| `serde_json` | 1.0.154 | 1.0.157 |
| `serde` | 1.0.229 | 1.0.230 |
| `serde_core` | 1.0.229 | 1.0.230 |
| `serde_derive` | 1.0.229 | 1.0.230 |
| `pin-project-lite` | 0.2.17 | 0.2.19 |

`cargo deny check` afterwards: `advisories ok, bans ok, licenses ok, sources ok`.

Re-confirmed in the implement session (2026-12-12, cargo-deny 0.22.3, rustc 1.100.1):
`cargo deny check` exit 0 with the same summary. `deny.toml` still has `yanked = "deny"` and
no ignore entries for these findings (`git diff -- deny.toml` empty). Locked versions
unchanged from the table above.

### T013 — v0.5.0 applicability (measured)

`git show v0.5.0:Cargo.lock` pins the same five packages at the same versions as pre-remediation
`main` (`serde_json` 1.0.154; `serde`/`serde_core`/`serde_derive` 1.0.229; `pin-project-lite` 0.2.17).
Running `cargo deny check` against an extracted `git archive v0.5.0` tree fails with the same
three advisories and four yanked-crate errors (`advisories FAILED, bans ok, licenses ok, sources ok`).
Re-run in the implement session on a fresh `git archive v0.5.0` extract: same five pins, same
RUSTSEC-2026-0649 / 0650 / 0659 errors and yanked `pin-project-lite` 0.2.17, `serde` 1.0.229,
`serde_core` 1.0.229, `serde_derive` 1.0.229. Conclusion: `v0.5.0` **is affected** by every finding;
the lockfile delta above applies cleanly as the `v0.5.1` content. Recommendation GO, publish not
authorized — see `docs/readiness/LEDGER.md`.

### T008–T010 / T024 — verification commands (implement session)

Environment: Linux x86_64, rustc 1.100.1 (stable), MSRV rustc 1.95.0, cargo-deny 0.22.3,
cargo-nextest 0.9.152. Docker 29.1.3 was installed and `dockerd` started for the full suite
(the VM did not ship a daemon).

| Check | Command | Result |
|-------|---------|--------|
| Format | `cargo fmt --all && cargo fmt --all -- --check` | pass |
| Lint | `cargo clippy --all-targets --all-features -- -D warnings` | pass (exit 0). Pre-existing cargo manifest notes (`unused_workspace_dependencies`, `redundant_homepage`, unused `tracing` in `parity-harness`) printed and did not fail the gate. |
| MSRV | `CARGO_TARGET_DIR=/tmp/msrv-target cargo +1.95 check --workspace --all-targets --all-features --locked` | pass |
| Fast tests | `make test-nextest-fast` | pass — 3792 passed, 28 skipped, 44s (`artifacts/nextest/dev-fast-timing.json`) |
| Full suite | `make test-nextest` | fail (fail-fast on host-shell probe timeouts). Complete enumeration: `cargo nextest run --profile full --no-fail-fast` — 4151 passed, 1 failed (`compose_service_port_is_forwarded`), 5 timed out (host-shell env probes), 34 skipped, 723s. See ledger Limitations. Not caused by this lockfile bump. |
| `make release-check` | | NOT-RUN. It repeats the failing `full` nextest profile after fmt and clippy. |

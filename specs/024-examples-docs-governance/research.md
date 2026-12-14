# Research: Examples, Documentation and Repository Governance

**Feature**: `024-examples-docs-governance` | **Date**: 2026-12-13

## Decisions

### Decision 1 — Inventory baseline and disposition policy

**Decision**: Treat the measured tree as **115** `examples/<area>/<name>` directories with **24** missing `exec.sh` (same count as Oct roadmap; different set may apply). Every row gets a disposition: **complete** (add `exec.sh`), **keep-unadvertised** (README may exist for developers but remove from aggregator/marketing), or **remove** (delete directory only when clearly obsolete duplicate). Prefer complete for consumer-command demos; demote historical unit-style fixtures under `container-lifecycle/` and `configuration/` that duplicate parity coverage.

**Rationale**: Spec clarification forbids marketing without canaries; forcing all 24 green invents product work.

**Alternatives considered**: Complete all 24 unconditionally (too large / low value); delete all incomplete (loses useful fixtures).

### Decision 2 — Canary binary and ledger protocol

**Decision**: Run with `cargo build --release -p deacon` and `DEACON_BIN=$PWD/target/release/deacon`. Record that commit in `CANARY_STATUS.md`. Packaged `v0.5.0` asset runs are optional bonus; if skipped, LEDGER says NOT-RUN for "release archive canaries". Dispositions: ✅ pass / ⚠️ fixture / ✗ product-bug / ❓ not-run (with reason). Follow existing canary patterns (`trap` cleanup, `clean_workspace_artifacts`, pinned tags, `--mount-workspace-git-root false` when running inside this monorepo).

**Rationale**: Matches CANARY_STATUS protocol and spec clarification.

### Decision 3 — Doc pin sources of truth

**Decision**:

| Claim | Authority |
|-------|-----------|
| Package version | `crates/deacon/Cargo.toml` `version` |
| MSRV / edition | workspace `Cargo.toml` `rust-version` / `edition` |
| Oracle CLI | `parity/oracle.json` (`0.92.0` as of draft) |
| Spec pin | `parity/spec/` + CLAUDE.md (`c95ffeed`) |
| Support wording | `docs/readiness/SUPPORT_TIERS.md` + `PLATFORM_MATRIX.md` |
| Stable release tag | Latest non-prerelease GitHub Release (`v0.5.0` as of draft) |

README manual download table uses **versioned URLs for that stable tag** (e.g. `.../download/deacon-v0.5.0-...`), not `/latest/download/deacon-v0.2.0-...`. Remove "While only pre-release builds are published" — stable exists. `DEACON_VERSION=0.2.0` examples become `0.5.0` (or omit in favor of default latest). Add a small hermetic check script/test that greps forbidden stale pins.

**Rationale**: Spec FR-006/007; batch 05 already left README URLs for task 28.

### Decision 4 — Migration guide location and content

**Decision**: Add `docs/MIGRATION.md` (top-level docs, linked from README). Cover: install side-by-side; config discovery paths; command map (`devcontainer` → `deacon`); flags that differ; identity labels (`devcontainer.local_folder` / `config_file`); lockfile; workspace trust / `DEACON_NO_PROMPT`; JSON/stdout contract; intentional divergences (cite DIFFERENTIATORS + SPEC_STATUS intentional rows); how to fall back to `@devcontainers/cli`. Link SUPPORT_TIERS. Do not claim Primary support.

**Rationale**: Task 29; G09 related.

### Decision 5 — Clap command reference

**Decision**: Add `scripts/docs/generate-cli-reference.sh` (or Rust bin/test helper) that uses `clap::CommandFactory` to emit Markdown into `docs/CLI_REFERENCE.md`. Document env-backed flags and precedence by linking existing architecture/settings docs rather than re-deriving merge algorithms. CI or `make docs-cli-reference` can refresh; hermetic test may assert file contains key subcommand headings. If full auto-gen of every nested help is brittle, generate top-level + per-subcommand `--help` dumps with a hand-written precedence section — still "from Clap where practical".

**Rationale**: Task 30; clap already imported in `cli.rs` tests via `CommandFactory`.

### Decision 6 — Pages scope (vs batch 08 site expansion)

**Decision**: Only fix **stale version/RC claims** in `scripts/pages/index.html` and ensure install scripts paths remain correct. Do **not** expand into full product site (task 35 / batch 08). After merge to main, Pages workflow deploys on path changes — no tag required.

**Rationale**: Spec out-of-scope for site expansion; task 28 calls out Pages old RC.

### Decision 7 — Hangar governance evidence

**Decision**: Create `docs/readiness/GOVERNANCE.md` checklist. For each control: method, result, links. Branch protection API → expect **NOT-RUN (403)** with current token; recommend owner screenshot/settings export. SHA-pin Actions: inventory tag refs (`actions/checkout@v7` etc.) as **fail/remediation recommended** unless already SHA-pinned; do not mass-rewrite all workflows in this batch unless low-risk — record debt and pin the highest-risk or document deferral with owner. Dependabot + `cargo deny` + CodeQL already present → pass with links. CONTRIBUTING + SECURITY disclosure → pass if present and linked.

**Rationale**: Spec clarification: 403 is NOT-RUN; no unapproved admin changes.

### Decision 8 — Tracked content audit

**Decision**: Audit `.devcontainer-state/` (lifecycle markers — appear non-secret), `.maverick/**` (plans/checkpoints/runs — likely clutter; check for tokens), coverage artifacts if tracked. Classify per data-model. Safe clutter removal via normal `git rm` on this branch. Confirmed secrets → private owner notify only (coordinator/Paul); **no** filter-repo. Note: `.gitignore` already ignores `/.devcontainer-state` and `**/.devcontainer-state/`, but **4 marker files remain tracked** on `main` (`dotfiles.json`, `postCreate.json`, `updateContent.json`, `prebuild/updateContent.json`) — untrack if audit says unnecessary. **32** `.maverick/` paths are tracked and are **not** gitignored. Primary example marketing surface for demotion is `examples/README.md` (plus area aggregators), not only `examples/*/exec.sh`.

**Rationale**: Task 31; FR-013. Measured via `git ls-files` 2026-12-13 (America/Nassau); explore seam map understated `.devcontainer-state` tracking.

### Decision 9 — Issue #74 and GitHub closes

**Decision**: Reconcile #74 against current CANARY_STATUS with an evidence comment draft in the PR / LEDGER. **Do not** attempt `gh issue close` (agent 403). Leave explicit "Paul: please close #74 if …" notes.

**Rationale**: Assignment constraint.

## Measured facts (2026-12-13 / 2026-12-14 UTC)

- `parity/oracle.json` → `0.92.0`
- Latest stable release → `v0.5.0` (2026-11-28)
- MSRV → `1.95`, edition → `2024`
- Examples: 115 total, 24 missing `exec.sh`, 0 missing README (excluding nested non-example dirs)
- BWA 06 Notion already **Superseded** → `specs/023-cli-agent-polish`
- Branch protection API: HTTP 403 with integration token

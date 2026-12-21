# Hangar-style governance evidence

First measured 2026-12-13/14 on branch `cursor/024-examples-docs-governance-9556` (base commit `b43f3f3`) with `gh` using the integration token. **Re-measured 2026-12-14** against `main` at `30d0579` for [#829](https://github.com/get2knowio/deacon/issues/829), with `gh` through the session proxy: the protection endpoint that returned 403 before now returns 200, so those rows carry measured settings. A check that was not executed is **NOT-RUN**. An empty or error response is not rewritten into a pass.

| Control | Method | Result | Evidence | Limitation |
|---|---|---|---|---|
| Branch protection (`main`) | `gh api repos/get2knowio/deacon/branches/main/protection` | **pass** (reviews are a separate row: fail) | 2026-12-14, HTTP 200: protection exists. `allow_force_pushes: false`, `allow_deletions: false`, `enforce_admins: true`, `required_signatures: false`, `required_linear_history: false`, `required_conversation_resolution: false`, `lock_branch: false`. (2026-12-13 the same call returned 403.) | Settings can change at any time; re-measure before a release. |
| Tag protection | `gh api repos/get2knowio/deacon/rulesets` (HTTP 200, body `[]`); `gh api repos/get2knowio/deacon/rules/branches/main` (`[]`); `gh api repos/get2knowio/deacon/tags/protection` | **fail** | 2026-12-14: no repository ruleset exists, so nothing restricts who can create, move or delete a `v*` tag. The legacy tag-protection route returns HTTP 404 (GitHub retired it in favor of rulesets). | Org-level rulesets would also appear under `rules/branches/main`; it is empty. A tag push is what starts `release.yml`, so this is the control that guards a release. |
| Required reviews | Same protection call | **fail** | 2026-12-14: a pull request is required, but `required_approving_review_count: 0`, `require_code_owner_reviews: false`, `dismiss_stale_reviews: false`, `require_last_push_approval: false`. A PR can merge with no approving review. | — |
| Required status checks | Same protection call | **pass** | 2026-12-14: 10 required contexts, `strict: false` (branch need not be up to date): `Test (MVP fast) (windows)`, `Test (MVP fast) (ubuntu)`, `Test (MVP fast) (macos)`, `Test (MVP integration)`, `Test (Podman)`, `Lint (fmt + clippy)`, `MSRV (cargo check)`, `Security (cargo deny)`, `Analyze (Rust)`, `Validate PR title follows Conventional Commits`. `Ledger (issue coverage)` is **not** required, matching the `ci.yml` comment. | `strict: false` means a PR can merge green against a stale base. |
| Actions permissions | `gh api repos/get2knowio/deacon/actions/permissions` | **NOT-RUN** | HTTP 403 on 2026-12-13 (integration token) and 2026-12-14 (session proxy refuses the Actions path). | Owner: export the Actions settings. |
| Least workflow `permissions:` | Read `.github/workflows/*.yml` | **fail** (debt, not edited) | Top-level `permissions:` is absent on `ci.yml`, `coverage.yml`, and `parity.yml`. Other workflows set a top-level key. `semantic-pr.yml` sets `statuses: write` so the title check can update the commit status. `ci.yml` job `ledger-coverage` sets `contents: read` and `issues: read`. `release.yml` narrows permissions on publish jobs. | Adding a restrictive default to `ci.yml` can break artifact upload and release-adjacent jobs. Not changed in this batch. |
| SHA-pinned Actions | Inventory `uses:` in `.github/workflows/*.yml`; `scripts/check-action-pins.sh` | **pass** | 2026-12-20: every remote `uses:` (99 lines, 21 unique action paths from 20 repositories) is `@<40-hex sha> # <tag>`, pinned to the newest release in the major already in use. No local (`./…`) or `docker://` refs exist. `scripts/check-action-pins.sh`, run by the CI `Lint (shell + workflows)` job, fails on any tag or branch ref. Dependabot (github-actions, one grouped weekly PR, 7-day cooldown) bumps SHA and comment together. | `dtolnay/rust-toolchain` is pinned to a `master` commit; the toolchain is its `with: toolchain:` input, and the guard checks every non-`stable` value equals `Cargo.toml` `rust-version`. |
| Dependency scanning | File inspection | **pass** | `cargo deny check` in `.github/workflows/ci.yml` job `security` and in `release.yml`. Config: `deny.toml`. Dependabot: `.github/dependabot.yml` (cargo + github-actions, weekly, 7-day cargo cooldown). CodeQL: `.github/workflows/codeql.yml` (`permissions: actions/contents: read`, `security-events: write`). | This records that the jobs exist. It does not claim the latest run is green. |
| Secret scanning | `gh api repos/get2knowio/deacon` (`security_and_analysis`) | **fail** | 2026-12-14: `secret_scanning`, `secret_scanning_push_protection`, `secret_scanning_non_provider_patterns` and `secret_scanning_validity_checks` all `disabled`; `dependabot_security_updates` `enabled`. The repository is public. | Enabling it is a settings change for the owner; not changed here. |
| CONTRIBUTING | File inspection | **pass** | `CONTRIBUTING.md` exists. Prerequisites now name MSRV 1.95 and edition 2024. `make docs-cli-reference` is in the task table. | — |
| Vulnerability disclosure | File inspection | **pass** | `SECURITY.md` "Reporting a vulnerability": GitHub private advisory and `security@get2know.io`. | — |
| Support policy | File inspection | **pass** | `SECURITY.md` supported-versions table is which releases get fixes. It links `docs/readiness/SUPPORT_TIERS.md` and does not call a platform Primary. | — |

## Action pin inventory

Re-measured 2026-12-20: 99 `uses:` lines, all pinned to a 40-character commit SHA, 0 floating refs. Each SHA was resolved with `git ls-remote` (the peeled commit for an annotated tag). The `# <tag>` comment beside each pin is the authority Dependabot updates; this list is a snapshot and goes stale with the first bump.

- `actions/attest-build-provenance` v4.2.2
- `actions/attest` v4.2.2 (already pinned)
- `actions/cache` v6.1.0
- `actions/checkout` v7.0.1
- `actions/configure-pages` v6.0.0
- `actions/deploy-pages` v5.0.1
- `actions/download-artifact` v8.0.2
- `actions/labeler` v7.0.0
- `actions/setup-node` v7.2.0
- `actions/upload-artifact` v7.0.2
- `actions/upload-pages-artifact` v5.0.1
- `amannn/action-semantic-pull-request` v6.1.4
- `anchore/sbom-action/download-syft` v0.24.4 (already pinned)
- `crazy-max/ghaction-github-labeler` v7.0.0
- `docker/setup-buildx-action` v4.4.1
- `docker/setup-docker-action` v5.8.0
- `dtolnay/rust-toolchain` `master` (toolchain via `with: toolchain:`: `stable`, or the MSRV `"1.95"`)
- `github/codeql-action/init`, `github/codeql-action/analyze` v4.39.7
- `sigstore/cosign-installer` v4.1.4 (already pinned)
- `taiki-e/install-action` v2.91.5 (the former `@nextest` ref is now `with: tool: nextest`)

## Not done from this agent

- No branch, tag, ruleset or secret-scanning changes. The owner decides on: requiring at least one approving review, a tag ruleset for `v*`, `strict` status checks, and secret scanning with push protection.
- No workflow permission rewrite.
- No tag and no release publish.

# Hangar-style governance evidence

Measured 2026-12-14 on branch `cursor/024-examples-docs-governance-9556` (base commit `b43f3f3`) with `gh`  using the integration token. A check that was not executed is **NOT-RUN**. An empty or error response is not rewritten into a pass.

| Control | Method | Result | Evidence | Limitation |
|---|---|---|---|---|
| Branch protection (`main`) | `gh api repos/get2knowio/deacon/branches/main/protection` | **NOT-RUN** | HTTP 403 `Resource not accessible by integration` | Token cannot read protection. Do not infer required reviews or status checks. Owner: export the branch settings. |
| Tag protection | `gh api repos/get2knowio/deacon/rulesets` (HTTP 200, body `[]`); `gh api repos/get2knowio/deacon/tags/protection` | **NOT-RUN** | Ruleset list succeeded and was empty. Tag-protection URL returned HTTP 404 (that route is not the ruleset API). | An empty ruleset list is what this token can see. It is not proof that org rules or classic protection are absent. Owner confirms tag rules. |
| Required reviews | Same protection call | **NOT-RUN** | Not readable (403) | — |
| Required status checks | Same protection call | **NOT-RUN** | Not readable (403). `ci.yml` comment on `ledger-coverage` says that job is not a required check until protection says so. | Comment is a hint, not a settings export. |
| Actions permissions | `gh api repos/get2knowio/deacon/actions/permissions` | **NOT-RUN** | HTTP 403 | — |
| Least workflow `permissions:` | Read `.github/workflows/*.yml` | **fail** (debt, not edited) | Top-level `permissions:` is absent on `ci.yml`, `coverage.yml`, and `parity.yml`. Other workflows set a top-level key. `semantic-pr.yml` sets `statuses: write` so the title check can update the commit status. `ci.yml` job `ledger-coverage` sets `contents: read` and `issues: read`. `release.yml` narrows permissions on publish jobs. | Adding a restrictive default to `ci.yml` can break artifact upload and release-adjacent jobs. Not changed in this batch. |
| SHA-pinned Actions | Inventory `uses:` in `.github/workflows/*.yml` | **fail** (remediation deferred) | 88 `uses:` references, all tag pins, zero 40-character SHAs. Unique refs listed below. | Decision 7: do not mass-rewrite pins in this batch. `dtolnay/rust-toolchain@1.95` is the MSRV pin and must stay aligned with `Cargo.toml` `rust-version`; Dependabot is configured to ignore that class of bump. |
| Dependency scanning | File inspection | **pass** | `cargo deny check` in `.github/workflows/ci.yml` job `security` and in `release.yml`. Config: `deny.toml`. Dependabot: `.github/dependabot.yml` (cargo + github-actions, weekly, 7-day cargo cooldown). CodeQL: `.github/workflows/codeql.yml` (`permissions: actions/contents: read`, `security-events: write`). | This records that the jobs exist. It does not claim the latest run is green. |
| CONTRIBUTING | File inspection | **pass** | `CONTRIBUTING.md` exists. Prerequisites now name MSRV 1.95 and edition 2024. `make docs-cli-reference` is in the task table. | — |
| Vulnerability disclosure | File inspection | **pass** | `SECURITY.md` "Reporting a vulnerability": GitHub private advisory and `security@get2know.io`. | — |
| Support policy | File inspection | **pass** | `SECURITY.md` supported-versions table is which releases get fixes. It links `docs/readiness/SUPPORT_TIERS.md` and does not call a platform Primary. | — |

## Action tag inventory (SHA debt)

All of these are floating tags. None are pinned to a commit SHA.

- `actions/attest-build-provenance@v4`
- `actions/cache@v6`
- `actions/checkout@v7`
- `actions/configure-pages@v6`
- `actions/deploy-pages@v5`
- `actions/download-artifact@v8`
- `actions/labeler@v7`
- `actions/setup-node@v7`
- `actions/upload-artifact@v7`
- `actions/upload-pages-artifact@v5`
- `amannn/action-semantic-pull-request@v6`
- `anchore/sbom-action@v0`
- `crazy-max/ghaction-github-labeler@v6`
- `docker/setup-buildx-action@v4`
- `docker/setup-docker-action@v5`
- `dtolnay/rust-toolchain@1.95`
- `dtolnay/rust-toolchain@stable`
- `github/codeql-action/analyze@v4`
- `github/codeql-action/init@v4`
- `taiki-e/install-action@nextest`
- `taiki-e/install-action@v2`

## Not done from this agent

- No branch or tag protection changes.
- No workflow permission rewrite.
- No mass SHA pin.
- No tag and no release publish.

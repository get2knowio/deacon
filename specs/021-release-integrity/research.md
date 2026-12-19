# Research: Release Integrity, Signing and Distribution

**Date**: 2026-12-13 (America/Nassau)  
**Baseline**: `main` @ `707af2fb61420cb13bc7faa2a20d6ff26bb94760` (spec 020 merged)  
**Latest tag**: `v0.5.0`  
**Anchors measured**: `.github/workflows/release.yml`, `scripts/install.sh`, `.github/workflows/pages.yml`, `get2knowio/homebrew-tap`

## Decision 1 — Harden in place; do not adopt cargo-dist

**Decision**: Keep the custom `release.yml` matrix and asset layout; refactor job graph and failure modes. Do not reintroduce `cargo-dist`.

**Rationale**: Roadmap already superseded cargo-dist; eight-target layout, SBOMs, and attestations exist. Replacing the pipeline would expand blast radius without addressing the named defects (public-before-assets, clobber, provenance skip, Pages coupling).

**Alternatives**: cargo-dist / goreleaser — rejected as rewrite; soft-fork only the promote step — rejected because create-release already publishes Latest.

## Decision 2 — Draft → validate → promote

**Decision**: `create-release` creates a **draft** release (stable and RC). Matrix builds upload to the draft. A `validate-release` job asserts the expected asset inventory (8 archives + per-archive `.sha256` + 8 SBOMs + `SHA256SUMS` + `RUSTC_VERSION.txt` + attestation subjects). A `promote-release` job undrafts only after validation. Prerelease flag still applied for `*-*` tags so undrafted RCs never become Latest.

**Rationale**: Spec FR-001/FR-004/FR-007. GitHub Latest ignores drafts and prefers non-prerelease.

**Alternatives**: Separate staging repo — heavier; keep public release but delay "latest" via API — brittle vs draft.

## Decision 3 — Fail closed on provenance; stop checksum clobber on published

**Decision**: Provenance job exits non-zero if `gh release download` fails or attestation action fails. For **published** (non-draft) releases, refuse upload when remote asset digest ≠ local digest; identical digest is OK (idempotent). During **draft** staging, uploads may replace within the same run as needed, but aggregate `SHA256SUMS` still requires the full expected checksum file count before upload.

**Rationale**: Current provenance step `exit 0` on download failure; checksums use `--clobber`. Spec FR-005/FR-006.

**Alternatives**: Soft-fail provenance with release note warning — rejected (G07). Always forbid clobber even on draft — acceptable stricter variant if implementer prefers; draft replace within one workflow run is allowed for recoverability.

## Decision 4 — Pages depends on promotion, not create-release

**Decision**: `deploy-pages` in `release.yml` `needs: [promote-release]` (or equivalent final gate). Standalone `pages.yml` (main path pushes) remains for install.sh edits on main but must not claim a version whose assets are incomplete; docs state Pages install script tracks repo main / last promoted release policy explicitly in the contract.

**Rationale**: Today `deploy-pages` needs only `create-release`, so Pages can move while assets are still uploading.

## Decision 5 — Installer checksum fail-closed + atomic replace + no quarantine strip

**Decision**: `verify_checksum` errors and exits when neither `sha256sum` nor `shasum` exists (and PowerShell uses `Get-FileHash`). Grep for digest lines must match **exact archive basename** (avoid substring false matches). Extract path members must stay under extract dir. Install via temp file in install dir + `mv`/`Move-Item`. Remove `strip_quarantine` entirely. On failure after backup, restore previous binary when a backup was taken.

**Rationale**: Measured skip at `scripts/install.sh:227` (`warn` + continue). Quarantine strip at `:265–283`. Spec FR-009–FR-013.

**Provenance policy**: Prefer `gh attestation verify <archive> --repo get2knowio/deacon` when `gh` is available and `DEACON_SKIP_ATTESTATION` is unset; if `DEACON_REQUIRE_ATTESTATION=true` (or documented default for CI), failure is fatal. Default for curl|bash end users: checksum required always; attestation best-effort with clear warning only when `gh` missing — **unless** research during implement finds a zero-dep verification path; document exact matrix in `contracts/installer-verification.md`. Clarification said fail closed when policy requires verification — encode env knobs so CI/release qualification can require attestation without forcing every laptop to install `gh`.

## Decision 6 — Trust root = GitHub Artifact Attestations

**Decision**: Trust root is GitHub Artifact Attestations for `get2knowio/deacon`, verifying subject digest + repo + workflow. Document `gh attestation verify`. Do not mandate cosign for users.

**Rationale**: Spec clarification; workflow already uses `actions/attest-build-provenance@v4`.

## Decision 7 — Signing/notarization: document, do not fake

**Decision**: No Apple Developer ID or Windows Authenticode secrets in this batch. Write `contracts/signing-decision.md` + user-facing SECURITY/README section: unsigned binaries verified via checksums (+ optional attestation); Gatekeeper/SmartScreen expectations; credential/cost checklist for owner. Keep ad-hoc `codesign -s -` in release matrix only if labeled non-identity (already present for macOS).

**Rationale**: Spec clarification; no credentials available to the agent.

## Decision 8 — Homebrew tap = get2knowio/homebrew-tap

**Decision**: Add `Formula/deacon.rb` (binary bottle-style or URL to GitHub release tarball + sha256 + `test do` version assert). Prepare as a PR against the tap or a patch artifact in this repo's `specs/021-release-integrity/contracts/` if cross-repo PR is blocked — prefer real tap PR, **do not merge** without approval. Formula must not reference incomplete releases.

**Rationale**: Tap exists; formulas present for other tools; no `deacon` formula today.

## Decision 9 — PowerShell installer + WinGet/Scoop evaluate-only

**Decision**: Add `scripts/install.ps1` with parity verification. Evaluate WinGet/Scoop in `contracts/distribution-channels.md`; no submission.

## Decision 10 — Testing approach

**Decision**: Hermetic installer tests using fixtures (fake SHA256SUMS, tiny archives) under `scripts/tests/` or `crates/deacon/tests/` as shell scripts invoked from a nextest binary or `make` target — prefer a small `tests/install_script/` with bash that CI can run without network. Workflow changes validated by structure assertions (e.g. ripgrep/yq checks that provenance has no `exit 0` skip, draft flag present, pages needs promote) in a hermetic test. Live attestation verify against `v0.5.0` if attestations exist; else NOT RUN.

**Measured gap**: Confirm whether `v0.5.0` has attestations attached (implementer verifies); do not claim pass without evidence.

## Measured during implementation (2026-12-13)

### Asset inventory vs ExpectedAssetInventory (T002)

`gh release view v0.5.0 --repo get2knowio/deacon` lists exactly the data-model set: 8 archives, 8 per-archive `.sha256` companions, 8 `sbom-v0.5.0-<target>.spdx.json` files, `SHA256SUMS`, and `RUSTC_VERSION.txt` (26 assets). There is no aggregate-only checksum drift. Windows-authored lines inside `SHA256SUMS` use CRLF; verifiers strip CR before the basename compare.

`release.yml` before this change uploaded those names with `gh release upload --clobber`, created the release public in `create-release`, and let `deploy-pages` need only `create-release`. Provenance used `exit 0` after a download warning.

### Attestations (T003)

`gh` 2.105.0 has no `gh attestation list` subcommand (`download`, `trusted-root`, `verify` only). `gh attestation verify` on the downloaded `deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz` exited 0. The statement's subject digest is `sha256:5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2`, matching `SHA256SUMS`. The same bundle lists all 8 archives plus `SHA256SUMS`. Workflow identity is `.github/workflows/release.yml` at `refs/tags/v0.5.0` in `https://github.com/get2knowio/deacon` (builder `.../release.yml@refs/tags/v0.5.0`, run `actions/runs/46181859838/attempts/1`). Predicate type `https://slsa.dev/provenance/v1`.

### Promotion API (gh 2.105.0)

`make_latest` is a string enum (`true`, `false`, `legacy`), not a JSON boolean. `v0.5.0` currently has `make_latest: null` while it is the stable tip. `gh release edit --draft=false` is documented to publish a draft; the Releases API says a newly published release defaults toward Latest. Promotion therefore PATCHes `make_latest` to `legacy` for stable tags (semver selection, so an older `workflow_dispatch` rebuild does not steal Latest) and to `false` for any tag containing `-`, with `prerelease: true`. Draft create passes `--draft --latest=false` and `--prerelease` only for `*-*` tags.

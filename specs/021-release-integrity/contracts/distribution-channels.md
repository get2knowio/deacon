# Contract: Distribution Channels

## GitHub Releases

Primary artifact source. Only promoted complete bundles are public non-draft. See `release-promotion.md`.

## GitHub Pages

- URL: `https://get2knowio.github.io/deacon/install.sh`
- Release-path deploy needs **promote-release**.
- `pages.yml` on `main` may still deploy install script edits; must not advertise a version lacking assets.

## Homebrew (`get2knowio/homebrew-tap`)

**Discovery (2026-12-13)**: Tap exists with `Formula/climax-mcp.rb`, `devcontainer-cli.rb`, `qmd.rb`. **No `deacon` formula.**

**Deliverable**: `Formula/deacon.rb` with:

- `desc`, `homepage`, `license "MIT"`
- `url` → GitHub release archive for the qualified version/macOS target(s) strategy chosen (prefer official release tarball + sha256)
- `sha256` matching `SHA256SUMS`
- `test do` asserting `deacon --version`

**Publish**: Open tap PR; **do not merge** without owner approval. If no qualified new release exists yet, formula may target `v0.5.0` digests measured from `SHA256SUMS` for structure, with ledger note that 1.0/0.5.1 cut still owner-gated — or ship formula as draft PR marked blocked until next complete promote.

## PowerShell

Ship `scripts/install.ps1` in-repo (and optionally Pages later). Same verification contract as shell installer.

## WinGet / Scoop (evaluate only)

Measured 2026-12-13. No package was submitted. No maintainer account was created.

| Channel | Recommendation | Blockers | Submission |
|---------|----------------|----------|------------|
| WinGet | Defer. Ship `scripts/install.ps1` as the native Windows path. Revisit a `microsoft/winget-pkgs` manifest only after the owner asks for a store listing. | Community PRs often wait days to weeks. A new publisher may have to prove it controls the repo. The manifest needs a stable installer URL and SHA256. Authenticode is not a hard schema requirement for a community manifest, and SmartScreen can still warn on an unsigned binary. Signing is the open decision in `signing-decision.md`. | **None this batch** |
| Scoop | Optional later, behind WinGet. A project-owned bucket is a JSON manifest (`url` + `hash`) updated on every release, with less review latency and less visibility than WinGet. | Hash updates every tag. A community-bucket PR is still a review. Unsigned binaries have the same SmartScreen story as a direct download. | **None this batch** |

Acceptance is not promised.

## Homebrew pull request (not opened)

`Formula/deacon.rb` content is mirrored at `homebrew-deacon.rb` in this directory. It pins the published **v0.5.0** macOS and Linux glibc archives to digests copied from that release's `SHA256SUMS` (`aarch64-apple-darwin` `c69b227b…`, `x86_64-apple-darwin` `7fd307ca…`, `aarch64-unknown-linux-gnu` `fd095713…`, `x86_64-unknown-linux-gnu` `5c43a38d…`). The archive layout is flat (`deacon`, `README.md`, `LICENSE`), measured by extracting the linux-gnu asset. `deacon --version` prints `deacon 0.5.0`.

`brew audit`, `brew install`, and `brew test` were **NOT RUN** (this host has no Homebrew and is not macOS).

This agent did not open or merge a pull request on `get2knowio/homebrew-tap`. To open one without merging:

```bash
gh repo fork get2knowio/homebrew-tap --clone
cd homebrew-tap
git checkout -b deacon-v0.5.0
mkdir -p Formula
cp /path/to/deacon/specs/021-release-integrity/contracts/homebrew-deacon.rb Formula/deacon.rb
git add Formula/deacon.rb
git commit -m "deacon 0.5.0"
git push -u origin deacon-v0.5.0
gh pr create --repo get2knowio/homebrew-tap \
  --title "deacon 0.5.0" \
  --body "Formula for the published v0.5.0 release. Do not merge without owner approval."
```

Stop there. Merging the tap PR, bottling, or pointing Pages at an unpublished formula needs owner approval. A later 0.5.1 or 1.0.0 cut still replaces these digests; do not retarget the formula at a draft tag.

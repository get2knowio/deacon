# Quickstart: Release Integrity (spec 021)

## Develop

```bash
git checkout cursor/021-release-integrity-ef08
# edit workflows / scripts/install.sh / scripts/install.ps1 / docs
cargo fmt --all && cargo clippy --all-targets --all-features -- -D warnings
make test-nextest-fast
```

## Hermetic installer checks (after tests land)

```bash
# Exact target name depends on tasks.md implementation
./scripts/tests/install/run.sh   # or: cargo nextest run -E 'test(install_script)'
```

## Attestation verify (when artifacts + gh available)

```bash
gh attestation verify ./deacon-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz \
  --repo get2knowio/deacon
```

## Workflow structure assertions

Confirm draft create, provenance fail-closed, pages `needs` promote — via hermetic tests or:

```bash
rg -n 'draft|attest-build-provenance|promote-release|strip_quarantine|Skipping checksum' \
  .github/workflows/release.yml scripts/install.sh
```

## Homebrew (tap repo; no merge without approval)

```bash
# In get2knowio/homebrew-tap checkout
brew audit --strict Formula/deacon.rb
brew install --build-from-source Formula/deacon.rb   # when network + macOS
brew test deacon
```

## Forbidden without owner approval

- `git tag` / push tags
- `gh release create` for production versions from this agent
- Merge of homebrew-tap PR
- WinGet/Scoop submission

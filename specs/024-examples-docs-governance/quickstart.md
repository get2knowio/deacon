# Quickstart: Examples, docs and governance (spec 024)

## Prerequisites

- Repo checkout on branch `cursor/024-examples-docs-governance-9556`
- Rust toolchain (MSRV 1.95+)
- Docker optional (canaries → NOT-RUN without daemon)
- `gh` optional (governance API may 403)

## Doc pin fix (fast path)

1. Set README MSRV badge to `1.95`.
2. Replace `deacon-v0.2.0-` download links with `deacon-v0.5.0-` (or current stable tag).
3. Remove "only pre-release builds" callout; keep `--prerelease` as optional.
4. Align Pages `scripts/pages/index.html` version claims.
5. Run drift grep: `rg 'MSRV-1.82|deacon-v0.2.0-' README.md scripts/pages` → empty.

## Examples

1. Build candidate: `cargo build --release -p deacon`
2. Inventory: list dirs missing `exec.sh`; choose complete vs demote.
3. For each completed example, clone patterns from `examples/build/basic-dockerfile/exec.sh`.
4. Run: `DEACON_BIN=$PWD/target/release/deacon bash examples/<area>/<name>/exec.sh`
5. Update `examples/CANARY_STATUS.md`.

## Docs artifacts

1. Write `docs/MIGRATION.md` per migration contract; link from README.
2. Generate `docs/CLI_REFERENCE.md` via clap helper; link from README.
3. Write `docs/readiness/GOVERNANCE.md` and `TRACKED_CONTENT_AUDIT.md`.
4. Update `docs/readiness/LEDGER.md` tasks 27–31 and G11 notes.

## Validation

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
make test-nextest-fast
# optional: representative canaries when Docker is up
```

## Forbidden without owner

- `git tag` / GitHub Release publish
- History rewrite / force-push of `main`
- Closing GitHub issues via API (leave notes for Paul)
- Public posting of confirmed secret values

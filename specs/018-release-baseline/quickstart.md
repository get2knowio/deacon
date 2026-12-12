# Quickstart: Release baseline remediation

## Prerequisites

- Rust stable + MSRV toolchain 1.95 available (`rustup`)
- `cargo-deny` installed (`cargo install cargo-deny` or `taiki-e/install-action`)
- `cargo-nextest` available (`make` targets install it)

## Remediate lockfile

```bash
cd /path/to/deacon
cargo update -p serde_json -p serde -p serde_core -p serde_derive -p pin-project-lite
cargo deny check
```

## Verify

```bash
cargo fmt --all && cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
# MSRV. Default toolchain may be newer than 1.95; pin the check:
cargo +1.95 check --workspace --all-targets --all-features --locked
make test-nextest-fast
# End gate before PR confidence:
make test-nextest
# Optional local gate (repeats fmt, clippy, and the full nextest profile, then doctests and a release build):
make release-check
```

## Docs / policy

1. Ensure `docs/readiness/LEDGER.md` exists with all task/gate rows and updated evidence for task 01 / G01.
2. Ensure `SECURITY.md` states Latest `0.x` security-fix support until `1.0.0`.
3. Ensure `release.yml` `verify` runs `cargo deny check`.
4. Do **not** `git tag` or publish a GitHub Release without owner approval.

## Patch recommendation (manual owner step)

If cutting `v0.5.1`: cherry-pick or recreate the lockfile remediation on a release branch from `v0.5.0`, re-run the verify list, then owner tags `v0.5.1`.

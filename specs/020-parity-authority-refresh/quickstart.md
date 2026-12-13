# Quickstart: 020 verification

## Prerequisites

- Rust toolchain (MSRV 1.95+), `cargo-nextest`
- Docker (and Podman when testing #723)
- For live differential: `npm install -g @devcontainers/cli@<oracle_to>` matching `parity/oracle.json`
- Optional: OrbStack / remote docker / buildx-less host for #799 cells

## Quality loop

```bash
cargo fmt --all && cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
make test-nextest-fast
```

## Parity

```bash
# PR-gating lanes (no live oracle required for hermetic)
cargo nextest run -E 'binary(=parity_hermetic) | binary(=parity_harness_faults)'

# With registry / docker as available:
cargo nextest run -E 'binary(=parity_registry) | binary(=parity_docker)'

# Live differential (needs pinned oracle + docker):
cargo nextest run --profile parity
```

Authority drift check (report-only):

```bash
./scripts/parity/check-pinned-authorities.sh
```

## Packaged binary matrix (#799)

```bash
# Example shape — record exact asset + commands in the ledger
curl -fsSL -o /tmp/deacon-v0.5.0.tgz <release-asset-url>
# extract, then:
DOCKER_CONTEXT=<nondefault> /path/to/deacon up --workspace-folder <fixture>
# explicit builder / remote DOCKER_HOST / --buildkit never cells likewise
```

## Flake stress

```bash
# #723 isolated
cargo nextest run -E 'binary(=smoke_compose_override_command)' --no-fail-fast

# #785 isolated
cargo nextest run -E 'test(test_down_all_sweeps_stale_by_local_folder)' --no-fail-fast

# Repeat under fuller docker/smoke profiles; log counts into contracts/flake-dossier instances under specs/020…/ or ledger notes
```

## Ledger

Update `docs/readiness/LEDGER.md` rows **06, 07, 08, 09, 11** (and G02–G04 notes) in the same change set as the evidence they cite.

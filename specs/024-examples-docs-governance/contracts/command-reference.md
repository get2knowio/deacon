# Contract: Clap command reference

## Artifact

`docs/CLI_REFERENCE.md` — generated or hybrid-generated from the shipped `Cli` clap definitions.

## Generation

- Prefer `clap::CommandFactory` over hand-maintained flag lists.
- Script or make target: e.g. `scripts/docs/generate-cli-reference.sh` / `make docs-cli-reference`.
- Regeneration MUST be documented in CONTRIBUTING or the script header.

## Required content

1. Top-level commands and short descriptions matching `--help`.
2. Per-subcommand flag summaries (or embedded `--help` text).
3. Env-backed flags called out (`DEACON_*` via clap `env=`).
4. Precedence section (hand-written OK): CLI > env > profile/settings > defaults; pointer to merge-config / override behavior from 016/017/023.
5. Extension limitations: consumer-only; no feature authoring; Deacon-original commands listed.

## Verification

- Hermetic check: reference file exists and contains headings for core commands (`up`, `build`, `exec`, `down`, `read-configuration`, `doctor`, …).
- Optional: CI job or `dev-fast` adjacent check that diff is empty after regenerate (if generator is deterministic).

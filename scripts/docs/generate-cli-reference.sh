#!/usr/bin/env bash
# Regenerate (or --check) docs/CLI_REFERENCE.md from the shipped clap tree.
#
# The renderer is crates/deacon/src/cli_reference.rs. Commit the regenerated
# markdown with the code change that moved the flags.
#
#   make docs-cli-reference
#   make docs-check
#   bash scripts/docs/generate-cli-reference.sh [--check]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
mkdir -p "$ROOT/docs"

args=("$@")
if [ "${#args[@]}" -eq 0 ]; then
	args=("$ROOT/docs/CLI_REFERENCE.md")
elif [ "${#args[@]}" -eq 1 ] && [ "${args[0]}" = "--check" ]; then
	args=(--check "$ROOT/docs/CLI_REFERENCE.md")
fi

cargo run -q -p deacon --example generate_cli_reference -- "${args[@]}"

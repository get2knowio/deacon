#!/usr/bin/env bash
# Regenerate docs/CLI_REFERENCE.md from the shipped clap CommandFactory tree.
#
# The renderer is crates/deacon/src/cli_reference.rs (the example just writes it). It walks
# `Cli::command()` and appends the hand-written precedence and extension
# sections that live in that file. Commit the regenerated markdown with the
# code change that moved the flags.
#
#   make docs-cli-reference
#   bash scripts/docs/generate-cli-reference.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
mkdir -p "$ROOT/docs"
cargo run -q -p deacon --example generate_cli_reference -- "$ROOT/docs/CLI_REFERENCE.md"

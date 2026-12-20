#!/usr/bin/env bash
# Fail if a workflow references a GitHub Action by anything but a full commit SHA.
#
# A tag or branch ref (`@v7`, `@main`) is mutable: whoever controls the action's
# repository can move it, and the next run executes the new code with this
# repository's token. Every remote `uses:` must therefore be `@<40-hex sha>`, with
# a trailing `# <tag>` comment so Dependabot can keep the pin current. Local
# actions (`./…`) and `docker://` images are not GitHub refs and are not checked.
#
# Also: `dtolnay/rust-toolchain` is SHA-pinned too, so the toolchain it installs is
# its `with: toolchain:` input. Any non-`stable` value must equal `rust-version` in
# the root Cargo.toml — the MSRV is raised in lockstep, never by a bot.
#
# Usage: scripts/check-action-pins.sh       (run by scripts/lint-scripts.sh)
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

status=0
mapfile -t files < <(git ls-files '.github/workflows/*.yml' '.github/workflows/*.yaml' '.github/actions/**/action.yml' '.github/actions/**/action.yaml')

# `uses:` lines (step- or job-level), minus local paths and docker images, minus SHA pins.
if unpinned=$(grep -nE '^[[:space:]]*(-[[:space:]]+)?uses:[[:space:]]' "${files[@]}" \
	| grep -vE 'uses:[[:space:]]+["'\'']?(\./|docker://)' \
	| grep -vE 'uses:[[:space:]]+["'\'']?[^@[:space:]]+@[0-9a-f]{40}["'\'']?([[:space:]]|$)'); then
	echo "error: GitHub Actions not pinned to a full commit SHA:" >&2
	printf '  %s\n' "$unpinned" >&2
	echo "Pin each to '@<40-hex sha> # <tag>' (resolve with: git ls-remote https://github.com/<owner>/<repo> 'refs/tags/<tag>^{}')." >&2
	status=1
fi

msrv=$(sed -nE 's/^rust-version[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' Cargo.toml | head -n1)
while IFS= read -r line; do
	[ -n "$line" ] || continue
	value=${line##*toolchain:}
	value=$(echo "$value" | sed -E 's/[[:space:]]*#.*$//; s/^[[:space:]]*//; s/[[:space:]]*$//; s/^"(.*)"$/\1/; s/^'\''(.*)'\''$/\1/')
	if [ "$value" != "stable" ] && [ "$value" != "$msrv" ]; then
		echo "error: rust-toolchain '$value' is neither 'stable' nor the MSRV '$msrv' (Cargo.toml rust-version): $line" >&2
		status=1
	fi
done < <(grep -nE '^[[:space:]]*toolchain:' "${files[@]}" || true)

if [ "$status" -eq 0 ]; then
	echo "${#files[@]} workflow files: every action is SHA-pinned; MSRV toolchain matches $msrv" >&2
fi
exit "$status"

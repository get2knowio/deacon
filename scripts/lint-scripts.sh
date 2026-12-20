#!/usr/bin/env bash
# Lint the repository's shell scripts (shellcheck) and GitHub workflows (actionlint,
# plus scripts/check-action-pins.sh: every action pinned to a commit SHA).
#
# Severity is `warning`: errors and warnings fail, style and info notes do not.
# A deliberate exception is marked inline with `# shellcheck disable=SCxxxx` and
# a one-line reason, never by lowering the bar here.
#
# Not linted, on purpose:
#   parity/fixtures/          vendored upstream fixtures; their bytes feed recorded
#                             fixture hashes, so they are never edited in place.
#   .specify/                 vendored spec-kit tooling, updated from upstream.
#   docs/readiness/evidence/  archived, redacted evidence scripts kept as recorded.
#
# Usage: scripts/lint-scripts.sh            (needs shellcheck and actionlint on PATH)
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

missing=0
for tool in shellcheck actionlint; do
	if ! command -v "$tool" >/dev/null 2>&1; then
		echo "error: $tool is not installed" >&2
		missing=1
	fi
done
[ "$missing" -eq 0 ] || exit 1

status=0

echo "== shellcheck ==" >&2
mapfile -t scripts < <(git ls-files '*.sh' ':!:parity/fixtures/**' ':!:.specify/**' ':!:docs/readiness/evidence/**')
if ! shellcheck --severity=warning "${scripts[@]}"; then
	status=1
fi
echo "${#scripts[@]} scripts checked" >&2

echo "== actionlint ==" >&2
# actionlint runs shellcheck over each `run:` block; hold it to the same severity.
if ! SHELLCHECK_OPTS="--severity=warning" actionlint; then
	status=1
fi

echo "== action pins ==" >&2
if ! scripts/check-action-pins.sh; then
	status=1
fi

exit "$status"

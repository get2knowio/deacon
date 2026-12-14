#!/usr/bin/env bash
# Hermetic drift guard for public doc pins (spec 024 / contracts/doc-pins.md).
# Fails if README or the Pages landing page still advertise the retired pins.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail=0
check() {
	local label="$1" pattern="$2" file="$3"
	if grep -n -E "$pattern" "$file" >/dev/null; then
		echo "FAIL: $label in $file" >&2
		grep -n -E "$pattern" "$file" >&2 || true
		fail=1
	fi
}

check "MSRV badge still says 1.82" "MSRV-1\\.82" README.md
check "download URL still names deacon-v0.2.0-" "deacon-v0\\.2\\.0-" README.md
check "pre-release-only callout" "While only pre-release builds are published" README.md
check "Pages still names deacon-v0.2.0-" "deacon-v0\\.2\\.0-" scripts/pages/index.html
check "Pages still says MSRV 1.82" "MSRV-1\\.82" scripts/pages/index.html
check "ROADMAP calls Podman decided-supported" "Decided: supported" docs/ROADMAP_TO_1.0.md
check "ROADMAP calls Podman resolved-supported" "resolved: supported" docs/ROADMAP_TO_1.0.md

if ! grep -q "MSRV-1.95" README.md; then
	echo "FAIL: README.md MSRV badge is not 1.95" >&2
	fail=1
fi
if ! grep -q "deacon-v0.5.0-" README.md; then
	echo "FAIL: README.md has no deacon-v0.5.0- download URL" >&2
	fail=1
fi
if ! grep -q '"version": "0.92.0"' parity/oracle.json && ! grep -q '"version":"0.92.0"' parity/oracle.json; then
	echo "FAIL: parity/oracle.json is not 0.92.0 (update this guard with the pin)" >&2
	fail=1
fi
if ! grep -q "0.92.0" docs/PARITY.md; then
	echo "FAIL: docs/PARITY.md does not mention the current oracle 0.92.0" >&2
	fail=1
fi

if [[ "$fail" -ne 0 ]]; then
	exit 1
fi
echo "doc pins ok"

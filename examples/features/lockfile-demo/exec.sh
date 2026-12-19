#!/usr/bin/env bash
# Hermetic canary for the committed lockfile. Does not call the registry or the
# container runtime.
#
# Every lockfile scenario runs deacon against the committed
# `devcontainer-lock.json`: `build --frozen-lockfile` reads and checks the
# lockfile before any registry or daemon work, and refuses there when it does
# not match. Each scenario is a refusal on purpose, so the run stops at that
# gate. `deacon upgrade` and `deacon outdated` resolve Features from the
# network and are not part of this script.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; fi
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
# `build` materializes its cache (and progress audit log) before the lockfile
# gate. Keep that inside the scratch directory, not in ~/.deacon/cache.
export DEACON_CACHE_DIR="$WORK/cache"

run() {
	echo "+ $*" >&2
	"$@"
}

# scratch <name>: a copy of the example the scenario may edit. The example
# itself is never modified.
scratch() {
	local dest="$WORK/$1"
	mkdir -p "$dest"
	cp "$SCRIPT_DIR/devcontainer.json" "$SCRIPT_DIR/devcontainer-lock.json" "$dest/"
	printf '%s' "$dest"
}

# frozen_build <workspace>: run the frozen-lockfile gate; prints stderr.
# Succeeding would mean the gate let the run through to the registry, which no
# scenario here intends.
frozen_build() {
	local ws="$1" err
	if err="$(run "$DEACON_BIN" build \
		--workspace-folder "$ws" \
		--config "$ws/devcontainer.json" \
		--frozen-lockfile 2>&1 >/dev/null)"; then
		echo "FAIL: build --frozen-lockfile passed the lockfile gate; this scenario expects a refusal" >&2
		exit 1
	fi
	printf '%s\n' "$err"
}

cd "$SCRIPT_DIR"

echo "== Scenario 1: deacon reads every committed lockfile entry ==" >&2
# The committed lockfile, unchanged, against a config that swaps git:1 for
# python:1. deacon must parse all three entries (version, resolved and integrity
# are required fields), match node:1 and docker-in-docker:2 from the file, and
# name only the two that differ.
ws="$(scratch swap)"
"$PYTHON_BIN" -c '
import json, sys
path = sys.argv[1]
with open(path) as f:
    config = json.load(f)
features = config["features"]
del features["ghcr.io/devcontainers/features/git:1"]
features["ghcr.io/devcontainers/features/python:1"] = {}
with open(path, "w") as f:
    json.dump(config, f, indent=2)
' "$ws/devcontainer.json"
err="$(frozen_build "$ws")"
expect() {
	printf '%s\n' "$err" | grep -qF -- "$1" || {
		echo "FAIL: expected '$1' in the refusal:" >&2
		printf '%s\n' "$err" >&2
		exit 1
	}
}
expect "Lockfile does not match."
expect "Features declared in config but missing from lockfile:"
expect "- ghcr.io/devcontainers/features/python:1"
expect "Features in lockfile but not declared in config:"
expect "- ghcr.io/devcontainers/features/git:1"
for matched in node:1 docker-in-docker:2; do
	if printf '%s\n' "$err" | grep -qF -- "- ghcr.io/devcontainers/features/$matched"; then
		echo "FAIL: $matched is locked and declared, but the refusal names it" >&2
		printf '%s\n' "$err" >&2
		exit 1
	fi
done
echo "  ok: 3 entries parsed; node:1 and docker-in-docker:2 matched; git:1 and python:1 named" >&2

echo "== Scenario 1b: an entry without version, resolved, or integrity is unreadable ==" >&2
for key in version resolved integrity; do
	ws="$(scratch "drop-$key")"
	"$PYTHON_BIN" -c '
import json, sys
path, key = sys.argv[1], sys.argv[2]
with open(path) as f:
    lock = json.load(f)
del lock["features"]["ghcr.io/devcontainers/features/git:1"][key]
with open(path, "w") as f:
    json.dump(lock, f, indent=2)
' "$ws/devcontainer-lock.json" "$key"
	err="$(frozen_build "$ws")"
	expect "Failed to read lockfile"
	expect "missing field \`$key\`"
	echo "  ok: missing $key refused" >&2
done

echo "== Scenario 2: read-configuration accepts the config ==" >&2
run "$DEACON_BIN" read-configuration \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json" >/dev/null
echo "  ok: read-configuration" >&2

echo "All scenarios run." >&2

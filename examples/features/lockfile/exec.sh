#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
LOCKFILE="${SCRIPT_DIR}/.devcontainer/devcontainer-lock.json"

run() {
	echo "+ $*" >&2
	"$@"
}

container_id() {
	docker ps -a --filter "label=devcontainer.source=deacon" --filter "label=devcontainer.name=Feature lockfile lifecycle" --format '{{.ID}}' | head -n1
}

cleanup() {
	local cid
	cid="$(container_id || true)"
	if [ -n "${cid:-}" ]; then
		local image
		image="$(docker inspect -f '{{.Config.Image}}' "$cid" 2>/dev/null || true)"
		docker rm -f "$cid" >/dev/null 2>&1 || true
		# `up` built a Feature-extended image for this container. Remove it too,
		# but only when it is the helper-named image this container ran.
		case "$image" in
		deacon-devcontainer-features:*) docker rmi "$image" >/dev/null 2>&1 || true ;;
		esac
	fi
	rm -f "$LOCKFILE"
}

# Runtime artifacts `deacon up` / `deacon build` may write into this example's
# workspace. Removing only these generated paths leaves the directory exactly as
# committed (#179); the committed `.devcontainer/` config is never touched.
clean_workspace_artifacts() {
	rm -rf \
		"${SCRIPT_DIR}/.devcontainer-state" \
		"${SCRIPT_DIR}/.devcontainer/build-cache" \
		"${SCRIPT_DIR}/.deacon" \
		"${SCRIPT_DIR}/.deacon-temp-build"
	# The lockfile sits beside the config and gains a leading dot when the
	# config basename has one (`.devcontainer.json` -> `.devcontainer-lock.json`).
	rm -f \
		"${SCRIPT_DIR}/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/.devcontainer-lock.json"
}
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"
rm -f "$LOCKFILE"

# Scenario 1: a plain `up` resolves the OCI feature and writes a lockfile that
# pins it to a content digest.
echo "== Scenario 1: up generates devcontainer-lock.json ==" >&2
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "$@" >/dev/null
[ -f "$LOCKFILE" ] || { echo "FAIL: lockfile not generated at ${LOCKFILE}" >&2; exit 1; }
grep -q 'sha256:' "$LOCKFILE" || { echo "FAIL: lockfile has no pinned digest" >&2; exit 1; }
echo "  ok: lockfile written with a digest" >&2

# Scenario 2: --frozen-lockfile succeeds when the lockfile already matches.
echo "== Scenario 2: up --frozen-lockfile passes when lock matches ==" >&2
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --frozen-lockfile "$@" >/dev/null
echo "  ok: frozen up succeeded against a matching lock" >&2

# Scenario 3: tamper the pinned digest -> --frozen-lockfile must fail closed.
echo "== Scenario 3: --frozen-lockfile fails on a mismatched lock ==" >&2
# Flip the resolved digest to a bogus one.
sed -i 's/sha256:[0-9a-f]\{64\}/sha256:0000000000000000000000000000000000000000000000000000000000000000/' "$LOCKFILE"
set +e
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --frozen-lockfile "$@" >/dev/null 2>"${SCRIPT_DIR}/frozen.log"
code=$?
set -e
echo "  exit code: ${code}" >&2
if [ "$code" -eq 0 ]; then
	echo "FAIL: --frozen-lockfile accepted a tampered lockfile" >&2
	rm -f "${SCRIPT_DIR}/frozen.log"; exit 1
fi
rm -f "${SCRIPT_DIR}/frozen.log"
echo "  ok: frozen up rejected the mismatched lock" >&2

echo "All scenarios passed." >&2

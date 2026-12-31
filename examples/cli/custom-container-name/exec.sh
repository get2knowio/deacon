#!/usr/bin/env bash
# Needs a Docker daemon. Exits 2 when Docker is absent so a missing daemon is not a pass.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
NAME="deacon-canary-custom-name"

run() {
	echo "+ $*" >&2
	"$@"
}

if ! docker info >/dev/null 2>&1; then
	echo "NOT-RUN: docker daemon is not available" >&2
	exit 2
fi

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove >/dev/null 2>&1 || true
	docker rm -f "$NAME" >/dev/null 2>&1 || true
	local ids
	ids="$(docker ps -aq --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" 2>/dev/null || true)"
	if [ -n "$ids" ]; then
		# shellcheck disable=SC2086
		docker rm -f $ids >/dev/null 2>&1 || true
	fi
}
clean_workspace_artifacts() {
	rm -rf \
		"${SCRIPT_DIR}/.devcontainer-state" \
		"${SCRIPT_DIR}/.devcontainer/build-cache" \
		"${SCRIPT_DIR}/.deacon" \
		"${SCRIPT_DIR}/.deacon-temp-build"
	rm -f \
		"${SCRIPT_DIR}/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/.devcontainer-lock.json"
}
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

UP_ARGS=(--workspace-folder "$SCRIPT_DIR" --mount-workspace-git-root false)

# `deacon up` prints one JSON document on stdout; pull containerId out of it.
up_container_id() {
	python3 -c 'import json,sys; print(json.load(sys.stdin)["containerId"])'
}

echo "== Default behavior: generated name ==" >&2
default_id="$(run "$DEACON_BIN" up "${UP_ARGS[@]}" --remove-existing-container | up_container_id)"
default_name="$(docker inspect -f '{{.Name}}' "$default_id" | sed 's#^/##')"
if ! printf '%s' "$default_name" | grep -Eq '^deacon-[0-9a-f]{8}$'; then
	echo "FAIL: generated name '$default_name' does not look like deacon-<8 hex>" >&2
	exit 1
fi
echo "  ok: generated name $default_name" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove >/dev/null
if docker inspect "$default_id" >/dev/null 2>&1; then
	echo "FAIL: $default_name still present after down --remove" >&2
	exit 1
fi

echo "== With custom name (--container-name) ==" >&2
first_id="$(run "$DEACON_BIN" up "${UP_ARGS[@]}" --remove-existing-container --container-name "$NAME" | up_container_id)"
got_name="$(docker inspect -f '{{.Name}}' "$NAME" | sed 's#^/##')" || { echo "FAIL: container $NAME was not created" >&2; exit 1; }
[ "$got_name" = "$NAME" ] || { echo "FAIL: expected name $NAME, got $got_name" >&2; exit 1; }
echo "  ok: named container exists" >&2

echo "== Existing name without --remove-existing-container: reused ==" >&2
reuse_id="$(run "$DEACON_BIN" up "${UP_ARGS[@]}" --container-name "$NAME" | up_container_id)"
if [ "$reuse_id" != "$first_id" ]; then
	echo "FAIL: expected reuse of $first_id, got $reuse_id" >&2
	exit 1
fi
echo "  ok: same container reused" >&2

echo "== Custom name with other flags (--remove-existing-container --skip-post-create): recreated ==" >&2
recreated_id="$(run "$DEACON_BIN" up "${UP_ARGS[@]}" --remove-existing-container --skip-post-create --container-name "$NAME" | up_container_id)"
if [ "$recreated_id" = "$first_id" ]; then
	echo "FAIL: --remove-existing-container kept the old container $first_id" >&2
	exit 1
fi
if docker inspect "$first_id" >/dev/null 2>&1; then
	echo "FAIL: old container $first_id still present after recreate" >&2
	exit 1
fi
[ "$(docker inspect -f '{{.Name}}' "$recreated_id" | sed 's#^/##')" = "$NAME" ] || { echo "FAIL: recreated container lost its name" >&2; exit 1; }
echo "  ok: recreated under the same name" >&2

echo "== down --remove ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove >/dev/null
if docker inspect "$NAME" >/dev/null 2>&1; then
	echo "FAIL: $NAME still present after down --remove" >&2
	exit 1
fi
echo "  ok: removed" >&2

echo "== Error handling: invalid name is rejected by the runtime ==" >&2
set +e
invalid_out="$(run "$DEACON_BIN" up "${UP_ARGS[@]}" --container-name 'invalid name!' 2>/dev/null)"
invalid_rc=$?
set -e
if [ "$invalid_rc" -eq 0 ]; then
	echo "FAIL: up with an invalid container name exited 0" >&2
	exit 1
fi
if [ "$(printf '%s' "$invalid_out" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("outcome"))')" != "error" ]; then
	echo "FAIL: expected an error outcome on stdout, got: $invalid_out" >&2
	exit 1
fi
if ! printf '%s' "$invalid_out" | grep -q 'invalid container name'; then
	echo "FAIL: expected the runtime's 'invalid container name' message, got: $invalid_out" >&2
	exit 1
fi
leftover="$(docker ps -aq --filter "label=devcontainer.local_folder=${SCRIPT_DIR}")"
if [ -n "$leftover" ]; then
	echo "FAIL: containers left for this workspace: $leftover" >&2
	exit 1
fi
echo "  ok: rejected (exit $invalid_rc), nothing created" >&2

echo "All scenarios run." >&2

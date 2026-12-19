#!/usr/bin/env bash
# Needs a Docker daemon and curl. Covers the README: `--forward-port` (single, repeated,
# host:container) is merged into the effective forwardPorts, and `--auto-forward` makes
# a detached forwarder that really answers on a host port, and on the requested host
# port for `--forward-port HOST:CONTAINER` (#824).
# `forwardPorts` entries are forwarding HINTS: `up` does not `docker run -p` them (only
# `appPort` is published), so the reachability assertion uses the forwarder, which picks a
# free loopback port itself. No fixed host port is bound, so there is nothing to collide with.
# The forwarder state goes to a throwaway --user-data-folder so the canary leaves nothing
# in ~/.deacon.
# Image tag is pinned in .devcontainer/devcontainer.json (nginx:1.27-alpine).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
}

if ! docker info >/dev/null 2>&1; then
	echo "NOT-RUN: docker daemon is not available" >&2
	exit 2
fi
command -v curl >/dev/null 2>&1 || { echo "NOT-RUN: curl is not installed" >&2; exit 2; }

UDF="$(mktemp -d)"

container_ids() {
	docker ps -a --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" --format '{{.ID}}'
}

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --user-data-folder "$UDF" --remove >/dev/null 2>&1 || true
	container_ids | xargs -r docker rm -f >/dev/null 2>&1 || true
	rm -rf "$UDF"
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

up() {
	run "$DEACON_BIN" up \
		--workspace-folder "$SCRIPT_DIR" \
		--user-data-folder "$UDF" \
		--remove-existing-container \
		--mount-workspace-git-root false \
		"$@"
}

forward_ports_of() {
	python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["configuration"].get("forwardPorts")))'
}

echo "== Scenario: --forward-port host:container ==" >&2
fp="$(up --include-configuration --forward-port 8080:80 | forward_ports_of)"
[ "$fp" = '["8080:80"]' ] || { echo "FAIL: forwardPorts is $fp, expected [\"8080:80\"]" >&2; exit 1; }
[ -n "$(container_ids)" ] || { echo "FAIL: no container after up" >&2; exit 1; }
echo "  ok: forwardPorts = $fp" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --user-data-folder "$UDF" --remove >/dev/null

echo "== Scenario: repeated --forward-port ==" >&2
fp="$(up --include-configuration --forward-port 8080 --forward-port 3000 | forward_ports_of)"
[ "$fp" = '[8080, 3000]' ] || { echo "FAIL: forwardPorts is $fp, expected [8080, 3000]" >&2; exit 1; }
echo "  ok: forwardPorts = $fp" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --user-data-folder "$UDF" --remove >/dev/null

echo "== Scenario: --auto-forward makes the port reachable on the host ==" >&2
up --auto-forward --forward-port 80 >/dev/null
log=""
local_port=""
for _ in $(seq 1 30); do
	log="$(cat "$UDF"/forward_daemon_*.log 2>/dev/null || true)"
	local_port="$(printf '%s\n' "$log" | sed -n 's#^Forwarding container 80 -> http://127.0.0.1:\([0-9][0-9]*\).*#\1#p' | head -n 1)"
	[ -n "$local_port" ] && break
	sleep 1
done
[ -n "$local_port" ] || { echo "FAIL: forwarder never reported a local port for container 80" >&2; printf '%s\n' "$log" >&2; exit 1; }
code=""
for _ in $(seq 1 15); do
	code="$(curl -s -m 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:${local_port}/" || true)"
	[ "$code" = "200" ] && break
	sleep 1
done
[ "$code" = "200" ] || { echo "FAIL: http://127.0.0.1:${local_port}/ answered '$code', expected 200" >&2; exit 1; }
echo "  ok: container port 80 answers 200 on 127.0.0.1:${local_port}" >&2

echo "== Scenario: --auto-forward honors HOST:CONTAINER ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --user-data-folder "$UDF" --remove >/dev/null
sleep 1
rm -f "$UDF"/forward_daemon_*.log
# A host port that is free right now (not a fixed number, so nothing collides).
want_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
up --auto-forward --forward-port "${want_port}:80" >/dev/null
host_port=""
for _ in $(seq 1 30); do
	log="$(cat "$UDF"/forward_daemon_*.log 2>/dev/null || true)"
	host_port="$(printf '%s\n' "$log" | sed -n 's#^Forwarding container 80 -> http://127.0.0.1:\([0-9][0-9]*\).*#\1#p' | head -n 1)"
	[ -n "$host_port" ] && break
	sleep 1
done
[ "$host_port" = "$want_port" ] || { echo "FAIL: forwarder bound '$host_port', expected requested host port $want_port" >&2; printf '%s\n' "$log" >&2; exit 1; }
code=""
for _ in $(seq 1 15); do
	code="$(curl -s -m 3 -o /dev/null -w '%{http_code}' "http://127.0.0.1:${host_port}/" || true)"
	[ "$code" = "200" ] && break
	sleep 1
done
[ "$code" = "200" ] || { echo "FAIL: http://127.0.0.1:${host_port}/ answered '$code', expected 200" >&2; exit 1; }
echo "  ok: ${want_port}:80 answers 200 on the requested host port" >&2
local_port="$host_port"

echo "== down --remove ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --user-data-folder "$UDF" --remove >/dev/null
[ -z "$(container_ids)" ] || { echo "FAIL: containers remain" >&2; exit 1; }
sleep 1
if curl -s -m 2 -o /dev/null "http://127.0.0.1:${local_port}/"; then
	echo "FAIL: forwarder still answers after down" >&2
	exit 1
fi
echo "  ok: container removed, forwarder torn down" >&2

echo "All scenarios run." >&2

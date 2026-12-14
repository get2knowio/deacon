#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

# README: demonstrates default (no profiles), dev, test, prod, and combined profiles.
run() {
	echo "+ $*" >&2
	"$@"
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
cd "$SCRIPT_DIR"
EXTRA_ARGS=("$@")
PROJECT="myapp" # top-level `name:` in docker-compose.yml

# Profiled services are only torn down when their profile is active, so enable
# every profile for teardown. `-v` removes the project's named volume.
teardown() {
	docker compose -p "$PROJECT" --profile '*' down -v --remove-orphans >/dev/null 2>&1 || true
}

assert_nothing_left() {
	local kind left
	for kind in container volume network; do
		if [ "$kind" = container ]; then
			left="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT}")"
		else
			left="$(docker "$kind" ls -q --filter "label=com.docker.compose.project=${PROJECT}")"
		fi
		if [ -n "$left" ]; then
			echo "FAIL: ${kind}(s) of compose project ${PROJECT} left behind: ${left}" >&2
			exit 1
		fi
	done
}

trap 'teardown; clean_workspace_artifacts' EXIT

# Args: COMPOSE_PROFILES value ("" for none), label, expected running services
# (space-separated, sorted).
run_profile() {
	local profile_env="$1"
	local label="$2"
	local expected="$3"
	local out got project
	echo "== ${label} ==" >&2
	if [ -n "$profile_env" ]; then
		# `run VAR=value cmd` doesn't propagate VAR to the child — `run`
		# sees VAR=value as a positional arg. Use `env` to set the var.
		out="$(run env COMPOSE_PROFILES="$profile_env" "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "${EXTRA_ARGS[@]}")"
	else
		out="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "${EXTRA_ARGS[@]}")"
	fi
	project="$(printf '%s' "$out" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["outcome"]=="success", d; print(d["composeProjectName"])')"
	if [ "$project" != "$PROJECT" ]; then
		echo "FAIL: composeProjectName '$project', want '$PROJECT'" >&2
		exit 1
	fi
	got="$(docker compose -p "$PROJECT" ps --services --status running | sort | tr '\n' ' ' | sed 's/ $//')"
	if [ "$got" != "$expected" ]; then
		echo "FAIL: running services '$got', want '$expected'" >&2
		exit 1
	fi
	echo "  ok: running services: $got" >&2
}

# README default path: no profiles
run_profile "" "Default (No Profiles) -> services: app, cache" "app cache"
teardown
assert_nothing_left

# README: Development Profile
run_profile "dev" "Development Profile -> services: app, cache, mailpit" "app cache mailpit"
teardown
assert_nothing_left

# README: Multiple Profiles (dev,test)
run_profile "dev,test" "Multiple Profiles (dev,test) -> services: app, cache, mailpit, test-db" "app cache mailpit test-db"
teardown
assert_nothing_left

# README: Testing Profile Only
run_profile "test" "Testing Profile Only -> services: app, cache, test-db" "app cache test-db"
teardown
assert_nothing_left

# README: Production Simulation (prod). nginx serves the committed nginx.conf.
run_profile "prod" "Production Simulation (prod) -> services: app, cache, nginx" "app cache nginx"
body="$(docker compose -p "$PROJECT" exec -T nginx wget -qO- http://127.0.0.1/)"
if [ "$body" != "compose-profiles prod nginx" ]; then
	echo "FAIL: nginx did not serve the committed nginx.conf (got '$body')" >&2
	exit 1
fi
echo "  ok: nginx serves nginx.conf" >&2
teardown
assert_nothing_left

echo "All compose-profiles scenarios passed ✓" >&2

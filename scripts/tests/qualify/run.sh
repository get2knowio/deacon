#!/usr/bin/env bash
# Hermetic tests for scripts/qualify (common.sh + run-shapes.sh).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
# shellcheck source=scripts/qualify/common.sh
source "$ROOT/scripts/qualify/common.sh"

pass=0
ok() { pass=$((pass + 1)); echo "ok: $1"; }

tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT

# --- resolve_bin_to_absolute: cwd file beats PATH shadow ---
shadow_bin="$tmpdir/shadow"
mkdir -p "$shadow_bin/ws"
printf '#!/bin/sh\necho deacon 0.0.0-shadow\n' >"$shadow_bin/deacon"
chmod +x "$shadow_bin/deacon"
printf '#!/bin/sh\necho deacon 9.9.9-real\n' >"$shadow_bin/ws/deacon"
chmod +x "$shadow_bin/ws/deacon"
(
  cd "$shadow_bin/ws"
  export PATH="$shadow_bin:$PATH"
  resolved=$(resolve_bin_to_absolute deacon)
  real=$(resolve_bin_to_absolute ./deacon)
  [[ "$resolved" == "$real" ]]
  ver=$("$resolved" --version)
  [[ "$ver" == *9.9.9-real* ]]
)
ok "resolve_bin prefers ./deacon over PATH shadow"

digest_a=$(sha256_file "$shadow_bin/ws/deacon")
digest_b=$(sha256_file "$(resolve_bin_to_absolute "$shadow_bin/ws/deacon")")
[[ "$digest_a" == "$digest_b" ]]
ok "sha256 uses same resolved path"

# --- /usr/bin/true must not pass assert_deacon_binary ---
if command -v true >/dev/null 2>&1; then
  if assert_deacon_binary "$(command -v true)" 2>/dev/null; then
    echo "FAIL: /usr/bin/true must not identify as deacon" >&2
    exit 1
  fi
  ok "assert_deacon_binary rejects /usr/bin/true"
fi

# --- run-shapes NOT-RUN without runtime ---
set +e
out=$("$ROOT/scripts/qualify/run-shapes.sh" --runtime docker --bin /bin/echo 2>&1)
ec=$?
set -e
[[ "$ec" -eq 2 ]]
printf '%s' "$out" | grep -q 'NOT-RUN'
ok "run-shapes exits 2 NOT-RUN for non-deacon binary"

# --- fixtures embed workspace mount keys ---
grep -q 'workspaceMount' "$ROOT/scripts/qualify/run-shapes.sh"
grep -q 'localWorkspaceFolder' "$ROOT/scripts/qualify/run-shapes.sh"
grep -q '../:/workspace' "$ROOT/scripts/qualify/run-shapes.sh"
ok "run-shapes fixtures declare workspace mounts"

# --- Compose-built images are scoped by this run's project label ---
# The Compose shape's service image (`<project>-app`) used to leak on every run.
grep -q 'com.docker.compose.project' "$ROOT/scripts/qualify/run-shapes.sh"
grep -q 'list_compose_project_image_refs' "$ROOT/scripts/qualify/run-shapes.sh"
ok "run-shapes removes Compose-built images by project label"

# Image refs a run-shapes run may create: helper tags and Compose-built images.
qualify_owned_images() {
  {
    docker image ls -a --format '{{.Repository}}:{{.Tag}} {{.ID}}' \
      | awk '$1 ~ /^(deacon-build|deacon-devcontainer-features):/ { print $2 }'
    docker image ls -a --filter label=com.docker.compose.project --format '{{.ID}}'
  } | sort -u
}

# --- optional Docker smoke (only when a cargo-built binary exists) ---
if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  DEACON_BIN=""
  TARGET_ROOT="${CARGO_TARGET_DIR:-$ROOT/target}"
  if [[ -x "$TARGET_ROOT/debug/deacon" ]]; then
    DEACON_BIN="$TARGET_ROOT/debug/deacon"
  elif [[ -x "$TARGET_ROOT/release/deacon" ]]; then
    DEACON_BIN="$TARGET_ROOT/release/deacon"
  fi
  if [[ -z "$DEACON_BIN" ]]; then
    echo "NOT RUN: docker smoke (daemon ok but no $TARGET_ROOT/debug or release deacon; see smoke_qualify_run_shapes in integration)"
  else
    json=$(mktemp)
    owned_before=$(qualify_owned_images)
    set +e
    "$ROOT/scripts/qualify/run-shapes.sh" --runtime docker --bin "$DEACON_BIN" >"$json"
    ec=$?
    set -e
    if [[ "$ec" -ne 0 ]]; then
      cat "$json" >&2
      echo "FAIL: run-shapes docker smoke exited $ec" >&2
      exit 1
    fi
    python3 -c 'import json,sys
doc=json.load(open(sys.argv[1]))
assert doc["result"]=="pass", doc
assert all(s["result"]=="pass" for s in doc["shapes"]), doc["shapes"]
assert "deacon" in (doc.get("binary_version") or "")' "$json"
    ok "run-shapes docker smoke passed all shapes"
    # A concurrent Compose build by something else on this daemon would show
    # here too; this smoke assumes the daemon is otherwise quiet.
    leaked=$(comm -13 <(printf '%s\n' "$owned_before") <(qualify_owned_images))
    if [[ -n "$leaked" ]]; then
      echo "FAIL: run-shapes left images behind:" >&2
      printf '%s\n' "$leaked" | xargs -r docker image inspect --format '{{.Id}} {{.RepoTags}}' >&2 || true
      exit 1
    fi
    ok "run-shapes docker smoke leaves no helper or Compose-built image"
  fi
else
  echo "NOT RUN: docker smoke (no usable docker daemon on this host)"
fi

echo "qualify script tests passed: $pass"
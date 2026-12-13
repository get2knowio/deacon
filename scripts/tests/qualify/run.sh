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

# --- optional Docker smoke (only when a cargo-built binary exists) ---
if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  DEACON_BIN=""
  if [[ -x "$ROOT/target/debug/deacon" ]]; then
    DEACON_BIN="$ROOT/target/debug/deacon"
  elif [[ -x "$ROOT/target/release/deacon" ]]; then
    DEACON_BIN="$ROOT/target/release/deacon"
  fi
  if [[ -z "$DEACON_BIN" ]]; then
    echo "NOT RUN: docker smoke (daemon ok but no target/debug or target/release deacon; see smoke_qualify_run_shapes in integration)"
  else
    json=$(mktemp)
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
  fi
else
  echo "NOT RUN: docker smoke (no usable docker daemon on this host)"
fi

echo "qualify script tests passed: $pass"
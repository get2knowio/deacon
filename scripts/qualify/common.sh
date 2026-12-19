# Shared helpers for qualification scripts. Source, do not execute.
# shellcheck shell=bash

# Resolve --bin to a single absolute path. Prefer a file in the current
# directory over PATH when the argument has no slash (fixes PATH shadowing).
resolve_bin_to_absolute() {
  local raw=$1
  local dir base resolved
  if [[ -z "$raw" ]]; then
    return 1
  fi
  if [[ "$raw" == /* ]]; then
    resolved=$raw
  elif [[ "$raw" == */* ]]; then
    dir=$(cd "$(dirname "$raw")" && pwd)
    base=$(basename "$raw")
    resolved="${dir}/${base}"
  elif [[ -f "./${raw}" ]]; then
    resolved="$(cd . && pwd)/${raw}"
  else
    resolved=$(command -v "$raw") || return 1
  fi
  if command -v readlink >/dev/null 2>&1; then
    readlink -f "$resolved"
  else
    # macOS without GNU readlink: python realpath fallback
    python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$resolved"
  fi
}

sha256_file() {
  local f=$1
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$f" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$f" | awk '{print $1}'
  else
    python3 -c 'import hashlib,sys; h=hashlib.sha256();
import pathlib
p=pathlib.Path(sys.argv[1])
with p.open("rb") as f:
    for chunk in iter(lambda: f.read(1<<20), b""):
        h.update(chunk)
print(h.hexdigest())' "$f"
  fi
}

# Verifies the path is an executable deacon (not a shell stub on PATH).
assert_deacon_binary() {
  local bin=$1
  local ver
  if [[ ! -f "$bin" || ! -x "$bin" ]]; then
    echo "not executable: $bin" >&2
    return 1
  fi
  ver=$("$bin" --version 2>&1) || {
    echo "binary --version failed: $bin" >&2
    return 1
  }
  if [[ "$ver" != *deacon* ]]; then
    echo "binary does not look like deacon (--version: ${ver})" >&2
    return 1
  fi
  return 0
}
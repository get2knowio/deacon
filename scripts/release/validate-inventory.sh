#!/usr/bin/env bash
# Fail closed unless DIR holds the expected asset set for VERSION and every
# archive digest matches SHA256SUMS and its .sha256 companion.
# Usage: validate-inventory.sh <version> <asset-dir>
set -euo pipefail

VERSION="${1:?version}"
DIR="${2:?asset-dir}"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

fail() {
  echo "ERROR: $*" >&2
  exit 1
}

[[ -d "$DIR" ]] || fail "asset directory not found: $DIR"

missing=0
while IFS= read -r name; do
  if [[ ! -s "$DIR/$name" ]]; then
    echo "ERROR: missing or empty asset: $name" >&2
    missing=1
  fi
done < <(expected_asset_names "$VERSION")
[[ "$missing" -eq 0 ]] || exit 1

file_sha256() {
  local f="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$f" | awk '{ print tolower($1) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$f" | awk '{ print tolower($1) }'
  else
    fail "no checksum tool available to validate inventory"
  fi
}

# Exact basename match. Strips CR so Windows-authored lines compare cleanly.
lookup_sha256() {
  local archive_name="$1"
  local sums_file="$2"
  local line hash name matches=0 found=""
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    [[ -z "$line" || "${line:0:1}" == "#" ]] && continue
    hash=$(printf '%s\n' "$line" | awk '{ print $1 }')
    name=$(printf '%s\n' "$line" | awk '{ print $2 }')
    name="${name#\*}"
    name="${name%$'\r'}"
    if [[ "$name" == "$archive_name" ]]; then
      matches=$((matches + 1))
      found="$hash"
    fi
  done <"$sums_file"
  if [[ "$matches" -ne 1 ]]; then
    echo "ERROR: checksum line for ${archive_name} matched ${matches} times in $(basename "$sums_file")" >&2
    return 1
  fi
  if [[ ! "$found" =~ ^[0-9a-fA-F]{64}$ ]]; then
    echo "ERROR: malformed checksum for ${archive_name}" >&2
    return 1
  fi
  printf '%s\n' "$found" | tr '[:upper:]' '[:lower:]'
}

expected_lines=$(expected_checksum_count)
actual_lines=$(grep -cve '^[[:space:]]*$' "$DIR/SHA256SUMS" || true)
[[ "$actual_lines" -eq "$expected_lines" ]] || fail "SHA256SUMS has ${actual_lines} lines, expected ${expected_lines}"

while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  archive="deacon-${VERSION}-${target}.${ext}"
  expected=$(lookup_sha256 "$archive" "$DIR/SHA256SUMS") || fail "unreadable SHA256SUMS entry for ${archive}"
  companion=$(lookup_sha256 "$archive" "$DIR/${archive}.sha256") || fail "unreadable companion checksum for ${archive}"
  actual=$(file_sha256 "$DIR/$archive")
  [[ "$actual" == "$expected" ]] || fail "SHA256SUMS digest mismatch for ${archive}"
  [[ "$companion" == "$expected" ]] || fail "companion .sha256 mismatch for ${archive}"
done < <(release_matrix_rows)

echo "inventory ok: ${VERSION} ($(expected_checksum_count) archives)"

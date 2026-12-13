#!/usr/bin/env bash
# Assemble SHA256SUMS from per-target *.sha256 files in DIR.
# Fails closed unless the file count equals the expected matrix size.
# Usage: assemble-checksums.sh <dir>
set -euo pipefail

DIR="${1:-.}"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

if [[ ! -d "$DIR" ]]; then
  echo "ERROR: checksum directory not found: $DIR" >&2
  exit 1
fi

expected=$(expected_checksum_count)
files=()
while IFS= read -r f; do
  files+=("$f")
done < <(find "$DIR" -maxdepth 1 -type f -name '*.sha256' | sort)
actual=${#files[@]}

if [[ "$actual" -ne "$expected" ]]; then
  echo "ERROR: expected ${expected} per-target checksum files, found ${actual}." >&2
  echo "Refusing to publish a partial SHA256SUMS." >&2
  exit 1
fi

for f in "${files[@]}"; do
  if [[ ! -s "$f" ]]; then
    echo "ERROR: empty checksum file: $f" >&2
    exit 1
  fi
done

# Sort by the archive name (field 2) so a rerun produces identical bytes.
# shellcheck disable=SC2016
awk '{ sub(/\r$/, ""); print }' "${files[@]}" | sort -k2 >"$DIR/SHA256SUMS"

if [[ ! -s "$DIR/SHA256SUMS" ]]; then
  echo "ERROR: SHA256SUMS is empty" >&2
  exit 1
fi

lines=$(grep -cve '^[[:space:]]*$' "$DIR/SHA256SUMS" || true)
if [[ "$lines" -ne "$expected" ]]; then
  echo "ERROR: SHA256SUMS has ${lines} lines, expected ${expected}" >&2
  exit 1
fi

echo "Assembled SHA256SUMS (${lines} entries)"

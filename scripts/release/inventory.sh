#!/usr/bin/env bash
# Expected release asset inventory for the eight-target matrix in release.yml.
# Source this file, or run: inventory.sh count | inventory.sh names <version>
set -euo pipefail

# target and archive extension, one pair per line. Order matches release.yml.
release_matrix_rows() {
  cat <<'EOF'
x86_64-unknown-linux-gnu tar.gz
aarch64-apple-darwin tar.gz
x86_64-pc-windows-msvc zip
x86_64-apple-darwin tar.gz
x86_64-unknown-linux-musl tar.gz
aarch64-unknown-linux-musl tar.gz
aarch64-unknown-linux-gnu tar.gz
aarch64-pc-windows-msvc zip
EOF
}

expected_checksum_count() {
  release_matrix_rows | awk 'NF { n++ } END { print n + 0 }'
}

expected_asset_names() {
  local version="$1"
  local target ext
  if [[ -z "$version" ]]; then
    echo "expected_asset_names: version is required" >&2
    return 2
  fi
  while read -r target ext; do
    [[ -z "${target:-}" ]] && continue
    printf 'deacon-%s-%s.%s\n' "$version" "$target" "$ext"
    printf 'deacon-%s-%s.%s.sha256\n' "$version" "$target" "$ext"
    printf 'sbom-%s-%s.spdx.json\n' "$version" "$target"
    # Per-target build toolchain note (the create-release runner is not the builder).
    printf 'RUSTC_VERSION-%s.txt\n' "$target"
  done < <(release_matrix_rows)
  printf '%s\n' SHA256SUMS
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  case "${1:-}" in
    count) expected_checksum_count ;;
    names)
      if [[ -z "${2:-}" ]]; then
        echo "usage: inventory.sh names <version>" >&2
        exit 2
      fi
      expected_asset_names "$2"
      ;;
    *)
      echo "usage: inventory.sh count | names <version>" >&2
      exit 2
      ;;
  esac
fi

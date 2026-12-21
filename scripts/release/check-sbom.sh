#!/usr/bin/env bash
# Fail closed unless an SBOM describes deacon's real dependency graph.
#
# v0.6.0-rc.1 shipped an "SBOM" whose only package was the build directory:
# syft was pointed at target/<triple>/release and found no Rust metadata in it.
# This guard is what turns that failure mode into a red build job instead of a
# published asset nobody looks at.
#
# Checks: SPDX JSON of the version the attestation predicate type names, at
# least MIN distinct Cargo crates (pkg:cargo purls), and each REQUIRED crate present.
#
# MIN was chosen from a measurement, not a guess: `cargo auditable build
# --release` of deacon v0.6.0 for x86_64-unknown-linux-gnu, scanned by syft
# 1.58.0, lists 196 Cargo packages (191 distinct crate names, which is what
# this counts). 100 is roughly half of that, so ordinary dependency churn
# passes and an SBOM that lost the graph does not.
#
# Usage: check-sbom.sh <sbom.spdx.json> [min-packages]
# Requires: jq
set -euo pipefail

SBOM="${1:?sbom path}"
MIN="${2:-${SBOM_MIN_PACKAGES:-100}}"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

REQUIRED=(tokio serde clap reqwest deacon-core)

fail() {
  echo "ERROR: $*" >&2
  exit 1
}

[[ -s "$SBOM" ]] || fail "SBOM missing or empty: $SBOM"
command -v jq >/dev/null 2>&1 || fail "jq is required to check the SBOM"
[[ "$MIN" =~ ^[0-9]+$ ]] || fail "minimum package count must be an integer (got '$MIN')"

# `tr -d '\r'`: jq on Windows runners writes CRLF in text mode.
version=$(jq -r '.spdxVersion // empty' "$SBOM" | tr -d '\r') || fail "$SBOM is not valid JSON"
[[ "$version" == "$SBOM_SPDX_VERSION" ]] ||
  fail "$(basename "$SBOM") is '${version:-not SPDX}', expected ${SBOM_SPDX_VERSION} (the attestation predicate type is derived from it)"

# One line per Cargo package: its purl name. Packages without a pkg:cargo purl
# (the scanned file itself, for example) do not count toward the graph.
names=$(jq -r '
  .packages[]?
  | [.externalRefs[]? | select(.referenceType == "purl") | .referenceLocator
     | select(startswith("pkg:cargo/"))][0] // empty
  | sub("^pkg:cargo/"; "") | sub("@.*$"; "")' "$SBOM" | tr -d '\r' | sort -u)
count=$(printf '%s\n' "$names" | awk 'NF { n++ } END { print n + 0 }')

if [[ "$count" -lt "$MIN" ]]; then
  fail "$(basename "$SBOM") lists ${count} distinct Cargo crates, expected at least ${MIN}. The SBOM does not describe the dependency graph."
fi

missing=()
for crate in "${REQUIRED[@]}"; do
  if ! printf '%s\n' "$names" | grep -qxF "$crate"; then
    missing+=("$crate")
  fi
done
[[ "${#missing[@]}" -eq 0 ]] || fail "$(basename "$SBOM") is missing required crates: ${missing[*]}"

echo "sbom ok: $(basename "$SBOM") (${version}, ${count} distinct Cargo crates; ${REQUIRED[*]} present)"

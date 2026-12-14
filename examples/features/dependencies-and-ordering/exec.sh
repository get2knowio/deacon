#!/usr/bin/env bash
# Consumer canary. `deacon features plan` is feature-authoring and is not shipped.
#
# Asserts on what deacon COMPUTES from the three local Features, not on the
# config it echoes: `read-configuration --include-features-configuration`
# resolves every `./.devcontainer/feature-*` directory, reads its metadata, and
# reports the Feature sets in resolved install order. Deleting a Feature
# directory, or dropping feature-c's `dependsOn`, makes this script fail.
# No Docker and no network.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

run() {
	echo "+ $*" >&2
	"$@"
}

# install_order <workspace>: the resolved install order, one id per line.
install_order() {
	local ws="$1" out
	out="$(run "$DEACON_BIN" read-configuration \
		--workspace-folder "$ws" \
		--config "$ws/devcontainer.json" \
		--include-features-configuration)"
	printf '%s' "$out" | python3 -c '
import json, sys
doc = json.load(sys.stdin)
for feature_set in doc["featuresConfiguration"]["featureSets"]:
    if feature_set["sourceInformation"]["type"] != "file-path":
        sys.exit("FAIL: a Feature did not resolve from its local directory: %r" % feature_set["sourceInformation"])
    for feature in feature_set["features"]:
        print(feature["id"])
'
}

# copy_example: a scratch copy for the what-if scenarios. The example itself is
# never modified.
copy_example() {
	local dest="$WORK/$1"
	mkdir -p "$dest"
	cp -R "$SCRIPT_DIR/devcontainer.json" "$SCRIPT_DIR/.devcontainer" "$dest/"
	printf '%s' "$dest"
}

# add_depends_on <feature dir> <dependency>: add a dependsOn entry.
add_depends_on() {
	python3 -c '
import json, sys
path = sys.argv[1] + "/devcontainer-feature.json"
with open(path) as f:
    meta = json.load(f)
meta.setdefault("dependsOn", {})[sys.argv[2]] = {}
with open(path, "w") as f:
    json.dump(meta, f, indent="\t")
' "$1" "$2"
}

cd "$SCRIPT_DIR"

echo "== 1. resolved install order puts feature-c after feature-a and feature-b ==" >&2
order="$(install_order "$SCRIPT_DIR")"
printf '  order: %s\n' "$(printf '%s' "$order" | paste -sd' ' -)" >&2
expected=$'feature-a\nfeature-b\nfeature-c'
if [[ "$order" != "$expected" ]]; then
	echo "FAIL: expected install order feature-a feature-b feature-c (independents in id order, then their dependent)" >&2
	exit 1
fi
echo "  ok: feature-c installs last" >&2

echo "== 2. dependsOn reorders independents (scratch copy: feature-a dependsOn feature-b) ==" >&2
ws="$(copy_example reorder)"
add_depends_on "$ws/.devcontainer/feature-a" "./.devcontainer/feature-b"
order="$(install_order "$ws")"
printf '  order: %s\n' "$(printf '%s' "$order" | paste -sd' ' -)" >&2
expected=$'feature-b\nfeature-a\nfeature-c'
if [[ "$order" != "$expected" ]]; then
	echo "FAIL: expected feature-b feature-a feature-c once feature-a depends on feature-b" >&2
	exit 1
fi
echo "  ok: feature-b moved ahead of feature-a" >&2

echo "== 3. a dependency cycle is refused (scratch copy: feature-a dependsOn feature-c) ==" >&2
ws="$(copy_example cycle)"
add_depends_on "$ws/.devcontainer/feature-a" "./.devcontainer/feature-c"
if err="$(run "$DEACON_BIN" read-configuration \
	--workspace-folder "$ws" \
	--config "$ws/devcontainer.json" \
	--include-features-configuration 2>&1 >/dev/null)"; then
	echo "FAIL: a feature-a -> feature-c -> feature-a cycle was accepted" >&2
	exit 1
fi
if ! printf '%s\n' "$err" | grep -q 'Dependency cycle detected'; then
	echo "FAIL: the cycle was refused, but not as a dependency cycle:" >&2
	printf '%s\n' "$err" >&2
	exit 1
fi
echo "  ok: cycle refused" >&2

echo "All scenarios run." >&2

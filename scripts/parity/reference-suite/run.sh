#!/usr/bin/env bash
# Run the reference Dev Containers CLI's own mocha test suite against deacon.
#
# Clones @devcontainers/cli at the oracle pin (parity/oracle.json), builds its real npm tarball and a
# shim tarball whose `devcontainer` bin runs deacon, then runs every class-A test in
# classification.tsv twice -- once per CLI -- and writes a per-test verdict report. No test is edited:
# the e2e tests `npm install devcontainers-cli-<version>.tgz` from the repository root, so swapping
# that tarball (and the root `devcontainer.js`, which cli.docker-arg.test.ts runs with `node`)
# redirects them. See docs/PARITY.md, "Running the reference CLI's own test suite".
#
# Usage:
#   scripts/parity/reference-suite/run.sh --deacon target/release/deacon [options]
#
# Options:
#   --deacon PATH     deacon binary to test (required unless --side reference or --check-only)
#   --work DIR        working directory (default: target/reference-suite)
#   --ref-dir DIR     use an existing checkout of the reference at the pin instead of cloning one
#   --file SUBSTR     run only files whose path contains SUBSTR (repeatable)
#   --grep REGEX      run only class-A tests whose full title matches REGEX
#   --side SIDE       both (default), reference or deacon
#   --jobs N          files to run in parallel (default 1); both sides of a file share a lane
#   --retries N       mocha --retries, as the reference CI uses (default 1)
#   --timeout-min N   per file and side (default 90)
#   --keep            keep each run's checkout after it finishes
#   --check-only      only verify classification.tsv against the suite, then exit
#
# Output: <work>/results/{reference,deacon}/<file>.{json,log}, runs.json, verdicts.json, report.md.
# Needs node, yarn, npm, git, python3 and a Docker daemon. Gates nothing; run it by hand or from the
# workflow_dispatch workflow .github/workflows/reference-suite.yml.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"

deacon=""
work="$repo/target/reference-suite"
ref_dir=""
side="both"
jobs=1
retries=1
timeout_min=90
keep=()
check_only=0
files=()
grep_args=()

die() { echo "run.sh: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
	case "$1" in
		--deacon) deacon="${2:?}"; shift 2 ;;
		--work) work="${2:?}"; shift 2 ;;
		--ref-dir) ref_dir="${2:?}"; shift 2 ;;
		--file) files+=(--file "${2:?}"); shift 2 ;;
		--grep) grep_args=(--grep "${2:?}"); shift 2 ;;
		--side) side="${2:?}"; shift 2 ;;
		--jobs) jobs="${2:?}"; shift 2 ;;
		--retries) retries="${2:?}"; shift 2 ;;
		--timeout-min) timeout_min="${2:?}"; shift 2 ;;
		--keep) keep=(--keep); shift ;;
		--check-only) check_only=1; shift ;;
		-h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
		*) die "unknown argument: $1" ;;
	esac
done

for tool in node npm yarn git python3; do
	command -v "$tool" >/dev/null || die "$tool is required"
done

version="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$repo/parity/oracle.json")"
package="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["package"])' "$repo/parity/oracle.json")"
[ "$package" = "@devcontainers/cli" ] || die "unexpected oracle package $package"

mkdir -p "$work"
work="$(cd "$work" && pwd)"
results="$work/results"
classification="$here/classification.tsv"

# 1. The reference checkout at the pin, with its dependencies.
if [ -z "$ref_dir" ]; then
	ref_dir="$work/reference"
	if [ ! -d "$ref_dir/.git" ]; then
		git clone --quiet --depth 1 --branch "v$version" https://github.com/devcontainers/cli "$ref_dir"
	fi
fi
ref_dir="$(cd "$ref_dir" && pwd)"
actual="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ref_dir/package.json")"
[ "$actual" = "$version" ] || die "$ref_dir is @devcontainers/cli $actual, the oracle pin is $version"
if [ ! -d "$ref_dir/node_modules" ]; then
	(cd "$ref_dir" && yarn install --frozen-lockfile --silent)
fi

python3 "$here/suite.py" check --ref "$ref_dir" --classification "$classification"
[ "$check_only" = 0 ] || exit 0

# 2. The real tarball (the reference CI's `yarn package`) and the shim tarball.
tarballs="$work/tarballs"
mkdir -p "$tarballs/real" "$tarballs/shim"
real_tgz="$tarballs/real/devcontainers-cli-$version.tgz"
if [ ! -f "$real_tgz" ]; then
	if [ ! -f "$ref_dir/devcontainers-cli-$version.tgz" ]; then
		(cd "$ref_dir" && yarn --silent package)
	fi
	cp "$ref_dir/devcontainers-cli-$version.tgz" "$real_tgz"
fi

shim_tgz="$tarballs/shim/devcontainers-cli-$version.tgz"
if [ "$side" != "reference" ]; then
	[ -n "$deacon" ] || die "--deacon is required unless --side reference"
	[ -x "$deacon" ] || die "$deacon is not an executable"
	deacon="$(cd "$(dirname "$deacon")" && pwd)/$(basename "$deacon")"
	stage="$tarballs/shim/src"
	rm -rf -- "$stage"
	mkdir -p "$stage"
	cp "$here/shim/devcontainer.js" "$stage/"
	python3 - "$here/shim/package.json" "$stage/package.json" "$version" <<'PY'
import json, sys
pkg = json.load(open(sys.argv[1]))
pkg["version"] = sys.argv[3]
json.dump(pkg, open(sys.argv[2], "w"), indent="\t")
PY
	python3 -c 'import json,sys; json.dump({"deaconBin": sys.argv[1]}, open(sys.argv[2], "w"))' "$deacon" "$stage/deacon-bin.json"
	(cd "$stage" && npm pack --silent --pack-destination "$tarballs/shim" >/dev/null)
	[ -f "$shim_tgz" ] || die "npm pack did not produce $shim_tgz"
	echo "deacon under test: $("$deacon" --version)" >&2
fi

# 3. Run, then report.
python3 "$here/suite.py" run \
	--ref "$ref_dir" --classification "$classification" --version "$version" \
	--real-tgz "$real_tgz" --shim-tgz "$shim_tgz" --shim-dir "$here/shim" \
	--deacon "$deacon" --out "$results" --side "$side" --jobs "$jobs" \
	--retries "$retries" --timeout-min "$timeout_min" \
	${files[@]+"${files[@]}"} ${grep_args[@]+"${grep_args[@]}"} ${keep[@]+"${keep[@]}"}

python3 "$here/suite.py" report --classification "$classification" --out "$results"
echo "report: $results/report.md" >&2

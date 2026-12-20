#!/usr/bin/env bash
# Hermetic tests for checksum assembly, inventory validation, immutable upload,
# and promotion payload selection. No network and no real gh.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
REL="$ROOT/scripts/release"
pass=0

ok() {
  echo "ok: $1"
  pass=$((pass + 1))
}

expect_fail() {
  local name="$1"
  shift
  set +e
  "$@" >/tmp/deacon-rel-out.txt 2>&1
  local ec=$?
  set -e
  if [[ "$ec" -eq 0 ]]; then
    echo "FAIL: $name (expected non-zero)" >&2
    cat /tmp/deacon-rel-out.txt >&2
    exit 1
  fi
  ok "$name"
}

# --- assemble-checksums ---
asm_dir=$(mktemp -d)
for i in 1 2 3 4 5 6 7; do
  printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa%02d  file-%s\n' "$i" "$i" >"$asm_dir/c-$i.sha256"
done
expect_fail "assemble rejects 7 checksum files" bash "$REL/assemble-checksums.sh" "$asm_dir"
printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa08  file-8\r\n' >"$asm_dir/c-8.sha256"
bash "$REL/assemble-checksums.sh" "$asm_dir" >/dev/null
lines=$(grep -cve '^[[:space:]]*$' "$asm_dir/SHA256SUMS")
[[ "$lines" -eq 8 ]] || { echo "FAIL: assembled line count $lines" >&2; exit 1; }
if grep -q $'\r' "$asm_dir/SHA256SUMS"; then
  echo "FAIL: SHA256SUMS still contains CR" >&2
  exit 1
fi
ok "assemble accepts 8 checksum files and strips CR"

count=$(bash "$REL/inventory.sh" count)
[[ "$count" -eq 8 ]] || { echo "FAIL: inventory count $count" >&2; exit 1; }
ok "inventory count is 8"

# --- validate-inventory ---
# shellcheck source=../../../scripts/release/inventory.sh
source "$REL/inventory.sh"
ver=v9.9.9
inv=$(mktemp -d)
while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  archive="deacon-${ver}-${target}.${ext}"
  printf 'payload-%s\n' "$target" >"$inv/$archive"
  hash=$(sha256sum "$inv/$archive" | awk '{print $1}')
  # Windows-style CR on one companion, LF on the aggregate. Both must match.
  if [[ "$ext" == "zip" ]]; then
    printf '%s  %s\r\n' "$hash" "$archive" >"$inv/${archive}.sha256"
  else
    printf '%s  %s\n' "$hash" "$archive" >"$inv/${archive}.sha256"
  fi
  printf '%s  %s\n' "$hash" "$archive" >>"$inv/SHA256SUMS"
  printf '{}\n' >"$inv/sbom-${ver}-${target}.spdx.json"
  printf 'rustc 1.95.0 (%s)\n' "$target" >"$inv/RUSTC_VERSION-${target}.txt"
done < <(release_matrix_rows)
bash "$REL/validate-inventory.sh" "$ver" "$inv" >/dev/null
ok "validate accepts a complete inventory"

rm -f "$inv/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json"
expect_fail "validate rejects a missing SBOM" bash "$REL/validate-inventory.sh" "$ver" "$inv"
printf '{}\n' >"$inv/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json"
printf 'tamper\n' >>"$inv/deacon-${ver}-x86_64-unknown-linux-gnu.tar.gz"
expect_fail "validate rejects a digest mismatch" bash "$REL/validate-inventory.sh" "$ver" "$inv"

# --- upload-immutable ---
write_upload_mock() {
  local dest="$1"
  cat >"$dest" <<'PY'
#!/usr/bin/env python3
import hashlib, os, re, shutil, sys
args = sys.argv[1:]
state = os.environ["GH_STATE"]
log = os.environ["GH_LOG"]

def logline(s):
    with open(log, "a", encoding="utf-8") as fh:
        fh.write(s + "\n")

if args[:2] == ["release", "view"]:
    joined = " ".join(args)
    if "isDraft" in joined and ".isDraft" in joined:
        draft_path = os.path.join(state, "draft")
        value = open(draft_path, encoding="utf-8").read().strip()
        sys.stdout.write(value + "\n")
        # First read returns the current value, then the file flips so a later
        # read in the same process sees the release become published.
        if os.environ.get("GH_DRAFT_FLIP") == "1" and value == "true":
            with open(draft_path, "w", encoding="utf-8") as fh:
                fh.write("false\n")
        raise SystemExit(0)
    if "--json" in args and "assets" in joined:
        m = re.search(r'select\(\.name=="([^"]*)"\)', joined)
        if not m:
            sys.stderr.write(f"no name in {joined}\n")
            raise SystemExit(2)
        name = m.group(1)
        path = os.path.join(state, "assets", name)
        if not os.path.isfile(path):
            raise SystemExit(0)
        if os.path.exists(os.path.join(state, "nodigest")):
            print("nodigest")
            raise SystemExit(0)
        digest = hashlib.sha256(open(path, "rb").read()).hexdigest()
        print(f"sha256:{digest}")
        raise SystemExit(0)
    sys.stderr.write(f"unhandled view {args}\n")
    raise SystemExit(2)

if args[:2] == ["release", "upload"]:
    clobber = "--clobber" in args
    positional = []
    skip = False
    for a in args:
        if skip:
            skip = False
            continue
        if a == "--repo":
            skip = True
            continue
        if a.startswith("--"):
            continue
        positional.append(a)
    file = positional[3]
    name = os.path.basename(file)
    dest_file = os.path.join(state, "assets", name)
    os.makedirs(os.path.dirname(dest_file), exist_ok=True)
    if os.path.exists(dest_file) and not clobber:
        logline(f"upload-reject {name}")
        sys.stderr.write("already exists\n")
        raise SystemExit(1)
    shutil.copyfile(file, dest_file)
    logline(f"upload clobber={clobber} {name}")
    raise SystemExit(0)

sys.stderr.write(f"unhandled {args}\n")
raise SystemExit(2)
PY
  chmod +x "$dest"
}

up_state=$(mktemp -d)
up_bin=$(mktemp -d)
write_upload_mock "$up_bin/gh"
mkdir -p "$up_state/assets"
export GH_STATE="$up_state" GH_LOG="$up_state/log" GITHUB_REPOSITORY="get2knowio/deacon"
: >"$GH_LOG"

printf 'true\n' >"$up_state/draft"
newfile=$(mktemp)
printf 'fresh\n' >"$newfile"
PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" >/dev/null
grep -q 'upload clobber=False' "$GH_LOG"
ok "draft upload of a new asset"

: >"$GH_LOG"
PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" >/dev/null
if grep -q '^upload ' "$GH_LOG"; then
  echo "FAIL: identical draft asset was uploaded again" >&2
  cat "$GH_LOG" >&2
  exit 1
fi
ok "identical draft asset is a no-op"

printf 'changed\n' >"$newfile"
: >"$GH_LOG"
PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" >/dev/null
grep -q 'upload clobber=True' "$GH_LOG"
[[ "$(cat "$up_state/assets/$(basename "$newfile")")" == "$(cat "$newfile")" ]]
ok "draft replace of a divergent asset"

printf 'false\n' >"$up_state/draft"
: >"$GH_LOG"
PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" >/dev/null
if grep -q '^upload ' "$GH_LOG"; then
  echo "FAIL: identical published asset was uploaded" >&2
  exit 1
fi
ok "identical published asset is a no-op"

kept=$(cat "$up_state/assets/$(basename "$newfile")")
printf 'other\n' >"$newfile"
set +e
out=$(PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" 2>&1)
ec=$?
set -e
[[ "$ec" -ne 0 ]]
printf '%s' "$out" | grep -q 'patch release'
[[ "$(cat "$up_state/assets/$(basename "$newfile")")" == "$kept" ]]
ok "divergent published asset is rejected"

touch "$up_state/nodigest"
printf 'mutated\n' >"$newfile"
set +e
out=$(PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" 2>&1)
ec=$?
set -e
[[ "$ec" -ne 0 ]]
printf '%s' "$out" | grep -q 'patch release'
[[ "$(cat "$up_state/assets/$(basename "$newfile")")" == "$kept" ]]
ok "published asset with no digest is not clobbered"
rm -f "$up_state/nodigest"

# The preflight read sees draft=true and flips the mock to published before
# the per-file read. A cached draft bit would still --clobber.
printf 'true\n' >"$up_state/draft"
printf 'stale\n' >"$newfile"
: >"$GH_LOG"
export GH_DRAFT_FLIP=1
set +e
out=$(PATH="$up_bin:$PATH" bash "$REL/upload-immutable.sh" v0.0.1 "$newfile" 2>&1)
ec=$?
set -e
unset GH_DRAFT_FLIP
[[ "$ec" -ne 0 ]]
printf '%s' "$out" | grep -q 'patch release'
[[ "$(cat "$up_state/assets/$(basename "$newfile")")" == "$kept" ]]
if grep -q 'clobber=True' "$GH_LOG"; then
  echo "FAIL: stale draft bit clobbered a published asset" >&2
  cat "$GH_LOG" >&2
  exit 1
fi
ok "draft bit is re-read before a published replace"

# --- promote-release ---
write_promote_mock() {
  local dest="$1"
  cat >"$dest" <<'PY'
#!/usr/bin/env python3
import os, sys
args = sys.argv[1:]
log = os.environ["GH_LOG"]
if args[:2] == ["release", "view"]:
    tag = next(a for a in args if a.startswith("v") and a != "view")
    joined = " ".join(args)
    if "databaseId" in joined:
        print("42")
        raise SystemExit(0)
    if "isDraft" in joined:
        print("false")
        raise SystemExit(0)
    if "isPrerelease" in joined:
        print("true" if "-" in tag else "false")
        raise SystemExit(0)
if args and args[0] == "api":
    body = sys.stdin.read()
    with open(log, "a", encoding="utf-8") as fh:
        fh.write(body + "\n")
    raise SystemExit(0)
sys.stderr.write(f"unhandled {args}\n")
raise SystemExit(2)
PY
  chmod +x "$dest"
}

pr_bin=$(mktemp -d)
write_promote_mock "$pr_bin/gh"
export GH_LOG="$pr_bin/log"
: >"$GH_LOG"
PATH="$pr_bin:$PATH" bash "$REL/promote-release.sh" v1.2.3 >/dev/null
grep -q '"make_latest":"legacy"' "$GH_LOG"
grep -q '"prerelease":false' "$GH_LOG"
ok "stable promote uses make_latest legacy"

: >"$GH_LOG"
PATH="$pr_bin:$PATH" bash "$REL/promote-release.sh" v1.2.3-rc.1 >/dev/null
grep -q '"make_latest":"false"' "$GH_LOG"
grep -q '"prerelease":true' "$GH_LOG"
ok "prerelease promote cannot become Latest"

# --- verify-attestations (provenance + SBOM) ---
# A mock gh: provenance verifies pass; an SBOM verify (--predicate-type) prints
# the predicate stored in $ATT_PRED_DIR/<archive>.json, as gh --format json does.
write_attest_mock() {
  local dest="$1"
  cat >"$dest" <<'PY'
#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
with open(os.environ["GH_LOG"], "a", encoding="utf-8") as fh:
    fh.write(" ".join(args) + "\n")
if args[:2] != ["attestation", "verify"]:
    sys.stderr.write(f"unhandled {args}\n")
    raise SystemExit(2)
subject = os.path.basename(args[2])
if "--predicate-type" not in args:
    raise SystemExit(0)
pred_file = os.path.join(os.environ["ATT_PRED_DIR"], subject + ".json")
with open(pred_file, encoding="utf-8") as fh:
    predicate = json.load(fh)
ptype = args[args.index("--predicate-type") + 1]
print(json.dumps([{"verificationResult": {"statement": {"predicateType": ptype, "predicate": predicate}}}]))
PY
  chmod +x "$dest"
}

att_bin=$(mktemp -d)
write_attest_mock "$att_bin/gh"
att_dir=$(mktemp -d)
ATT_PRED_DIR=$(mktemp -d)
export ATT_PRED_DIR
export GH_LOG="$att_bin/log"
while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  printf 'payload-%s\n' "$target" >"$att_dir/deacon-${ver}-${target}.${ext}"
  printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"%s"}\n' "$target" \
    >"$att_dir/sbom-${ver}-${target}.spdx.json"
  cp "$att_dir/sbom-${ver}-${target}.spdx.json" "$ATT_PRED_DIR/deacon-${ver}-${target}.${ext}.json"
done < <(release_matrix_rows)
printf 'sums\n' >"$att_dir/SHA256SUMS"

: >"$GH_LOG"
GITHUB_REPOSITORY=get2knowio/deacon PATH="$att_bin:$PATH" \
  bash "$REL/verify-attestations.sh" "$ver" "$att_dir" >/dev/null
sbom_calls=$(grep -c -- '--predicate-type https://spdx.dev/Document/v2.3 --format json' "$GH_LOG")
[[ "$sbom_calls" -eq 8 ]] || { echo "FAIL: expected 8 SBOM verifies, got $sbom_calls" >&2; exit 1; }
if grep -qv -- '--signer-workflow get2knowio/deacon/.github/workflows/release.yml' "$GH_LOG"; then
  echo "FAIL: an attestation verify did not pin the release workflow" >&2
  exit 1
fi
ok "verify checks provenance and an SBOM attestation for every archive"

gnu_pred="$ATT_PRED_DIR/deacon-${ver}-x86_64-unknown-linux-gnu.tar.gz.json"
printf '{"spdxVersion":"SPDX-2.3","SPDXID":"SPDXRef-DOCUMENT","name":"someone-else"}\n' >"$gnu_pred"
expect_fail "verify rejects an SBOM attestation that does not match the shipped SBOM" \
  env GITHUB_REPOSITORY=get2knowio/deacon PATH="$att_bin:$PATH" \
  bash "$REL/verify-attestations.sh" "$ver" "$att_dir"

: >"$GH_LOG"
printf '{"spdxVersion":"SPDX-2.4","SPDXID":"SPDXRef-DOCUMENT","name":"x86_64-unknown-linux-gnu"}\n' \
  | tee "$att_dir/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json" >"$gnu_pred"
GITHUB_REPOSITORY=get2knowio/deacon PATH="$att_bin:$PATH" \
  bash "$REL/verify-attestations.sh" "$ver" "$att_dir" >/dev/null
grep -q -- 'x86_64-unknown-linux-gnu.tar.gz .*--predicate-type https://spdx.dev/Document/v2.4 ' "$GH_LOG"
ok "the SBOM predicate type follows the shipped document's spdxVersion"

printf '{"SPDXID":"SPDXRef-DOCUMENT"}\n' >"$att_dir/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json"
expect_fail "verify rejects an SBOM without an spdxVersion" \
  env GITHUB_REPOSITORY=get2knowio/deacon PATH="$att_bin:$PATH" \
  bash "$REL/verify-attestations.sh" "$ver" "$att_dir"

echo "release-script tests passed: $pass"

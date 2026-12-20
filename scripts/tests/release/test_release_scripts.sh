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
printf '{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n' >"$inv/SHA256SUMS.sigstore.json"
bash "$REL/validate-inventory.sh" "$ver" "$inv" >/dev/null
ok "validate accepts a complete inventory"

mv "$inv/SHA256SUMS.sigstore.json" "$inv/bundle.bak"
expect_fail "validate rejects a missing SHA256SUMS signature bundle" bash "$REL/validate-inventory.sh" "$ver" "$inv"
mv "$inv/bundle.bak" "$inv/SHA256SUMS.sigstore.json"

rm -f "$inv/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json"
expect_fail "validate rejects a missing SBOM" bash "$REL/validate-inventory.sh" "$ver" "$inv"
printf '{}\n' >"$inv/sbom-${ver}-x86_64-unknown-linux-gnu.spdx.json"
printf 'tamper\n' >>"$inv/deacon-${ver}-x86_64-unknown-linux-gnu.tar.gz"
expect_fail "validate rejects a digest mismatch" bash "$REL/validate-inventory.sh" "$ver" "$inv"

# --- check-sbom ---
# mk_sbom <path> <spdxVersion> <count> [crate...]: an SPDX document with the
# named crates plus filler crates up to <count> Cargo packages, and one
# non-Cargo package (the scanned file) that must not count.
mk_sbom() {
  python3 - "$@" <<'PY'
import json, sys
path, version, count, *named = sys.argv[1:]
names = list(named) + [f"filler-{i}" for i in range(int(count) - len(named))]
pkgs = [{"name": "deacon", "SPDXID": "SPDXRef-file"}]
for i, n in enumerate(names):
    pkgs.append({"name": n, "SPDXID": f"SPDXRef-{i}", "externalRefs": [
        {"referenceCategory": "SECURITY", "referenceType": "cpe23Type", "referenceLocator": f"cpe:2.3:a:{n}:{n}:1.0.0"},
        {"referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl", "referenceLocator": f"pkg:cargo/{n}@1.0.0"}]})
json.dump({"spdxVersion": version, "SPDXID": "SPDXRef-DOCUMENT", "packages": pkgs}, open(path, "w"))
PY
}
sb=$(mktemp -d)
REQ=(tokio serde clap reqwest deacon-core)
mk_sbom "$sb/good.json" SPDX-2.3 196 "${REQ[@]}"
bash "$REL/check-sbom.sh" "$sb/good.json" >/dev/null
ok "check-sbom accepts a dependency-graph SBOM"
# The v0.6.0-rc.1 shape: one package, the build directory, no purls.
printf '%s\n' '{"spdxVersion":"SPDX-2.3","packages":[{"name":"target/x86_64-unknown-linux-gnu/release","SPDXID":"SPDXRef-DocumentRoot-Directory"}]}' >"$sb/dir.json"
expect_fail "check-sbom rejects the directory-only SBOM v0.6.0-rc.1 shipped" bash "$REL/check-sbom.sh" "$sb/dir.json"
mk_sbom "$sb/small.json" SPDX-2.3 99 "${REQ[@]}"
expect_fail "check-sbom rejects fewer than 100 crates" bash "$REL/check-sbom.sh" "$sb/small.json"
mk_sbom "$sb/notokio.json" SPDX-2.3 196 serde clap reqwest deacon-core
expect_fail "check-sbom rejects an SBOM without tokio" bash "$REL/check-sbom.sh" "$sb/notokio.json"
mk_sbom "$sb/old.json" SPDX-2.2 196 "${REQ[@]}"
expect_fail "check-sbom rejects an SPDX version the predicate type does not name" bash "$REL/check-sbom.sh" "$sb/old.json"
printf 'not json\n' >"$sb/bad.json"
expect_fail "check-sbom rejects non-JSON" bash "$REL/check-sbom.sh" "$sb/bad.json"
expect_fail "check-sbom rejects a missing file" bash "$REL/check-sbom.sh" "$sb/absent.json"

# --- verify-attestations ---
att_bin=$(mktemp -d)
cat >"$att_bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$GH_LOG"
case " $* " in
  *" --predicate-type "*)
    [[ "${GH_SBOM_EXIT:-0}" -eq 0 ]] || exit "$GH_SBOM_EXIT"
    # Serve the attested predicate: $GH_SBOM_PREDICATE if set, else the
    # published file's own content (the honest case).
    sbom=""
    for a in "$@"; do case "$a" in *.tar.gz | *.zip) sbom="$a" ;; esac; done
    sbom="${sbom%/*}/sbom-$(basename "$sbom" | sed -E 's/^deacon-//; s/\.(tar\.gz|zip)$//').spdx.json"
    pred="${GH_SBOM_PREDICATE:-$(cat "$sbom")}"
    printf '[{"verificationResult":{"statement":{"predicate":%s}}}]\n' "$pred"
    ;;
  *) exit "${GH_PROV_EXIT:-0}" ;;
esac
EOF
chmod +x "$att_bin/gh"
export GH_LOG="$att_bin/log" GITHUB_REPOSITORY="get2knowio/deacon" ATTESTATION_RETRY_DELAY=0
: >"$GH_LOG"
PATH="$att_bin:$PATH" bash "$REL/verify-attestations.sh" "$ver" "$inv" >/dev/null
sbom_calls=$(grep -c -- '--predicate-type https://spdx.dev/Document/v2.3' "$GH_LOG")
[[ "$sbom_calls" -eq 8 ]] || { echo "FAIL: ${sbom_calls} SBOM verifications, want 8" >&2; exit 1; }
prov_calls=$(grep -vc -- '--predicate-type' "$GH_LOG")
[[ "$prov_calls" -eq 9 ]] || { echo "FAIL: ${prov_calls} provenance verifications, want 9" >&2; exit 1; }
if grep -v -- '--signer-workflow get2knowio/deacon/.github/workflows/release.yml' "$GH_LOG" | grep -q .; then
  echo "FAIL: an attestation verify ran without the release workflow signer pin" >&2
  exit 1
fi
if grep -- '--predicate-type' "$GH_LOG" | grep -q 'SHA256SUMS'; then
  echo "FAIL: SHA256SUMS has no SBOM and must not be verified for one" >&2
  exit 1
fi
ok "verify-attestations checks provenance and the SBOM attestation, signer pinned"
export GH_SBOM_EXIT=1
expect_fail "verify-attestations fails closed without an SBOM attestation" \
  env PATH="$att_bin:$PATH" bash "$REL/verify-attestations.sh" "$ver" "$inv"
unset GH_SBOM_EXIT
# An SBOM attestation exists and is signed correctly, but attests different
# content from the sbom-*.spdx.json published next to the archive (a re-staged
# or replaced SBOM). Must fail.
export GH_SBOM_PREDICATE='{"spdxVersion":"SPDX-2.3","name":"something-else"}'
expect_fail "verify-attestations rejects an SBOM attestation whose predicate differs from the published SBOM" \
  env PATH="$att_bin:$PATH" bash "$REL/verify-attestations.sh" "$ver" "$inv"
unset GH_SBOM_PREDICATE
# Same content, different key order and whitespace: compared as parsed JSON, so
# it passes. Every published SBOM gets the reordered text; the attestation
# serves the compact form.
for f in "$inv"/sbom-"${ver}"-*.spdx.json; do printf '{ "b": 2,\n  "a": 1 }\n' >"$f"; done
GH_SBOM_PREDICATE='{"a":1,"b":2}' PATH="$att_bin:$PATH" bash "$REL/verify-attestations.sh" "$ver" "$inv" >/dev/null
ok "verify-attestations compares the attested SBOM as JSON, not bytes"
for f in "$inv"/sbom-"${ver}"-*.spdx.json; do printf '{}\n' >"$f"; done
rm -f "$inv/sbom-${ver}-aarch64-apple-darwin.spdx.json"
expect_fail "verify-attestations fails when the published SBOM is missing" \
  env PATH="$att_bin:$PATH" bash "$REL/verify-attestations.sh" "$ver" "$inv"
printf '{}\n' >"$inv/sbom-${ver}-aarch64-apple-darwin.spdx.json"
unset ATTESTATION_RETRY_DELAY

# --- verify-checksums-signature / sign-checksums ---
sig_bin=$(mktemp -d)
cat >"$sig_bin/cosign" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$COSIGN_LOG"
if [[ "$1" == "sign-blob" ]]; then
  while [[ $# -gt 0 ]]; do
    if [[ "$1" == "--bundle" ]]; then
      printf '{"fresh":true}\n' >"$2"
    fi
    shift
  done
  exit 0
fi
exit "${COSIGN_EXIT:-0}"
EOF
chmod +x "$sig_bin/cosign"
export COSIGN_LOG="$sig_bin/log"
: >"$COSIGN_LOG"
PATH="$sig_bin:$PATH" bash "$REL/verify-checksums-signature.sh" v1.2.3-rc.1 "$inv" >/dev/null
grep -qF -- '--certificate-identity-regexp ^https://github\.com/get2knowio/deacon/\.github/workflows/release\.yml@refs/(tags/v1\.2\.3-rc\.1|heads/main)$' "$COSIGN_LOG"
grep -qF -- '--certificate-oidc-issuer https://token.actions.githubusercontent.com' "$COSIGN_LOG"
grep -qF -- "--bundle $inv/SHA256SUMS.sigstore.json" "$COSIGN_LOG"
ok "verify-checksums-signature pins the release workflow identity and OIDC issuer"
expect_fail "verify-checksums-signature fails closed on a bad signature" \
  env COSIGN_EXIT=1 PATH="$sig_bin:$PATH" bash "$REL/verify-checksums-signature.sh" v1.2.3 "$inv"
mv "$inv/SHA256SUMS.sigstore.json" "$inv/bundle.bak"
expect_fail "verify-checksums-signature fails closed without a bundle" \
  env PATH="$sig_bin:$PATH" bash "$REL/verify-checksums-signature.sh" v1.2.3 "$inv"
mv "$inv/bundle.bak" "$inv/SHA256SUMS.sigstore.json"

# sign-checksums: the gh mock serves whatever sits in $REMOTE as release assets.
cat >"$sig_bin/gh" <<'EOF'
#!/usr/bin/env bash
[[ "$1 $2" == "release download" ]] || { echo "unhandled $*" >&2; exit 2; }
dir="" pats=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dir) dir="$2"; shift ;;
    --pattern) pats+=("$2"); shift ;;
  esac
  shift
done
for p in "${pats[@]}"; do
  [[ -f "$REMOTE/$p" ]] || { echo "no asset $p" >&2; exit 1; }
  cp "$REMOTE/$p" "$dir/$p"
done
EOF
chmod +x "$sig_bin/gh"
work=$(mktemp -d)
cp "$inv/SHA256SUMS" "$work/SHA256SUMS"
export REMOTE
REMOTE=$(mktemp -d)
: >"$COSIGN_LOG"
PATH="$sig_bin:$PATH" bash "$REL/sign-checksums.sh" v1.2.3 "$work" >/dev/null
grep -q '^sign-blob --yes --bundle .*SHA256SUMS.sigstore.json .*SHA256SUMS$' "$COSIGN_LOG"
grep -q '"fresh"' "$work/SHA256SUMS.sigstore.json"
grep -q '^verify-blob' "$COSIGN_LOG"
ok "sign-checksums signs a new SHA256SUMS keylessly and verifies the bundle"

cp "$work/SHA256SUMS" "$REMOTE/SHA256SUMS"
printf '{"published":true}\n' >"$REMOTE/SHA256SUMS.sigstore.json"
rm -f "$work/SHA256SUMS.sigstore.json"
: >"$COSIGN_LOG"
PATH="$sig_bin:$PATH" bash "$REL/sign-checksums.sh" v1.2.3 "$work" >/dev/null
if grep -q '^sign-blob' "$COSIGN_LOG"; then
  echo "FAIL: identical SHA256SUMS was re-signed instead of reusing the published bundle" >&2
  exit 1
fi
cmp -s "$REMOTE/SHA256SUMS.sigstore.json" "$work/SHA256SUMS.sigstore.json"
ok "sign-checksums reuses the verified bundle when SHA256SUMS is unchanged (rerun is a no-op upload)"

printf 'changed\n' >>"$REMOTE/SHA256SUMS"
rm -f "$work/SHA256SUMS.sigstore.json"
: >"$COSIGN_LOG"
PATH="$sig_bin:$PATH" bash "$REL/sign-checksums.sh" v1.2.3 "$work" >/dev/null
grep -q '^sign-blob' "$COSIGN_LOG"
ok "sign-checksums re-signs when SHA256SUMS changed"

cp "$work/SHA256SUMS" "$REMOTE/SHA256SUMS"
rm -f "$work/SHA256SUMS.sigstore.json"
: >"$COSIGN_LOG"
export COSIGN_EXIT=1
expect_fail "sign-checksums fails closed when the bundle does not verify" \
  env PATH="$sig_bin:$PATH" bash "$REL/sign-checksums.sh" v1.2.3 "$work"
unset COSIGN_EXIT
grep -q '^sign-blob' "$COSIGN_LOG"
ok "sign-checksums signs afresh when the published bundle does not verify"
unset REMOTE COSIGN_LOG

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

echo "release-script tests passed: $pass"

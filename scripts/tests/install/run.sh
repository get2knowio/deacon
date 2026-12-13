#!/usr/bin/env bash
# Hermetic installer tests plus release-script and workflow-structure checks.
# No network. Fixture archives are generated in temporary directories.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
INSTALL="$ROOT/scripts/install.sh"
BASH=$(command -v bash)
pass=0
LAST_STDERR=""

ok() {
  echo "ok: $1"
  pass=$((pass + 1))
}

DEACON_INSTALL_LIB=1
# shellcheck source=../../../scripts/install.sh
source "$INSTALL"
unset DEACON_INSTALL_LIB

os=$(detect_os)
arch=$(detect_arch)
libc=$(detect_libc)
target=$(get_target "$os" "$arch" "$libc")
ext=$(get_archive_ext "$os")
echo "fixture target: ${target} (${ext})"

make_sandbox() {
  local dest="$1"
  shift
  mkdir -p "$dest"
  local cmd src
  for cmd in "$@"; do
    src=$(command -v "$cmd") || {
      echo "missing tool $cmd" >&2
      exit 1
    }
    ln -sfn "$src" "$dest/$cmd"
  done
  if command -v ldd >/dev/null 2>&1; then
    ln -sfn "$(command -v ldd)" "$dest/ldd"
  fi
}

BASE_CMDS=(bash uname tar gzip mktemp mkdir cp mv chmod rm cat awk grep head sleep tr dirname basename stat)
SANDBOX_HASH=$(mktemp -d)
make_sandbox "$SANDBOX_HASH" "${BASE_CMDS[@]}" sha256sum
SANDBOX_SHASUM=$(mktemp -d)
make_sandbox "$SANDBOX_SHASUM" "${BASE_CMDS[@]}" shasum
SANDBOX_NOHASH=$(mktemp -d)
make_sandbox "$SANDBOX_NOHASH" "${BASE_CMDS[@]}"
SANDBOX_GH=$(mktemp -d)
make_sandbox "$SANDBOX_GH" "${BASE_CMDS[@]}" sha256sum
cat >"$SANDBOX_GH/gh" <<'EOF'
#!/bin/sh
if [ -n "${GH_LOG:-}" ]; then
  printf '%s\n' "$*" >>"$GH_LOG"
fi
exit "${GH_EXIT:-0}"
EOF
chmod +x "$SANDBOX_GH/gh"

reset_env() {
  unset DEACON_VERSION DEACON_PRERELEASE DEACON_FORCE DEACON_REQUIRE_ATTESTATION \
    DEACON_SKIP_ATTESTATION DEACON_TEST_FAILPOINT GH_EXIT GH_LOG || true
}

new_root() {
  local root
  root=$(mktemp -d)
  mkdir -p "$root/assets"
  printf '%s' "$root"
}

archive_name() {
  printf 'deacon-%s-%s.%s' "$1" "$target" "$ext"
}

mk_archive() {
  local assets="$1" version="$2" payload="$3"
  local work name hash
  work=$(mktemp -d)
  printf '%s\n' '#!/bin/sh' "printf '%s\\n' '$payload'" >"$work/deacon"
  chmod +x "$work/deacon"
  echo readme >"$work/README.md"
  echo license >"$work/LICENSE"
  mkdir -p "$assets"
  name=$(archive_name "$version")
  if [[ "$ext" == "tar.gz" ]]; then
    tar -czf "$assets/$name" -C "$work" deacon README.md LICENSE
  else
    (cd "$work" && zip -q "$assets/$name" deacon README.md LICENSE)
  fi
  hash=$(sha256sum "$assets/$name" | awk '{print $1}')
  printf '%s  %s\n' "$hash" "$name" >>"$assets/SHA256SUMS"
  rm -rf "$work"
}

run_install() {
  local path_dir="$1" fix="$2" dest="$3"
  shift 3
  mkdir -p "$dest"
  LAST_STDERR="$dest/stderr"
  set +e
  PATH="$path_dir" \
    DEACON_FIXTURE_ROOT="$fix" \
    DEACON_INSTALL_DIR="$dest" \
    DEACON_NO_MODIFY_PATH=true \
    "$BASH" "$INSTALL" "$@" >"$dest/stdout" 2>"$dest/stderr"
  INSTALL_EC=$?
  set -e
}

expect_ok_install() {
  local name="$1"
  shift
  run_install "$@"
  if [[ "$INSTALL_EC" -ne 0 ]]; then
    echo "FAIL: $name (install exited $INSTALL_EC)" >&2
    cat "$LAST_STDERR" >&2 || true
    exit 1
  fi
  ok "$name"
}

expect_fail_install() {
  local name="$1"
  shift
  run_install "$@"
  if [[ "$INSTALL_EC" -eq 0 ]]; then
    echo "FAIL: $name (install succeeded)" >&2
    cat "$LAST_STDERR" >&2 || true
    exit 1
  fi
  ok "$name"
}

reset_env
fix=$(new_root)
printf 'v0.0.1\n' >"$fix/latest_tag"
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
expect_fail_install "missing checksum tool refuses install" "$SANDBOX_NOHASH" "$fix" "$dest"
[[ ! -e "$dest/deacon" ]]
grep -q 'sha256sum' "$dest/stderr"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_FORCE=true
expect_ok_install "shasum-only checksum tool installs" "$SANDBOX_SHASUM" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_ok_install "fresh install with sha256sum" "$SANDBOX_HASH" "$fix" "$dest"
name=$(archive_name v0.0.1)
printf 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  %s\n' "$name" >"$fix/assets/SHA256SUMS"
export DEACON_FORCE=true
expect_fail_install "checksum mismatch does not replace the binary" "$SANDBOX_HASH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
name=$(archive_name v0.0.1)
hash=$(awk '{print $1}' "$fix/assets/SHA256SUMS")
printf '%s  %s.extra\n' "$hash" "$name" >"$fix/assets/SHA256SUMS"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_fail_install "partial basename is not a checksum match" "$SANDBOX_HASH" "$fix" "$dest"
[[ ! -e "$dest/deacon" ]]
grep -q 'Could not find checksum' "$dest/stderr"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
name=$(archive_name v0.0.1)
hash=$(awk '{print $1}' "$fix/assets/SHA256SUMS")
printf '%s  %s\n%s  %s\n' "$hash" "$name" "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc" "$name" >"$fix/assets/SHA256SUMS"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_fail_install "duplicate basename is rejected" "$SANDBOX_HASH" "$fix" "$dest"
grep -q 'Ambiguous checksum' "$dest/stderr"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
name=$(archive_name v0.0.1)
hash=$(awk '{print $1}' "$fix/assets/SHA256SUMS")
printf '%s  %s.extra\n' "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd" "$name" >>"$fix/assets/SHA256SUMS"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_ok_install "exact basename wins over a longer name" "$SANDBOX_HASH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
name=$(archive_name v0.0.1)
printf 'not-a-hash  %s\n' "$name" >"$fix/assets/SHA256SUMS"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_fail_install "malformed checksum is rejected" "$SANDBOX_HASH" "$fix" "$dest"
grep -q 'Malformed checksum' "$dest/stderr"

if [[ "$ext" == "tar.gz" ]]; then
  reset_env
  fix=$(new_root)
  name=$(archive_name v0.0.1)
  python3 - "$fix/assets/$name" '../evil' <<'PY'
import io, sys, tarfile
path, member = sys.argv[1], sys.argv[2]
with tarfile.open(path, "w:gz") as tar:
    data = b"pwned\n"
    info = tarfile.TarInfo(member)
    info.size = len(data)
    tar.addfile(info, io.BytesIO(data))
    body = b"#!/bin/sh\nprintf '%s\\n' 'deacon pwned'\n"
    info = tarfile.TarInfo("deacon")
    info.size = len(body)
    info.mode = 0o755
    tar.addfile(info, io.BytesIO(body))
PY
  hash=$(sha256sum "$fix/assets/$name" | awk '{print $1}')
  printf '%s  %s\n' "$hash" "$name" >"$fix/assets/SHA256SUMS"
  dest=$(mktemp -d)
  export DEACON_VERSION=v0.0.1 TMPDIR="$dest/tmp"
  mkdir -p "$TMPDIR"
  expect_fail_install "path traversal member is rejected" "$SANDBOX_HASH" "$fix" "$dest"
  grep -q 'escapes the extract directory' "$dest/stderr"
  if find "$dest" -name evil | grep -q .; then
    echo "FAIL: traversal member was written" >&2
    exit 1
  fi
  [[ ! -e "$dest/deacon" ]]
  unset TMPDIR

  reset_env
  fix=$(new_root)
  abs_sentinel="/tmp/deacon-021-abs-$$"
  rm -f "$abs_sentinel"
  name=$(archive_name v0.0.1)
  python3 - "$fix/assets/$name" "$abs_sentinel" <<'PY'
import io, sys, tarfile
path, member = sys.argv[1], sys.argv[2]
with tarfile.open(path, "w:gz") as tar:
    data = b"pwned\n"
    info = tarfile.TarInfo(member)
    info.size = len(data)
    tar.addfile(info, io.BytesIO(data))
PY
  hash=$(sha256sum "$fix/assets/$name" | awk '{print $1}')
  printf '%s  %s\n' "$hash" "$name" >"$fix/assets/SHA256SUMS"
  dest=$(mktemp -d)
  export DEACON_VERSION=v0.0.1
  expect_fail_install "absolute archive member is rejected" "$SANDBOX_HASH" "$fix" "$dest"
  grep -q 'absolute' "$dest/stderr"
  [[ ! -e "$abs_sentinel" ]]
  rm -f "$abs_sentinel"
fi

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_ok_install "baseline install before failpoint" "$SANDBOX_HASH" "$fix" "$dest"
fix2=$(new_root)
mk_archive "$fix2/assets" v0.0.2 "deacon 0.0.2"
export DEACON_VERSION=v0.0.2 DEACON_FORCE=true DEACON_TEST_FAILPOINT=after-backup
expect_fail_install "failpoint after backup restores the previous binary" "$SANDBOX_HASH" "$fix2" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.2 "deacon 0.0.2"
export DEACON_VERSION=v0.0.2 DEACON_FORCE=true
unset DEACON_TEST_FAILPOINT
expect_ok_install "DEACON_FORCE replaces the binary" "$SANDBOX_HASH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.2" ]]

reset_env
fix=$(new_root)
printf 'v0.0.1\n' >"$fix/latest_tag"
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
expect_ok_install "latest channel reads latest_tag" "$SANDBOX_HASH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
fix=$(new_root)
printf 'v0.0.1\n' >"$fix/latest_tag"
printf 'v0.0.2-rc.1\n' >"$fix/prerelease_tag"
mk_archive "$fix/assets" v0.0.2-rc.1 "deacon 0.0.2-rc.1"
dest=$(mktemp -d)
expect_ok_install "prerelease channel" "$SANDBOX_HASH" "$fix" "$dest" --prerelease
[[ "$("$dest/deacon" --version)" == "deacon 0.0.2-rc.1" ]]

reset_env
fix=$(new_root)
printf 'v9.9.9\n' >"$fix/latest_tag"
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=0.0.1
expect_ok_install "pinned version ignores latest_tag" "$SANDBOX_HASH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]

reset_env
ub=$(mktemp -d)
cat >"$ub/uname" <<'EOF'
#!/bin/sh
echo Plan9
EOF
chmod +x "$ub/uname"
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1
expect_fail_install "unsupported OS errors before install" "$ub:$SANDBOX_HASH" "$fix" "$dest"
[[ ! -e "$dest/deacon" ]]
grep -q 'Unsupported operating system' "$dest/stderr"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_REQUIRE_ATTESTATION=true GH_EXIT=1
GH_LOG=$(mktemp)
export GH_LOG
expect_fail_install "required attestation failure does not install" "$SANDBOX_GH" "$fix" "$dest"
[[ ! -e "$dest/deacon" ]]
grep -q 'attestation verify' "$GH_LOG"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 GH_EXIT=1
GH_LOG=$(mktemp)
export GH_LOG
expect_ok_install "optional attestation failure still installs after checksum" "$SANDBOX_GH" "$fix" "$dest"
[[ "$("$dest/deacon" --version)" == "deacon 0.0.1" ]]
grep -q 'Continuing because the checksum matched' "$dest/stderr"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_REQUIRE_ATTESTATION=true
expect_fail_install "required attestation without gh fails" "$SANDBOX_HASH" "$fix" "$dest"
grep -q 'gh is not installed' "$dest/stderr"
[[ ! -e "$dest/deacon" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_REQUIRE_ATTESTATION=true GH_EXIT=0
GH_LOG=$(mktemp)
export GH_LOG
expect_ok_install "required attestation success installs" "$SANDBOX_GH" "$fix" "$dest"
grep -q 'attestation verify' "$GH_LOG"
grep -q -- '--signer-workflow' "$GH_LOG"
grep -q 'get2knowio/deacon/.github/workflows/release.yml' "$GH_LOG"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_SKIP_ATTESTATION=true GH_EXIT=1
GH_LOG=$(mktemp)
export GH_LOG
expect_ok_install "skip attestation does not invoke gh" "$SANDBOX_GH" "$fix" "$dest"
[[ ! -s "$GH_LOG" ]]

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
name=$(archive_name v0.0.1)
printf 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  %s\n' "$name" >"$fix/assets/SHA256SUMS"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_SKIP_ATTESTATION=true
expect_fail_install "skip attestation does not skip checksums" "$SANDBOX_GH" "$fix" "$dest"

reset_env
fix=$(new_root)
mk_archive "$fix/assets" v0.0.1 "deacon 0.0.1"
dest=$(mktemp -d)
export DEACON_VERSION=v0.0.1 DEACON_REQUIRE_ATTESTATION=true DEACON_SKIP_ATTESTATION=true GH_EXIT=1
GH_LOG=$(mktemp)
export GH_LOG
expect_fail_install "require attestation wins over skip" "$SANDBOX_GH" "$fix" "$dest"
[[ -s "$GH_LOG" ]]
[[ ! -e "$dest/deacon" ]]

# No-TTY overwrite refusal, exercised on the function the installer calls.
have_tty() { return 1; }
set +e
overwrite_out=$(confirm_overwrite "deacon 0.0.1" 2>&1)
overwrite_ec=$?
set -e
[[ "$overwrite_ec" -ne 0 ]]
printf '%s' "$overwrite_out" | grep -q 'DEACON_FORCE=true'
ok "no terminal refuses overwrite without DEACON_FORCE"
DEACON_FORCE=true confirm_overwrite "deacon 0.0.1"
ok "DEACON_FORCE skips the overwrite prompt"

reset_env
linkdest=$(mktemp -d)
printf 'previous\n' >"$linkdest/deacon"
chmod +x "$linkdest/deacon"
ln -s /etc/hostname "$linkdest/via-symlink"
set +e
link_out=$(install_binary_atomic "$linkdest/via-symlink" "$linkdest/deacon" 2>&1)
link_ec=$?
set -e
[[ "$link_ec" -ne 0 ]]
[[ "$(cat "$linkdest/deacon")" == "previous" ]]
printf '%s' "$link_out" | grep -q 'symlink'
ok "symlink source does not replace the previous binary"

reset_env
harddest=$(mktemp -d)
printf 'previous\n' >"$harddest/deacon"
chmod +x "$harddest/deacon"
echo secret >"$harddest/secret"
ln "$harddest/secret" "$harddest/via-hardlink"
set +e
hard_out=$(install_binary_atomic "$harddest/via-hardlink" "$harddest/deacon" 2>&1)
hard_ec=$?
set -e
[[ "$hard_ec" -ne 0 ]]
[[ "$(cat "$harddest/deacon")" == "previous" ]]
printf '%s' "$hard_out" | grep -q 'hard link'
ok "hard link source does not replace the previous binary"

if command -v python3 >/dev/null 2>&1 && command -v tar >/dev/null 2>&1; then
  reset_env
  arrow=$(mktemp -d)
  python3 - "$arrow/slip.tar.gz" <<'PY'
import sys, tarfile
path = sys.argv[1]
with tarfile.open(path, "w:gz") as tar:
    info = tarfile.TarInfo("deacon")
    info.type = tarfile.SYMTYPE
    # The text after the last arrow is a safe relative name. The real target
    # is absolute. Listing parsers that keep only that suffix used to accept it.
    info.linkname = "/etc/hostname -> safe"
    tar.addfile(info)
PY
  set +e
  arrow_out=$(reject_unsafe_tar "$arrow/slip.tar.gz" 2>&1)
  arrow_ec=$?
  set -e
  [[ "$arrow_ec" -ne 0 ]]
  printf '%s' "$arrow_out" | grep -q 'not a regular file'
  ok "tar symlink whose target contains an arrow is rejected"

  python3 - "$arrow/hard.tar.gz" <<'PY'
import sys, tarfile
path = sys.argv[1]
with tarfile.open(path, "w:gz") as tar:
    info = tarfile.TarInfo("deacon")
    info.type = tarfile.LNKTYPE
    info.linkname = "/etc/hostname"
    tar.addfile(info)
PY
  set +e
  hardarc_out=$(reject_unsafe_tar "$arrow/hard.tar.gz" 2>&1)
  hardarc_ec=$?
  set -e
  [[ "$hardarc_ec" -ne 0 ]]
  printf '%s' "$hardarc_out" | grep -q 'not a regular file'
  ok "tar hard link to an absolute path is rejected"
fi

if command -v python3 >/dev/null 2>&1 && command -v unzip >/dev/null 2>&1; then
  zipdir=$(mktemp -d)
  python3 - "$zipdir" <<'PY'
import os, sys, zipfile
root = sys.argv[1]
plain = os.path.join(root, "plain.zip")
with zipfile.ZipFile(plain, "w") as zh:
    zh.writestr("deacon", b"#!/bin/sh\nprintf '%s\\n' 'deacon plain'\n")
    zh.writestr("README.md", b"readme\n")
    zh.writestr("LICENSE", b"license\n")
link = os.path.join(root, "link.zip")
with zipfile.ZipFile(link, "w") as zh:
    info = zipfile.ZipInfo("deacon")
    info.create_system = 3
    info.external_attr = (0o120777 << 16)
    zh.writestr(info, "/etc/hostname")
slip = os.path.join(root, "slip.zip")
with zipfile.ZipFile(slip, "w") as zh:
    zh.writestr("../outside", b"pwned\n")
PY
  plain_dest=$(mktemp -d)
  extract_archive "$zipdir/plain.zip" "$plain_dest" windows
  [[ -f "$plain_dest/deacon" ]]
  ok "zip without unix modes still extracts"

  link_ex=$(mktemp -d)
  set +e
  linkzip_out=$(extract_archive "$zipdir/link.zip" "$link_ex" windows 2>&1)
  linkzip_ec=$?
  set -e
  [[ "$linkzip_ec" -ne 0 ]]
  printf '%s' "$linkzip_out" | grep -q 'not a regular file'
  if find "$link_ex" -type l | grep -q .; then
    echo "FAIL: zip symlink was extracted" >&2
    exit 1
  fi
  ok "zip symlink is not extracted"

  slip_ex=$(mktemp -d)
  set +e
  slipzip_out=$(extract_archive "$zipdir/slip.zip" "$slip_ex" windows 2>&1)
  slipzip_ec=$?
  set -e
  [[ "$slipzip_ec" -ne 0 ]]
  printf '%s' "$slipzip_out" | grep -q 'escapes the extract directory'
  [[ ! -e "$slip_ex/outside" ]]
  ok "zip path escape is rejected"
fi

if grep -n -E 'strip_quarantine|com\.apple\.quarantine|xattr -d' "$INSTALL" >/dev/null; then
  echo "FAIL: install.sh still strips quarantine" >&2
  exit 1
fi
ok "install.sh has no quarantine strip"

if grep -n -E 'Unblock-File|com\.apple\.quarantine|xattr' "$ROOT/scripts/install.ps1" >/dev/null; then
  echo "FAIL: install.ps1 still strips quarantine or mark-of-the-web" >&2
  exit 1
fi
ok "install.ps1 has no quarantine or mark-of-the-web strip"

echo "installer tests passed: $pass"

bash "$ROOT/scripts/tests/release/test_release_scripts.sh"
python3 "$ROOT/scripts/tests/release/assert_workflow.py"

if command -v pwsh >/dev/null 2>&1; then
  pwsh -NoProfile -File "$ROOT/scripts/tests/install/run.ps1"
else
  echo "NOT RUN: pwsh is not installed; PowerShell installer execution was not run on this host"
fi

bash "$ROOT/scripts/tests/qualify/run.sh"

echo "install harness complete"

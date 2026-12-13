#!/usr/bin/env python3
"""Hermetic assertions for the release promotion job graph and installer bans."""

from __future__ import annotations

import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
RELEASE = ROOT / ".github/workflows/release.yml"
PAGES = ROOT / ".github/workflows/pages.yml"
INSTALL_SH = ROOT / "scripts/install.sh"
INSTALL_PS1 = ROOT / "scripts/install.ps1"


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def needs_list(value) -> list[str]:
    if value is None:
        return []
    if isinstance(value, str):
        return [value]
    return list(value)


def main() -> None:
    text = RELEASE.read_text()
    doc = yaml.safe_load(text)
    jobs = doc["jobs"]
    for name in ("validate-release", "promote-release", "deploy-pages", "provenance", "checksums"):
        if name not in jobs:
            fail(f"missing job {name}")

    create_blob = yaml.dump(jobs["create-release"])
    if "--draft" not in create_blob or "--latest=false" not in create_blob:
        fail("create-release does not create a draft with --latest=false")
    if "gh release upload" in create_blob:
        fail("create-release still uploads with gh release upload")

    logical = []
    buf = ""
    for line in text.splitlines():
        if line.rstrip().endswith("\\"):
            buf += line.rstrip()[:-1] + " "
            continue
        logical.append(buf + line)
        buf = ""
    if buf:
        logical.append(buf)
    for line in logical:
        if "gh release upload" in line:
            fail(f"workflow still calls gh release upload: {line.strip()}")
        stripped = line.strip()
        if stripped.startswith("#"):
            continue
        if "--clobber" in line and "release download" not in line:
            fail(f"unexpected --clobber: {stripped}")

    provenance = yaml.dump(jobs["provenance"])
    if "exit 0" in provenance or "Provenance will be skipped" in provenance:
        fail("provenance still has a soft-skip")
    if "expected_checksum_count" not in provenance:
        fail("provenance does not check the subject count")

    checksums = yaml.dump(jobs["checksums"])
    if "assemble-checksums.sh" not in checksums:
        fail("checksums job does not assemble via assemble-checksums.sh")

    validate = yaml.dump(jobs["validate-release"])
    if "validate-inventory.sh" not in validate or "verify-attestations.sh" not in validate:
        fail("validate-release does not check inventory and attestations")
    if "id-token" in (jobs["validate-release"].get("permissions") or {}):
        fail("validate-release can mint an OIDC token")

    attest = (ROOT / "scripts/release/verify-attestations.sh").read_text()
    if "--signer-workflow" not in attest or ".github/workflows/release.yml" not in attest:
        fail("attestation verify does not pin the release workflow")

    promote_job = jobs["promote-release"]
    promote = yaml.dump(promote_job)
    if "promote-release.sh" not in promote:
        fail("promote-release does not call promote-release.sh")
    if "validate-release" not in needs_list(promote_job.get("needs")):
        fail("promote-release does not need validate-release")
    recheck = promote
    v_at = recheck.find("validate-inventory.sh")
    a_at = recheck.find("verify-attestations.sh")
    p_at = recheck.find("promote-release.sh")
    if not (0 <= v_at < a_at < p_at):
        fail("promote-release does not re-validate before undraft")

    pages_needs = needs_list(jobs["deploy-pages"].get("needs"))
    if pages_needs != ["promote-release"]:
        fail(f"deploy-pages needs {pages_needs}, want ['promote-release']")
    pages_blob = yaml.dump(jobs["deploy-pages"])
    if "install.ps1" not in pages_blob:
        fail("deploy-pages does not publish install.ps1")

    pages_text = PAGES.read_text()
    if "scripts/install.ps1" not in pages_text or "cp scripts/install.ps1" not in pages_text:
        fail("pages.yml does not publish install.ps1")

    sh = INSTALL_SH.read_text()
    for banned in ("strip_quarantine", "com.apple.quarantine", "Skipping checksum"):
        if banned in sh:
            fail(f"install.sh still contains {banned}")
    if "DEACON_REQUIRE_ATTESTATION" not in sh or "--signer-workflow" not in sh:
        fail("install.sh missing attestation workflow pin")

    ps1 = INSTALL_PS1.read_text()
    for banned in ("Unblock-File", "com.apple.quarantine", "xattr"):
        if banned in ps1:
            fail(f"install.ps1 still contains {banned}")
    for required in ("Get-FileHash", "DEACON_REQUIRE_ATTESTATION", "Move-Item"):
        if required not in ps1:
            fail(f"install.ps1 missing {required}")

    promote_sh = (ROOT / "scripts/release/promote-release.sh").read_text()
    if 'make_latest":"legacy"' not in promote_sh and '"make_latest":"legacy"' not in promote_sh:
        fail("promote-release.sh does not set make_latest legacy for stable tags")
    if '"make_latest":"false"' not in promote_sh:
        fail("promote-release.sh does not keep prereleases off Latest")

    print("ok: workflow structure")


if __name__ == "__main__":
    main()

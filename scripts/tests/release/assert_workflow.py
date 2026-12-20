#!/usr/bin/env python3
"""Hermetic assertions for the release promotion job graph and installer bans."""

from __future__ import annotations

import subprocess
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

    concurrency = doc.get("concurrency") or {}
    group = str(concurrency.get("group", ""))
    if "release-" not in group or "github.event.inputs.version" not in group:
        fail("workflow concurrency group does not serialize by normalized tag")
    if concurrency.get("cancel-in-progress") is not False:
        fail("release concurrency must set cancel-in-progress: false")

    if "RELEASE_TOOLS_REF" not in str(doc.get("env", {})):
        fail("workflow missing RELEASE_TOOLS_REF for trusted helpers")

    create_blob = yaml.dump(jobs["create-release"])
    if "--draft" not in create_blob or "--latest=false" not in create_blob:
        fail("create-release does not create a draft with --latest=false")
    if "gh release upload" in create_blob:
        fail("create-release still uploads with gh release upload")
    if "Require release helpers" not in create_blob and "upload-immutable.sh" not in create_blob:
        fail("create-release does not require trusted helpers before mutation")
    if "RELEASE_TOOLS_REF" not in create_blob and ".release-tools" not in create_blob:
        fail("create-release does not check out release tooling from the default branch")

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

    if "cargo build --locked" not in text or "cross build --locked" not in text:
        fail("build jobs missing --locked")
    if "RUSTC_VERSION-${{ matrix.target }}.txt" not in text and "RUSTC_VERSION-" not in text:
        fail("build jobs do not capture per-target rustc notes")

    provenance = yaml.dump(jobs["provenance"])
    if "exit 0" in provenance or "Provenance will be skipped" in provenance:
        fail("provenance still has a soft-skip")
    if "release-bundle" not in provenance:
        fail("provenance does not upload a staged release-bundle artifact")
    if "validate-inventory.sh" not in provenance:
        fail("provenance does not validate the staged inventory before attesting")

    checksums = yaml.dump(jobs["checksums"])
    if "assemble-checksums.sh" not in checksums:
        fail("checksums job does not assemble via assemble-checksums.sh")
    # Owner decision 2026-12-20: no GPG signature; the build attestation signs SHA256SUMS.
    for dead in ("SIGNING_ENABLED", "SHA256SUMS.asc"):
        if dead in text:
            fail(f"release.yml still carries the retired GPG signing placeholder ({dead})")

    validate_job = jobs["validate-release"]
    validate = yaml.dump(validate_job)
    if "validate-inventory.sh" not in validate or "verify-attestations.sh" not in validate:
        fail("validate-release does not check inventory and attestations")
    if "id-token" in (validate_job.get("permissions") or {}):
        fail("validate-release can mint an OIDC token")
    if "download-artifact" not in validate and "release-bundle" not in validate:
        fail("validate-release does not consume the staged release-bundle artifact")
    if "gh release download" in validate:
        fail("validate-release must not depend on draft gh release download")

    attest = (ROOT / "scripts/release/verify-attestations.sh").read_text()
    if "--signer-workflow" not in attest or ".github/workflows/release.yml" not in attest:
        fail("attestation verify does not pin the release workflow")
    if "--predicate-type" not in attest or ".verificationResult.statement.predicate" not in attest:
        fail("attestation verify does not check each archive's SBOM attestation against the shipped SBOM")

    # SBOM attestations: one leg per target, after provenance, before validation.
    if "sbom-attestations" not in jobs:
        fail("missing job sbom-attestations")
    sbom_job = jobs["sbom-attestations"]
    if "provenance" not in needs_list(sbom_job.get("needs")):
        fail("sbom-attestations does not need provenance (the validated release-bundle)")
    if "sbom-attestations" not in needs_list(validate_job.get("needs")):
        fail("validate-release does not need sbom-attestations")
    sbom_perms = sbom_job.get("permissions") or {}
    if sbom_perms.get("id-token") != "write" or sbom_perms.get("attestations") != "write":
        fail("sbom-attestations cannot mint an OIDC token or write attestations")
    if sbom_perms.get("contents") not in (None, "read"):
        fail("sbom-attestations must not hold contents: write")
    attest_steps = [s for s in sbom_job.get("steps", []) if str(s.get("uses", "")).startswith("actions/attest@")]
    if len(attest_steps) != 1 or "sbom-path" not in (attest_steps[0].get("with") or {}):
        fail("sbom-attestations does not attest an SBOM with actions/attest")
    build_targets = [row["target"] for row in jobs["build"]["strategy"]["matrix"]["include"]]
    sbom_rows = [(row["target"], row["ext"]) for row in sbom_job["strategy"]["matrix"]["include"]]
    inventory_rows = [
        tuple(line.split())
        for line in subprocess.run(
            ["bash", "-c", f"source {ROOT / 'scripts/release/inventory.sh'}; release_matrix_rows"],
            check=True, capture_output=True, text=True,
        ).stdout.splitlines()
        if line.strip()
    ]
    if [t for t, _ in sbom_rows] != build_targets:
        fail(f"sbom-attestations targets {sbom_rows} differ from the build matrix {build_targets}")
    if sbom_rows != inventory_rows:
        fail(f"sbom-attestations rows {sbom_rows} differ from inventory.sh {inventory_rows}")

    promote_job = jobs["promote-release"]
    promote = yaml.dump(promote_job)
    if "promote-release.sh" not in promote:
        fail("promote-release does not call promote-release.sh")
    if "validate-release" not in needs_list(promote_job.get("needs")):
        fail("promote-release does not need validate-release")
    if "gh release download" not in promote:
        fail("promote-release must independently download draft assets")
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
    if "RELEASE_TOOLS_REF" not in pages_blob:
        fail("deploy-pages does not publish installers from the default branch")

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
    if "Get-Command curl" in ps1 or "& curl -fsSL" in ps1:
        fail("install.ps1 still invokes curl (broken under WinPS 5.1 alias)")
    for required in ("Get-FileHash", "DEACON_REQUIRE_ATTESTATION", "Invoke-WebRequest -UseBasicParsing", "File]::Replace"):
        if required not in ps1:
            fail(f"install.ps1 missing {required}")

    promote_sh = (ROOT / "scripts/release/promote-release.sh").read_text()
    if 'make_latest":"legacy"' not in promote_sh and '"make_latest":"legacy"' not in promote_sh:
        fail("promote-release.sh does not set make_latest legacy for stable tags")
    if '"make_latest":"false"' not in promote_sh:
        fail("promote-release.sh does not keep prereleases off Latest")

    inv = (ROOT / "scripts/release/inventory.sh").read_text()
    if "RUSTC_VERSION-%s.txt" not in inv and "RUSTC_VERSION-" not in inv:
        fail("inventory does not expect per-target RUSTC_VERSION notes")
    if 'printf \'%s\\n\' RUSTC_VERSION.txt' in inv or 'printf "%s\\n" RUSTC_VERSION.txt' in inv:
        fail("inventory still expects a single create-runner RUSTC_VERSION.txt")

    print("ok: workflow structure")


if __name__ == "__main__":
    main()

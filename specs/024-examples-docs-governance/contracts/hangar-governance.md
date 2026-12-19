# Contract: Hangar-style governance evidence

## Artifact

`docs/readiness/GOVERNANCE.md` — checklist with results.

## Controls (minimum)

| Control | How to check | Pass criteria |
|---------|--------------|---------------|
| Branch protection (`main`) | `gh api .../branches/main/protection` or owner export | Required PR + checks if readable; else **NOT-RUN** with status code |
| Tag protection | Settings / API | Recorded; NOT-RUN if inaccessible |
| Required reviews | Protection rules | Documented |
| Required status checks | Protection rules / branch ruleset | Documented |
| Least workflow permissions | Inspect `permissions:` in workflows | Top-level restrictive defaults preferred; note exceptions |
| SHA-pinned Actions | Inventory `uses:` lines | Prefer SHA pins; tag-only refs → fail or deferred remediation list |
| Dependency scanning | `cargo deny` in CI, Dependabot, CodeQL | Jobs present and linked |
| CONTRIBUTING | File exists + accurate toolchain pointers | Pass with gaps noted |
| Vulnerability disclosure | `SECURITY.md` reporting section | Pass |
| Support policy | `SECURITY.md` supported versions + SUPPORT_TIERS link | Pass / align |

## Rules

- Never mark **pass** when the check was not executed.
- 403 / missing admin → **NOT-RUN**, not fail-closed invention of green.
- Do not change org/repo protection settings from this agent without owner approval.
- Mass Action SHA-pinning may be deferred with an explicit debt list if too invasive; still record the inventory.

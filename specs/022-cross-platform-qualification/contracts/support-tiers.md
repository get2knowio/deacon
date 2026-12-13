# Contract: Support Tiers Publication

## Location

`docs/readiness/SUPPORT_TIERS.md` (canonical) + README section aligned to it (link or short mirror).

## Tier meanings

| Tier | Meaning |
|------|---------|
| **Primary** | Advertised supported; requires qualifying pass evidence (packaged binary preferred) on native/representative runtime |
| **Limited** | Works with documented prerequisites/limitations; partial evidence |
| **Preview** | Exercises exist (e.g. non-required nightly) but not launch-blocking; no full-support claim |
| **Unverified** | Binary may ship; no native runtime evidence |
| **Unsupported** | Product refuses or explicitly out of scope |

## Hard rules

- Windows Podman ≤ **Preview** until a required lane qualifies it. #773 and #774 are closed; neither closure is full support. Remaining product gaps stay on #30.
- Podman GPU = limitation (not Primary feature).
- OrbStack / non-default context: claim only what matrix cells show for the **packaged** version users install; "fixed on main, unreleased" must be explicit when true.
- Do not use "supported" for cargo-only or cross-compile-only evidence.

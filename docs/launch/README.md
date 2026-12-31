# Launch preparation (staged, not published)

Drafts for readiness tasks 34–37 ([spec 025](../../specs/025-benchmarks-launch-prep/spec.md)).
**Nothing in this folder is public.** No page here is on the GitHub Pages
publication path, no article has been posted, and nobody has been contacted.
Publication waits for the owner's go-ahead (Before We Announce 09).

| File | Task | What it is |
|---|---|---|
| [POSITIONING.md](POSITIONING.md) | 34 | Message, audience, and every claim mapped to its evidence; claims we must not make |
| [COMPATIBILITY.md](COMPATIBILITY.md) | 34, 35 | Compatibility report derived from `parity/SPEC_STATUS.md` and the support tiers |
| [../benchmarks/README.md](../benchmarks/README.md) | 32 | Benchmark method and measured results |
| [site/index.html](site/index.html) | 35 | Staged expansion of `scripts/pages/index.html` |
| [demo/](demo/) | 36 | Reproducible, sanitized demo script and its recorded transcript |
| [articles/](articles/) | 36 | Seven article drafts |
| [COMMUNITY.md](COMMUNITY.md) | 37 | Community entry points, support, moderation and contributor onboarding |

## Why the site is staged here

`.github/workflows/pages.yml` deploys on any push to `main` that touches
`scripts/pages/index.html`, `scripts/install.sh`, `scripts/install.ps1` or the
workflow itself. Merging a change to the live page IS publishing it. The draft
therefore lives at `docs/launch/site/index.html`, which no workflow reads.
Promoting it is a one-line copy, made only with the owner's approval:

```bash
cp docs/launch/site/index.html scripts/pages/index.html   # publishes on merge
```

## Before anything here goes public

- Re-measure the benchmarks on the release candidate that will be announced, and
  replace every number that came from an earlier build.
- Re-derive the compatibility counts from `parity/SPEC_STATUS.md` at the release
  commit, and the tiers from `docs/readiness/SUPPORT_TIERS.md`.
- Re-run the demo against the published release archive, not a local build.
- Check each article against the claims table in [POSITIONING.md](POSITIONING.md).

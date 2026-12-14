# Contract: Documentation pins

## Forbidden stale claims (must not remain after this feature)

- MSRV badge or prose claiming **1.82** (authority: workspace `rust-version` = **1.95**).
- Manual download URLs containing **`deacon-v0.2.0-`** (authority: latest stable tag, currently **v0.5.0**).
- Prose: "While only pre-release builds are published" (stable `v0.5.0` exists).
- Oracle "current pin" prose claiming **0.87.0** / **0.89.0** when describing the live pin (authority: `parity/oracle.json` = **0.92.0**). Historical measurement sentences may keep old versions if clearly dated.
- Support claims of **Primary/supported** that contradict `docs/readiness/SUPPORT_TIERS.md` Allowed-now column.

## Required updates

| Surface | Change |
|---------|--------|
| `README.md` | MSRV badge; install table URLs; prerelease callout; `DEACON_VERSION` example; link SUPPORT_TIERS / PLATFORM_MATRIX / MIGRATION / CLI_REFERENCE |
| `scripts/pages/index.html` | Remove stale RC-only / wrong version advertising |
| `CLAUDE.md` / `docs/PARITY.md` | Align "current oracle" statements with `parity/oracle.json` where they claim currency |
| `docs/ROADMAP_TO_1.0.md` | Note examples hygiene progress; do not treat roadmap as gate evidence |
| Notion | Preserve historical readiness page; pointer that BWA vision + LEDGER are authoritative (repo docs sufficient if Notion write fails) |

## Drift guard

Provide a hermetic script or test that fails if README still contains `MSRV-1.82` or `deacon-v0.2.0-`.

## Measured pins (2026-12-14)

| Claim | Source | Value |
|---|---|---|
| Package version | `crates/deacon/Cargo.toml` `version` | `0.5.0` |
| MSRV | workspace `Cargo.toml` `rust-version` | `1.95` |
| Edition | workspace `Cargo.toml` `edition` | `2024` |
| Oracle | `parity/oracle.json` | `0.92.0` |
| Stable tag | `gh release view v0.5.0` (`isPrerelease: false`, published 2026-11-28) and `git tag` | `v0.5.0` |

Guard: `public_docs_do_not_advertise_retired_pins` in `crates/deacon/tests/docs_hygiene.rs` (versions are derived from `CARGO_PKG_VERSION` and `parity/oracle.json`, not hardcoded).

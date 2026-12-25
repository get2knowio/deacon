# Compatibility report (draft)

How closely deacon matches the reference Dev Containers CLI, derived from the
ledger rather than written by hand. Regenerate the table at the release commit with
`python3 scripts/launch/compat-table.py`.

## Authorities and pins

| | Pin | Source |
|---|---|---|
| Specification | [devcontainers/spec](https://github.com/devcontainers/spec) at `c95ffeed` (2026-03-20) | `parity/spec/c95ffeed/` |
| Reference CLI (oracle) | `@devcontainers/cli` `0.93.0` | `parity/oracle.json` |
| Ledger | `parity/SPEC_STATUS.md` | read at `main` `3c6b108` (2026-12-25) |
| Platforms | `docs/readiness/SUPPORT_TIERS.md`, evidence in `PLATFORM_MATRIX.md` | measured 2026-12-13/14 against `v0.5.0` |

Both pins are watched weekly by `scripts/parity/check-pinned-authorities.sh`.

## What the statuses mean

- **Matches**: the spec defines it, deacon follows it, and the reference agrees.
- **deacon follows the spec, reference deviates**: an observable difference where
  deacon is the conformant side.
- **Documented choice**: the spec is silent and the two tools differ deliberately;
  each has a written reason in `parity/ALLOWLIST.json`.
- **Extension**: something the reference has no equivalent for (`down`, `doctor`,
  workspace trust, host CA injection, `extends` resolution, …).
- **Open gap**: deacon is wrong and it is known; every one has an issue.

## Recorded behaviours by area

| Area | Matches | deacon follows the spec, reference deviates | Documented choice | Extension | Open gap | Total |
|---|---|---|---|---|---|---|
| `build` | 47 | 1 | 4 | 2 |  | 54 |
| `clean` |  |  |  | 1 |  | 1 |
| `config` |  |  |  | 1 |  | 1 |
| `doctor` |  |  |  | 2 |  | 2 |
| `down` |  |  |  | 7 |  | 7 |
| `exec` | 15 |  |  |  |  | 15 |
| `host-ca` |  |  |  | 1 |  | 1 |
| `observable-state` | 5 |  | 5 | 1 |  | 11 |
| `outdated` | 2 | 1 | 1 |  |  | 4 |
| `ports` |  |  |  | 1 |  | 1 |
| `profiles` |  |  |  | 1 |  | 1 |
| `read-configuration` | 43 | 6 | 4 | 4 |  | 57 |
| `run-user-commands` | 18 | 1 |  |  |  | 19 |
| `secrets` |  |  |  | 1 |  | 1 |
| `set-up` | 8 |  |  |  |  | 8 |
| `settings` |  |  |  | 1 |  | 1 |
| `templates-apply` | 2 |  |  |  | 1 | 3 |
| `trust` |  |  |  | 1 |  | 1 |
| `up` | 76 | 1 | 4 | 9 |  | 90 |
| `upgrade` | 1 | 1 |  | 1 |  | 3 |
| **All** | **217** | **11** | **18** | **34** | **1** | **281** |

The one open gap at `3c6b108` is `templates apply`'s output
([#908](https://github.com/get2knowio/deacon/issues/908)); its fix is
[#910](https://github.com/get2knowio/deacon/pull/910), which moves it to
"matches" and leaves **0** open gaps.

## What this report does not claim

- **It is measured coverage, not exhaustive compliance.** A behaviour is in the
  ledger because a scenario exercises it. Behaviours nobody has written a scenario
  for are not counted either way. `SPEC_STATUS.md` ("Coverage this document does
  not claim") lists four kinds of comparison consciously not made.
- **The comparison is on Linux.** The differential lane runs nightly on Linux with
  Docker. It does not show behaviour on macOS, Windows or Podman.
- **It does not cover authoring.** Feature and template authoring is out of
  deacon's scope.

## Platforms

| Combination | Status today |
|---|---|
| Linux x86_64 + Docker Engine | **Qualified for `v0.5.0` only** (packaged gnu and musl binaries, three shapes, Docker Engine 29.9.3) |
| Linux x86_64 + rootless Podman | Unverified as a packaged binary; required CI lane runs a cargo build |
| Windows + Podman | Preview (nightly smoke, non-required) |
| macOS (ARM64, x86_64), Windows (x86_64, ARM64), Linux ARM64, WSL2 | Archives published; not run against a container runtime |
| Podman GPU, BuildKit-only flags on Podman | Unsupported (refused with an error) |

Any release announced must re-run `scripts/qualify/run-shapes.sh` against its own
archives before it inherits a tier.

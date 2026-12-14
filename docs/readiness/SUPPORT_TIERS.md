# Support tiers

Canonical statement of what this tree is allowed to call supported.
[PLATFORM_MATRIX.md](./PLATFORM_MATRIX.md) is the evidence. If this file and
the matrix disagree, the matrix wins and this file is wrong.

Measured 2026-12-13 against tag `v0.5.0` assets and `main` CI, and updated
2026-12-14 when the packaged `v0.5.0` gnu and musl binaries ran the three
qualification shapes on Linux x86_64 Docker Engine 29.9.3 (all `pass`). No other
packaged binary has been executed against a container runtime. **Nothing
below is "supported" on the strength of a cross-compile or a cargo CI job.**

## Tier meanings

| Tier | Meaning |
|------|---------|
| Primary | Intended advertised runtime. Requires a qualifying `pass` (packaged binary on that OS and runtime). |
| Limited | Works with a documented prerequisite or a cut-down surface, and has partial evidence. |
| Preview | A non-required exercise exists. Not a launch blocker and not full support. |
| Unverified | An archive may ship, or CI may compile, but there is no qualifying runtime pass. |
| Unsupported | The product refuses the shape, or the shape is out of scope. |

## What this batch allows

"Intended" is the tier the project wants after a qualifying pass. "Allowed
now" is the only wording README and this file may use until that pass exists.

| Combination | Intended | Allowed now | Why |
|-------------|----------|-------------|-----|
| Linux x86_64 + Docker Engine | Primary | **Primary, qualified for `v0.5.0` only** | Packaged `v0.5.0` gnu (`e6eb8eaf…`) and musl (`19a41cd7…`) passed image, Dockerfile+Features and Compose+Features on Docker Engine 29.9.3 / buildx 0.39.0 / Compose 5.7.1, 2026-12-14 ([matrix](./PLATFORM_MATRIX.md#linux-x86_64-docker-engine-run-2026-12-14)). One host and one engine version. Any later candidate (1.0 included) must re-run the cells with its own archive before it inherits this tier. The cleanup surface is `fail` (one Compose service image left per run, a qualification-script gap), and the other extended surfaces (custom builder, remote context, registry auth, export) are NOT-RUN. |
| Linux x86_64 + rootless Podman | Primary, with the limitations below | **Unverified** | Required `test-podman` job is cargo-built. Packaged musl/gnu shapes are NOT-RUN (no Podman on either measurement host). Lane reliability is not clean: [#723](https://github.com/get2knowio/deacon/issues/723) (`conmon bytes ""` exec flake) is open, and `main` [run 49330109166](https://github.com/get2knowio/deacon/actions/runs/49330109166) failed once with a Podman `layer not known` build error that passed on the next lane execution. GPU, BuildKit refusals, and the Compose socket stay limitations after any future pass. |
| macOS ARM64 + Docker Desktop | Primary | **Unverified** | `macos-15` dev-fast CI compiles and runs unit tests. It does not start Docker. Packaged `aarch64-apple-darwin` was not run. |
| macOS ARM64 + OrbStack | Primary | **Unverified** | No OrbStack here, so the OrbStack cell was not run. [#799](https://github.com/get2knowio/deacon/issues/799) (0.4.0 failing under a non-default Docker context) was closed on 2026-12-14: the packaged `v0.5.0` Linux binary passed `up` with a Feature under a non-default context pointing at the local engine (ledger row 08). That run is not OrbStack and does not qualify this cell. |
| Windows x86_64 native + Docker Desktop | Primary | **Unverified** | `windows-latest` dev-fast has no Docker. Packaged `deacon.exe` was not run. |
| WSL2 + Linux binary | Primary, distinct from Windows-native | **Unverified** | Not run. The Windows Podman smoke workflow does not execute the Linux binary inside WSL. |
| Linux aarch64 | — | **Unverified** | Archives ship (gnu and musl). No ARM64 host ran them. |
| macOS x86_64 | — | **Unverified** | Archive ships. No Intel Mac ran it. |
| Windows aarch64 | — | **Unverified** | Archive ships. No Windows ARM64 host ran it. |
| macOS + Podman | — | **Unverified** | No evidence. |
| Windows + Podman | — | **Preview** | Nightly [windows-podman-smoke](https://github.com/get2knowio/deacon/actions/runs/49030745567) passes an image `up`/`exec`/`down` with a cargo debug binary. Non-required. Not full support. |
| SELinux-enforcing host | — | **Unverified** | Not measured. Product `label=disable` is not a pass. |
| Podman GPU (`--gpu detect`) | — | **Unsupported** | Detection returns unavailable. Not a primary feature. |
| Podman BuildKit-only `build` flags | — | **Unsupported** | Refused before the build (`Cannot use <flag> with Podman`). |
| Unix auto-forward | — | **Limited** | TCP only, loopback only, Unix only (`crates/core/src/port_forward`). |
| Compose on Podman without the API socket | — | **Unsupported** as a silent success | The socket is a prerequisite. A connection error is not a pass. |

## Rules that keep this file honest

- Windows Podman stays at preview until a required lane and the remaining
  product gaps on [#30](https://github.com/get2knowio/deacon/issues/30) say
  otherwise. [#773](https://github.com/get2knowio/deacon/issues/773) is
  **closed** (Job Object fix in `v0.5.0` via #781). [#774](https://github.com/get2knowio/deacon/issues/774)
  is **closed** (cgroupfs workaround in the smoke workflow). Neither closure
  promotes the lane.
- Do not describe Podman GPU as supported.
- Do not describe a cargo-only or cross-compile-only result as supported.
- OrbStack / non-default context: claim only a packaged cell. There is no
  such cell yet.
- A pass qualifies the binary that ran. The Linux x86_64 Docker Engine tier
  above is for `v0.5.0`; do not carry it to a new release without re-running
  `scripts/qualify/run-shapes.sh` against that release's archives.

Downstream Remo is not a support tier. See [REMO_DOWNSTREAM.md](./REMO_DOWNSTREAM.md).

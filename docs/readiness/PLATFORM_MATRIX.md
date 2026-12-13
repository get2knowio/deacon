# Platform qualification matrix

Dated cells for readiness tasks 10, 25, and 26 and gate G05. Distribution
archives are not runtime qualification. A cell is `pass` only when that
binary was executed on that host against that runtime. Cross-compilation,
a published archive, and a cargo-built CI job are not a `pass`.

Measured 2026-12-13 on Ubuntu 24.04.5 LTS, Linux 6.12.115+ x86_64 (agent VM).
Base commit of this tree: `7f411c8a18cd52a041cee99f843500a88e1cd8dc`.
Packaged assets are tag `v0.5.0` (`da0e6669487de84a36ff0cf17d39b6db894dd465`),
published 2026-11-28. No tag was created and nothing was published.

## Measurement rules

| Result | Meaning |
|--------|---------|
| `pass` | The named binary ran the named shape on the named host and runtime, and the command exited 0. |
| `fail` | The command ran and exited non-zero. |
| `skip` | Deliberately not attempted for a reason other than a missing prerequisite. None in this batch. |
| `NOT-RUN` | Not executed. The cause is in the cell. This is not a pass. |

- **Packaged** means a GitHub Release asset. **Cargo** means `cargo build` / `cargo nextest` on a runner. Cargo evidence is recorded as non-qualifying and never upgrades a cell to `pass`.
- **Archive digest** is SHA-256 of the release tarball or zip. **Binary digest** is SHA-256 of the `deacon` (or `deacon.exe`) file inside it. They are different numbers.
- Local digests below were produced with `sha256sum` on 2026-12-13. The other six archive digests are copied from the release `SHA256SUMS` asset and match the GitHub asset `digest` field from `gh release view v0.5.0`. Those six archives were not re-downloaded, and their inner binaries were not hashed.

## Distribution targets

Eight release triples from `.github/workflows/release.yml`. Shipping an
archive does not qualify the runtime.

| Target | Asset | Archive SHA-256 | Binary SHA-256 | How measured |
|--------|-------|-----------------|----------------|--------------|
| Linux x86_64 gnu | `deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz` | `5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2` | `e6eb8eaf1e96b4fc612f9d886444a704f42d46a8db92c7de260c2cf3c4a58fd2` | Downloaded and hashed. `deacon --version` → `deacon 0.5.0`. ELF dynamically linked. |
| Linux x86_64 musl | `deacon-v0.5.0-x86_64-unknown-linux-musl.tar.gz` | `bcd93552c8fa7ca01e108d72441953d1a97c5997c88eb01553111f143d519f65` | `19a41cd7c3d261e7a11d8a671f0793b588071d398cb2c78cb5eddba21b1e4407` | Downloaded and hashed. `deacon --version` → `deacon 0.5.0`. ELF static-pie. Remo's pin uses this archive. |
| Linux aarch64 gnu | `deacon-v0.5.0-aarch64-unknown-linux-gnu.tar.gz` | `fd095713ec7eba38227510224c0bb277ebe6880023794aa9de98a492b69b9575` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |
| Linux aarch64 musl | `deacon-v0.5.0-aarch64-unknown-linux-musl.tar.gz` | `633a78d47c06fa3809d5122aa00b397fb86bcfba3b343f61f36f6165ef5628b0` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |
| macOS x86_64 | `deacon-v0.5.0-x86_64-apple-darwin.tar.gz` | `7fd307cadd9f47ccea847f50b9d949ca792e46d78e683c75d9ff950aac961972` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |
| macOS aarch64 | `deacon-v0.5.0-aarch64-apple-darwin.tar.gz` | `c69b227b2d88e58a4d0273a6306ad56b45d0e6dfb4449ea496450b8e41a7ea39` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |
| Windows x86_64 | `deacon-v0.5.0-x86_64-pc-windows-msvc.zip` | `f8f66db06bc80a2c95f049d61b8243b59dde1235894b04e3e841b36eb87e2c0e` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |
| Windows aarch64 | `deacon-v0.5.0-aarch64-pc-windows-msvc.zip` | `acd79dadcbc4ffb985b28169773fe4e5892dc120eb809427fcf95fd9ab4b37f8` | NOT-RUN | `SHA256SUMS` + GitHub asset digest. Not re-downloaded. |

Command (the two assets that were downloaded):

```bash
gh release download v0.5.0 --repo get2knowio/deacon \
  --pattern 'deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz' \
  --pattern 'deacon-v0.5.0-x86_64-unknown-linux-musl.tar.gz'
sha256sum deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz \
          deacon-v0.5.0-x86_64-unknown-linux-musl.tar.gz
# both matched SHA256SUMS and the GitHub asset digest
```

## Runtime × config — primary

Every primary cell below is `NOT-RUN`. Cause, unless a row says otherwise:
**this agent VM has no container runtime** (`command -v docker` and
`command -v podman` both empty). The helper records that itself and exits 2:

```bash
scripts/qualify/run-shapes.sh --runtime docker --bin /tmp/deacon-bins/gnu/deacon
# exit 2; JSON result NOT-RUN; binary_sha256 e6eb8eaf…; binary_version "deacon 0.5.0"
scripts/qualify/run-shapes.sh --runtime podman --bin /tmp/deacon-bins/musl/deacon
# exit 2; JSON result NOT-RUN; binary_sha256 19a41cd7…; binary_version "deacon 0.5.0"
```

CI rows in the last section are cargo jobs. They do not fill these cells.

Intended tier is what the project wants to advertise after a qualifying pass.
The tier **this batch allows** is in [SUPPORT_TIERS.md](./SUPPORT_TIERS.md).
No primary cell is allowed to say supported.

| Cell | Host | Runtime | Shape | Intended tier | Result | Evidence |
|------|------|---------|-------|---------------|--------|----------|
| `linux-x64-docker-image` | Linux x86_64 | Docker Engine | image | primary | NOT-RUN | No docker. Packaged gnu binary was not executed against a daemon. |
| `linux-x64-docker-dockerfile-features` | Linux x86_64 | Docker Engine | dockerfile+features | primary | NOT-RUN | Same cause. |
| `linux-x64-docker-compose-features` | Linux x86_64 | Docker Engine | compose+features | primary | NOT-RUN | Same cause. |
| `linux-x64-podman-image` | Linux x86_64 | rootless Podman | image | primary | NOT-RUN | No podman. Socket prerequisite not reachable. |
| `linux-x64-podman-dockerfile-features` | Linux x86_64 | rootless Podman | dockerfile+features | primary | NOT-RUN | Same cause. |
| `linux-x64-podman-compose-features` | Linux x86_64 | rootless Podman | compose+features | primary | NOT-RUN | Compose needs `$XDG_RUNTIME_DIR/podman/podman.sock`. No daemon, so a live run did not separate that prerequisite from a product failure. If the other shapes pass and only the socket is missing, the script's top-level result is `NOT-RUN` and it exits 2. That is not a pass and not a product fail. |
| `macos-arm64-docker-image` | macOS ARM64 | Docker Desktop | image | primary | NOT-RUN | No macOS host. Packaged `aarch64-apple-darwin` binary was not run. |
| `macos-arm64-docker-dockerfile-features` | macOS ARM64 | Docker Desktop | dockerfile+features | primary | NOT-RUN | Same cause. |
| `macos-arm64-docker-compose-features` | macOS ARM64 | Docker Desktop | compose+features | primary | NOT-RUN | Same cause. |
| `macos-arm64-orbstack-image` | macOS ARM64 | OrbStack | image | primary | NOT-RUN | No OrbStack. See #799 below. |
| `macos-arm64-orbstack-dockerfile-features` | macOS ARM64 | OrbStack | dockerfile+features | primary | NOT-RUN | Same cause. |
| `macos-arm64-orbstack-compose-features` | macOS ARM64 | OrbStack | compose+features | primary | NOT-RUN | Same cause. |
| `windows-x64-docker-image` | Windows x86_64 native | Docker Desktop | image | primary | NOT-RUN | No Windows host. Packaged `x86_64-pc-windows-msvc` binary was not run. |
| `windows-x64-docker-dockerfile-features` | Windows x86_64 native | Docker Desktop | dockerfile+features | primary | NOT-RUN | Same cause. |
| `windows-x64-docker-compose-features` | Windows x86_64 native | Docker Desktop | compose+features | primary | NOT-RUN | Same cause. |
| `wsl2-linux-binary-image` | WSL2 | Docker or Podman inside the distro, **Linux** binary | image | primary | NOT-RUN | Distinct from Windows-native. Not executed. |
| `wsl2-linux-binary-dockerfile-features` | WSL2 | same | dockerfile+features | primary | NOT-RUN | Same cause. |
| `wsl2-linux-binary-compose-features` | WSL2 | same | compose+features | primary | NOT-RUN | Same cause. |

### WSL2 is not Windows-native

| Cell | What would be executed | Result |
|------|------------------------|--------|
| Windows-native | `deacon.exe` from `x86_64-pc-windows-msvc` on the Windows host, talking to Docker Desktop's Windows engine | NOT-RUN |
| WSL2 Linux binary | `deacon` from a Linux gnu or musl archive, executed **inside** a WSL2 distro | NOT-RUN |

`windows-podman-smoke.yml` is neither of those Docker cells. It builds a
**cargo debug** `deacon.exe` on `windows-latest` and talks to a Podman machine
whose VM uses a WSL2 backend. That is the Windows Podman preview row, not a
WSL2 Linux-binary pass and not a Windows Docker pass.

## Runtime × config — secondary

| Cell | Intended tier | Result | Cause |
|------|---------------|--------|-------|
| Linux aarch64, any runtime | unverified | NOT-RUN | No ARM64 hardware. Archive exists (see distribution). |
| macOS x86_64 Docker / OrbStack / Podman | unverified | NOT-RUN | No Intel Mac. `macos-15` CI is Apple Silicon and does not run Docker (see CI). |
| Windows aarch64 Docker / Podman | unverified | NOT-RUN | No Windows ARM64 host. Archive exists. |
| macOS Podman | unverified | NOT-RUN | No macOS host and no Podman. |
| SELinux-enforcing Linux + rootless Podman | unverified | NOT-RUN | This VM is not enforcing, and Podman is absent. `label=disable` in the product is not an SELinux pass. |
| Windows x64 Podman | preview | NOT-RUN locally | Nightly smoke is cited under limitations. It is cargo, image-only, and non-required. It does not fill this cell as `pass`. |

## Extended surfaces

Recorded against the intended Linux x86_64 Docker primary. All `NOT-RUN`.
None of these are passes.

| Surface | Result | Cause |
|---------|--------|-------|
| Private registry auth | NOT-RUN | No registry credentials in this environment. |
| Custom Buildx builder | NOT-RUN | No Docker daemon and no builder. |
| Non-default Docker context / OrbStack (#799) | NOT-RUN | No Docker context and no OrbStack. `DOCKER_HOST` and `DOCKER_CONTEXT` unset. The packaged gnu binary was not asked to build. Source note, not a pass: `v0.5.0` and current `main` no longer pass a hardcoded `--builder default` (the old pin is comments only, #595). Issue [#799](https://github.com/get2knowio/deacon/issues/799) is still **open**. Its title still says the fix is unreleased relative to 0.4.0. This batch does not claim `v0.5.0` passes or fails the OrbStack case. |
| Remote daemon | NOT-RUN | No remote daemon. |
| Build export / `--push` restrictions | NOT-RUN | No daemon. Product refusals for Podman BuildKit exporters are covered by the hermetic test in limitations, which is not a live export. |
| Lifecycle / cleanup (unrelated resources left alone) | NOT-RUN | No daemon, so no live cleanup was attempted. The script calls `down --remove` (plain `down` only stops, and leaves the Compose network). That path was not exercised. Built images are not deleted by `down`. |

## Known limitations

These are product or lane facts. They are not new support claims.

Local `make test-nextest-fast` on this VM (2026-12-13, exit 0): **3842 passed,
28 skipped**. That run includes
`buildkit_only_flags_fail_fast_on_podman_without_building` and
`gpu::tests::test_detect_gpu_capability_podman_is_unavailable_not_error`.
Those two do not need a daemon. They are not a live Podman qualification.

### Podman GPU — unsupported

`detect_gpu_capability` returns unavailable when the runtime path is Podman,
without spawning the binary (`crates/core/src/gpu.rs`). `--gpu detect` does
not become a GPU pass. Unit test
`test_detect_gpu_capability_podman_is_unavailable_not_error` does not need a
daemon. Tracked on [#30](https://github.com/get2knowio/deacon/issues/30).

### Podman BuildKit flags — refused before build

`deacon build` under Podman rejects BuildKit-only shapes (`--output` other
than `type=local` / `type=tar`, a multi-platform `--platform`,
`--cache-to` / `--cache-from type=…`) with `Cannot use <flag> with Podman`
and a description that says Buildah, not BuildKit. Hermetic test
`buildkit_only_flags_fail_fast_on_podman_without_building` in
`crates/deacon/tests/build_runtime_routing.rs`. A live Podman build was
NOT-RUN here.

### Compose on Podman — socket prerequisite

`podman compose` talks to `$XDG_RUNTIME_DIR/podman/podman.sock`. If nothing
listens, Compose fails with a daemon connection error. That failure is a
missing prerequisite, not a product pass. The required CI job starts
`podman system service` before tests (`.github/workflows/ci.yml` job
`test-podman`). This VM could not start one.

### Unix port forwarding — TCP only

`crates/core/src/port_forward/mod.rs` documents the forwarder as TCP-only,
loopback-only, and Unix-only in v1. It is a deacon extension, not a
containers.dev requirement. UDP and non-Unix hosts are outside that surface.

### Windows Podman — preview

Workflow: `.github/workflows/windows-podman-smoke.yml`. It does not run on
pull requests. It pins `podman-cli` 6.1.4, builds **cargo debug**
`target/debug/deacon.exe`, and runs image `up` → `exec` → `down` against
`docker.io/library/alpine:3.18`. Latest success at measurement time:

- [run 49030745567](https://github.com/get2knowio/deacon/actions/runs/49030745567) (2026-12-12, `main` `20636428`, schedule, success)

That run is not current `main` (`7f411c8`). Earlier successes on `18fe9e9`
include [48894601684](https://github.com/get2knowio/deacon/actions/runs/48894601684)
and [48659853815](https://github.com/get2knowio/deacon/actions/runs/48659853815).
This is preview evidence for one cargo-built image shape. It is not full
Windows + Podman support and not a packaged-binary pass.

### #773 and #774

Measured with `gh issue view` on 2026-12-13. The feature research note that
called #773 open was stale.

| Issue | State | What closed it | What this batch concludes |
|-------|-------|----------------|---------------------------|
| [#773](https://github.com/get2knowio/deacon/issues/773) | **Closed** `COMPLETED` 2026-11-01 | [PR #781](https://github.com/get2knowio/deacon/pull/781) `ab5f627`, which is an ancestor of tag `v0.5.0`. Job Object via `process-wrap` so a Chocolatey shim does not leave `podman events` behind. | The orphaned-events gap shipped in the packaged tree. The smoke workflow still asserts no leftover `podman.exe`. Closing #773 does **not** make Windows Podman supported. The lane is still non-required, cargo-built, and image-only. Full support stays deferred (tasks T032). |
| [#774](https://github.com/get2knowio/deacon/issues/774) | **Closed** `COMPLETED` 2026-11-01 | [PR #786](https://github.com/get2knowio/deacon/pull/786). cgroupfs workaround when the WSL machine has no `pids` controller. | The workaround remains in the smoke workflow. It is a runner/machine fix, not a support upgrade. |

## CI citations (non-qualifying)

These jobs run `cargo nextest` on a checkout. They are evidence that the
source tree's tests passed on that runner. They are **not** packaged-binary
qualification and they do not mark any matrix cell `pass`.

Latest **completed** successful `CI` on `main` at the end of this batch:
[run 49126687594](https://github.com/get2knowio/deacon/actions/runs/49126687594)
(2026-12-13, push, head `7f411c8a18cd52a041cee99f843500a88e1cd8dc`, conclusion
`success`). The previous complete success is
[run 49113762584](https://github.com/get2knowio/deacon/actions/runs/49113762584)
(`707af2fb`).

| Job | Conclusion on 49126687594 | What it actually is |
|-----|---------------------------|---------------------|
| Test (MVP integration) | success | Ubuntu, Docker Engine started in the job, `cargo nextest run --profile mvp-integration`. Cargo binary. |
| Test (Podman) | success | Ubuntu, rootless Podman from the runner image, API socket started in the job, `DEACON_CONTAINER_RUNTIME=podman`. Cargo binary. Required lane. |
| Test (MVP fast) (ubuntu) | success | `cargo nextest run --profile dev-fast`. Not the Docker integration job. |
| Test (MVP fast) (macos) | success | `macos-15`, same dev-fast profile. No Colima step in `ci.yml`. Not Docker Desktop and not a packaged binary. |
| Test (MVP fast) (windows) | success | `windows-latest`, dev-fast, which excludes Docker tests. The workflow comment states container behavior on Windows stays unverified. |

Docker Engine and Podman versions inside those jobs were not copied out of
the logs. These jobs do not change any runtime cell above from `NOT-RUN`.

## Reproduce a cell

```bash
scripts/qualify/run-shapes.sh --runtime docker --bin /path/to/deacon
scripts/qualify/run-shapes.sh --runtime podman --bin /path/to/deacon
sha256sum /path/to/deacon
```

Paste each `shapes[]` entry into its own row. The top-level `result` is
`pass` only when every shape passed. Do not change a `NOT-RUN` to `pass`
from a cargo log.

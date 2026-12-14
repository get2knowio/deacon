# Platform qualification matrix

Dated cells for readiness tasks 10, 25, and 26 and gate G05. Distribution
archives are not runtime qualification. A cell is `pass` only when that
binary was executed on that host against that runtime. Cross-compilation,
a published archive, and a cargo-built CI job are not a `pass`.

First measured 2026-12-13 on Ubuntu 24.04.5 LTS, Linux 6.12.115+ x86_64 (agent
VM, no container runtime), base commit `7f411c8a18cd52a041cee99f843500a88e1cd8dc`.
**The three Linux x86_64 Docker Engine cells were re-measured 2026-12-14** on a
host that has a Docker daemon (Ubuntu 24.04.5 LTS, Linux 6.18.44 x86_64; tree
`30d0579c0c7473552030879de895e5488e826ea1`). See
[Linux x86_64 Docker run](#linux-x86_64-docker-engine-run-2026-12-14).
Packaged assets are tag `v0.5.0` (`da0e6669487de84a36ff0cf17d39b6db894dd465`),
published 2026-11-28. No tag was created and nothing was published.

**What the pass cells qualify:** `v0.5.0`, the current Latest release. It is
not a 1.0 candidate. A cell that says `pass` qualifies that `v0.5.0` binary
only; a later candidate must re-run the cell with its own archive.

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
- 2026-12-14: the gnu and musl x86_64 archives and `SHA256SUMS` were downloaded again through the REST API (asset ids 805785925, 805787545, 805795980). Each archive's `sha256sum` equals the `SHA256SUMS` line with the exact same basename, and the inner binaries hash to the same values as 2026-12-13.

## Distribution targets

Eight release triples from `.github/workflows/release.yml`. Shipping an
archive does not qualify the runtime.

| Target | Asset | Archive SHA-256 | Binary SHA-256 | How measured |
|--------|-------|-----------------|----------------|--------------|
| Linux x86_64 gnu | `deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz` | `5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2` | `e6eb8eaf1e96b4fc612f9d886444a704f42d46a8db92c7de260c2cf3c4a58fd2` | Downloaded and hashed (2026-12-13, again 2026-12-14). `deacon --version` → `deacon 0.5.0`. ELF dynamically linked. Ran the three Docker shapes 2026-12-14. |
| Linux x86_64 musl | `deacon-v0.5.0-x86_64-unknown-linux-musl.tar.gz` | `bcd93552c8fa7ca01e108d72441953d1a97c5997c88eb01553111f143d519f65` | `19a41cd7c3d261e7a11d8a671f0793b588071d398cb2c78cb5eddba21b1e4407` | Downloaded and hashed (2026-12-13, again 2026-12-14). `deacon --version` → `deacon 0.5.0`. ELF static-pie. Remo's pin uses this archive. Ran the three Docker shapes 2026-12-14. |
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

The three Linux x86_64 Docker Engine cells are `pass` for `v0.5.0` (gnu and
musl, 2026-12-14). Every other primary cell is `NOT-RUN`. The 2026-12-13 cause
was **that agent VM had no container runtime** (`command -v docker` and
`command -v podman` both empty). The helper records that itself and exits 2:

```bash
scripts/qualify/run-shapes.sh --runtime docker --bin /tmp/deacon-bins/gnu/deacon
# exit 2; JSON result NOT-RUN; binary_sha256 e6eb8eaf…; binary_version "deacon 0.5.0"
scripts/qualify/run-shapes.sh --runtime podman --bin /tmp/deacon-bins/musl/deacon
# exit 2; JSON result NOT-RUN; binary_sha256 19a41cd7…; binary_version "deacon 0.5.0"
```

The 2026-12-14 host has Docker but no Podman, no macOS, no Windows and no
WSL2, so those cells stay `NOT-RUN`. Each one now carries its deferral reason
and the acceptance that would turn it into `pass` in the
[deferrals table](#deferred-primary-cells).

CI rows in the last section are cargo jobs. They do not fill these cells.

Intended tier is what the project wants to advertise after a qualifying pass.
The tier **this batch allows** is in [SUPPORT_TIERS.md](./SUPPORT_TIERS.md).
Only the Linux x86_64 Docker Engine cells have a qualifying pass, and only for
`v0.5.0`. No other primary cell is allowed to say supported.

| Cell | Host | Runtime | Shape | Intended tier | Result | Evidence |
|------|------|---------|-------|---------------|--------|----------|
| `linux-x64-docker-image` | Linux x86_64 | Docker Engine 29.9.3 | image | primary | pass (`v0.5.0` gnu and musl) | 2026-12-14. gnu binary `e6eb8eaf…` and musl binary `19a41cd7…`, each exit 0, `shapes[image].result = pass`. |
| `linux-x64-docker-dockerfile-features` | Linux x86_64 | Docker Engine 29.9.3 | dockerfile+features | primary | pass (`v0.5.0` gnu and musl) | 2026-12-14. Same two runs, `shapes[dockerfile+features].result = pass`. |
| `linux-x64-docker-compose-features` | Linux x86_64 | Docker Engine 29.9.3, Compose v5.7.1 | compose+features | primary | pass (`v0.5.0` gnu and musl) | 2026-12-14. Same two runs, `shapes[compose+features].result = pass`. Each run left one Compose service image (`deacon_compose_<hash>-app:latest`); removed by hand, see the run section. |
| `linux-x64-podman-image` | Linux x86_64 | rootless Podman | image | primary | NOT-RUN | No podman on either measurement host. Socket prerequisite not reachable. Reliability evidence from the cargo lane, not a pass: see [Podman lane reliability](#podman-lane-reliability-non-qualifying). |
| `linux-x64-podman-dockerfile-features` | Linux x86_64 | rootless Podman | dockerfile+features | primary | NOT-RUN | Same cause. The one-off `layer not known` failure below hit a Podman `build`. |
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

### Deferred primary cells

Every primary cell that is still `NOT-RUN` is deferred, not silently missing.
A cell leaves this table only when the acceptance is met and recorded in its
row above.

| Cells | Why deferred | Acceptance to turn it into `pass` |
|-------|--------------|-----------------------------------|
| `linux-x64-podman-*` (3) | Neither measurement host has `podman`. The required `test-podman` CI lane is cargo-built, so it cannot fill the cell. | On Linux x86_64 with rootless Podman and `podman system service` listening on `$XDG_RUNTIME_DIR/podman/podman.sock`: download the candidate musl and gnu archives, match `SHA256SUMS` by basename, run `scripts/qualify/run-shapes.sh --runtime podman --bin <binary>` for each, exit 0 with all three `shapes[]` `pass`, and no container, network or volume left. Record Podman, conmon and kernel versions. |
| `macos-arm64-docker-*` (3) | No macOS ARM64 host. `macos-15` CI runs dev-fast only and starts no Docker. | On Apple Silicon with Docker Desktop: run the packaged `aarch64-apple-darwin` binary through `run-shapes.sh --runtime docker`, exit 0, all three shapes `pass`. Record Docker Desktop, engine and buildx versions. |
| `macos-arm64-orbstack-*` (3) | No OrbStack. [#799](https://github.com/get2knowio/deacon/issues/799) (v0.4.0 failing under a non-default Docker context) was closed on 2026-12-14: the packaged v0.5.0 Linux binary passed `up` under a non-default context pointing at the local engine. That is not OrbStack. | Same as above with OrbStack as the active Docker context, plus a recorded `docker context ls` showing the non-default context. |
| `windows-x64-docker-*` (3) | No Windows host. `windows-latest` CI is dev-fast without Docker. `run-shapes.sh` is bash; a Windows-native run needs a PowerShell or Git-Bash driver for `deacon.exe`. | On Windows x86_64 with Docker Desktop (Linux containers): run the packaged `x86_64-pc-windows-msvc` `deacon.exe` through the three shapes, exit 0, all `pass`, cleanup recorded. |
| `wsl2-linux-binary-*` (3) | No WSL2 distro. The Windows Podman nightly runs a Windows cargo binary, not the Linux binary inside WSL2. | Inside a WSL2 distro with Docker (or Podman with its socket): run the packaged Linux gnu or musl binary through `run-shapes.sh`, exit 0, all `pass`. Record the distro, the WSL kernel and which engine. |

The matching spec deferral entries are T033–T037 in
[`specs/022-cross-platform-qualification/tasks.md`](../../specs/022-cross-platform-qualification/tasks.md);
this table is the evidence-side statement.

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

Recorded against the intended Linux x86_64 Docker primary. All `NOT-RUN`
except lifecycle / cleanup, which ran on 2026-12-14 and is `fail` (one
leftover image per run). None of these are passes.

| Surface | Result | Cause |
|---------|--------|-------|
| Private registry auth | NOT-RUN | No registry credentials in this environment. |
| Custom Buildx builder | NOT-RUN | No Docker daemon and no builder. |
| Non-default Docker context / OrbStack (#799) | NOT-RUN | No Docker context and no OrbStack. `DOCKER_HOST` and `DOCKER_CONTEXT` unset. The packaged gnu binary was not asked to build. Source note, not a pass: `v0.5.0` and current `main` no longer pass a hardcoded `--builder default` (the old pin is comments only, #595). Issue [#799](https://github.com/get2knowio/deacon/issues/799) was closed on 2026-12-14 after the packaged `v0.5.0` gnu binary passed `up` with a Feature under a non-default context pointing at the local engine (ledger row 08). That is not OrbStack: the OrbStack case stays NOT-RUN. |
| Remote daemon | NOT-RUN | No remote daemon. |
| Build export / `--push` restrictions | NOT-RUN | No daemon. Product refusals for Podman BuildKit exporters are covered by the hermetic test in limitations, which is not a live export. |
| Lifecycle / cleanup (unrelated resources left alone) | fail (2026-12-14, Linux Docker, `v0.5.0`) | `run-shapes.sh` against both `v0.5.0` binaries: `down --remove` left no container, network or volume, and `cleanup_errors` was `[]`. A before/after `docker ps -a` / `image ls -a` / `volume ls` / `network ls` diff showed exactly one leftover per run, the Compose service image `deacon_compose_<hash>-app:latest`, which the script does not yet remove (fix in progress in a separate change). Removed by hand. Resources that existed before the run were untouched. `fail` because the run left a resource it created; it becomes `pass` when the script removes that image itself and a re-run leaves an empty diff. |

## Linux x86_64 Docker Engine run (2026-12-14)

| Field | Value |
|-------|-------|
| Date | 2026-12-14T20:31:32Z (gnu), 2026-12-14T20:32:05Z (musl) |
| Host | Ubuntu 24.04.5 LTS, `Linux 6.18.44-fc-v1607 x86_64` (cloud dev container, uid 0) |
| Docker | Engine 29.9.3 (API 1.56, containerd v2.4.2, runc 1.5.3), client 29.9.3, context `default`, storage `overlayfs`. buildx v0.39.0, builder `default` (docker driver, BuildKit v0.34.2). Docker Compose v5.7.1 |
| Base image | `alpine:3.18`, already in the local store (pulled from `mirror.gcr.io` and tagged, because Docker Hub answered `429 Too Many Requests` from this host) |
| gnu | archive `5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2`, binary `e6eb8eaf1e96b4fc612f9d886444a704f42d46a8db92c7de260c2cf3c4a58fd2`, `deacon 0.5.0` |
| musl | archive `bcd93552c8fa7ca01e108d72441953d1a97c5997c88eb01553111f143d519f65`, binary `19a41cd7c3d261e7a11d8a671f0793b588071d398cb2c78cb5eddba21b1e4407`, `deacon 0.5.0` |
| Script | `scripts/qualify/run-shapes.sh` at tree `30d0579c0c7473552030879de895e5488e826ea1` |

```bash
gh api repos/get2knowio/deacon/releases/tags/v0.5.0          # asset ids
gh api -H 'Accept: application/octet-stream' \
  repos/get2knowio/deacon/releases/assets/<id> > <asset>      # archive + SHA256SUMS
sha256sum <archive>   # compared to the SHA256SUMS line with the same basename
tar -xzf <archive>
scripts/qualify/run-shapes.sh --runtime docker --bin <dir>/deacon
```

| Binary | Exit | `result` | image | dockerfile+features | compose+features | `cleanup_errors` | Left behind |
|--------|------|----------|-------|---------------------|------------------|------------------|-------------|
| gnu | 0 | pass | pass | pass | pass | `[]` | `deacon_compose_d5296ba4_995dd075-app:latest` (removed by hand) |
| musl | 0 | pass | pass | pass | pass | `[]` | `deacon_compose_dcc410e5_995dd075-app:latest` (removed by hand) |

This qualifies `v0.5.0` on Linux x86_64 Docker Engine 29.9.3 only. It says
nothing about older engines, rootless Docker, a custom buildx builder or a
remote context.

## Podman lane reliability (non-qualifying)

The Linux Podman cells are `NOT-RUN`. These are the known reliability facts of
the cargo-built `Test (Podman)` lane (rootless Podman on `ubuntu-latest`,
cargo binary). They are recorded so a future packaged Podman run is read
against them. They are not passes and not product verdicts.

| Evidence | What happened | Read as |
|----------|---------------|---------|
| [#723](https://github.com/get2knowio/deacon/issues/723) (open) | `podman exec` intermittently fails with `conmon bytes "": readObjectStart: expect { or n, but found ^@`, surfacing as `postCreateCommand … exit code 255` in `smoke_compose_override_command`. Two hypotheses (contention, container not running) refuted in the issue. The lane's own step comment says the conmon pin does not fix it. | Open runtime flake on the lane. A packaged Podman cell must report it if it recurs, not re-run until green silently. |
| [CI run 49330109166](https://github.com/get2knowio/deacon/actions/runs/49330109166), `main` `c791a804`, 2026-12-14, attempt 1 | `Test (Podman)` failed once: `integration_build_output::build_success_emits_json_result_on_stdout` → `Docker build failed: Error: checking if cached image exists from a previous build: getting top layer info: layer not known`. 34 of 35 tests in that binary passed. | One-off Podman image-store error during `build`. Not reproduced. |
| [CI run 49359378139](https://github.com/get2knowio/deacon/actions/runs/49359378139), PR branch `claude/relaxed-brown-q80bdc` head `b1a376d5` (merged as `30d0579`, #827) | `Test (Podman)` was skipped on attempts 1 and 2 (an upstream job was cancelled) and passed on attempt 3 (2026-12-14T20:07Z). This is a PR run, not a `main` run; the next `main` push run [49383516646](https://github.com/get2knowio/deacon/actions/runs/49383516646) had not concluded when measured. | The next Podman lane execution after the `layer not known` failure passed. |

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

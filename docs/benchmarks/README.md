# Benchmarks: deacon and the reference CLI

This page is the methodology and the current measured results for readiness task 32
(spec [025](../../specs/025-benchmarks-launch-prep/spec.md)). The rule is: measure,
don't assume. Each scenario is reported on its own, with its spread and its failures.
There is no single "N times faster" figure, because the results do not support one:
deacon is faster at some operations and slower at others.

## How to reproduce

```bash
cargo build --release -p deacon
npm install -g @devcontainers/cli@0.93.0      # the pinned oracle (parity/oracle.json)
python3 scripts/bench/bench.py \
  --deacon target/release/deacon \
  --reference "$(command -v devcontainer)" \
  --out results.json --markdown results.md
```

The harness is standard-library Python (3.9+) and needs Docker. It exits non-zero if any
sample fails its correctness check. Recorded runs live in [`results/`](results/): the raw
JSON holds every sample, the seed of the order shuffle, and the host and tool versions.

## Method

- **Same conditions.** Both CLIs run on the same host, against the same Docker daemon,
  with the same configuration files, back to back. Each CLI gets its own copy of every
  fixture workspace, so neither finds the other's container.
- **Fixtures.** [`scripts/bench/fixtures/`](../../scripts/bench/fixtures/): an image
  configuration (`alpine:3.20`) and a Dockerfile configuration (`FROM alpine:3.20` plus one
  `RUN`). No Features, so no registry traffic is timed.
- **Order and repetition.** One untimed warmup round, then 10 samples for scenarios
  without a runtime and 5 for scenarios that start containers or build. The order of the
  two CLIs is shuffled for every round (the seed is recorded).
- **Correctness.** A sample counts only if it did its job: exit 0; `read-configuration`
  printed `configuration.image == "alpine:3.20"`; `up` left a container for the workspace;
  `exec … echo ok` printed `ok`. A failed sample is counted and excluded from the
  statistics, never retried silently.
- **Scenarios.**

  | Scenario | What is timed | Precondition (untimed) |
  |---|---|---|
  | `version`, `help` | process start to exit | none |
  | `read-config` | `read-configuration --workspace-folder` | none |
  | `up-cold` | `up` creating the container | container removed; image already pulled |
  | `up-warm` | `up` against the running container | container running |
  | `exec` | `exec … echo ok` | container running |
  | `build-cached` | `build --image-name` | every layer already in the build cache |

- **Memory.** Two figures per sample. *Own peak RSS* is the CLI process alone (`VmHWM`,
  sampled every millisecond until exit, so a spike in the last millisecond can be missed).
  *Tree peak RSS* is `ru_maxrss` from `wait4`: the largest process in the tree the CLI
  waited for. That includes the `docker` CLI processes both tools spawn, which is why
  deacon's tree figure is larger than its own.
- **Footprint.** deacon is one binary. The reference is its npm package plus the Node
  runtime it needs. Both figures are reported separately, because a host that already
  has Node pays only the package.

## Current results

Run [`results/2026-12-25-linux-x86_64.md`](results/2026-12-25-linux-x86_64.md):
deacon `0.6.0` at `3c6b108` (local release build) and `@devcontainers/cli 0.93.0` on
Node `v22.23.5`. Docker 29.9.3. Linux 6.18 x86_64, 4 vCPUs (Intel Xeon @ 2.10GHz),
16 GiB. All 100 timed samples passed their correctness check.

| Scenario | deacon median (IQR) | reference median (IQR) |
|---|---|---|
| `version` | 0.006 s (0.006–0.006) | 0.130 s (0.126–0.135) |
| `help` | 0.006 s (0.005–0.006) | 0.145 s (0.132–0.157) |
| `read-config` | 0.033 s (0.032–0.036) | 0.223 s (0.214–0.235) |
| `up-cold` | 2.263 s (2.159–2.306) | 0.923 s (0.874–0.980) |
| `up-warm` | 1.937 s (1.902–1.974) | 0.612 s (0.602–0.652) |
| `exec` | 0.832 s (0.821–0.846) | 0.697 s (0.686–0.728) |
| `build-cached` | 0.222 s (0.212–0.246) | 0.646 s (0.625–0.669) |

Own peak RSS: 8–14 MiB for deacon, 58–69 MiB for the reference. Footprint: 13.6 MiB for
the deacon binary; 2.1 MiB for the reference package plus 117.8 MiB for the `node` binary.

What these results support, scoped to this host and these fixtures:

- deacon starts and answers runtime-free commands (`--version`, `--help`,
  `read-configuration`) in a small fraction of the reference's time, and with a fraction
  of its memory.
- A fully cached `build` is faster with deacon.
- **`up` and `exec` are slower with deacon.** The cause is measured, not guessed: on a
  running container one `deacon up` makes 18 sequential `docker exec` calls (about 90 ms
  each). The login-shell detection (five `test -x`/`echo $SHELL` probes) runs three times
  and the environment probe twice. That repetition is a deacon inefficiency to fix, not
  a property of the approach.

**Since this run:** [#912](https://github.com/get2knowio/deacon/issues/912) fixes the
repetition (warm `up` makes 3 `docker exec` calls). On the same host, with the same
harness and its fix applied, 5 samples each: warm `up` 0.605 s (reference 0.570 s),
cold `up` 0.860 s (0.863 s), `exec` 0.420 s (0.617 s). Those figures are from the fix
branch, not from `main`; record a full run here once it lands.

What they do **not** support: any claim that deacon is faster overall, any claim about
Feature installation or image pulls (not measured), and any claim on another OS,
architecture, Docker version or Podman (not run).

## Limitations

- One host, one run. The interquartile ranges are tight, but the absolute numbers are
  specific to this VM.
- Cold image pulls, Feature downloads and uncached builds are not measured; they are
  dominated by the network and the registry rather than by either CLI.
- The memory sampler can miss a spike in a process's final millisecond.
- The deacon binary measured is a local `cargo build --release` (glibc); the shipped musl
  binaries were not measured.
- Not run: macOS, Windows, arm64, Podman.

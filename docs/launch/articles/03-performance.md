# Native CLI performance, measured

*Draft. Not published. Every figure below is **[re-measure]** against the release
being announced.*

"Rust, therefore fast" is not a measurement. We wrote a benchmark, ran it, and
publish the results, including the ones that were not flattering.

## The setup

`scripts/bench/bench.py` runs deacon and the pinned reference CLI on the same host,
against the same Docker daemon, with the same configuration files. Each CLI gets
its own copy of every workspace. Each round shuffles which CLI goes first. There is
an untimed warmup. A sample counts only if the operation did its job: the right
configuration was read, a container exists after `up`, `exec` printed what it
should. Failed samples are counted, never quietly retried. The raw JSON, with every
sample and the host details, is in `docs/benchmarks/results/`.

Host: one 4-vCPU Linux VM, Docker Engine 29.9.3, the reference CLI on Node 22.

## Where deacon is ahead

| Operation | deacon | reference |
|---|---|---|
| `--version` | 0.006 s | 0.130 s |
| `read-configuration` | 0.033 s | 0.223 s |
| cached `build` | 0.222 s | 0.646 s |
| peak memory of the CLI process | 8–14 MiB | 58–69 MiB |

Most of the first two rows is process start-up: a native binary against a
JavaScript runtime loading its bundle. For a script that calls the CLI many times,
or an agent that reads the configuration before every step, that adds up.

## Where deacon was behind, and why

The first run showed deacon *slower* at the operations people use most:

| Operation | deacon (first run) | reference |
|---|---|---|
| `up`, container already running | 1.94 s | 0.61 s |
| `up`, creating the container | 2.26 s | 0.92 s |
| `exec` | 0.83 s | 0.70 s |

Debug logs showed why. One `up` on a running container made **18 `docker exec`
calls** in a row, about 90 ms each. It detected the user's shell three times, up
to six round trips each time, and probed the environment twice. Two code paths
each did the work, unaware of the other.

The fix ([#912](https://github.com/get2knowio/deacon/issues/912)) probes once and
passes the result along, and detects the shell in one round trip. Warm `up` now
makes 3 calls:

| Operation | before | after | reference |
|---|---|---|---|
| `up`, running | 1.94 s | 0.61 s | 0.57 s |
| `up`, creating | 2.26 s | 0.86 s | 0.86 s |
| `exec` | 0.83 s | 0.42 s | 0.62 s |

So for `up`, deacon and the reference are now level: most of the time is Docker's.
That is the honest result, and why there is no "N times faster" headline.

## Install footprint

deacon is one 13.6 MiB binary. The reference package is 2.1 MiB, plus a Node.js
runtime (the `node` binary alone was 117.8 MiB on this host). If Node is already
on the machine, you pay only for the package.

## What we did not measure

Image pulls, Feature downloads and uncached builds: the network and the registry
dominate those, not either CLI. Also not yet run: macOS, Windows, ARM64 and Podman.
The script is in the repository; we would like to see your numbers.

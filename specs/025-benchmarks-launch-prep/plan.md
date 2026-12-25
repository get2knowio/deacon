# Plan: 025 Benchmarks, positioning and launch preparation

## US1 (this branch)

- **Harness**: `scripts/bench/bench.py`, standard-library Python, so it has no install step and runs wherever Docker does. Chosen over `hyperfine` because the comparison needs per-sample correctness checks, untimed preconditions (removing a container before `up-cold`), and RSS for both the CLI process and its process tree, which `hyperfine` does not provide.
- **Fixtures**: `scripts/bench/fixtures/{image,dockerfile}`, pinned to `alpine:3.20`, no Features (registry traffic is not CLI work).
- **Isolation**: each CLI gets its own copy of every fixture workspace; containers and the built image are removed at the end.
- **Output**: raw JSON (every sample, seed, environment) and a rendered markdown table; `--render <json> <md>` re-renders a recorded run without re-measuring.
- **Report**: `docs/benchmarks/README.md` holds the method, the current results, what they do and do not support, and the limitations. Recorded runs go in `docs/benchmarks/results/`.

## US2–US5 (later branches)

Each depends on US1's results and on the current ledger. The site is staged on a branch or preview, never on the Pages publication path, until the owner approves.

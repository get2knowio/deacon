# Contract: Runtime Flake Dossier (#723 / #785)

## Purpose

Evidence root-cause work without masking intermittent failures.

## Schema (per issue)

```markdown
# Flake dossier — #<n> — YYYY-MM-DD

## Commands
- Isolated: `<exact command>` × N
- Full suite / group: `<exact command>` × M

## Results
| Mode | Pass | Fail | Environment |
|------|------|------|-------------|
| isolated | | | |
| suite | | | |

## Hypotheses
| Hypothesis | Status (refuted|supported|open) | Evidence |
|------------|----------------------------------|----------|

## Disposition
- fixed-with-scenario | non-reproducing | open-blocked
- Scenario/case id (if fixed): …
- Product/test change summary: …
- Explicitly NOT done: global retry, assertion deletion for silence
```

# Flake dossier — #723 — 2026-12-13

## Commands

- Isolated: `cargo nextest run -E 'binary(=smoke_compose_override_command)' --no-fail-fast` — **NOT-RUN**
- Full suite / group: docker/smoke profile — **NOT-RUN**

## Results

| Mode | Pass | Fail | Environment |
|------|------|------|-------------|
| isolated | 0 | 0 | NOT-RUN: `podman` and `docker` are absent (`command -v` empty). Linux x86_64, rustc 1.100.1 |
| suite | 0 | 0 | NOT-RUN: same |

## Hypotheses

| Hypothesis | Status (refuted\|supported\|open) | Evidence |
|------------|----------------------------------|----------|
| Concurrent rootless compose projects starve conmon | refuted | Issue #723: recurred after `smoke-lite` was halved to 2, then the change was reverted |
| Exec target container was not running | refuted | Issue #723: exited-container error is a different string; compose `up -d` returns already running |
| Resource ceiling (pids/fds/OOM of conmon) | open | No failure log in this environment. Diagnostics already exist on the Podman job (`if: failure()`). Not reproduced here because Podman is not installed. |

## Disposition

- open-blocked
- Scenario/case id (if fixed): none — no product change
- Product/test change summary: none. Adding a retry or quarantining the test would hide the signal the issue forbids.
- Explicitly NOT done: global retry, assertion deletion, concurrency reduction

# Flake dossier — #785 — 2026-12-13

## Commands

- Isolated: `cargo nextest run -E 'test(test_down_all_sweeps_stale_by_local_folder)' --no-fail-fast` — **NOT-RUN** (no container runtime)
- Hermetic stand-in: `cargo nextest run -E 'test(removal_of_a_gone_container_succeeds_and_a_present_one_does_not)'` — **pass** (1 test)
- Full suite / group: docker/smoke — **NOT-RUN**

## Results

| Mode | Pass | Fail | Environment |
|------|------|------|-------------|
| isolated (docker smoke) | 0 | 0 | NOT-RUN: no docker/podman. Linux x86_64, rustc 1.100.1 |
| suite | 0 | 0 | NOT-RUN |
| hermetic removal contract | 1 | 0 | same host, fake runtime, 7 attempts, 1ms interval |

## Hypotheses

| Hypothesis | Status (refuted\|supported\|open) | Evidence |
|------------|----------------------------------|----------|
| `docker run --rm` starts a daemon auto-removal that outlasts 7×1s while the container is still present | supported | Issue #785 job log: `already in progress` after 7 attempts. The reference's `removeContainer` also throws on the 7th attempt (`dockerUtils.ts` at v0.92.0). Lengthening the wait would diverge from that cap. |
| After the 7th `already in progress`, the container is sometimes already gone and the error is stale | supported | `container_confirmed_absent` returns success only when inspect reports `no such container` / `no such object`. A still-present container still errors. |
| The sweep test needs `--rm` | refuted | The test's subject is the `devcontainer.local_folder` sweep. `--rm` is not that subject. |

## Disposition

- fixed-with-scenario
- Scenario/case id (if fixed): `removal_of_a_gone_container_succeeds_and_a_present_one_does_not` (hermetic; lands with the product change). The smoke fixture drops `--rm`.
- Product/test change summary: `CliRuntime::run_removal` inspects after the 7th in-progress failure and succeeds only when the container is confirmed absent. `test_down_all_sweeps_stale_by_local_folder` no longer passes `--rm`. Attempt count stays 7.
- Explicitly NOT done: global retry, raising the attempt count, deleting the absence assertion in `down_wins_a_race_with_a_concurrent_removal`

## Invariants

1. Both isolated and suite (or docker-group) modes MUST be attempted when the runtime exists; otherwise NOT-RUN with reason.
2. Disposition `fixed-with-scenario` requires the scenario/case commit **before** or **with** the fix (same PR ok if order in history is clear).
3. Disposition `non-reproducing` requires nonzero attempt counts and environment details — not a vibes pass.
4. Test changes MUST NOT introduce suite-wide retries or remove assertions whose only purpose is hiding the flake.

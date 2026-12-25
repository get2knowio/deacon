---
description: "Task list for 025-benchmarks-launch-prep"
---

# Tasks: Benchmarks, positioning and launch preparation

## US1: Measured performance comparison (readiness task 32)

- [X] T001 Harness `scripts/bench/bench.py`: scenarios, randomized order with a recorded seed, untimed warmup and preconditions, correctness check per sample, own and tree peak RSS, footprint, environment capture, raw JSON plus markdown
- [X] T002 Fixtures `scripts/bench/fixtures/{image,dockerfile}` pinned to `alpine:3.20`
- [X] T003 Record a run against the candidate (`3c6b108`, release build) and oracle `0.93.0`: `docs/benchmarks/results/2026-12-25-linux-x86_64.{json,md}`, 100/100 samples correct
- [X] T004 Methodology, results, supported and unsupported claims, limitations: `docs/benchmarks/README.md`
- [X] T005 Update readiness LEDGER row 32 with refs, command, environment and NOT-RUN platforms
- [X] T006 Investigate the slower `up`/`exec`: one warm `up` made 18 sequential `docker exec` calls (shell detection ×3, environment probe ×2). Filed [#912](https://github.com/get2knowio/deacon/issues/912); fix in its own PR (warm `up` 3 calls; 1.94 → 0.61 s). Re-record a full run once it is on `main`
- [ ] T007 Re-run on the shipped musl binary, on arm64, on macOS and with Podman; record each run, or record NOT-RUN

- [ ] T008 **Before publication**: re-run the benchmark, the qualification shapes, the compatibility table and the demo against the release being announced; refresh every figure marked [re-measure]

## US2: Positioning (task 34)

- [X] T010 Draft positioning copy; map each claim to a benchmark result, a SPEC_STATUS row or the platform matrix: `docs/launch/POSITIONING.md`
- [X] T011 Compatibility report derived from the ledger by script: `docs/launch/COMPATIBILITY.md`, `scripts/launch/compat-table.py`

## US3: Product site (task 35)

- [X] T020 Expanded site staged at `docs/launch/site/index.html` (install paths, docs, migration, benchmark and compatibility summaries, security, community, license); not on the Pages publication path
- [X] T021 Responsive, accessibility and link checks: `scripts/launch/site-check.js` (axe-core WCAG 2.1 AA + best practice, phone/desktop, light/dark): 0 violations, no horizontal overflow; all repository links resolve (two point at files this branch adds)

## US4: Demo and articles (task 36)

- [X] T030 Sanitized, reproducible demo: `docs/launch/demo/` (script, project, transcript recorded with the published `v0.6.0-rc.4`, CI example). [ ] Terminal recording (asciinema) on an ordinary network, with the announced release
- [X] T031 Seven article drafts: `docs/launch/articles/`

## US5: Community (task 37)

- [X] T040 Issue templates (staged), support and moderation policy (proposed), contributor onboarding: `docs/launch/COMMUNITY.md`
- [ ] T041 **Owner**: enable Discussions, approve policies, name the conduct contact, enable the templates

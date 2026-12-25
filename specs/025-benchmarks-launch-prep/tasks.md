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
- [ ] T006 Investigate the slower `up`/`exec`: one warm `up` makes 18 sequential `docker exec` calls (shell detection ×3, environment probe ×2). File and fix separately; re-measure after
- [ ] T007 Re-run on the shipped musl binary, on arm64, on macOS and with Podman; record each run, or record NOT-RUN

## US2: Positioning (task 34)

- [ ] T010 Draft positioning copy; map each claim to a benchmark result, a SPEC_STATUS row or the platform matrix

## US3: Product site (task 35)

- [ ] T020 Expand `scripts/pages/index.html` (install paths, docs, migration, benchmark and compatibility reports, links); staged, not published
- [ ] T021 Responsive, accessibility and link checks

## US4: Demo and articles (task 36)

- [ ] T030 Sanitized, reproducible demo script and recording
- [ ] T031 Seven article drafts

## US5: Community (task 37)

- [ ] T040 Discussions or approved channel (needs owner), issue reproduction template, support and moderation notes, contributor onboarding

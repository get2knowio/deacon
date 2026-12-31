# Feature Specification: Benchmarks, positioning and launch preparation

**Feature branch**: `claude/benchmarks-025`
**Source**: Notion spec prompt "Deacon — Before We Announce 08 — Benchmarks, positioning and launch preparation" (Ready)
**Readiness tasks**: 32, 34, 35, 36, 37 ([LEDGER](../../docs/readiness/LEDGER.md))
**Constraint**: prepare only. Nothing is published, posted, tagged or released, and nobody is contacted, until the owner approves (prompt 09).

## User stories

### US1: Measured performance comparison (task 32), P1

A maintainer or evaluator can re-run one script and get deacon and the pinned reference CLI measured under identical conditions, with raw samples, spread, failures, environment and correctness checks, so every performance statement is backed by a recorded run.

**Acceptance**

1. One command measures `--version`, `--help`, `read-configuration`, cold and warm `up`, `exec` into a running container, and a fully cached `build`, for both CLIs.
2. Each sample records wall time, exit status, own peak RSS and process-tree peak RSS; installed footprint is recorded separately for the deacon binary, the reference package and the Node runtime.
3. CLI order is randomized per round with a recorded seed; warmups are untimed; failed samples are counted, never retried silently.
4. A sample counts only if the operation did its job (correct configuration read, container present, `exec` output).
5. Results are reported per scenario. No single speed multiplier. Where deacon is slower, the report says so and why, if measured.

### US2: Positioning (task 34), P1

Positioning "Dev Containers, beyond the IDE": native Rust, IDE-independent, predictable automation, evidence-based compatibility, security-conscious defaults. Consumer only, and no sandbox claims. Every claim maps to a measured result, the parity ledger or the release matrix.

### US3: Lightweight product site (task 35), P1

Expand `scripts/pages/index.html` with qualified install paths, docs, migration, benchmark and compatibility reports, GitHub, license and support links; responsive, accessible, link-checked; no framework. Staged without triggering Pages publication.

### US4: Demo and seven article drafts (task 36), P1

A sanitized, reproducible demo of install, `up`, `exec`, `down`, port forwarding and a CI/agent workflow. Drafts: introducing deacon, differential correctness, performance, coding agents, Docker/Podman, corporate CA/proxy, migration.

### US5: Community entry point (task 37), P1

Discussions or an approved channel, an issue reproduction template, support and moderation notes, the private disclosure path, and contributor onboarding stressing "every wild bug becomes a scenario".

## Requirements

- **FR-001** Compare the exact candidate binary with the pinned reference version (`parity/oracle.json`), on the same host, runtime, configuration and network.
- **FR-002** Record hardware, OS, Docker, Node, Python and both tool versions with every run.
- **FR-003** Separate measurements that a cache or the network dominates; do not time registry traffic as CLI work.
- **FR-004** The compatibility report is derived from `parity/SPEC_STATUS.md` and the platform matrix, distinguishing matching, reference deviations, documented choices, extensions and open gaps.
- **FR-005** No public claim changes before owner approval.

## Out of scope for this branch

This branch delivers US1 and drafts of US2–US5 under `docs/launch/`. Publication (copying the staged site to `scripts/pages/`, posting articles, enabling templates or Discussions) is out of scope until the owner approves.

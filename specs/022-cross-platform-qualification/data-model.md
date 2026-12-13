# Data Model: Cross-Platform Qualification

## QualificationCell

| Field | Type | Notes |
|-------|------|-------|
| id | string | Stable key e.g. `linux-x64-docker-dockerfile-features` |
| axis | enum | `distribution` \| `runtime` |
| date | date | Measurement date (ISO) |
| commit_or_tag | string | git SHA or release tag |
| binary_digest | string \| null | SHA-256 of executed binary; null if cargo/NOT-RUN |
| binary_source | enum | `release-asset` \| `draft-asset` \| `cargo` \| `none` |
| host_os | string | e.g. Ubuntu 24.04, macOS 15, Windows 11 |
| host_arch | string | x86_64 \| aarch64 \| … |
| runtime_product | string | Docker Engine, Docker Desktop, OrbStack, Podman, … |
| runtime_version | string | measured version string |
| context_socket | string | default context, orbstack, DOCKER_HOST, podman.sock, … |
| config_shape | string | image \| dockerfile+features \| compose+features \| extended:* |
| support_tier | enum | primary \| limited \| preview \| unverified \| unsupported |
| result | enum | pass \| fail \| skip \| NOT-RUN |
| command | string | exact command(s) |
| evidence | string | log pointer / CI run URL / notes |
| limitations | string | free text |

## DistributionTarget

Eight release triples from `release.yml` (linux gnu/musl × x64/arm64, macOS × x64/arm64, windows × x64/arm64). Axis=`distribution`. Runtime qualification is separate.

## SupportTierPublication

Published mapping of claims → cells. Must not list `supported` without ≥1 qualifying `pass` cell (prefer `release-asset`).

## RemoDownstreamRecord

| Field | Notes |
|-------|-------|
| remo_ref | commit/tag/branch inspected |
| deacon_pin | e.g. 0.5.0 musl |
| surfaces | provision, attach, resume, rebuild, agent exec, nested runtime, cleanup, trust |
| result | pass/fail/NOT-RUN/blocker |
| separate_pr | link or none |

## LedgerLink

LEDGER rows 10, 25, 26, 33, G05 reference matrix sections and Remo record; status vocabulary unchanged from batch 01.

# Contract: Qualification Matrix

## Location

`docs/readiness/PLATFORM_MATRIX.md`

## Required sections

1. **Measurement rules** — vocabulary (`pass`/`fail`/`skip`/`NOT-RUN`); packaged vs cargo; cross-compile ≠ pass.
2. **Distribution targets** — eight release assets; digest of latest measured release where known; no runtime claim implied.
3. **Runtime × config grid** — primary cells first; secondary labeled.
4. **Extended surfaces** — registry, builder, remote, context/OrbStack, export/push, lifecycle.
5. **Known limitations** — Podman GPU, Podman BuildKit refusals, Compose socket, TCP-only Unix forward, Windows Podman preview, #773/#774.

## Cell completeness rule

A primary cell without measurement MUST show `NOT-RUN` + cause before merge of this batch. Empty primary cells are a spec failure.

## Citation rule

Prefer CI run URLs and local command lines that include binary path + `sha256sum`/`Get-FileHash` output.

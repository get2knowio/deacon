# Configuration examples

> **Unadvertised fixtures** in this directory have no `exec.sh`. They are not canaries. Rationales are in [docs/readiness/EXAMPLE_INVENTORY.md](../../docs/readiness/EXAMPLE_INVENTORY.md).

## Canaries (have `exec.sh`)

- `extends-chain-cycle/` — cycle detection in `extends`
- `secrets-declarative/` — top-level `secrets`
- `substitute/` — variable substitution preview (`deacon config substitute`)
- `workspace-trust/` — workspace trust gate

Prefer `examples/read-configuration/` when the scenario is config discovery or merged output.

## Fixtures without `exec.sh`

These stay on disk because they overlap `read-configuration/` and the parity cases. Do not treat them as runnable examples.

| Directory | What the files illustrate |
|---|---|
| `basic/` | A large config (`devcontainer.jsonc`): features, lifecycle commands, ports, mounts |
| `with-variables/` | Built-in and environment variable substitution |
| `extends-chain/` | Multi-file `extends` (base → mid → leaf) |
| `nested-variables/` | Nested substitution |

There is no `deacon config validate` subcommand. `deacon config` only has `substitute`.

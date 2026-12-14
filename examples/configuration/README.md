# Configuration examples

## Canaries (have `exec.sh`)

- `extends-chain-cycle/` — cycle detection in `extends`
- `secrets-declarative/` — top-level `secrets`
- `substitute/` — variable substitution preview (`deacon config substitute`)
- `workspace-trust/` — workspace trust gate

Prefer `examples/read-configuration/` when the scenario is config discovery or merged output.

There is no `deacon config validate` subcommand. `deacon config` only has `substitute`.

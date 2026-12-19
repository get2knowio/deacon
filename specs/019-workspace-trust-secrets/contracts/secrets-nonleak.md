# Contract: Synthetic secrets non-leakage

## Ingress under test

1. `--secrets-file` / `DEACON_SECRETS_FILE` values merged into remoteEnv for lifecycle.
2. Registry credentials from `DEACON_REGISTRY_PASS` / `DEACON_REGISTRY_TOKEN` (when exercised).
3. `--build-secret` / `--secret` when a hermetic build path is available.

## Host surfaces that MUST NOT contain the synthetic token (redaction enabled)

- stderr tracing logs (default and verbose / debug where CI can capture)
- stdout JSON results from `up` / relevant commands
- deacon-written lockfiles and image/container labels
- generated feature Dockerfiles / build context left on the host after the command

## Allowed

- Secret visible **inside** the container to lifecycle/feature scripts (intentional delivery).
- Appearance under `--no-redact` (debug escape hatch).

## Test method

Use a unique high-entropy token (length ≥ 8). Fail the test if the token substring appears in captured host artifacts.

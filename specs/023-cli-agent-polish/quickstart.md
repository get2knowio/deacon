# Quickstart: verifying 023 locally

## Settings

```bash
UD=$(mktemp -d)
cargo run --quiet -- settings set hostCa auto --user-data-folder "$UD"
cargo run --quiet -- settings get hostCa --user-data-folder "$UD" --output json
cargo run --quiet -- settings list --user-data-folder "$UD"
cargo run --quiet -- settings reset hostCa --user-data-folder "$UD"
```

## Headless JSON failure

```bash
# invalid config (expect JSON on stdout, exit != 0)
CI=1 DEACON_NO_PROMPT=1 cargo run --quiet -- read-configuration --workspace-folder /tmp/does-not-exist-xyz 2>/tmp/err | jq .
```

## Clean dry-run

```bash
cargo run --quiet -- clean --dry-run --all-machine --output json
```

## Doctor probes

```bash
cargo run --quiet -- doctor --json | jq '.probes // .'
```

## Forwarder (needs Docker)

```bash
# Prefer existing nextest binary
cargo nextest run -E 'binary(=integration_auto_forward)'
```

## Quality gate

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
make test-nextest-fast
```

# Quickstart: Verify trust & secrets boundaries

## Trust gate

```bash
# Untrusted workspace with initializeCommand → must fail
DEACON_NO_PROMPT=1 cargo run -- up --workspace-folder "$WS"

# One-shot
cargo run -- up --workspace-folder "$WS" --trust-workspace

# Persist then reuse
cargo run -- --user-data-folder "$UD" up --workspace-folder "$WS" --trust-workspace-persist
cargo run -- --user-data-folder "$UD" trust list
cargo run -- --user-data-folder "$UD" trust revoke "$WS"
```

## Secrets canary

```bash
# After adding synthetic token to secrets file, confirm it is absent from logs/JSON
cargo nextest run -E 'binary(=integration_up_secrets_redaction)'
```

## Host CA

```bash
cargo nextest run -E 'binary(=integration_host_ca_runtime) or binary(=integration_host_ca_build)'
```

## Quality gate

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
make test-nextest-fast
```

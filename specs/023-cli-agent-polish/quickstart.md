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

`read-configuration` prints **nothing** on stdout when it fails; the diagnostic is on stderr
and the exit status is non-zero. This matches the reference CLI and the live differential
(`contracts/automation-output.md`; guarded by
`integration_automation::read_configuration_invalid_config_keeps_empty_stdout`).
`run-user-commands`, `build --output-format json`, `up` and `down --output json` print exactly
one `{"outcome":"error",...}` document on stdout instead.


```bash
WS=$(mktemp -d); mkdir -p "$WS/.devcontainer"
printf '{ not json' > "$WS/.devcontainer/devcontainer.json"

# read-configuration: exit != 0, empty stdout, diagnostic on stderr
CI=1 DEACON_NO_PROMPT=1 cargo run --quiet -- --workspace-folder "$WS" read-configuration \
  >/tmp/out 2>/tmp/err; echo "exit=$?"; test ! -s /tmp/out && echo "stdout empty"

# run-user-commands: exit != 0, one error document on stdout
CI=1 DEACON_NO_PROMPT=1 cargo run --quiet -- --workspace-folder "$WS" \
  --docker-path /nonexistent/docker run-user-commands 2>/dev/null | jq .outcome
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

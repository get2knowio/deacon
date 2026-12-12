# Contract: Dependency advisory / yank gate

## Gate command

```bash
cargo deny check
```

Configuration: repository-root `deny.toml`.

## Invariants (this feature)

1. `[advisories] yanked = "deny"` remains in force.
2. No new `ignore` entries are added for RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659, or the yanked versions of `serde`, `serde_core`, `serde_derive`, `pin-project-lite` remediated here.
3. CI job `security` in `.github/workflows/ci.yml` continues to run `cargo deny check`.
4. Release workflow `.github/workflows/release.yml` job `verify` MUST also run `cargo deny check` after this feature (install cargo-deny before the check).
5. MSRV remains `1.95`; edition remains `2024`. Locked MSRV check:

```bash
# As in ci.yml msrv job (toolchain 1.95)
cargo check --workspace --all-targets --all-features --locked
```

## Exit criteria

- `cargo deny check` exit 0 on the remediation commit.
- Lockfile versions for the named packages are ≥ the targets in `research.md` Decision 2.

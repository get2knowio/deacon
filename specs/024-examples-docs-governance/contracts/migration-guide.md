# Contract: Migration guide (`docs/MIGRATION.md`)

## Audience

Developers using `@devcontainers/cli` who want to try Deacon without rewriting configs.

## Required sections

1. **Side-by-side install** — Deacon via install script / from source; keep reference CLI until confident.
2. **Config reuse** — Same `devcontainer.json` / `.devcontainer/`; discovery locations (note: plain `devcontainer.json` at workspace root is **not** a discovery path).
3. **Command map** — Table of reference subcommands → Deacon equivalents; Deacon-only (`doctor`, `down`, `settings`, `clean`, `trust`, …).
4. **Flags & identity** — Workspace folder, id-labels, `devcontainer.local_folder` / `config_file` labeling notes.
5. **Lockfiles** — Feature lockfile behavior; `--frozen-lockfile` / related flags as shipped.
6. **Trust & CI** — Workspace trust gate for host hooks; `DEACON_NO_PROMPT`; `--trust-workspace` / persist.
7. **Automation** — JSON stdout contract pointer (`specs/023-cli-agent-polish/contracts/automation-output.md`).
8. **Intentional differences** — Link `docs/DIFFERENTIATORS.md` and intentional SPEC_STATUS rows; fail-fast validation vs reference lenient echo.
9. **Fallback** — How to switch back to `@devcontainers/cli` unchanged.
10. **Support honesty** — Link `SUPPORT_TIERS.md` / `PLATFORM_MATRIX.md`; no Primary claims without evidence.

## Non-goals

- Remo/Maverick announcement.
- Benchmarks or speed claims.
- Expanding Pages into a marketing site.

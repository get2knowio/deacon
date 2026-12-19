# Contract: `deacon trust` CLI

## Commands

### `deacon trust list`

- **Exit 0** always when store readable or missing (missing ≡ empty list).
- **Stdout (text)**: one workspace per line: `<canonical-path>\t<lastTrustedAt>` (or stable columnar text). Empty store → no lines (or a single stderr note is OK; stdout must stay parse-friendly — prefer zero lines).
- **Stdout (JSON)** if global `--output json` / `--json` is wired consistently with other subcommands: `{"workspaces":[{"path":"...","lastTrustedAt":"..."}]}`.
- Does **not** execute host hooks.
- Honors `--user-data-folder`.

### `deacon trust revoke <path>`

- Canonicalizes `<path>` with `canonicalize_workspace`.
- Removes matching store entry.
- **Exit 0** if removed; **exit non-zero** if not found or store corrupt (clear message on stderr).
- Does not run host hooks.
- After successful revoke, `up` with `initializeCommand` and no trust flags must deny for that workspace.

### `deacon trust check [path]` (optional)

- Exit 0 if current/default policy would allow host hooks for the path; non-zero if denied.
- Useful for scripts; no mutation.

## Invariants

- Trust flags remain global on `up`; `trust` subcommands never imply auto-trust of cwd beyond check.
- Corrupt store → clear error; never treat as allow-all.

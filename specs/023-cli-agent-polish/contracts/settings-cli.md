# Contract: `deacon settings` (#198 / task 17)

## Commands

```text
deacon settings list [--output text|json] [--user-data-folder DIR]
deacon settings get <key> [--output text|json] [--user-data-folder DIR]
deacon settings set <key> <value> [--user-data-folder DIR]
deacon settings reset <key> [--user-data-folder DIR]
deacon settings reset --all --yes [--user-data-folder DIR]
```

## Keys (v1 write surface)

| Key | Value |
|-----|-------|
| `hostCa` | `auto` or absolute PEM path |
| `browser` | program path/name or `none` |
| `mergeConfig` | absolute path, or JSON array of paths (CLI accepts single path; multi via JSON string if needed) |
| `defaultProfile` | profile name string |

Unknown keys → exit 1, stderr lists valid keys.  
`get` missing key → exit 1 (or JSON null + non-zero — prefer fail-fast exit 1 with clear message).

## Persistence

- Path: `{user_data_folder}/settings.json` (same as load today).
- Write: advisory lock + unique temp + `rename`.
- Never create/modify files under the workspace for this command.
- Preserve unknown `extra` keys on read-modify-write.
- Do not print secret material (none expected; still apply redaction helpers if values look like tokens).

## Precedence (unchanged)

CLI flags / process env / selected profile scalars / root settings / defaults — as implemented in 016/017. Settings CLI only mutates the file; it does not bypass runtime precedence.

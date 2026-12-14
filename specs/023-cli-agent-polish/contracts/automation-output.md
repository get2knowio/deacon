# Contract: Automation output (tasks 15–16 / G10)

## Stream rules

| Mode | stdout | stderr |
|------|--------|--------|
| JSON result mode | Exactly one JSON document (newline-terminated preferred) | tracing, progress, diagnostics |
| Text result mode | Human result only | tracing, progress, diagnostics |
| `exec` | Child process stdout | Child stderr + deacon diagnostics |

## Per-command matrix (target state after 023)

| Command | JSON mode | Failure JSON | Exit notes |
|---------|-----------|--------------|------------|
| `up` | always | yes (`outcome` / error fields) | 1 on failure; trust deny fail-closed |
| `build` | `--output-format json` | yes when JSON selected | 1 on failure |
| `read-configuration` | success always JSON | **no** synthetic failure document (empty stdout; stderr diagnostics) — matches reference / live differential | 1 on failure |
| `run-user-commands` | always | yes | 1 on failure |
| `outdated` | `--output json` | yes when JSON | 2 with `--fail-on-outdated` when outdated |
| `trust check\|list\|revoke` | `--output json` | yes when JSON | non-zero on deny / missing revoke target |
| `doctor` | `--json` | yes when `--json` | non-zero on hard failure |
| `down` | `--output json` (new) | yes when JSON | 1 on failure |
| `settings *` | `--output json` on get/list | errors may be JSON when flag set | 1 on validation error |
| `clean` | `--output json` optional | same | 1 on refusal |
| `exec` | none | n/a | propagate child status / signal |

## Headless / CI

- `DEACON_NO_PROMPT=1` → trust deny without prompt. `up` still writes one JSON error document on stdout (`outcome: error`); the denial text is also on stderr.
- `CI=1` (or `GITHUB_ACTIONS` / `CONTINUOUS_INTEGRATION`) or non-TTY stderr → the OS-default browser opener is not launched.
- An explicit machine-owner browser program (`DEACON_BROWSER` or settings `browser` other than `none`) is an opt-in and is still launched. `browser: none` disables auto-open unconditionally.
- `exec` does not grow a JSON envelope. The child status is the process exit code; a signalled docker CLI with no code becomes `128+signal` (`resolve_exit_code`).
- Closed stdin must not hang prompts.

## Test obligations

Scripted coverage for: invalid config, absent daemon, trust denied, at least one build/feature/pull failure in JSON mode, browser suppression.

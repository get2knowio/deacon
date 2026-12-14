# Data Model: 023-cli-agent-polish

## AutomationContractRow

| Field | Type | Notes |
|-------|------|-------|
| command | string | e.g. `up`, `build`, `exec` |
| json_mode | enum | `always`, `flag`, `none` |
| json_flag | string? | `--output json`, `--json`, `--output-format json` |
| stdout_on_success | string | `json-document` \| `process-stdio` \| `text` |
| stdout_on_failure | string | same; must be `json-document` when json_mode ≠ none |
| stderr | string | logs/diagnostics/progress |
| exit_codes | map | documented meanings (0, 1, 2, …) |
| trust_behavior | string | fail-closed notes |
| browser_tty_policy | string | n/a or suppression rules |
| tests | links | integration/unit anchors |

## SettingsDocument

Persisted at `{user_data_folder}/settings.json` (existing shape).

| Field | Type | Mutability via CLI |
|-------|------|--------------------|
| hostCa | string? | get/set/reset |
| browser | string? | get/set/reset (`none` disables) |
| mergeConfig | string \| string[]? | get/set/reset (paths absolute or home-relative as today) |
| defaultProfile | string? | get/set/reset |
| profiles | map | list visible; nested set deferred (Decision 3) |
| extra | map | preserved; get of unknown top-level fails for write keys but list may show passthrough |

**Invariants**: atomic save; flock; never path under workspace for the settings file itself; invalid enum/path values rejected.

## CleanupTarget

| Field | Type | Notes |
|-------|------|-------|
| kind | enum | `cache`, `forwarder_registry`, `forwarder_marker`, `lifecycle_marker` |
| path | path | absolute |
| owned | bool | deacon ownership predicate |
| workspace | path? | for lifecycle markers |
| container_id | string? | forwarder association |

## DoctorProbeResult

| Field | Type | Notes |
|-------|------|-------|
| name | string | `runtime`, `context`, `socket`, `buildkit`, `compose`, … |
| status | enum | `pass`, `fail`, `skip` |
| detail | string | version or skip cause |
| remediation | string? | human hint |

## ForwarderIssueDisposition

| Field | Type | Notes |
|-------|------|-------|
| issue | number | 186, 189–194 |
| disposition | enum | `close`, `narrow`, `defer` |
| evidence | string | test/command/PR link |

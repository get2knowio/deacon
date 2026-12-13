# Contract: Doctor probes (task 22)

## Additional JSON fields (additive)

Under the existing `doctor --json` document, add (names may nest under a `probes` object):

| Probe | pass | fail | skip |
|-------|------|------|------|
| `runtime` | version + ping ok | ping fail | binary missing |
| `context` | current context name | | unavailable / not applicable |
| `socket` | host/socket summary | unreachable | unset / unknown |
| `buildkit` | buildx or builder info | probe error | not installed |
| `compose` | `compose version` | probe error | plugin/socket missing |

Existing host/env/proxy/trust/CA-related fields remain. Cache placeholders may gain real stats when cheap; otherwise leave skip.

## Support bundle

- Include probe section.
- Apply existing redaction to env and file snippets.
- Synthetic secret in env must not appear in zip (test).

## CLI

Unchanged surface: `deacon doctor [--json] [--bundle PATH]` plus global `--runtime` / env already threaded into `DoctorContext`.

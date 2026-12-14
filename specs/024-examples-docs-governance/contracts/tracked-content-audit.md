# Contract: Tracked content audit

## Artifact

`docs/readiness/TRACKED_CONTENT_AUDIT.md` — findings table (no secret values).

## Scope

- Tracked files under `.devcontainer-state/`
- Tracked files under `.maverick/` (checkpoints, runs, plans, runway)
- Tracked coverage / test artifacts / history blobs if present
- Other suspicious tracked paths discovered during audit (`.env`, credential files)

## Classification

| Class | Meaning | Action |
|-------|---------|--------|
| confirmed-secret | Live credential/token/private key | Private owner notify; rotate via authorized process; **no** public paste; **no** history rewrite without approval |
| suspicious | Looks sensitive; unconfirmed | Owner review note; do not claim confirmed |
| unnecessary | Non-secret clutter that should not be tracked | `git rm --cached` / delete on feature branch if safe |
| clean | OK to keep | none |

## Rules

- Distinguish suspicion from confirmation.
- Prefer untracking lifecycle markers already covered by `.gitignore`.
- History rewrite (`filter-repo`, force-push) is **out of scope** without explicit owner approval.

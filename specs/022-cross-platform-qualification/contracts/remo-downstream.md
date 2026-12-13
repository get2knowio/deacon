# Contract: Remo Downstream Record

## Location

`docs/readiness/REMO_DOWNSTREAM.md`

## Required content

1. Remo repository ref inspected (`get2knowio/remo`).
2. Deacon pin from `ansible/roles/deacon/defaults/main.yml` (currently `0.5.0` musl).
3. Flags the deacon role comment names, and the flags the templates at the inspected commit actually pass. Those can differ. At `55f8233` the comment still lists `--trust-workspace-persist`; the templates do not pass it (`devcontainer_up_extra_args` defaults to empty).
4. Surfaces checklist: provisioning, attach/resume, rebuild, agent exec, nested runtime, cleanup, workspace trust — each `pass`/`fail`/`NOT-RUN`/`blocker` with cause.
5. Explicit statement: **no Remo announcement coupling**; Deacon 1.0 does not wait on Remo launch; no duplicate Remo spec in Deacon.
6. Separate PR policy: Deacon product changes for Remo only with owner authorization.

## Non-goals

- Installing Remo's full provider matrix in Deacon CI.
- Docker Sandbox lifecycle ownership (#793).
- Bumping Remo's pin in the Remo repo from this batch unless owner authorizes a separate Remo PR.

# Community, support and contribution (draft, task 37)

Prepared, not enabled. Items marked **owner** are repository settings or
decisions only the owner can make.

## Entry points

| Need | Where | State |
|---|---|---|
| Bug reports | GitHub Issues, with the template in [community/ISSUE_TEMPLATE/](community/ISSUE_TEMPLATE/) | Templates staged here; move to `.github/ISSUE_TEMPLATE/` to enable |
| Feature requests | GitHub Issues, feature template | Staged |
| Questions, show-and-tell | GitHub Discussions | **Owner**: Discussions is currently **off** for the repository |
| Security reports | GitHub private vulnerability reporting, per `SECURITY.md` | **On** (verified 2026-12-25); `SECURITY.md` commits to acknowledging within 7 days |

Enabling the staged templates:

```bash
mkdir -p .github/ISSUE_TEMPLATE
cp docs/launch/community/ISSUE_TEMPLATE/*.yml .github/ISSUE_TEMPLATE/
```

They take effect as soon as that lands on `main`.

## Proposed Discussions categories (owner)

- **Q&A** (answer marking on): "how do I…", configuration help.
- **Configurations that work**: people sharing real configurations deacon runs,
  which doubles as a source of new parity scenarios.
- **Ideas**: before a feature request becomes an issue.
- **Announcements** (maintainers only): releases.

## Support policy (proposed)

- Best effort, no SLA. Security reports follow `SECURITY.md`.
- A bug report needs the configuration, the exact command, `deacon --version`
  and `deacon doctor`. Without a reproduction, the issue gets the
  `needs-reproduction` label and closes after 30 days without one.
- Platforms outside the qualified tiers get a best-effort answer and no fix
  commitment until the tier is qualified.
- Out of scope, closed with a pointer: Feature/template authoring, editor
  integrations, container runtime bugs (report them upstream).

## Moderation (proposed)

- Adopt the Contributor Covenant 2.1 as `CODE_OF_CONDUCT.md`, with reports going to
  the maintainer **(owner: name the contact address)**.
- Maintainers can hide, lock or delete content that breaks it; repeat or severe
  cases lead to a block.
- Do not paste secrets or internal hostnames. A maintainer who sees one redacts it
  and tells the reporter to rotate it.

## Contributor onboarding: every wild bug becomes a scenario

The first contribution we ask for is a reproduction, not a fix:

1. Reproduce the bug with the smallest configuration.
2. Add a fixture under `parity/fixtures/<id>/` and a record in
   `parity/cases/<area>.json`. It is a data edit, no Rust. `docs/PARITY.md`
   explains the record.
3. Run it: `cargo nextest run -E 'binary(=parity_hermetic)'` for a case that needs
   nothing, or the lane its prerequisites pick. It should fail, showing the bug.
4. Open the pull request with the failing scenario. The fix can come in the same
   PR or from a maintainer.
5. When the fix lands, the row in `parity/SPEC_STATUS.md` changes in the same
   commit.

Proposed additions to `CONTRIBUTING.md` (not yet made): a "Your first
contribution" section with the five steps above, and `good first issue` labels on
reported bugs that lack a scenario.

## What needs the owner

- Turn on Discussions and create the categories.
- Approve the support and moderation policy and name the conduct contact.
- Approve enabling the issue templates.
- Add the `needs-reproduction` and `good first issue` labels to `.github/labels.yml`
  (neither exists yet; `bug` and `enhancement`, which the templates use, do).

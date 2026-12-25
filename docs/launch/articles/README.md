# Article drafts (task 36)

Seven drafts, not posted anywhere. Every factual sentence must trace to a row in
[../POSITIONING.md](../POSITIONING.md); figures marked **[re-measure]** come from a
build earlier than the release being announced and must be refreshed first.

| # | Draft | Main evidence |
|---|---|---|
| 1 | [Introducing deacon](01-introducing-deacon.md) | Demo transcript, README |
| 2 | [How we know it is correct](02-differential-correctness.md) | `parity/`, `docs/PARITY.md`, ledger |
| 3 | [Native CLI performance, measured](03-performance.md) | `docs/benchmarks/`, #912 |
| 4 | [Dev Containers for CI and coding agents](04-coding-agents.md) | Output contract, trust gate, `ci-example.yml` |
| 5 | [Docker or Podman](05-docker-or-podman.md) | README runtime section, support tiers |
| 6 | [Behind the corporate firewall](06-corporate-ca.md) | `SECURITY.md`, measured `--inject-host-ca` run |
| 7 | [Migrating from @devcontainers/cli](07-migration.md) | `docs/MIGRATION.md` |

Review checklist for each: no unqualified "faster", "supported", "secure" or
"drop-in"; platform statements match `SUPPORT_TIERS.md` for the announced release;
commands are copied from a real run.

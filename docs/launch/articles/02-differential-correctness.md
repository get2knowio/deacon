# How we know deacon is correct

*Draft. Not published.*

"Compatible with the Dev Containers CLI" is an easy sentence to write and a hard
one to check. This is how we check it.

## Two authorities

The [Dev Containers specification](https://containers.dev) says what a
configuration means. The reference CLI, `@devcontainers/cli`, is how most people
experience it. They mostly agree. Where the specification is silent, which is
often for command output, the reference's behaviour is the authority. Both are
pinned: the specification at commit `c95ffeed`, the reference at version `0.93.0`
**[re-check at publication]**. A weekly job compares the pins with upstream and
opens an issue when either moves; bumping one is a deliberate act, because it
changes what "correct" means.

## Scenarios as data

A scenario is a record in `parity/cases/<area>.json`: a fixture directory, the
commands to run, and what to observe. There are eleven observable channels, among
them exit code, stdout JSON, files written, the container's environment and
mounts, and the image produced. Adding a scenario is a data edit, not new code.

Each scenario runs in one of several lanes, chosen by what it needs, not by what
it is about:

- **hermetic**: needs nothing; runs on every pull request, on Linux, macOS and
  Windows, inside a network namespace that proves it does not touch the network;
- **registry**: needs an OCI registry;
- **docker**: needs a Docker daemon;
- **differential**: runs both deacon and the pinned reference CLI and compares
  them, nightly.

## A difference has to be explained

When the two CLIs differ, the difference is classified and written down in
`parity/SPEC_STATUS.md`:

- **matches**: no difference;
- **deacon follows the specification, the reference does not**: deacon is the
  conformant side;
- **documented choice**: the specification is silent and we differ on purpose,
  with the reason recorded;
- **extension**: the reference has nothing to compare against;
- **open gap**: deacon is wrong, and there is an issue.

**[re-measure]** At the time of writing: 281 behaviours, 217 matching, 11 where
deacon follows the specification, 18 documented choices, 34 extensions, and one
open gap, with its fix in review.

That is measured coverage, not a proof of compliance. A behaviour nobody has
written a scenario for is not counted either way, and the ledger lists the kinds
of comparison we deliberately do not make.

## Proving the test can fail

A comparison that always passes is worthless, so the suite tests itself. A
dedicated binary injects an oracle mismatch, a timeout, a normalization failure and
a made-up difference, and checks each one turns the run red. When a scenario's
subject is an input, we disable that input and check the scenario diverges; one
case once passed with its input switched off, which is how we learned to do this.

## Every wild bug becomes a scenario

The rule we hold contributors, and ourselves, to: when someone reports a bug, the
first commit is a scenario that reproduces it, and the fix comes after. A recent
example **[pick at publication, e.g. #908]**: `templates apply` wrote files the
reference does not write. The scenario went in first, and both CLIs now produce
byte-identical output on published templates.

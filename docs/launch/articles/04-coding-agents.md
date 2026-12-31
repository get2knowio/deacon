# Dev Containers for CI and coding agents

*Draft. Not published.*

A coding agent and a CI job want the same thing from a development environment:
the project's real toolchain, started the same way every time, with output a
program can read and failures it can detect. A `devcontainer.json` already
describes that environment. deacon makes it usable without a person or an editor
in the loop.

## A contract a program can rely on

- **stdout is one JSON document.** `deacon up` prints `{"outcome": "success",
  "containerId": …, "remoteUser": …, "remoteWorkspaceFolder": …}`. Logs, progress
  and diagnostics go to stderr. Parsing never has to skip log lines.
- **Exit codes mean something.** A failed hook, a bad configuration or an
  unavailable runtime fails the command, with a reason in the JSON.
- **No prompts without a person.** When nothing can answer, deacon does not ask;
  with `DEACON_NO_PROMPT=1` it fails closed rather than guessing.
- **Arguments pass through untouched.** `deacon exec node --version` runs
  `node --version`; deacon does not try to parse `--version` itself.
- **A closed pipe is an error, not a crash.** `deacon doctor | head -0` exits 1
  cleanly instead of panicking; a closed stderr drops the message and keeps the
  exit code.

## In CI

```yaml
- name: Start the dev container
  run: |
    deacon up --workspace-folder . > up.json
    jq -e '.outcome == "success"' up.json
- name: Run the tests inside it
  run: deacon exec --workspace-folder . make test
- name: Tear down
  if: always()
  run: deacon down --workspace-folder . --remove
```

(Full workflow: `docs/launch/demo/ci-example.yml`.) `down` is a deacon command;
the reference CLI has no teardown, which is why CI scripts written for it end in
`docker rm -f $(docker ps -q --filter label=…)`.

## For agents

An agent that edits code and runs tests in a loop calls the CLI many times. Two
properties matter there:

- **Start-up cost.** `read-configuration` answers in about 33 ms against the
  reference's 223 ms **[re-measure]**; `exec` into a running container in about
  0.42 s against 0.62 s **[re-measure, after #912]**.
- **Host-side hooks.** `initializeCommand` runs on the *host*, before any
  container exists. An agent that clones a repository and runs `up` runs that
  repository's `initializeCommand` on the machine it lives on. deacon can require
  explicit workspace trust first (`--trust-workspace`, or a persisted allowlist),
  and `deacon trust list/revoke` shows and removes what was trusted.

Be clear about what that gate is: consent, not isolation. A container's mounts,
privileges and Features are still a trust boundary you are responsible for.
deacon is not a sandbox for hostile repositories.

## Where this is going

**[Owner to decide what to say about Remo/Maverick, if anything.]**

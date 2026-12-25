# Introducing deacon: Dev Containers, beyond the IDE

*Draft. Not published.*

A `devcontainer.json` is one of the best things a repository can carry. It says
which image to build, which tools to install, which ports matter and what to run
once the container exists. Open the repository in an editor that understands it,
and you have the project's environment a minute later.

The catch is the editor. Outside one, using that file meant installing the
reference CLI, `@devcontainers/cli`, which needs a Node.js runtime on the host. On
a laptop that is a small cost. In a CI image, a minimal VM or a sandbox a coding
agent runs in, it is one more runtime to provision, pin and patch, just to start a
container.

deacon is a native command-line tool for the same job. It reads the configuration
you already have and builds, starts, enters and tears down the container from a
terminal:

```console
$ deacon up --auto-forward
$ deacon exec make test
$ curl -s http://127.0.0.1:8000/
<h1>hello from a dev container</h1>
$ deacon down --remove
```

That is from the recorded demo (`docs/launch/demo/transcript.txt`), run with a
published release.

## What it is

- **The consumer side of the Dev Containers specification.** Images, Dockerfiles,
  Compose, Features, lifecycle hooks, dotfiles, templates, lockfiles. Authoring
  Features and templates is out of scope, permanently.
- **One self-contained binary**, about 14 MiB, for Linux, macOS and Windows on
  x86_64 and ARM64. No Node.js.
- **Built for automation.** One JSON document on stdout, logs on stderr, no prompts
  when there is no one to answer them, exit codes that mean something.
- **A few things the reference CLI does not have**: `down`, `doctor`,
  `config substitute`, `trust`, `settings`, `clean`.

## What it is not

It is not an editor or a replacement for one, it is not a container runtime, and
it is not a sandbox. It drives Docker or Podman; whatever a container's
configuration grants, it still grants.

## How we keep it honest

Two things make claims about deacon checkable rather than promised:

1. **Compatibility is measured.** Every behaviour we care about is a scenario run
   against both deacon and the reference CLI. At the time of writing the ledger
   records **[re-measure]** 281 behaviours, and a bug a user reports becomes a
   scenario before it is fixed. Article 2 explains how.
2. **Performance is measured.** The benchmark script and its raw data are in the
   repository, including the results where deacon was slower. Article 3 has the
   numbers.

## Try it

```console
curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash
```

The installer verifies the archive's checksum and its GitHub build attestation,
and installs nothing if either check fails. Platform status, honestly stated, is
on the project page **[link at publication]**: today one combination, Linux x86_64
with Docker Engine, is qualified as a packaged release **[re-qualify]**.

If something in your configuration does not work, that is exactly the report we
want: open an issue with the configuration and `deacon doctor` output.

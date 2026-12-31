# Docker or Podman

*Draft. Not published. Platform statements must match `SUPPORT_TIERS.md` for the
announced release.*

deacon drives either Docker or Podman. Pick with `--runtime docker|podman` (or
`DEACON_CONTAINER_RUNTIME`); `--docker-path podman` also selects Podman.

## What deacon does for Podman

Rootless Podman behaves differently from Docker in ways a configuration should not
have to know about. deacon handles them:

- **Image references.** Podman qualifies locally built images as `localhost/…`
  and short names as `docker.io/library/…`; deacon resolves both.
- **`ps` output.** Podman's JSON shape (`Id`, a `Names` array) differs from
  Docker's.
- **SELinux.** Bind mounts get `--security-opt label=disable` so the workspace is
  readable on an enforcing host.
- **Rootless users.** For a non-root container user, deacon passes
  `--userns=keep-id`, as the reference CLI does, so files you create in the
  workspace are yours on the host.

A required CI job runs deacon's integration suite against rootless Podman on every
pull request.

## What it does not do, and says so

- **GPUs.** Not wired for Podman. `--gpu-availability detect` reports no GPU.
- **BuildKit-only build options.** Podman builds with Buildah, which cannot honour
  some `build` shapes: `--output` other than `type=local`/`type=tar`,
  multi-platform `--platform`, `--cache-to`/`--cache-from type=…`. deacon refuses
  them before building, with `Cannot use <flag> with Podman`, instead of reporting
  a success Podman did not deliver.
- **Compose needs the Podman API socket.** Without it, a Compose configuration
  fails with a connection error, not a silent success.

## Platform status today **[re-qualify]**

| Combination | Status |
|---|---|
| Linux x86_64, Docker Engine | Qualified (packaged release, three configuration shapes) |
| Linux x86_64, rootless Podman | CI-tested with a source build; the packaged binary is not yet qualified |
| Windows, Podman | Preview (nightly smoke test) |
| macOS, Windows, Linux ARM64 | Binaries published; not yet qualified |

"Qualified" means the published archive ran the qualification shapes on that
platform. A binary that only compiles there does not count, and we do not call it
supported.

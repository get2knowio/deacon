# Demo (draft, task 36)

A reproducible, sanitized walk through install, `up`, `exec`, port forwarding,
JSON output for scripts, and `down`.

- [`demo.sh`](demo.sh): the demo. `docs/launch/demo/demo.sh [path-to-deacon]`.
  Needs Docker, `curl` and `jq`. It copies [`project/`](project/) to a temp
  directory, rewrites home paths and container ids in what it prints, and removes
  its container and temp directory when it exits.
- [`project/`](project/): the demo project, a `busybox:1.36` container whose
  `httpd` serves one page on port 8000. No Features and no package installs, so it
  runs without registry or mirror access beyond pulling the image.
- [`transcript.txt`](transcript.txt): its output, recorded 2026-12-25 with
  **`v0.6.0-rc.4`** (the published release archive, installed by
  `scripts/install.sh`) on Linux x86_64 with Docker Engine 29.9.3.
- [`ci-example.yml`](ci-example.yml): the CI workflow shown in article 4.

## Install step, as recorded

The installer verified the archive's SHA-256 and then **refused to install**,
because this recording host could not reach Sigstore's TUF hosts to check the
build attestation; that is the fail-closed default working. The recording used
the documented override `DEACON_SKIP_ATTESTATION=true` (checksum only). Re-record
the install on an ordinary network, where the default path verifies the
attestation, before showing it publicly.

## Before it is shown publicly

- Re-record with the release being announced.
- Record the terminal (asciinema or similar) from `demo.sh`'s output; the
  transcript is the script for it.
- Not shown yet: Podman, macOS and Windows. Add them only after their tiers are
  qualified.

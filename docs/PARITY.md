# Parity: How deacon Knows It's Correct

deacon is a reimplementation. Someone else defined what it should do, and someone else
already built a tool that does it. That is the whole reason this repo verifies itself the
way it does.

**Read this if** you have seen "parity", "divergence" or "waiver" in a PR and were not sure
whether they mean the same thing. They don't.

---

## The instrument, in one sentence

**Run deacon and the pinned reference CLI over the same scenarios, normalize both outputs,
and diff them.** A difference is either a bug (an issue) or a documented choice (one
allowlist entry). Every wild bug becomes a scenario before it is fixed.

That is the whole design. It used to be much larger — a conformance crate plus discovery,
drift, canary, coverage and certification layers, six CI lanes, thirty-six validation
classes: roughly 90k lines verifying a 115k-line product, generating enough housekeeping to
fill most of its own commit history. All of it is gone. If you find yourself about to add a
validation class, an obligation model or a lane registry, that is the thing that was
deleted.

## Two authorities, and why both

**The spec.** [containers.dev](https://containers.dev) defines what a devcontainer tool
must do. It is pinned at commit `c95ffeed`, so "the spec" means one exact document rather
than a moving target.

**The reference.** [`@devcontainers/cli`](https://github.com/devcontainers/cli), pinned at
`0.93.0` (`parity/oracle.json`). It matters independently of the spec, because users compare deacon against *it*,
not against a document.

The two disagree sometimes, and the direction of disagreement is the most important
distinction here — see below.

## Vocabulary

**Divergence** — an observable difference between deacon and the reference that has been
*characterized*: measured, explained, recorded. A divergence is a claim about behavior,
never a placeholder for "we haven't looked yet".

**Allowed difference (tolerance)** — a divergence a scenario may see without failing.
Declared on the case, scoped to one `(behavior, observablePath)` pair; there are no global
ignore lists. Each names a backing identity in `parity/ALLOWLIST.json`, where the rationale
lives — argued from measured output.

The split is deliberate: the case says WHERE the difference is tolerated, the allowlist
says WHY. Restating the scope in the allowlist would be a second copy that drifts, so the
loader computes the relationship instead and fails **both** ways — a tolerance naming an id
no record defines (unbacked, excusing a difference on the authority of nothing) and a
record no case references (an orphan, reading as characterized coverage nothing exercises).

**Tolerances are self-invalidating.** One whose difference *stops reproducing* fails the
run as **stale**. Not politeness — a stale tolerance is strictly worse than none, because
it keeps excusing a path where the difference is already fixed, and will silently excuse a
*new* difference that appears there later.

**A tolerance is consumed by the MOST SPECIFIC covering path, not the first match.**
Diverging paths join object keys with `.`, and Docker label keys contain dots, so
`labels.com.docker.compose.project` and `labels.com.docker.compose.project.config_files`
are two separate flat keys a prefix rule cannot tell apart as parent and child. First-match
let the shorter swallow the longer, and the longer then reported stale.

Which records are backed and which are orphans is no longer a question anyone answers by
hand — `Registry::load` fails on both. What is still worth querying ad hoc is the SHAPE of
the tolerance surface: how many observable paths each record excuses, across how many
cases. A record excusing many paths on many cases is doing more work than its one rationale
may cover.

```bash
jq -s '[.[].records[]]' parity/cases/*.json  > /tmp/c.json
jq       '.records'     parity/ALLOWLIST.json > /tmp/w.json
jq -rn --slurpfile c /tmp/c.json --slurpfile w /tmp/w.json '
  ([$c[0][] | .id as $case | (.allowedDifferences // [])[]
    | {id: (.waiverId // .divergenceId), case: $case}]) as $tol
| $w[0][] | .id as $wid
| [$wid, ([$tol[] | select(.id == $wid)] | length | tostring),
   ([$tol[] | select(.id == $wid) | .case] | unique | length | tostring)] | @tsv' \
| column -t   # record → tolerances → distinct cases
```

Two things that have cost time here. A tolerance names its backing id in **either**
`waiverId` **or** `divergenceId`, so a query reading only one silently under-counts. And
`$tol[] | select(.id == $wid)` must bind the id to a variable first: `$tol | index(.id)`
pipes the whole **array** into `.id` and quietly yields nothing.

**deacon is sometimes the conformant side.** When deacon follows the spec and the reference
deviates, that is the reference's deviation, not work we owe. Filing it as a deacon
divergence-to-fix is the most common way this record goes wrong, which is why
`parity/SPEC_STATUS.md` gives it its own status.

**Out of scope is recorded nowhere.** deacon implements the consumer surface only. Feature
authoring (`features test|info|plan|package|publish`) is not a divergence and not tracked —
it is a decision about product scope. See the constitution.

### Every case runs against a copy

A case never runs in `parity/fixtures/`. Its fixture is materialized into an isolated temp
workspace — a Docker-aware one for a Docker-backed case, a filesystem-only one otherwise —
and `FixtureIntegrity` fingerprints the committed trees before and after the operations,
failing the case if they changed.

That was true of Docker and `fs-heavy` cases only until [#680]. Everything else ran in the
committed fixture directory on the assumption that it was read-only, which nothing
enforced: a `build` that got past a policy gate resolved a Feature and wrote a
`devcontainer-lock.json` into the repository. **"Significant filesystem operations" was
never the property that mattered — writing at all was, and a case cannot declare in advance
that the CLI will not write.**

The guard should therefore never fire. That is the point: the copy is the fix and the guard
is the proof it is working. A mutation matters beyond a dirty working tree — `fixtureHash`
feeds `caseHash`, so a case that writes into its own fixture changes its own hash *by
running*, silently invalidating the freshness that hash exists to protect.

[#680]: https://github.com/get2knowio/deacon/issues/680

### The operation `env` channel

An operation may set environment variables on its child:

```json
{ "id": "op-up", "subcommand": "up",
  "argv": ["--workspace-folder", "${WORKSPACE}"],
  "fixtures": ["fx-up-control-manifest-file"],
  "env": { "DEACON_CONTROL_MANIFEST": "${WORKSPACE}/control-manifest.json" } }
```

It exists because a whole class of behavior had no other ingress. Knobs with no backing flag —
`DEACON_DISALLOWED_FEATURES`, `DEACON_NO_PROMPT`, `DEACON_CACHE_DIR` — were unreachable from a
case, so five ledger rows carried *"no scenario"* and two consecutive pull requests shipped with
hermetic Rust tests standing in for scenarios nobody could write.

Four rules travel with it:

- **`${WORKSPACE}` is substituted in values**, exactly as in `argv`, and a value using the token
  with no fixture to root it is the same fail-loud authoring error. This is what makes
  *source*-shaped knobs reachable and not merely value-shaped ones: a case can point a variable
  at a file its own fixture materialized. `${IMAGE_TAG}` and `${CONTAINER_ID}` are deliberately
  NOT substituted here — they name resources an earlier operation produced and belong in `argv`,
  where the case reads as "address THIS container".
- **A `DEACON_`-prefixed variable is refused on a `live-differential` case**, at load time, in
  every lane. The reference CLI cannot honor one, so the two sides would receive different
  inputs and every difference reported would be this suite's own doing. Re-point such a case at
  `spec-expectation`, which pins deacon's side and asks the reference nothing.
- **The child's environment is inherited and overlaid, never cleared**, so `PATH`, the Docker
  socket and the locale survive. The channel is additive by construction: a case cannot unset an
  ambient variable, which is the right default for a suite whose premise is that both sides see
  the same world.
- **It is a `BTreeMap`.** Unlike `argv`, environment is a set and its order changes nothing a
  child observes, so sorting keeps `caseHash` stable against a reordered edit that means the
  same thing.

### The case-local registry

A case can serve Features from an OCI registry the harness runs itself, on loopback, for that
case alone:

```json
{ "id": "case-up-reuse-local-feature",
  "oracleType": "live-differential",
  "resourceGroup": "docker-shared",
  "localRegistry": { "features": { "feat/marker": "fx-up-local-feature/features/marker" } },
  "operations": [
    { "id": "op-up-1", "subcommand": "up", "fixtures": ["fx-up-local-feature"],
      "argv": ["--workspace-folder", "${WORKSPACE}"] },
    { "id": "op-up-2", "subcommand": "up", "stopRegistryBefore": true,
      "argv": ["--workspace-folder", "${WORKSPACE}"] } ],
  "expected": [ { "channel": "chan-exit-code", "operation": "op-up-2",
                  "assertion": { "equals": 0 } } ] }
```

with the fixture's `.devcontainer/devcontainer.json` naming the Feature as
`"${REGISTRY}/feat/marker:1"`.

It exists for #882. The repeat-`up` cases used a bare image with no Features, so a second `up`
that rebuilt the image before looking the container up had nothing to rebuild and the defect
was invisible — and `ghcr.io` is neither reachable from every job nor hermetic. Served from
here, a Feature gives the second `up` something it must NOT rebuild, and `stopRegistryBefore`
makes that observable: with the registry gone, an `up` that fetches or builds Features fails,
while one that finds the container and reattaches succeeds. MEASURED against the pinned
reference: its second `up` makes no registry request at all, and every request its first `up`
makes goes out as plain HTTP — the reference picks the scheme from the host, `localhost` →
`http`, anything else → `https`.

- **`localRegistry.features`** maps an OCI repository name to a Feature directory, given
  relative to the FIXTURES ROOT (`<fixture-id>/<path>`; no `..`, no leading `/`). Each is
  packaged the way `devcontainer features package` would — one uncompressed, deterministic tar
  layer (`application/vnd.devcontainers.layer.v1+tar`, mtime 0, uid/gid 0, sorted `./`
  entries), a `{}` config, and the `devcontainer-feature.json` as the `dev.containers.metadata`
  manifest annotation — and tagged with its version, major, major.minor and `latest`. The
  version must be a plain `X.Y.Z`.
- **`${REGISTRY}`** resolves to `localhost:<port>` in `argv`, in `env` values, and in every
  text file of the materialized workspace COPY. The committed fixture keeps the token; the
  fixture-integrity guard is what proves the substitution never reaches it. Using the token,
  or `stopRegistryBefore`, on a case with no `localRegistry` fails at load time.
- **`stopRegistryBefore`** is the registry-side twin of `stopContainerBefore`: a modifier on a
  real operation, after which the port REFUSES connections and any live keep-alive connection
  has been severed. A refusal, not a hang — and a client that speaks TLS to it gets an
  immediate `400`, as from any plain-HTTP registry, rather than a timeout.
- **One registry per case, shared by both sides.** It starts before the first operation and
  stops with the case; a `live-differential` hands the same instance to the reference side,
  re-started on the SAME port if the deacon side stopped it. Nothing the port leaks into can
  therefore differ side-to-side, and the normalizer's `registry_host_token` rewrites
  `localhost:<port>` (and `127.0.0.1:<port>`) to `<REGISTRY>` in every channel so evidence is
  also stable run-to-run. An assertion can name `<REGISTRY>/feat/marker:1`.
- **It feeds `caseHash`**: the declaration, and the bytes of every fixture it publishes from.
- **It is not `needsRegistry`.** That axis means `ghcr.io`; this registry needs nothing from
  the job. A Docker or `live-differential` case using it stays in its lane. A config-only case
  using it goes to `parity_registry`, not `parity_hermetic` — MEASURED: the hermetic guard's
  namespace (`unshare --user --net`, no root mapping) has its loopback DOWN, so a bind to
  `127.0.0.1` succeeds and the connect fails `ENETUNREACH`, and raising `lo` needs a
  capability the unmapped child does not have.

## Where things live

| Path | What it is |
|---|---|
| `parity/cases/<area>.json` | the scenarios — **data**, not code |
| `parity/fixtures/fx-*/` | one directory per fixture id, 1:1 with case references |
| `parity/ALLOWLIST.json` | every tolerated difference's identity and its reasoning |
| `parity/oracle.json` | the oracle pin, `include_str!`-embedded at compile time |
| `parity/spec/c95ffeed/` | the vendored upstream spec revision the scenarios are pinned to |
| `parity/SPEC_STATUS.md` | the hand-maintained answer to "does deacon behave like the CLI?" |
| `crates/parity-harness/` | the runner. Dev-only; not a dependency of the shipped binary |

A scenario is **ordered `operations[]`** (a consumer subcommand plus argv, with
`${WORKSPACE}`, `${IMAGE_TAG}`, `${CONTAINER_ID}` and `${REGISTRY}` tokens), an `oracleType`, and
per-channel `expected[]` assertions. Adding one is a pure data edit — no new Rust.

`case.cleanup` is declared on every case and consumed by **nothing**: reclamation is the
`DockerWorkspace` RAII guard, unconditionally. Do not reach for a fixed global resource
name (a named volume, a fixed host port) on the assumption that field will clean it up.

## Three oracle types

| Type | Compares against |
|---|---|
| `spec-expectation` | the declared assertion. No reference run, so no oracle needed. |
| `live-differential` | the verified pinned oracle, run over the same operations. |
| `invariant-metamorphic` | a declared *relationship* across ≥2 operations (idempotence, first-create-vs-restart) rather than a fixed output. |

A `live-differential` may ALSO declare an assertion, which is evaluated against deacon's
side. Do that whenever the case knows what the output should *be*: a differential alone
cannot fail when both sides are equally wrong.

## Eleven observable channels

`chan-exit-code`, `chan-stdout`, `chan-stderr`, `chan-structured-output`,
`chan-filesystem`, `chan-file-content`, `chan-image`, `chan-process-graph`,
`chan-injected-process`, `chan-temporal`, `chan-container-state`.

Evidence is captured RAW, then normalized by the single `normalize.rs` using named,
field-specific rules — `path_token`, `image_tag_token`, `registry_host_token`, `label_semantic`,
`mount_source_canonical`, `path_env_segmented`, `feature_staging_dir_token`,
`compose_override_file_token`, `null_preserving`. **Nothing is blanket removed.** A rule that dropped a field wholesale
would hide the very differences it was written to make comparable.

Two channels capture things that *cannot* agree and deliberately omit them: a built image's
identity (id, digests, tags) and a Compose service's image digest when Features force a
rebuild. Both sides build separately, so those differ by construction and comparing them
would report a divergence every run while saying nothing about behavior.

## An assertion that cannot fail is worse than no assertion

Four have been committed here, and every one was found by *breaking it and watching what
happened*, never by reading:

1. `jsonSubset: {}` matches any value.
2. `contains` cannot see APPENDED output.
3. An `assertion` on a `live-differential` was loaded and never evaluated.
4. A stale tolerance was computed and then discarded by the driver.
5. **An assertion satisfied by the wrong failure.** `case-build-disallowed-env-gate` asserted
   `outcome: error` on a policy refusal — and `build` fails in a hermetic lane anyway, for want
   of a daemon, so the case passed with the policy input deliberately disabled. Its three
   siblings caught the same sabotage instantly because `disallowedFeatureId` can only come from
   the policy. The fix was to assert the sentence only the refusal produces.

The first two are guarded by `model.rs::is_vacuous_assertion` and a loader test; the third and
fourth are now failures. The fifth cannot be guarded mechanically — a case that fails for a
plausible other reason is indistinguishable from a passing one until you take the input away.
**After writing any assertion, perturb it once and confirm it fails.** For a case whose subject
is an *input* rather than an output, perturb the INPUT: disable the channel that carries it and
confirm the case diverges. A case in a lane where the command fails regardless needs an
assertion naming something only the behavior under test can produce.

## The lanes

Four lane binaries, split by what a case NEEDS rather than by what it is about, which is
what lets most of the suite gate every pull request. `driver::lane_of` derives a case's lane
from **three** prerequisites — `oracleType` (the pinned reference), `resourceGroup` (the
daemon) and `needsRegistry` (an OCI registry) — so a lane never *skips* a case it cannot run
— a case it cannot run is in another lane. A skip and a pass look identical in a report; a
non-selection does not. The table of binaries and how to run them is in
[`CLAUDE.md`](../CLAUDE.md) § Differential Parity Suite.

**The registry axis, and why it exists** (#544). For a long time `lane_of` derived from
`oracleType` and `resourceGroup` alone. That axis encodes the reference and the daemon, and
"reaches `ghcr.io`" cannot be said on it — so six cases that resolve OCI Features at case
time (`read-configuration --include-merged-configuration` folding Feature metadata into the
merged document; `upgrade --dry-run` resolving digests to regenerate a lockfile) sat in
`parity_hermetic`, the lane whose promise is *no network*, gating every pull request on a job
with no registry token. They passed only because CI happened to have network; each was a
standing dependency waiting to present as a transient, with the signature of #454.

A case now declares `"needsRegistry": true` and lands in `parity_registry`, which the
`mvp-integration` profile selects and `dev-fast` excludes — so those six still gate every
pull request, on `Test (MVP integration)`, the required check that already acquires a
read-only GHCR bearer token. Two rules travel with the axis:

- **The dependency is DERIVED from the case's own record**, exactly as Docker-ness is
  derived from its `resourceGroup`. A list of case ids in the driver would be the same
  defect one level up — it would live apart from the case it describes, and adding a case
  would stop being a pure data edit.
- **Re-laning is a laning change, not a coverage change.** Nothing a moved case asserts may
  be rewritten to fit its new lane. `bhv-extends-feature-version-override` (#411) keeps its
  `git:1.3.2` → `git:1.3.8` pin exactly as authored: that pin *is* the behavior, and a local
  Feature has no version in its id, so the claim cannot be expressed hermetically at all.

**Hermeticity is enforced, not promised.** `parity_hermetic`'s own
`hermetic_lane_runs_without_a_network` re-runs the lane's drivers inside a fresh user +
network namespace, so a case that reaches out cannot resolve anything and the contract is
true by construction. Before it existed, the promise lived in a docstring and nowhere else,
which is exactly how six cases drifted out of it unnoticed. It is Linux-only (`unshare(2)`
is a Linux facility) while the lane itself runs on macOS and Windows since #441: the `#[cfg]`
is a visible non-selection, and the property it checks belongs to the case DATA, which is
identical on every platform. At run time it never skips — a host that cannot create a
namespace FAILS with that cause named, because "could not verify" is not "verified".

The namespace catches a case whose RESULT changes offline, not one that reaches out and
ignores the answer — eleven `outdated` cases asked `ghcr.io` for `latest` on every run and
asserted only what the lockfile supplies, and stayed green in it (#1052). So a second guard,
`hermetic_lane_requests_no_real_host`, re-runs the drivers with every proxy variable pointed
at a listener the test owns and FAILS on any request naming a host outside the reserved
names (`.invalid`, `.test`, `.example`, `.localhost`, `example.{com,net,org}`, loopback). It
sees only clients that honour the proxy variables (deacon's `reqwest` client, `git`); a raw
socket is the namespace guard's to catch. The two are complementary.

**Selection is profile-based. There is no env-var opt-in and no silent skip.** Live parity
runs ONLY under `cargo nextest run --profile parity`; every other profile excludes it, so
those lanes are truthful by non-selection — a green fast run never *implies* parity ran. A
missing oracle, absent Docker, or a normalization failure FAILS with a cause-specific error
rather than skipping to green.

`.github/workflows/parity.yml` runs the profile nightly and **gates nothing** — it is not in
the release path, which runs the two no-oracle lanes instead. It runs `--no-fail-fast`
deliberately: its job is to enumerate a work queue, and cancel-on-first-failure once
truncated a nightly to 7 of 26 tests, hiding every Docker group behind one config-only
failure.

**Where the current state lives.** Behavior-by-behavior, `parity/SPEC_STATUS.md`; the
current verdict, the latest nightly run (`gh run list --workflow=parity.yml --branch=main`).
Neither belongs in this file — status snapshots in prose go stale within the day.

**What a failing run leaves behind.** Every lane writes its raw capture and report fragments
under `target/parity/`, and every job that runs a parity binary uploads that tree as a
`parity-evidence-*` artifact — the nightly on any outcome, the gating lanes (`ci.yml`'s fast,
MVP-integration and Podman jobs; `release.yml`'s verify job) on failure only. The hermetic
guard's namespaced re-run writes to a temp root of its own rather than to `target/parity`,
so its evidence cannot be confused with the lane's; what it reports is in the failure text. Download it
before re-running: a re-run that goes green destroys the only copy of what happened (#474).
The failure text itself carries the diverging observable paths, and — for a `chan-exit-code`
divergence specifically — a tail-bounded excerpt of the stderr of whichever side exited
non-zero, because that channel's verdict otherwise names nothing to fix.

## What to do when you find a difference

1. **Measure it.** Run both CLIs over the same fixture and record both values verbatim. A
   rationale arguing from reasoning rather than from output is not evidence.
2. **Decide which side is wrong.** deacon → file an issue, write the scenario, leave it
   red; do not waive it. The reference → record it as deacon following the spec. Spec
   silent and the difference deliberate → allowlist it, scoped to one observable path, with
   the measurement in the rationale.
3. **Update `parity/SPEC_STATUS.md` in the same commit.** It is hand-maintained; a row
   describing yesterday's behavior is worse than no row.

**A `wvr-` record is the maintainer's to grant, and the maintainer's to retire.** The
standing rule, in the maintainer's words:

> "I want almost no waivers — a waiver should be when you and I have discussed the item and
> I've agreed that a waiver makes sense. And there will be very few cases where I will think
> a waiver makes sense."

So: never author one on the harness's say-so, and never remove one on it either. Bring each
up individually; do not batch rulings. A ruling is recorded by folding an `ADJUDICATED
<date> and KEPT` sentence — with the argument, not just the verdict — into the record's own
`rationale`, so the reasoning travels with the thing it excuses.

## Verifying locally

Docker works in the dev container and the pinned oracle installs cleanly, so verify parity
changes for real rather than reasoning about them:

```bash
npm install -g @devcontainers/cli@0.93.0
cargo nextest run --profile parity
```

Docker-backed cases run in isolated temp workspaces behind an RAII cleanup guard, and a
cancelled run leaves orphans that trip the next run's resource guard. The reclamation recipe
is in [`CLAUDE.md`](../CLAUDE.md) § Differential Parity Suite.

## Running the reference CLI's own test suite

The parity cases are deacon's own scenarios. A second, independent instrument runs the
**reference's own mocha suite** against deacon, unedited: `scripts/parity/reference-suite/run.sh`.
The goal is the maintainer's: every reference test that does not exercise the reference's
TypeScript internals must pass against deacon.

How it redirects the suite without editing a test: the e2e files `npm install
devcontainers-cli-<version>.tgz` from the repository root and run `npx devcontainer`, so the
harness puts a **shim tarball** there — a stand-in `@devcontainers/cli` whose `devcontainer` bin
(`scripts/parity/reference-suite/shim/devcontainer.js`) runs deacon with the same argv, stdio and
exit code. `cli.docker-arg.test.ts` runs the repo-root `devcontainer.js` with `node` instead, so
that file is swapped for the same shim.

Every one of the 693 tests at the pin is classified in
`scripts/parity/reference-suite/classification.tsv`, which makes the denominator reviewable:

| Class | Tests | Meaning | Run? |
|---|---:|---|---|
| A | 257 | binary-level, inside deacon's consumer scope | yes, against both CLIs; MUST pass on deacon |
| B | 26 | binary-level, but drives a feature-authoring or `templates metadata`/`features info` command | no: out of scope by decision (consumer-only) |
| C | 410 | imports the reference's TypeScript internals | no: not reachable through a binary |

`run.sh` checks that the classification and the suite's own `mocha --dry-run` agree before it
runs anything, so a pin bump that adds or renames a test fails loudly until it is classified.

```bash
cargo build --release -p deacon
scripts/parity/reference-suite/run.sh --deacon target/release/deacon --jobs 3
# a subset, for iteration:
scripts/parity/reference-suite/run.sh --deacon target/release/deacon --file cli.up --grep 'project name'
# reuse an existing checkout of the reference at the pin (with node_modules):
scripts/parity/reference-suite/run.sh --deacon target/release/deacon --ref-dir ~/src/devcontainers-cli
```

It clones `@devcontainers/cli` at `parity/oracle.json`'s version, runs `yarn install` and `yarn
package` (the real tarball), packs the shim, then runs each selected file once per CLI in a
fresh `git clone --shared` of the reference (both sides of one file share a lane, because the
suite tags images with fixed names). Each run gets its own `DOCKER_CONFIG`, because
`cli.build.test.ts` runs `docker buildx create --use`, and its own `TMPDIR`, because the suite
and both CLIs write fixed names under the temp folder (`output.tar`, `vsch-template-temp`) that
otherwise leak between runs and between users. After each run the harness removes, by
literal ID, the containers whose `devcontainer.local_folder` or Compose labels name that run's
checkout, their Compose networks and volumes, unlabelled containers the run started from
images the suite names, and at the end the images the run built or tagged.

Results land in `target/reference-suite/results/`: raw mocha JSON and logs per file and side,
`verdicts.json`, and `report.md`. The per-test verdicts:

- **deacon-fails** — the reference passes and deacon fails: an inconsistency, to be filed.
- **both-fail** — environmental (no arm64 emulation, no credentials, no network inside
  containers); reported, not counted.
- **deacon-only-pass** — reported too: usually the reference tripping over the environment.
- **both-pass**.

The verdict is a difference between two runs on the same machine, so environmental failures
cancel out; a run on a substrate the reference CI does not resemble measures less, not
something else. It gates nothing. `.github/workflows/reference-suite.yml` runs it on demand
(`workflow_dispatch`) on a runner with QEMU binfmt installed, as the reference CI does.

## Further reading

- [`CLAUDE.md`](../CLAUDE.md) § Differential Parity Suite — how the lanes run, how to verify
  a change locally, and the rules that have cost time
- [`parity/SPEC_STATUS.md`](../parity/SPEC_STATUS.md) — the behavior-by-behavior record
- [`.specify/memory/constitution.md`](../.specify/memory/constitution.md) — the principles
  the strictness choices appeal to
- [`examples/CANARY_STATUS.md`](../examples/CANARY_STATUS.md) — canary state and protocol

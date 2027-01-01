//! Isolated external workspaces + guaranteed resource cleanup for cases that must not run
//! against the committed fixture tree (research D10, T052, FR-036/037/039).
//!
//! Each Docker case runs in an isolated external temp workspace ([`tempfile`]) with a
//! collision-resistant run id. Because deacon derives its container identity (and the
//! `devcontainer.local_folder` label) from the workspace path, a unique temp workspace
//! yields non-colliding container/network/volume names for free — two concurrent cases
//! never collide (FR-037). [`DockerWorkspace`] is an RAII cleanup GUARD: its `Drop`
//! reclaims every resource — `deacon down`, a container sweep by the workspace label, any
//! tracked images/networks/volumes, and the images either side built for the workspace —
//! on success AND on unwind (panic / early return),
//! then the temp dir removes itself (FR-039). Cleanup is synchronous + best-effort (Drop
//! cannot be async and must never itself panic).
//!
//! An **`fs-heavy`** case gets the same isolated temp workspace through
//! [`DockerWorkspace::new_filesystem_only`], with Docker reclamation switched off. Its
//! group means "significant filesystem operations, no Docker" — and *significant
//! filesystem operations* is exactly the thing that must not happen inside
//! `parity/fixtures/`, which is version-controlled input shared by every other case.
//! Running such a case in place would leave the repository dirty and let one case's writes
//! become the next case's input. Reclaiming Docker for it, on the other hand, would make
//! the config-only lane shell out to a daemon it is defined not to need.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use tempfile::TempDir;

/// A before/after fingerprint of the fixture trees a case reads, so a case that writes
/// into version-controlled input is caught rather than discovered later as an
/// unexplained modified file.
///
/// This exists because it once happened. Until [#680] a non-Docker case ran in the
/// COMMITTED fixture directory itself — `resolve_workspace` returned
/// `fixtures_root.join(fixture)` with no copy — and a case whose command wrote to its
/// workspace wrote into `parity/fixtures/`. It was safe by accident (hermetic cases read
/// or refuse early) until a `build` reached Feature resolution and left a
/// `devcontainer-lock.json` behind.
///
/// Every case now runs against a copy, so this guard should never fire. That is exactly
/// why it is here: the copy is the fix and this is the proof the copy is working. A
/// mutation matters beyond a dirty tree — `fixtureHash` feeds `caseHash`, so a case that
/// writes into its own fixture changes its own hash BY RUNNING, silently invalidating
/// the freshness that hash exists to protect.
///
/// [#680]: https://github.com/get2knowio/deacon/issues/680
pub struct FixtureIntegrity {
    dirs: Vec<(String, PathBuf)>,
    before: String,
}

impl FixtureIntegrity {
    /// Fingerprint `fixture_ids` under `fixtures_root`. A missing directory is left to
    /// the materialize step, which reports it as [`crate::HarnessError::FixtureMissing`]
    /// with the path — a better diagnostic than anything this could produce.
    pub fn capture(fixtures_root: &Path, fixture_ids: &[String]) -> std::io::Result<Self> {
        let dirs: Vec<(String, PathBuf)> = fixture_ids
            .iter()
            .map(|id| (id.clone(), fixtures_root.join(id)))
            .filter(|(_, dir)| dir.is_dir())
            .collect();
        let before = crate::case_hash::combined_fixture_hash(&dirs)?;
        Ok(Self { dirs, before })
    }

    /// Re-fingerprint and report a mutation. `Ok(None)` when the trees are untouched.
    pub fn verify(&self) -> std::io::Result<Option<String>> {
        let after = crate::case_hash::combined_fixture_hash(&self.dirs)?;
        if after == self.before {
            return Ok(None);
        }
        let names: Vec<&str> = self.dirs.iter().map(|(id, _)| id.as_str()).collect();
        Ok(Some(format!(
            "the fixture tree(s) {} changed while the case ran. A case must never write \
             into `parity/fixtures/`: that tree is version-controlled input every other \
             case reads, and `fixtureHash` feeds `caseHash`, so a case that writes into \
             its own fixture changes its own hash by running. Every case is materialized \
             into an isolated temp workspace (#680), so this means the copy was bypassed \
             — check `execute_ops` and `git status parity/fixtures`",
            names.join(", ")
        )))
    }
}

/// Process-wide monotonic counter → the collision-resistant run-id suffix.
static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// Every workspace directory [`DockerWorkspace::new`] has created in this process, in
/// creation order — the attribution record [`workspaces_created`] reads.
static CREATED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The workspace directories this PROCESS has created so far, in creation order (#1070).
///
/// This is what lets a leak guard attribute a Docker resource to the run that made it,
/// rather than to "some workspace that no longer exists": nextest runs every test in its own
/// process, so a sibling test's workspaces never appear here, however its teardown
/// interleaves with the caller's. A guard takes the length before its window and slices off
/// what its own cases appended. Only ever appended to, so indices stay stable.
pub fn workspaces_created() -> Vec<PathBuf> {
    CREATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// An isolated external temp workspace for a Docker-backed case, and the RAII guard that
/// reclaims its Docker resources on drop.
#[derive(Debug)]
pub struct DockerWorkspace {
    /// Held for its `Drop` alone: auto-removes the tree (after Docker cleanup). The
    /// workspace directory lives INSIDE it; nothing reads this field.
    _tempdir: TempDir,
    /// The lowercase-named workspace directory the case actually runs in (see `new` —
    /// Compose lowercases project names, so the basename must already be lowercase for
    /// the name-marker sweeps and the reclamation guard's predicate to match).
    workspace: PathBuf,
    /// Collision-resistant id, unique per process across concurrent cases.
    run_id: String,
    /// `deacon` binary path for `down` (best-effort); `None` skips the down call.
    deacon_path: Option<PathBuf>,
    /// Whether cleanup touches Docker at all (the label sweep + tracked resources).
    /// `false` for a filesystem-only workspace, whose lane has no daemon to talk to.
    reclaim_docker: bool,
    /// Image tags to `docker rmi -f` on cleanup.
    images: Vec<String>,
    /// Network names to `docker network rm` on cleanup.
    networks: Vec<String>,
    /// Volume names to `docker volume rm -f` on cleanup.
    volumes: Vec<String>,
    /// Set once cleanup has run so `Drop` does not double-reclaim.
    reclaimed: bool,
}

impl DockerWorkspace {
    /// Create an isolated temp workspace with a collision-resistant run id. `deacon_path`
    /// is used for `deacon down` at cleanup; pass `None` to rely on the label sweep only.
    pub fn new(deacon_path: Option<&Path>) -> std::io::Result<DockerWorkspace> {
        let tempdir = tempfile::Builder::new().prefix("deacon-conf-").tempdir()?;
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let run_id = format!("dcr-{}-{seq}", std::process::id());

        // The WORKSPACE is a lowercase-named child of the random tempdir, not the tempdir
        // itself (#442, the fourth and root cause of the leak family). Docker Compose
        // LOWERCASES its project name, and the reference CLI derives that project from the
        // workspace directory's basename — so a mixed-case `tempfile` basename
        // (`deacon-conf-0GWl5d`) yields Compose resources named for a basename that exists
        // nowhere (`deacon-conf-0gwl5d_default`), which every name-marker sweep here and
        // the reclamation guard's workspace-exists predicate then compare CASE-SENSITIVELY
        // and miss. Measured live: the leaked network's
        // `com.docker.compose.project.working_dir` was the mixed-case dir while every
        // resource name was its lowercase fold. A lowercase basename makes the project
        // name EQUAL the basename, and every existing comparison is correct as written.
        // The parent tempdir still provides collision-free randomness (its suffix is
        // folded into the child's name; a case-folded collision needs two live parents
        // agreeing on 6 alphanumerics modulo case) and removes the child on drop.
        let parent_name = tempdir
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let suffix = parent_name
            .strip_prefix("deacon-conf-")
            .unwrap_or(&parent_name)
            .to_lowercase();
        let workspace = tempdir.path().join(format!("deacon-conf-{suffix}-{seq}"));
        std::fs::create_dir(&workspace)?;
        CREATED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(workspace.clone());

        Ok(DockerWorkspace {
            _tempdir: tempdir,
            workspace,
            run_id,
            deacon_path: deacon_path.map(Path::to_path_buf),
            reclaim_docker: true,
            images: Vec::new(),
            networks: Vec::new(),
            volumes: Vec::new(),
            reclaimed: false,
        })
    }

    /// An isolated temp workspace whose cleanup is the temp dir and nothing else — for an
    /// `fs-heavy` case, which writes to its workspace but creates no container.
    ///
    /// Deliberately a separate constructor rather than a boolean on [`new`](Self::new):
    /// the two differ in whether cleanup may shell out to `docker`, and that is a property
    /// of the lane a case runs in, not a tuning knob. The config-only lanes are defined
    /// to need no daemon, so a workspace they create must not try to reach one.
    pub fn new_filesystem_only() -> std::io::Result<DockerWorkspace> {
        let mut ws = DockerWorkspace::new(None)?;
        ws.reclaim_docker = false;
        Ok(ws)
    }

    /// The isolated workspace directory (the `--workspace-folder` for the case's ops).
    pub fn path(&self) -> &Path {
        &self.workspace
    }

    /// The collision-resistant run id — unique across concurrent cases in this process.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// A collision-resistant resource name of the form `<run-id>-<kind>` for any resource
    /// the case names explicitly (network, volume, built image tag).
    pub fn resource_name(&self, kind: &str) -> String {
        format!("{}-{kind}", self.run_id)
    }

    /// A private `TMPDIR` for one SIDE of one case, created on demand.
    ///
    /// The reference CLI stages its generated `Dockerfile-with-features` under
    /// `<os.tmpdir()>/devcontainercli-<user>/container-features/<version>-<Date.now()>`
    /// (`spec-node/utils.ts:600` at the pinned tag). That path carries no pid and no
    /// randomness, so two oracle invocations reaching it in the same MILLISECOND share the
    /// directory and the second overwrites the first's Dockerfile before `docker buildx
    /// build` reads it. MEASURED on the `docker-shared` group (98 cases, bounded
    /// concurrency): `case-build-failure-reported` compared deacon building its own
    /// fixture (`exit 17`) against the oracle building a DIFFERENT case's
    /// (`exit 19`), and reported the exit codes as a divergence (#721).
    ///
    /// A sibling of the workspace, deliberately NOT a child of it: the workspace is a
    /// docker build context, and a temp tree inside it would be uploaded with every build
    /// and change what the CLI sees.
    ///
    /// Per SIDE as well as per case. Both sides get the same treatment — asymmetry here
    /// would be its own bug, since the two must run in comparable worlds — but they need
    /// distinct directories, or deacon's leftovers become the oracle's inputs.
    pub fn side_tmpdir(&self, side: &str) -> std::io::Result<PathBuf> {
        let dir = self._tempdir.path().join(format!("tmp-{side}"));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Materialize a fixture directory tree into the workspace (recursive copy). Repeated
    /// calls layer fixtures into the same workspace.
    pub fn materialize(&self, fixture_dir: &Path) -> std::io::Result<()> {
        copy_tree(fixture_dir, &self.workspace)
    }

    /// Track a built image tag for removal at cleanup.
    pub fn track_image(&mut self, tag: impl Into<String>) {
        self.images.push(tag.into());
    }

    /// Track a network name for removal at cleanup.
    pub fn track_network(&mut self, name: impl Into<String>) {
        self.networks.push(name.into());
    }

    /// Track a volume name for removal at cleanup.
    pub fn track_volume(&mut self, name: impl Into<String>) {
        self.volumes.push(name.into());
    }

    /// Explicitly reclaim all Docker resources now (idempotent). `Drop` calls this too,
    /// so a test can invoke it and then assert zero residual resources.
    pub fn cleanup_now(&mut self) {
        self.reclaim();
    }

    /// Best-effort synchronous resource reclamation (never panics). Order: `deacon down`
    /// (removes deacon's container + its network/volumes for this workspace), then a
    /// label sweep for any straggler containers, then tracked images/networks/volumes, then
    /// the images either side built for this workspace.
    fn reclaim(&mut self) {
        if self.reclaimed {
            return;
        }
        self.reclaimed = true;
        let ws = self.workspace.to_string_lossy().into_owned();

        // Read BEFORE `deacon down` removes the containers that carry it: the one handle on
        // deacon's `deacon-devcontainer-features:<workspaceHash>` image, whose name does not
        // carry the workspace basename (see `sweep_workspace_images`).
        let deacon_workspace_hashes = if self.reclaim_docker {
            self.deacon_workspace_hashes(&ws)
        } else {
            Vec::new()
        };

        if let Some(deacon) = &self.deacon_path {
            let _ = std::process::Command::new(deacon)
                .args(["down", "--remove", "--workspace-folder", &ws])
                .current_dir(&self.workspace)
                .output();
        }

        if !self.reclaim_docker {
            return;
        }

        // Sweep any container still labeled with THIS workspace (collision-safe — the
        // workspace path is unique).
        let list = std::process::Command::new("docker")
            .args([
                "ps",
                "-aq",
                "--filter",
                &format!("label=devcontainer.local_folder={ws}"),
            ])
            .output();
        if let Ok(out) = list {
            if out.status.success() {
                for id in String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                {
                    let _ = std::process::Command::new("docker")
                        .args(["rm", "-f", id])
                        .output();
                }
            }
        }

        // Compose projects are not reached by the container label sweep above: only a
        // project's primary container carries `devcontainer.local_folder`, never its
        // NETWORK or VOLUMES. Both CLIs name a project that authors nothing
        // `<basename>_devcontainer` (deacon since #997), so the name sweep below reaches
        // the projects of both sides of a differential.
        //
        // Left alone they accumulate across runs until the daemon answers a compose `up`
        // with "all predefined address pools have been fully subnetted", and the tier fails
        // in whichever compose case happened to run next. That is a leak presenting as a
        // flake in an unrelated case, which is the worst shape a leak can take.
        //
        // Swept by NAME rather than by label because a compose network carries only
        // `com.docker.compose.project`, not the working directory: every resource compose
        // creates is named `<project>_<resource>`, and this workspace's basename
        // (`deacon-conf-<unique>`) appears in the project name of any project rooted here and
        // in no other. Same collision-safety the container sweep relies on (FR-037).
        //
        // CONTAINERS must join the name sweep, not only networks and volumes (#442's third
        // and final half). A Compose SIDECAR (`<project>-db-1`) carries no
        // `devcontainer.local_folder` label — only the primary container does — so the
        // label sweep above never removes it, and while it exists its network's removal
        // fails with "active endpoints" on EVERY retry: a permanent leak no settle window
        // or retry loop can close, which is exactly the shape two nightly runs measured
        // after those two fixes landed. Containers go first for the same dependency
        // reason networks precede volumes below.
        self.sweep_containers_by_name_marker();
        self.sweep_compose_leftovers();

        for image in &self.images {
            let _ = std::process::Command::new("docker")
                .args(["rmi", "-f", image])
                .output();
        }
        for network in &self.networks {
            remove_docker_resource_with_retry("network", network, false);
        }
        for volume in &self.volumes {
            remove_docker_resource_with_retry("volume", volume, true);
        }

        // Last, once nothing of this workspace's can still be running from them.
        self.sweep_workspace_images(&deacon_workspace_hashes);
    }

    /// The `devcontainer.workspaceHash` labels on deacon's containers for this workspace.
    fn deacon_workspace_hashes(&self, ws: &str) -> Vec<String> {
        let list = std::process::Command::new("docker")
            .args([
                "ps",
                "-a",
                "--filter",
                &format!("label=devcontainer.local_folder={ws}"),
                "--format",
                "{{.Label \"devcontainer.workspaceHash\"}}",
            ])
            .output();
        let Ok(out) = list else { return Vec::new() };
        if !out.status.success() {
            return Vec::new();
        }
        let mut hashes: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.contains(char::is_whitespace))
            .map(str::to_string)
            .collect();
        hashes.sort();
        hashes.dedup();
        hashes
    }

    /// Remove the images BOTH sides built for this workspace.
    ///
    /// Containers, networks and volumes were reclaimed per case long before images were,
    /// and the images accumulated instead: ~540 reference-built `vsc-deacon-conf-…` images
    /// and ~100 Compose-built `deacon-conf-…_devcontainer-<service>` images were measured on
    /// one development daemon, about 10 GB between them, every one named for a workspace
    /// that no longer existed. Each CLI names what it builds for the WORKSPACE, not for the
    /// case, so only the harness — which owns the workspace — can reclaim them:
    ///
    /// - `vsc-<basename>-<sha256>[-features|-uid]` — the reference's `getFolderImageName`,
    ///   which deacon shares for its Compose Feature image and its `updateRemoteUserUID`
    ///   image (#265, #1044, #1082);
    /// - `<basename>_devcontainer-<service>` — what Compose names a `build:` service's image
    ///   in the project both CLIs derive from the workspace (#997), plus any image, dangling
    ///   or not, carrying that project's `com.docker.compose.project` label (an image a later
    ///   build re-tagged away from is still this workspace's);
    /// - `deacon-devcontainer-features:<workspaceHash>` — deacon's single-container Feature
    ///   image, keyed on a hash of the workspace path, found through the label on deacon's
    ///   container.
    ///
    /// **Scoped to THIS workspace, never a prune** (#442): sibling cases run concurrently,
    /// and every name above is unique to a workspace by construction. Base images a fixture
    /// pulls (`alpine:3.19`, `debian:…`) carry no workspace name and are never selected.
    ///
    /// - every image deacon built for the workspace, by its `org.deacon.localFolder` label —
    ///   the one handle on `deacon-build:<hash>`, whose name is keyed on the configuration
    ///   hash or on the built image's own ID and never on the workspace (it used to leak
    ///   about two tags per run of `image_building_cases_reclaim_every_image_either_side_builds`).
    ///   Removed by image ID, which takes every tag on it. The label is part of the image
    ///   configuration, so two workspaces building the same content get two image IDs: an
    ///   image carrying THIS workspace's label is never a concurrent sibling's, where a
    ///   content-keyed tag could be.
    fn sweep_workspace_images(&self, deacon_workspace_hashes: &[String]) {
        let Some(marker) = self
            .workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let mut refs: Vec<String> = Vec::new();

        let list = std::process::Command::new("docker")
            .args([
                "images",
                "-a",
                "--no-trunc",
                "--format",
                "{{.Repository}}:{{.Tag}}\t{{.ID}}",
            ])
            .output();
        if let Ok(out) = list {
            if out.status.success() {
                refs.extend(workspace_image_refs(
                    &String::from_utf8_lossy(&out.stdout),
                    &marker,
                    deacon_workspace_hashes,
                ));
            }
        }

        let project = marker.to_ascii_lowercase();
        for project in [format!("{project}_devcontainer"), project] {
            let list = std::process::Command::new("docker")
                .args([
                    "images",
                    "-a",
                    "-q",
                    "--no-trunc",
                    "--filter",
                    &format!("label=com.docker.compose.project={project}"),
                ])
                .output();
            let Ok(out) = list else { continue };
            if out.status.success() {
                refs.extend(
                    String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(str::to_string),
                );
            }
        }

        refs.extend(self.deacon_labelled_image_ids());

        let mut seen = std::collections::BTreeSet::new();
        refs.retain(|r| seen.insert(r.clone()));
        if refs.is_empty() {
            return;
        }
        // Two passes: on the legacy builder an image cannot be removed by ID while a child
        // image still exists, and the listing gives no parent-first order. A tag removal never
        // has that dependency, and the second pass picks up whatever the first could not.
        for _ in 0..2 {
            let _ = std::process::Command::new("docker")
                .arg("rmi")
                .arg("-f")
                .args(&refs)
                .output();
            refs.retain(|r| {
                std::process::Command::new("docker")
                    .args(["image", "inspect", r])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
            });
            if refs.is_empty() {
                return;
            }
        }
    }

    /// The IDs of the images deacon built for this workspace or a folder inside it, by their
    /// `org.deacon.localFolder` label (see [`labelled_image_ids`]). Best-effort: an empty
    /// list when Docker cannot answer.
    fn deacon_labelled_image_ids(&self) -> Vec<String> {
        let Ok(out) = std::process::Command::new("docker")
            .args([
                "images",
                "-a",
                "-q",
                "--no-trunc",
                "--filter",
                &format!("label={DEACON_IMAGE_LOCAL_FOLDER_LABEL}"),
            ])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let mut ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return Vec::new();
        }
        let Ok(inspect) = std::process::Command::new("docker")
            .args(["image", "inspect", "--format"])
            .arg(format!(
                "{{{{.Id}}}}\t{{{{index .Config.Labels \"{DEACON_IMAGE_LOCAL_FOLDER_LABEL}\"}}}}"
            ))
            .args(&ids)
            .output()
        else {
            return Vec::new();
        };
        // `image inspect` exits non-zero when ANY id vanished meanwhile (a sibling's sweep),
        // and still prints the rest, so the output is read either way.
        labelled_image_ids(
            &String::from_utf8_lossy(&inspect.stdout),
            &crate::normalize::path_spellings(&self.workspace),
        )
    }

    /// Remove every network and volume whose name carries this workspace's unique basename
    /// — the Compose resources the reference side leaves behind (see `reclaim`).
    ///
    /// Best-effort and never panics, like the rest of `reclaim`. Networks go first: a volume
    /// removal does not depend on a network, but a network removal fails while a container
    /// still attaches to it, and the container sweep has already run by this point.
    fn sweep_compose_leftovers(&self) {
        let Some(marker) = self
            .workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        for kind in ["network", "volume"] {
            let list = std::process::Command::new("docker")
                .args([kind, "ls", "--format", "{{.Name}}"])
                .output();
            let Ok(out) = list else { continue };
            if !out.status.success() {
                continue;
            }
            let listing = String::from_utf8_lossy(&out.stdout);
            for name in compose_leftovers(&listing, &marker) {
                remove_docker_resource_with_retry(kind, name, kind == "volume");
            }
        }
    }

    /// Remove every CONTAINER whose name carries this workspace's unique basename — the
    /// Compose containers the reference side creates, which the label sweep cannot see
    /// (#442).
    ///
    /// Only the PRIMARY container of a devcontainer Compose project carries
    /// `devcontainer.local_folder`; a sidecar service's container
    /// (`<project>-<service>-1`) carries Compose's own labels and nothing of ours, so the
    /// only handle on it is its NAME — which embeds the project, which embeds this
    /// workspace's basename, unique by construction (FR-037). Without this sweep a
    /// surviving sidecar pins its network's endpoints and the network removal below fails
    /// on every retry: the permanent-leak shape two nightlies reproduced after the settle
    /// window and the removal retry had both landed.
    fn sweep_containers_by_name_marker(&self) {
        let Some(marker) = self
            .workspace
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        let list = std::process::Command::new("docker")
            .args(["ps", "-aq", "--filter", &format!("name={marker}")])
            .output();
        let Ok(out) = list else { return };
        if !out.status.success() {
            return;
        }
        for id in String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", id])
                .output();
        }
    }
}

/// Remove a network/volume, retrying briefly on failure (#442's persistent half).
///
/// `docker rm -f <container>` returns before the daemon has detached the container's
/// endpoints, so a `network rm` issued right after the container sweep can fail with
/// "active endpoints" — and a swallowed single-shot failure is a PERMANENT leak: the
/// workspace directory is gone by the next observation, so the orphaned network survives
/// every later sweep keyed on it and eventually exhausts the daemon's address pools.
/// Bounded (a few attempts over ~5s), checks between attempts whether the resource is
/// already gone (an "rm" of a nonexistent name also fails, and retrying THAT would turn
/// the common already-clean path into a five-second stall), and never panics — this runs
/// on the RAII drop path, unwind included.
fn remove_docker_resource_with_retry(kind: &str, name: &str, force: bool) {
    for attempt in 0..5u64 {
        if attempt > 0 {
            // Only worth waiting if the resource still exists; a failed `rm` of a name
            // the daemon no longer knows is success in different clothes.
            let exists = std::process::Command::new("docker")
                .args([kind, "inspect", name])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !exists {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500 * attempt));
        }
        let mut cmd = std::process::Command::new("docker");
        cmd.arg(kind).arg("rm");
        if force {
            cmd.arg("-f");
        }
        if let Ok(out) = cmd.arg(name).output() {
            if out.status.success() {
                return;
            }
        }
    }
}

/// The names in a `docker <network|volume> ls` listing that belong to a Compose project
/// rooted in the workspace whose directory basename is `marker`.
///
/// Split out from the sweep so the SELECTION is testable without a daemon: matching too
/// widely here would delete a concurrent case's live resources, and matching too narrowly
/// restores the leak. Compose names every resource `<project>_<resource>`, and the
/// workspace basename is unique per run, so containment is both sufficient and safe.
///
/// **Matched case-INSENSITIVELY, which is not a nicety.** A Compose project name is
/// lowercased, and `tempfile` mixes case in its suffix (`deacon-conf-6HzJJt` becomes
/// project `deacon-conf-6hzjjt`), so an exact match silently selects nothing and leaves the
/// leak exactly where it was — with a sweep in place that looks like it is working.
fn compose_leftovers<'a>(listing: &'a str, marker: &str) -> Vec<&'a str> {
    let marker = marker.to_ascii_lowercase();
    listing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && l.to_ascii_lowercase().contains(&marker))
        .collect()
}

/// The image references in a `docker images --format '{{.Repository}}:{{.Tag}}\t{{.ID}}'`
/// listing that the workspace whose directory basename is `marker` built (see
/// `DockerWorkspace::sweep_workspace_images`).
///
/// Split out, like [`compose_leftovers`], so the SELECTION is testable without a daemon:
/// too wide deletes a concurrent case's image or a fixture's pulled base, too narrow is the
/// leak. A repository matches when it contains the basename as a whole segment —
/// case-insensitively, for Compose's lowercased project (#442), and followed by an end or a
/// non-alphanumeric character, so workspace `…-1` never claims workspace `…-12`'s image.
/// A `<none>` tag is referenced by image ID, since `repo:<none>` names nothing.
fn workspace_image_refs(
    listing: &str,
    marker: &str,
    deacon_workspace_hashes: &[String],
) -> Vec<String> {
    let marker = marker.to_ascii_lowercase();
    let features: Vec<String> = deacon_workspace_hashes
        .iter()
        .map(|h| format!("deacon-devcontainer-features:{h}"))
        .collect();
    listing
        .lines()
        .filter_map(|line| {
            let (reference, id) = line.trim().split_once('\t')?;
            let (repo, tag) = reference.rsplit_once(':')?;
            let ours = names_workspace(&repo.to_ascii_lowercase(), &marker)
                || features.iter().any(|f| f == reference);
            ours.then(|| {
                if tag == "<none>" {
                    id.trim().to_string()
                } else {
                    reference.to_string()
                }
            })
        })
        .collect()
}

/// The label deacon puts on every image it builds, naming the workspace folder it built it
/// for (`deacon_core::container::LABEL_IMAGE_LOCAL_FOLDER`; spelled out here because the
/// harness does not link deacon-core's runtime, and guarded against drift by a test).
pub const DEACON_IMAGE_LOCAL_FOLDER_LABEL: &str = "org.deacon.localFolder";

/// The image IDs in `inspected` — `<id>\t<org.deacon.localFolder value>` lines — whose
/// label names the workspace in any of its `spellings` (`normalize::path_spellings`: the
/// path as created, and its canonical forms), or a folder inside it: a case may point
/// `--workspace-folder` at a subdirectory of its workspace.
///
/// A sibling workspace whose path merely EXTENDS this one (`…-1` vs `…-12`) is not inside
/// it, so the match requires a separator after the prefix.
fn labelled_image_ids(inspected: &str, spellings: &[String]) -> Vec<String> {
    inspected
        .lines()
        .filter_map(|line| {
            let (id, folder) = line.trim_end_matches('\r').split_once('\t')?;
            let folder = folder.trim();
            let ours = spellings.iter().filter(|s| !s.is_empty()).any(|s| {
                folder == s
                    || folder
                        .strip_prefix(s.as_str())
                        .is_some_and(|rest| rest.starts_with(['/', '\\']))
            });
            ours.then(|| id.trim().to_string())
        })
        .collect()
}

/// Whether `name` contains `marker` followed by an end or a non-alphanumeric character.
fn names_workspace(name: &str, marker: &str) -> bool {
    if marker.is_empty() {
        return false;
    }
    name.match_indices(marker).any(|(at, m)| {
        name[at + m.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
    })
}

impl Drop for DockerWorkspace {
    fn drop(&mut self) {
        // RAII guarantee: reclaim on success AND on unwind (panic / early return). The
        // TempDir field drops after this, removing the workspace directory (FR-039).
        self.reclaim();
    }
}

/// Recursively copy `src`'s contents into `dst` (creating `dst`), preserving the tree.
fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod fixture_integrity_tests {
    use super::FixtureIntegrity;

    fn fixture_root(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        dir
    }

    #[test]
    fn an_untouched_tree_reports_nothing() {
        let root = fixture_root(&[("fx-a/.devcontainer/devcontainer.json", "{}")]);
        let guard = FixtureIntegrity::capture(root.path(), &["fx-a".to_string()]).unwrap();
        assert!(guard.verify().unwrap().is_none());
    }

    #[test]
    fn a_new_file_is_caught() {
        // The exact shape of #680: a `build` that got past a policy gate left a
        // `devcontainer-lock.json` in the committed fixture.
        let root = fixture_root(&[("fx-a/.devcontainer/devcontainer.json", "{}")]);
        let guard = FixtureIntegrity::capture(root.path(), &["fx-a".to_string()]).unwrap();
        std::fs::write(
            root.path()
                .join("fx-a/.devcontainer/devcontainer-lock.json"),
            "{}",
        )
        .unwrap();
        let problem = guard
            .verify()
            .unwrap()
            .expect("a written file must be reported");
        assert!(problem.contains("fx-a"), "must name the fixture: {problem}");
        assert!(
            problem.contains("caseHash"),
            "must say why it matters beyond a dirty tree: {problem}"
        );
    }

    #[test]
    fn an_edited_file_is_caught() {
        // Content, not just presence — a rewritten config changes `fixtureHash` too.
        let root = fixture_root(&[("fx-a/.devcontainer/devcontainer.json", "{}")]);
        let guard = FixtureIntegrity::capture(root.path(), &["fx-a".to_string()]).unwrap();
        std::fs::write(
            root.path().join("fx-a/.devcontainer/devcontainer.json"),
            r#"{"image":"alpine"}"#,
        )
        .unwrap();
        assert!(guard.verify().unwrap().is_some());
    }

    #[test]
    fn a_fixture_that_does_not_exist_is_left_to_the_materialize_step() {
        // Capture must not fail here: `materialize` reports a missing fixture as
        // `FixtureMissing` with the path, which is a better diagnostic than anything
        // this guard could produce.
        let root = fixture_root(&[("fx-a/.devcontainer/devcontainer.json", "{}")]);
        let guard = FixtureIntegrity::capture(root.path(), &["fx-absent".to_string()]).unwrap();
        assert!(guard.verify().unwrap().is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_are_collision_resistant() {
        let a = DockerWorkspace::new(None).expect("workspace a");
        let b = DockerWorkspace::new(None).expect("workspace b");
        assert_ne!(a.run_id(), b.run_id(), "concurrent run ids must differ");
        assert_ne!(a.path(), b.path(), "temp workspaces must be distinct");
        // Names derived from run ids are also distinct.
        assert_ne!(a.resource_name("net"), b.resource_name("net"));
    }

    /// The attribution record a leak guard reads lists every workspace this process
    /// created, filesystem-only ones included, by the exact path the case runs in.
    #[test]
    fn workspaces_created_records_each_new_workspace() {
        let a = DockerWorkspace::new(None).expect("workspace a");
        let b = DockerWorkspace::new_filesystem_only().expect("workspace b");
        let created = workspaces_created();
        for ws in [&a, &b] {
            assert!(
                created.iter().any(|p| p == ws.path()),
                "{} missing from {created:?}",
                ws.path().display()
            );
        }
    }

    /// BOTH CLIs name a Compose project for the workspace DIRECTORY,
    /// `<basename>_devcontainer` (deacon since #997), so both are reclaimed by this one
    /// name marker; a sibling workspace's resources are not touched.
    #[test]
    fn compose_leftovers_select_this_workspace_only() {
        let listing = "\
bridge
deacon-conf-aaaaaa_devcontainer_default
deacon-conf-bbbbbb_devcontainer_default
deacon-conf-aaaaaa_devcontainer_app-data
unrelated_default
host

";
        let mine = compose_leftovers(listing, "deacon-conf-aaaaaa");
        assert_eq!(
            mine,
            vec![
                "deacon-conf-aaaaaa_devcontainer_default",
                "deacon-conf-aaaaaa_devcontainer_app-data",
            ],
            "this workspace's project resources are selected"
        );
        assert!(
            !mine.iter().any(|n| n.contains("bbbbbb")),
            "a concurrent workspace's live resources must never be swept (FR-037)"
        );
        assert!(
            compose_leftovers(listing, "deacon-conf-zzzzzz").is_empty(),
            "a workspace that created no Compose project sweeps nothing"
        );
        // The workspace directory keeps `tempfile`'s mixed-case suffix; the Compose project
        // derived from it is lowercased. An exact match here selects NOTHING and leaves the
        // leak in place behind a sweep that appears to work.
        assert_eq!(
            compose_leftovers(listing, "deacon-conf-AAAAAA").len(),
            2,
            "the project name is lowercased; the workspace basename is not"
        );
    }

    /// deacon's `deacon-build:<hash>` is found by its `org.deacon.localFolder` label, not its
    /// name: this workspace's images (in either spelling, or built for a folder inside it)
    /// are selected, and a sibling whose path merely extends this one's is not.
    #[test]
    fn labelled_image_ids_select_this_workspaces_images_only() {
        let inspected = "\
sha256:01\t/tmp/deacon-conf-ab12cd-3
sha256:02\t/private/tmp/deacon-conf-ab12cd-3
sha256:03\t/tmp/deacon-conf-ab12cd-3/sub
sha256:04\t/tmp/deacon-conf-ab12cd-31
sha256:05\t/tmp/deacon-conf-zz99yy-3
sha256:06\t
sha256:07\tC:\\tmp\\deacon-conf-ab12cd-3\\sub\r
";
        let spellings = vec![
            "/private/tmp/deacon-conf-ab12cd-3".to_string(),
            "/tmp/deacon-conf-ab12cd-3".to_string(),
            r"C:\tmp\deacon-conf-ab12cd-3".to_string(),
        ];
        assert_eq!(
            labelled_image_ids(inspected, &spellings),
            vec!["sha256:01", "sha256:02", "sha256:03", "sha256:07"],
        );
        assert!(
            labelled_image_ids(inspected, &[String::new()]).is_empty(),
            "an empty spelling must not match every image"
        );
    }

    #[test]
    fn workspace_image_refs_select_this_workspaces_built_images_only() {
        let listing = "\
vsc-deacon-conf-ab12cd-3-0f1e2d-uid:latest\tsha256:01
vsc-deacon-conf-ab12cd-3-0f1e2d-features:latest\tsha256:02
vsc-deacon-conf-ab12cd-3-0f1e2d:latest\tsha256:03
deacon-conf-ab12cd-3_devcontainer-app:latest\tsha256:04
vsc-deacon-conf-ab12cd-3-0f1e2d:<none>\tsha256:05
vsc-deacon-conf-ab12cd-31-99aa-uid:latest\tsha256:06
vsc-deacon-conf-zz99yy-3-0f1e2d-uid:latest\tsha256:07
deacon-devcontainer-features:1a2b3c4d\tsha256:08
deacon-devcontainer-features:ffffffff\tsha256:09
deacon-build:0123456789ab\tsha256:10
alpine:3.19\tsha256:11
<none>:<none>\tsha256:12
";
        let refs = workspace_image_refs(listing, "deacon-conf-AB12cd-3", &["1a2b3c4d".into()]);
        assert_eq!(
            refs,
            [
                "vsc-deacon-conf-ab12cd-3-0f1e2d-uid:latest",
                "vsc-deacon-conf-ab12cd-3-0f1e2d-features:latest",
                "vsc-deacon-conf-ab12cd-3-0f1e2d:latest",
                "deacon-conf-ab12cd-3_devcontainer-app:latest",
                "sha256:05",
                "deacon-devcontainer-features:1a2b3c4d",
            ],
            "a sibling workspace (`-31`, `zz99yy`), another workspace's Feature image, the \
             content-keyed `deacon-build` tag and a pulled base must all be left alone"
        );
    }

    #[test]
    fn materialize_copies_the_fixture_tree() {
        let fixture = tempfile::tempdir().expect("fixture");
        std::fs::create_dir_all(fixture.path().join(".devcontainer")).unwrap();
        std::fs::write(fixture.path().join(".devcontainer/devcontainer.json"), "{}").unwrap();
        let ws = DockerWorkspace::new(None).expect("workspace");
        ws.materialize(fixture.path()).expect("materialize");
        assert!(ws.path().join(".devcontainer/devcontainer.json").is_file());
    }

    #[test]
    fn tempdir_is_removed_on_drop() {
        let path = {
            let ws = DockerWorkspace::new(None).expect("workspace");
            ws.path().to_path_buf()
        };
        assert!(!path.exists(), "the temp workspace is removed on drop");
    }

    /// #721: the two sides must not share a TMPDIR, or one side's scratch files
    /// become the other's inputs. The concrete cost was the reference CLI staging
    /// its generated Dockerfile under a `Date.now()`-keyed shared path and a
    /// sibling invocation overwriting it.
    #[test]
    fn side_tmpdirs_are_private_per_side_and_per_case() {
        let a = DockerWorkspace::new_filesystem_only().unwrap();
        let b = DockerWorkspace::new_filesystem_only().unwrap();

        let a_deacon = a.side_tmpdir("deacon").unwrap();
        let a_oracle = a.side_tmpdir("oracle").unwrap();
        let b_oracle = b.side_tmpdir("oracle").unwrap();

        assert!(
            a_deacon.is_dir(),
            "the directory is created, not just named"
        );
        assert!(a_oracle.is_dir());
        assert_ne!(a_deacon, a_oracle, "the two SIDES of one case must differ");
        assert_ne!(a_oracle, b_oracle, "the same side of two CASES must differ");

        // A sibling of the workspace, never inside it: the workspace is a docker
        // build context, and a temp tree within it would be uploaded with every
        // build and change what the CLI sees.
        assert!(
            !a_deacon.starts_with(a.path()),
            "the side tmpdir must not live inside the build context ({} is under {})",
            a_deacon.display(),
            a.path().display()
        );
    }

    /// Repeated calls are the same directory — the runner asks once per operation,
    /// and a fresh directory each time would strand whatever the previous operation
    /// of the same case left for itself.
    #[test]
    fn side_tmpdir_is_stable_across_calls() {
        let ws = DockerWorkspace::new_filesystem_only().unwrap();
        assert_eq!(
            ws.side_tmpdir("oracle").unwrap(),
            ws.side_tmpdir("oracle").unwrap()
        );
    }

    /// It goes away with the case, like everything else the workspace owns.
    #[test]
    fn side_tmpdir_is_reclaimed_with_the_workspace() {
        let path = {
            let ws = DockerWorkspace::new_filesystem_only().unwrap();
            ws.side_tmpdir("oracle").unwrap()
        };
        assert!(!path.exists(), "the side tmpdir is removed on drop");
    }
}

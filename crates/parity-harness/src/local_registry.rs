//! The case-local OCI registry: Feature (and Template) fixtures served over plain HTTP on
//! loopback.
//!
//! **Why it exists** (#882). `deacon up` on a workspace whose container already exists
//! rebuilt the image before looking the container up; the reference CLI looks up first and
//! builds only when there is no container. The suite's repeat-`up` cases used a bare image
//! with no Features, so there was nothing to build and the defect was invisible. A case that
//! declares Features served from HERE has something a second `up` must not rebuild — and
//! with [`crate::model::Operation::stop_registry_before`] the registry is gone by then, so a
//! second `up` that fetches or builds Features FAILS while one that reattaches succeeds.
//!
//! It also pins a second behavior: a registry on `localhost` is reached over plain HTTP. The
//! reference CLI decides the scheme from the host (`localhost` → `http`, anything else →
//! `https`); measured against the pinned oracle, its log reads `Sending as plain HTTP
//! request` for every request to this registry.
//!
//! **What it is.** A read-only, unauthenticated subset of the OCI distribution API — exactly
//! what a Feature pull needs and nothing else:
//!
//! - `GET|HEAD /v2/` → `200 {}`
//! - `GET|HEAD /v2/<name>/manifests/<tag-or-digest>`
//! - `GET|HEAD /v2/<name>/blobs/<digest>`
//! - `GET|HEAD /v2/<name>/tags/list`
//! - `404` for anything else, `405` for any other method.
//!
//! Content is packaged from Feature directories in the fixture tree into the devcontainers
//! OCI shape ([`package_feature`]): one layer of `application/vnd.devcontainers.layer.v1+tar`
//! — an uncompressed, DETERMINISTIC tar (mtime 0, uid/gid 0, no owner names, entries sorted)
//! — a `{}` config of `application/vnd.devcontainers`, and an OCI image manifest carrying the
//! Feature's `devcontainer-feature.json` as the `dev.containers.metadata` annotation. Each
//! Feature is tagged with its version, its major, its major.minor, and `latest`. A Template
//! (`localRegistry.templates`, #899) is packaged the same way from its
//! `devcontainer-template.json`, which is how `templates publish` ships one.
//!
//! **Why hand-rolled.** The harness already owns everything else it needs (`sha2`, `tar`,
//! `serde_json`); a web framework would add a dependency tree to answer four GET routes. The
//! server is std-only and runs on its OWN threads rather than on the caller's tokio runtime:
//! the parity drivers run on a current-thread runtime and shell out through blocking probes,
//! and a registry that only made progress while the executor happened to be polled would
//! stall a CLI mid-pull for reasons that have nothing to do with the CLI.
//!
//! **Stopping means refusing.** [`LocalRegistry::stop`] closes the listening sockets AND
//! shuts down every live connection, then joins every thread before returning — so a
//! client holding a pooled keep-alive connection cannot be served after the stop, and a
//! connection attempt is refused rather than left to hang in a backlog nobody accepts from.
//! [`LocalRegistry::ensure_serving`] re-binds the SAME port, which is what lets both sides
//! of a live-differential see an identical `localhost:<port>` even when the first side
//! stopped the registry partway through.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::model::LocalRegistryDeclaration;

/// The token a case writes wherever it means "this case's registry": in an operation's
/// `argv` and `env` values, and in any file of its materialized workspace copy. Resolves to
/// `localhost:<port>`.
pub const REGISTRY_TOKEN: &str = "${REGISTRY}";

/// What the normalizer rewrites the resolved registry host to, so evidence is stable across
/// runs (the port is ephemeral) and an assertion can name `<REGISTRY>/feat/x:1`.
pub const REGISTRY_NORMALIZED: &str = "<REGISTRY>";

/// The manifest media type every Feature manifest is served as.
pub const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
/// The config media type of a devcontainers Feature artifact.
pub const CONFIG_MEDIA_TYPE: &str = "application/vnd.devcontainers";
/// The layer media type of a devcontainers Feature artifact.
pub const LAYER_MEDIA_TYPE: &str = "application/vnd.devcontainers.layer.v1+tar";
/// The annotation carrying the Feature's `devcontainer-feature.json`.
pub const METADATA_ANNOTATION: &str = "dev.containers.metadata";
/// The layer annotation naming the archive.
pub const TITLE_ANNOTATION: &str = "org.opencontainers.image.title";

/// How long the accept loop sleeps between polls of its non-blocking listeners, and the read
/// timeout a connection thread re-checks the stop flag on. Bounds how long `stop` waits.
const POLL: Duration = Duration::from_millis(5);
const READ_TIMEOUT: Duration = Duration::from_millis(100);
/// The largest request head accepted; nothing a registry client sends comes close.
const MAX_HEAD: usize = 64 * 1024;
/// How many times an ephemeral allocation is retried when the IPv6 twin of a fresh IPv4
/// port turns out to be taken.
const BIND_ATTEMPTS: usize = 16;

/// `sha256:<hex>` over `bytes` — the OCI content-digest spelling.
pub fn sha256_digest(bytes: &[u8]) -> String {
    let digest = Sha256::new().chain_update(bytes).finalize();
    let mut out = String::with_capacity(71);
    out.push_str("sha256:");
    for b in digest.iter() {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// One Feature directory packaged into the devcontainers OCI shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagedFeature {
    /// The Feature's `id`, from its `devcontainer-feature.json`.
    pub id: String,
    /// The Feature's full `version` (`X.Y.Z`).
    pub version: String,
    /// The tags it is published under: major, major.minor, full version, `latest`.
    pub tags: Vec<String>,
    /// The uncompressed, deterministic layer tar.
    pub layer: Vec<u8>,
    pub layer_digest: String,
    /// The config blob (`{}`).
    pub config: Vec<u8>,
    pub config_digest: String,
    /// The serialized OCI manifest.
    pub manifest: Vec<u8>,
    pub manifest_digest: String,
}

/// Package the Feature directory `dir` (a `devcontainer-feature.json` plus `install.sh` and
/// whatever else it ships) into a [`PackagedFeature`].
///
/// Fails, naming the problem, when the directory has no readable `devcontainer-feature.json`,
/// when that document lacks a string `id`, or when its `version` is not a plain `X.Y.Z` — the
/// version is what the tags are derived from, and a Feature published under tags nobody can
/// predict is a case that cannot be written.
pub fn package_feature(dir: &Path) -> Result<PackagedFeature, String> {
    package_artifact(dir, "feature")
}

/// Package the Template directory `dir` (a `devcontainer-template.json` plus the files it
/// scaffolds) into the same OCI shape as a Feature, which is how `devcontainer templates
/// publish` ships one: one layer, a `{}` config, and the template's metadata as the
/// `dev.containers.metadata` annotation (#899). Same refusals as [`package_feature`].
pub fn package_template(dir: &Path) -> Result<PackagedFeature, String> {
    package_artifact(dir, "template")
}

/// [`package_feature`] / [`package_template`]: `kind` names the metadata document
/// (`devcontainer-<kind>.json`) and the layer's title annotation.
fn package_artifact(dir: &Path, kind: &str) -> Result<PackagedFeature, String> {
    let meta_path = dir.join(format!("devcontainer-{kind}.json"));
    let raw = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("cannot read {}: {e}", meta_path.display()))?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is not JSON: {e}", meta_path.display()))?;
    let id = meta
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{} declares no string `id`", meta_path.display()))?
        .to_string();
    let version = meta
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{} declares no string `version`", meta_path.display()))?
        .to_string();
    let parts: Vec<&str> = version.split('.').collect();
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 3 || !parts.iter().all(|p| numeric(p)) {
        return Err(format!(
            "{} declares version {version:?}; the local registry derives its tags from a plain \
             `X.Y.Z`",
            meta_path.display()
        ));
    }
    let tags = vec![
        parts[0].to_string(),
        format!("{}.{}", parts[0], parts[1]),
        version.clone(),
        "latest".to_string(),
    ];

    let layer =
        feature_layer_tar(dir).map_err(|e| format!("cannot package {}: {e}", dir.display()))?;
    let layer_digest = sha256_digest(&layer);
    let config = b"{}".to_vec();
    let config_digest = sha256_digest(&config);
    let metadata = serde_json::to_string(&meta)
        .map_err(|e| format!("cannot re-serialize {}: {e}", meta_path.display()))?;
    let manifest_doc = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST_MEDIA_TYPE,
        "config": {
            "mediaType": CONFIG_MEDIA_TYPE,
            "digest": config_digest,
            "size": config.len(),
        },
        "layers": [{
            "mediaType": LAYER_MEDIA_TYPE,
            "digest": layer_digest,
            "size": layer.len(),
            "annotations": { TITLE_ANNOTATION: format!("devcontainer-{kind}-{id}.tgz") },
        }],
        "annotations": { METADATA_ANNOTATION: metadata },
    });
    let manifest = serde_json::to_vec(&manifest_doc)
        .map_err(|e| format!("cannot serialize the manifest for {}: {e}", dir.display()))?;
    let manifest_digest = sha256_digest(&manifest);
    Ok(PackagedFeature {
        id,
        version,
        tags,
        layer,
        layer_digest,
        config,
        config_digest,
        manifest,
        manifest_digest,
    })
}

/// The uncompressed layer tar for the Feature directory `dir`, byte-identical for identical
/// directory CONTENTS regardless of when, where or by whom the tree was checked out.
///
/// Every entry is `./<relative path>` with mtime 0, uid/gid 0 and empty owner names, in
/// sorted path order. The mode is derived from the NAME rather than read from disk — `0755`
/// for `*.sh` and directories, `0644` otherwise — because the executable bit is exactly the
/// kind of checkout detail (a Windows clone, `core.fileMode=false`) that would otherwise make
/// two packagings of one fixture differ.
pub fn feature_layer_tar(dir: &Path) -> std::io::Result<Vec<u8>> {
    let mut entries: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    collect_entries(dir, dir, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut builder = tar::Builder::new(Vec::new());
    for (rel, data) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("")?;
        header.set_groupname("")?;
        let (name, bytes) = match data {
            Some(bytes) => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(if rel.ends_with(".sh") { 0o755 } else { 0o644 });
                (format!("./{rel}"), bytes)
            }
            None => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                (format!("./{rel}/"), Vec::new())
            }
        };
        header.set_size(bytes.len() as u64);
        // Written into the raw name field rather than through `set_path`, which normalizes
        // the `./` prefix away; `devcontainer features package` writes `./`-relative entries,
        // and this is the shape both CLIs see from a real registry.
        let field = &mut header
            .as_ustar_mut()
            .ok_or_else(|| std::io::Error::other("ustar"))?
            .name;
        if name.len() > field.len() {
            return Err(std::io::Error::other(format!(
                "{name} is longer than a ustar name field ({} bytes)",
                field.len()
            )));
        }
        field.fill(0);
        field[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        builder.append(&header, bytes.as_slice())?;
    }
    builder.into_inner()
}

/// Every file (`Some(bytes)`) and subdirectory (`None`) under `dir`, relative to `base`
/// with `/` separators. Symlinks are followed: fixtures are trusted, committed input.
fn collect_entries(
    base: &Path,
    dir: &Path,
    out: &mut Vec<(String, Option<Vec<u8>>)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let rel = path
            .strip_prefix(base)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if std::fs::metadata(&path)?.is_dir() {
            out.push((rel, None));
            collect_entries(base, &path, out)?;
        } else {
            out.push((rel, Some(std::fs::read(&path)?)));
        }
    }
    Ok(())
}

/// Whether `name` is a valid OCI repository name (distribution-spec `<name>` grammar).
pub fn valid_repository_name(name: &str) -> bool {
    static RE: std::sync::OnceLock<Option<regex::Regex>> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"^[a-z0-9]+(?:(?:\.|_|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:\.|_|__|-+)[a-z0-9]+)*)*$",
        )
        .ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(name))
}

/// The authoring errors in a `localRegistry` declaration, one message each — empty when it
/// is well-formed. Checked at load time (`Registry::load`) so a mistake surfaces in every
/// lane, not only where a daemon and an oracle exist.
pub fn validate_declaration(decl: &LocalRegistryDeclaration) -> Vec<String> {
    let mut errors = Vec::new();
    if decl.features.is_empty() && decl.templates.is_empty() {
        errors.push(
            "`localRegistry.features` and `localRegistry.templates` are both empty — a \
             registry that publishes nothing gives no operation anything to fetch"
                .to_string(),
        );
    }
    let mut repositories_seen = std::collections::BTreeSet::new();
    for (field, entries) in [("features", &decl.features), ("templates", &decl.templates)] {
        for (repository, rel) in entries {
            if !repositories_seen.insert(repository) {
                errors.push(format!(
                    "`localRegistry.{field}` names repository {repository:?}, which another \
                     entry already publishes"
                ));
            }
            if !valid_repository_name(repository) {
                errors.push(format!(
                    "`localRegistry.{field}` names repository {repository:?}, which is not a \
                     valid OCI repository name (lowercase path components such as \
                     `feat/marker`)"
                ));
            }
            if let Err(problem) = fixture_relative_components(rel) {
                errors.push(format!(
                    "`localRegistry.{field}.{repository}` is {rel:?}: {problem}"
                ));
            }
        }
    }
    errors
}

/// The fixture ids a declaration publishes from — the first component of each path — sorted
/// and de-duplicated. These feed `caseHash` and the fixture-integrity guard exactly like an
/// operation's fixtures, because their bytes are an input the CLI receives.
pub fn declaration_fixture_ids(decl: &LocalRegistryDeclaration) -> Vec<String> {
    let mut ids: Vec<String> = decl
        .features
        .values()
        .chain(decl.templates.values())
        .filter_map(|rel| fixture_relative_components(rel).ok())
        .filter_map(|parts| parts.first().cloned())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Split a fixtures-root-relative path into its components, refusing anything that could
/// leave the fixture tree: an empty path, an absolute one, a `..`, or a backslash (a
/// Windows-only separator that would make the path mean different things per platform).
fn fixture_relative_components(rel: &str) -> Result<Vec<String>, &'static str> {
    if rel.is_empty() {
        return Err("a fixture-relative path must not be empty");
    }
    if rel.contains('\\') {
        return Err("use `/` separators — a backslash means different things per platform");
    }
    let path = Path::new(rel);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => {
                return Err(
                    "must be relative to the fixtures root and stay inside it (no leading `/`, \
                     no `..`)",
                );
            }
        }
    }
    if parts.is_empty() {
        return Err("names no fixture");
    }
    Ok(parts)
}

/// Packages one fixture directory ([`package_feature`] or [`package_template`]).
type Packager = fn(&Path) -> Result<PackagedFeature, String>;

/// One repository's content: tags to manifest digests, manifests by digest, blobs by digest.
#[derive(Debug, Default, Clone)]
struct Repository {
    tags: BTreeMap<String, String>,
    manifests: BTreeMap<String, Vec<u8>>,
    blobs: BTreeMap<String, Vec<u8>>,
}

/// Everything a [`LocalRegistry`] serves. Immutable once the registry starts.
#[derive(Debug, Default, Clone)]
pub struct RegistryContent {
    repositories: BTreeMap<String, Repository>,
}

impl RegistryContent {
    /// Publish `feature` under `repository` with all of its tags.
    pub fn publish(&mut self, repository: &str, feature: &PackagedFeature) {
        let repo = self.repositories.entry(repository.to_string()).or_default();
        for tag in &feature.tags {
            repo.tags
                .insert(tag.clone(), feature.manifest_digest.clone());
        }
        repo.manifests
            .insert(feature.manifest_digest.clone(), feature.manifest.clone());
        repo.blobs
            .insert(feature.layer_digest.clone(), feature.layer.clone());
        repo.blobs
            .insert(feature.config_digest.clone(), feature.config.clone());
    }

    /// Package and publish every Feature a case's declaration names, rooting each path at
    /// `fixtures_root`. BLOCKING filesystem work; async callers offload it.
    pub fn from_declaration(
        decl: &LocalRegistryDeclaration,
        fixtures_root: &Path,
    ) -> Result<RegistryContent, String> {
        let problems = validate_declaration(decl);
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        let mut content = RegistryContent::default();
        let packagers: [(&str, &BTreeMap<String, String>, Packager); 2] = [
            ("features", &decl.features, package_feature),
            ("templates", &decl.templates, package_template),
        ];
        for (field, entries, package) in packagers {
            for (repository, rel) in entries {
                let dir = fixtures_root.join(rel);
                if !dir.is_dir() {
                    return Err(format!(
                        "`localRegistry.{field}.{repository}` names {}, which is not a directory",
                        dir.display()
                    ));
                }
                let artifact = package(&dir)?;
                content.publish(repository, &artifact);
            }
        }
        Ok(content)
    }

    /// Route one request — the pure half of the server, so it is testable without a socket.
    fn route(&self, method: &str, target: &str) -> Response {
        if method != "GET" && method != "HEAD" {
            return Response::error(405, "Method Not Allowed", "UNSUPPORTED", method);
        }
        let path = target.split(['?', '#']).next().unwrap_or("");
        if path == "/v2/" || path == "/v2" {
            return Response::ok("application/json", None, b"{}".to_vec());
        }
        let Some(rest) = path.strip_prefix("/v2/") else {
            return Response::not_found(path);
        };
        let mut parts = rest.rsplitn(3, '/');
        let (Some(reference), Some(kind), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Response::not_found(path);
        };
        let Some(repo) = self.repositories.get(name) else {
            return Response::error(404, "Not Found", "NAME_UNKNOWN", name);
        };
        match (kind, reference) {
            ("tags", "list") => {
                let doc = serde_json::json!({
                    "name": name,
                    "tags": repo.tags.keys().collect::<Vec<_>>(),
                });
                Response::ok(
                    "application/json",
                    None,
                    serde_json::to_vec(&doc).unwrap_or_default(),
                )
            }
            ("manifests", reference) => {
                let digest = if reference.contains(':') {
                    Some(reference.to_string())
                } else {
                    repo.tags.get(reference).cloned()
                };
                match digest.and_then(|d| repo.manifests.get(&d).map(|m| (d, m.clone()))) {
                    Some((digest, body)) => Response::ok(MANIFEST_MEDIA_TYPE, Some(digest), body),
                    None => Response::error(404, "Not Found", "MANIFEST_UNKNOWN", reference),
                }
            }
            ("blobs", digest) => match repo.blobs.get(digest) {
                Some(body) => Response::ok(
                    "application/octet-stream",
                    Some(digest.to_string()),
                    body.clone(),
                ),
                None => Response::error(404, "Not Found", "BLOB_UNKNOWN", digest),
            },
            _ => Response::not_found(path),
        }
    }
}

/// A routed response.
#[derive(Debug)]
struct Response {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    digest: Option<String>,
    body: Vec<u8>,
}

impl Response {
    fn ok(content_type: &'static str, digest: Option<String>, body: Vec<u8>) -> Response {
        Response {
            status: 200,
            reason: "OK",
            content_type,
            digest,
            body,
        }
    }

    fn error(status: u16, reason: &'static str, code: &str, detail: &str) -> Response {
        let doc = serde_json::json!({ "errors": [{ "code": code, "message": detail }] });
        Response {
            status,
            reason,
            content_type: "application/json",
            digest: None,
            body: serde_json::to_vec(&doc).unwrap_or_default(),
        }
    }

    fn not_found(path: &str) -> Response {
        Response::error(404, "Not Found", "NOT_FOUND", path)
    }
}

/// Lock a mutex, recovering the data from a poisoned one: every value guarded here stays
/// consistent across a panicking holder (a list of handles, a log), and a registry that
/// could no longer be stopped because some thread panicked would leak a listening port.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Every live connection: a clone of its socket (so `stop` can sever it) and its thread.
type Connections = Arc<Mutex<Vec<(TcpStream, JoinHandle<()>)>>>;

/// The live half of a serving registry: what `stop` must tear down.
struct Serving {
    stop: Arc<AtomicBool>,
    accept: JoinHandle<()>,
    connections: Connections,
}

/// A running (or stopped, and re-startable) case-local registry on `localhost:<port>`.
///
/// The port is allocated once, at [`start`](Self::start), and kept for the registry's life:
/// [`ensure_serving`](Self::ensure_serving) re-binds the same port after a
/// [`stop`](Self::stop). Dropping the registry stops it.
pub struct LocalRegistry {
    content: Arc<RegistryContent>,
    port: u16,
    serving: Mutex<Option<Serving>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for LocalRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalRegistry")
            .field("port", &self.port)
            .field("serving", &self.is_serving())
            .finish()
    }
}

impl LocalRegistry {
    /// Bind an ephemeral loopback port (IPv4, and IPv6 too when the host has it — `localhost`
    /// may resolve to either) and start serving `content`.
    pub fn start(content: RegistryContent) -> std::io::Result<LocalRegistry> {
        let (listeners, port) = bind_ephemeral()?;
        let registry = LocalRegistry {
            content: Arc::new(content),
            port,
            serving: Mutex::new(None),
            log: Arc::new(Mutex::new(Vec::new())),
        };
        *lock(&registry.serving) = Some(registry.spawn(listeners)?);
        Ok(registry)
    }

    /// The port this registry owns.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The host a case addresses it by: `localhost:<port>` — what `${REGISTRY}` resolves to.
    pub fn host(&self) -> String {
        format!("localhost:{}", self.port)
    }

    /// Whether the registry is currently accepting connections.
    pub fn is_serving(&self) -> bool {
        lock(&self.serving).is_some()
    }

    /// Every request served so far, as `METHOD target` lines in arrival order.
    pub fn requests(&self) -> Vec<String> {
        lock(&self.log).clone()
    }

    /// Stop serving: close the listeners, shut down every live connection, and join every
    /// thread before returning, so nothing can be served after this returns. Idempotent.
    pub fn stop(&self) {
        let Some(serving) = lock(&self.serving).take() else {
            return;
        };
        serving.stop.store(true, Ordering::SeqCst);
        // The accept thread owns the listeners and drops them on exit: once joined, the
        // port refuses connections.
        let _ = serving.accept.join();
        let connections = std::mem::take(&mut *lock(&serving.connections));
        for (stream, _) in &connections {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        for (_, handle) in connections {
            let _ = handle.join();
        }
    }

    /// Serve again if stopped, on the SAME port. A no-op while serving. Fails when the port
    /// was taken in the meantime — reported, never papered over with a different port,
    /// because the case's workspace and argv already name this one.
    pub fn ensure_serving(&self) -> std::io::Result<()> {
        let mut serving = lock(&self.serving);
        if serving.is_some() {
            return Ok(());
        }
        let listeners = bind_port(self.port)?;
        *serving = Some(self.spawn(listeners)?);
        Ok(())
    }

    fn spawn(&self, listeners: Vec<TcpListener>) -> std::io::Result<Serving> {
        for l in &listeners {
            l.set_nonblocking(true)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let connections: Connections = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let stop = Arc::clone(&stop);
            let connections = Arc::clone(&connections);
            let content = Arc::clone(&self.content);
            let log = Arc::clone(&self.log);
            std::thread::Builder::new()
                .name(format!("local-registry-{}", self.port))
                .spawn(move || accept_loop(listeners, stop, connections, content, log))?
        };
        Ok(Serving {
            stop,
            accept,
            connections,
        })
    }
}

impl Drop for LocalRegistry {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Bind a fresh ephemeral port on loopback, retrying when the IPv6 twin is taken.
fn bind_ephemeral() -> std::io::Result<(Vec<TcpListener>, u16)> {
    let mut last = None;
    for _ in 0..BIND_ATTEMPTS {
        let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let port = v4.local_addr()?.port();
        match bind_v6(port) {
            Ok(v6) => return Ok((std::iter::once(v4).chain(v6).collect(), port)),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no loopback port could be allocated")))
}

/// Bind exactly `port` on loopback (IPv4, plus IPv6 where available).
fn bind_port(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    Ok(std::iter::once(v4).chain(bind_v6(port)?).collect())
}

/// The IPv6 loopback listener for `port`: `Ok(None)` when the host has no IPv6 loopback (a
/// client cannot reach `::1` there either), an error only when the port is TAKEN on `::1`.
fn bind_v6(port: u16) -> std::io::Result<Option<TcpListener>> {
    match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
        Ok(l) => Ok(Some(l)),
        Err(e) if e.kind() == ErrorKind::AddrInUse => Err(e),
        Err(_) => Ok(None),
    }
}

fn accept_loop(
    listeners: Vec<TcpListener>,
    stop: Arc<AtomicBool>,
    connections: Connections,
    content: Arc<RegistryContent>,
    log: Arc<Mutex<Vec<String>>>,
) {
    while !stop.load(Ordering::SeqCst) {
        let mut accepted = false;
        for listener in &listeners {
            let Ok((stream, _)) = listener.accept() else {
                continue;
            };
            accepted = true;
            // An accepted socket inherits O_NONBLOCK on some platforms; this one blocks with
            // a read timeout instead.
            let Ok(handle_stream) = stream.try_clone() else {
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
            let stop = Arc::clone(&stop);
            let content = Arc::clone(&content);
            let log = Arc::clone(&log);
            if let Ok(handle) = std::thread::Builder::new()
                .name("local-registry-conn".to_string())
                .spawn(move || {
                    // The accept loop keeps a clone of this socket (so `stop` can sever it),
                    // which keeps the descriptor open after this thread drops its own: shut
                    // it down explicitly, or a `Connection: close` client never sees EOF.
                    let closer = stream.try_clone();
                    serve_connection(stream, &stop, &content, &log);
                    if let Ok(closer) = closer {
                        let _ = closer.shutdown(std::net::Shutdown::Both);
                    }
                })
            {
                lock(&connections).push((handle_stream, handle));
            }
        }
        if !accepted {
            std::thread::sleep(POLL);
        }
    }
    // `listeners` drops here: the port now refuses connections.
}

/// Serve requests on one keep-alive connection until the client closes it, asks for
/// `Connection: close`, sends something unparseable, or the registry stops.
fn serve_connection(
    mut stream: TcpStream,
    stop: &AtomicBool,
    content: &RegistryContent,
    log: &Mutex<Vec<String>>,
) {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let head_end = loop {
            // A request line starts with an uppercase method. Anything else — above all the
            // `0x16` of a TLS ClientHello from a client that chose `https` for this host —
            // gets the `400` a real plain-HTTP registry sends, so such a client fails FAST
            // with a protocol error instead of waiting out its timeout for a ServerHello
            // that never comes (measured: 3 × 10 s retries per operation otherwise).
            if buf.first().is_some_and(|b| !b.is_ascii_uppercase()) {
                let _ = stream.write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\n\
                      Content-Length: 48\r\nConnection: close\r\n\r\n\
                      Client sent a non-HTTP request to an HTTP server",
                );
                lock(log).push("<non-HTTP request refused with 400>".to_string());
                return;
            }
            if let Some(i) = find_head_end(&buf) {
                break i;
            }
            if buf.len() > MAX_HEAD || stop.load(Ordering::SeqCst) {
                return;
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let mut request_line = lines.next().unwrap_or("").split_whitespace();
        let (Some(method), Some(target), version) = (
            request_line.next(),
            request_line.next(),
            request_line.next().unwrap_or("HTTP/1.0"),
        ) else {
            return;
        };
        let mut keep_alive = version == "HTTP/1.1";
        let mut body_len = 0usize;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("connection") {
                if value.eq_ignore_ascii_case("close") {
                    keep_alive = false;
                } else if value.eq_ignore_ascii_case("keep-alive") {
                    keep_alive = true;
                }
            } else if name.eq_ignore_ascii_case("content-length") {
                body_len = value.parse().unwrap_or(0);
            }
        }
        // Discard any request body (a GET/HEAD client sends none; be robust anyway).
        let consumed = head_end + 4 + body_len;
        while buf.len() < consumed {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let mut chunk = [0u8; 4096];
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return,
            }
        }
        buf.drain(..consumed);
        if stop.load(Ordering::SeqCst) {
            return;
        }
        lock(log).push(format!("{method} {target}"));

        let response = content.route(method, target);
        let mut out = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Docker-Distribution-API-Version: registry/2.0\r\n",
            response.status,
            response.reason,
            response.content_type,
            response.body.len()
        );
        if let Some(digest) = &response.digest {
            out.push_str(&format!("Docker-Content-Digest: {digest}\r\n"));
        }
        out.push_str(if keep_alive {
            "Connection: keep-alive\r\n\r\n"
        } else {
            "Connection: close\r\n\r\n"
        });
        let mut bytes = out.into_bytes();
        if method != "HEAD" {
            bytes.extend_from_slice(&response.body);
        }
        if stream
            .write_all(&bytes)
            .and_then(|()| stream.flush())
            .is_err()
            || !keep_alive
        {
            return;
        }
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Replace [`REGISTRY_TOKEN`] with `host` in every UTF-8 file under `root` that contains it,
/// returning the workspace-relative paths rewritten (sorted). Non-UTF-8 files are left alone:
/// a token cannot appear in one as text anyway, and rewriting bytes we cannot read as text
/// could corrupt a binary fixture.
///
/// Applied to a case's materialized workspace COPY only, never to `parity/fixtures/` — the
/// fixture-integrity guard is what proves that.
pub fn substitute_in_tree(root: &Path, host: &str) -> std::io::Result<Vec<String>> {
    let mut rewritten = Vec::new();
    for path in files_containing_token(root)? {
        let text = std::fs::read_to_string(&path)?;
        std::fs::write(&path, text.replace(REGISTRY_TOKEN, host))?;
        rewritten.push(
            path.strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/"),
        );
    }
    rewritten.sort();
    Ok(rewritten)
}

/// Every UTF-8 file under `root` whose text contains [`REGISTRY_TOKEN`].
pub fn files_containing_token(root: &Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let ty = entry.file_type()?;
            if ty.is_dir() {
                stack.push(path);
            } else if ty.is_file() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if text.contains(REGISTRY_TOKEN) {
                        out.push(path);
                    }
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feature_dir(version: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("devcontainer-feature.json"),
            format!(r#"{{"id": "marker", "version": "{version}", "name": "Marker"}}"#),
        )
        .expect("write feature json");
        std::fs::write(dir.path().join("install.sh"), "#!/bin/sh\necho hi\n").expect("write sh");
        dir
    }

    #[test]
    fn tags_follow_the_version() {
        let dir = feature_dir("2.3.4");
        let f = package_feature(dir.path()).expect("package");
        assert_eq!(f.tags, ["2", "2.3", "2.3.4", "latest"]);
        assert_eq!(f.id, "marker");
    }

    /// A Template is packaged from `devcontainer-template.json`, in the same shape, and its
    /// layer carries the scaffolded tree (#899).
    #[test]
    fn a_template_is_packaged_from_its_own_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("devcontainer-template.json"),
            r#"{"id": "minimal", "version": "1.2.0", "options": {}}"#,
        )
        .expect("write");
        std::fs::create_dir(dir.path().join(".devcontainer")).expect("mkdir");
        std::fs::write(dir.path().join(".devcontainer/devcontainer.json"), "{}\n").expect("write");
        let t = package_template(dir.path()).expect("package");
        assert_eq!(t.id, "minimal");
        assert_eq!(t.tags, ["1", "1.2", "1.2.0", "latest"]);
        let m: serde_json::Value = serde_json::from_slice(&t.manifest).expect("json");
        assert_eq!(
            m["layers"][0]["annotations"][TITLE_ANNOTATION],
            "devcontainer-template-minimal.tgz"
        );
        let mut names = Vec::new();
        let mut archive = tar::Archive::new(t.layer.as_slice());
        for entry in archive.entries().expect("entries") {
            let entry = entry.expect("entry");
            names.push(String::from_utf8_lossy(&entry.path_bytes()).into_owned());
        }
        assert!(
            names.contains(&"./.devcontainer/devcontainer.json".to_string()),
            "{names:?}"
        );
        // A directory with only a Feature's metadata is not a Template.
        let feature = feature_dir("1.0.0");
        assert!(package_template(feature.path()).is_err());
    }

    #[test]
    fn a_non_semver_version_is_refused() {
        let dir = feature_dir("1.0");
        let err = package_feature(dir.path()).expect_err("must refuse");
        assert!(err.contains("X.Y.Z"), "{err}");
    }

    #[test]
    fn the_manifest_has_the_devcontainers_shape() {
        let dir = feature_dir("1.0.0");
        let f = package_feature(dir.path()).expect("package");
        let m: serde_json::Value = serde_json::from_slice(&f.manifest).expect("json");
        assert_eq!(m["mediaType"], MANIFEST_MEDIA_TYPE);
        assert_eq!(m["config"]["mediaType"], CONFIG_MEDIA_TYPE);
        assert_eq!(m["config"]["digest"], sha256_digest(b"{}"));
        assert_eq!(m["layers"][0]["mediaType"], LAYER_MEDIA_TYPE);
        assert_eq!(m["layers"][0]["digest"], f.layer_digest);
        assert_eq!(m["layers"][0]["size"], f.layer.len());
        assert_eq!(
            m["layers"][0]["annotations"][TITLE_ANNOTATION],
            "devcontainer-feature-marker.tgz"
        );
        let meta: serde_json::Value =
            serde_json::from_str(m["annotations"][METADATA_ANNOTATION].as_str().expect("str"))
                .expect("metadata json");
        assert_eq!(meta["id"], "marker");
        assert_eq!(f.manifest_digest, sha256_digest(&f.manifest));
    }

    #[test]
    fn routes_answer_the_distribution_subset() {
        let dir = feature_dir("1.0.0");
        let f = package_feature(dir.path()).expect("package");
        let mut c = RegistryContent::default();
        c.publish("feat/marker", &f);

        let r = c.route("GET", "/v2/");
        assert_eq!((r.status, r.body.as_slice()), (200, b"{}".as_slice()));
        let r = c.route("GET", "/v2/feat/marker/manifests/1");
        assert_eq!(r.status, 200);
        assert_eq!(r.content_type, MANIFEST_MEDIA_TYPE);
        assert_eq!(r.digest.as_deref(), Some(f.manifest_digest.as_str()));
        let r = c.route(
            "HEAD",
            &format!("/v2/feat/marker/manifests/{}", f.manifest_digest),
        );
        assert_eq!(r.status, 200);
        let r = c.route("GET", &format!("/v2/feat/marker/blobs/{}", f.layer_digest));
        assert_eq!((r.status, r.body.len()), (200, f.layer.len()));
        let r = c.route("GET", "/v2/feat/marker/tags/list?n=10");
        let tags: serde_json::Value = serde_json::from_slice(&r.body).expect("json");
        assert_eq!(
            tags["tags"],
            serde_json::json!(["1", "1.0", "1.0.0", "latest"])
        );
        assert_eq!(c.route("GET", "/v2/feat/other/manifests/1").status, 404);
        assert_eq!(c.route("GET", "/v2/feat/marker/manifests/9").status, 404);
        assert_eq!(
            c.route("GET", "/v2/feat/marker/blobs/sha256:00").status,
            404
        );
        assert_eq!(c.route("GET", "/nope").status, 404);
        assert_eq!(c.route("PUT", "/v2/feat/marker/manifests/1").status, 405);
    }

    #[test]
    fn declarations_are_validated() {
        let mut decl = LocalRegistryDeclaration::default();
        assert!(
            !validate_declaration(&decl).is_empty(),
            "empty must be refused"
        );
        decl.features
            .insert("feat/marker".into(), "fx-a/features/marker".into());
        assert!(validate_declaration(&decl).is_empty());
        assert_eq!(declaration_fixture_ids(&decl), ["fx-a"]);
        for bad_path in ["", "/abs", "fx-a/../x", "..", "fx\\a"] {
            let mut d = LocalRegistryDeclaration::default();
            d.features.insert("feat/marker".into(), bad_path.into());
            assert!(
                !validate_declaration(&d).is_empty(),
                "{bad_path:?} must be refused"
            );
        }
        // A templates-only declaration is well-formed, and its fixture feeds the hash.
        let mut templates_only = LocalRegistryDeclaration::default();
        templates_only
            .templates
            .insert("tmpl/minimal".into(), "fx-t/template".into());
        assert!(validate_declaration(&templates_only).is_empty());
        assert_eq!(declaration_fixture_ids(&templates_only), ["fx-t"]);
        // One repository cannot be published twice.
        let mut twice = templates_only.clone();
        twice
            .features
            .insert("tmpl/minimal".into(), "fx-a/features/marker".into());
        assert!(
            !validate_declaration(&twice).is_empty(),
            "a repository published by both maps must be refused"
        );
        for bad_name in ["Feat/x", "feat//x", "/feat", "feat/", "localhost:5000/x"] {
            let mut d = LocalRegistryDeclaration::default();
            d.features.insert(bad_name.into(), "fx-a".into());
            assert!(
                !validate_declaration(&d).is_empty(),
                "{bad_name:?} must be refused"
            );
        }
    }
}

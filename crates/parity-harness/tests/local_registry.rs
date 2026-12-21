//! The case-local OCI registry (#882), demonstrated end to end against real sockets and the
//! real runner — never asserted by inspection.
//!
//! - the registry serves a Feature a client can PULL: manifest by tag → layer blob →
//!   untarred bytes identical to the fixture directory;
//! - the layer is byte-identical across two packagings, even of two checkouts whose mtimes
//!   and modes differ;
//! - `stop` makes the endpoint REFUSE connections (and severs a live keep-alive one), and
//!   `ensure_serving` brings it back on the same port;
//! - `${REGISTRY}` reaches the workspace COPY and argv, never the committed fixture;
//! - `stopRegistryBefore` is what makes a later operation fail — removing the flag makes the
//!   same case pass the other way — and a live-differential's second side gets the registry
//!   back on the same port.
//!
//! Hermetic apart from loopback: no Docker, no oracle, no network. The runner-level legs
//! drive a `bash` stub (it speaks HTTP through `/dev/tcp`), so they are Unix-only.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use parity_harness::local_registry::{
    LAYER_MEDIA_TYPE, LocalRegistry, MANIFEST_MEDIA_TYPE, RegistryContent, feature_layer_tar,
    package_feature, sha256_digest,
};
use parity_harness::model::LocalRegistryDeclaration;

/// A minimal HTTP/1.1 response.
struct Reply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// Issue one `Connection: close` request to `127.0.0.1:port` and read the whole reply.
fn http(port: u16, method: &str, path: &str) -> std::io::Result<Reply> {
    let mut s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .expect("a status line");
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    Ok(Reply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    })
}

/// Write a Feature directory: metadata, an install script, and a nested file.
fn write_feature(dir: &Path) {
    std::fs::create_dir_all(dir.join("lib")).expect("mkdir");
    std::fs::write(
        dir.join("devcontainer-feature.json"),
        r#"{"id": "marker", "version": "1.0.0", "name": "Marker"}"#,
    )
    .expect("write metadata");
    std::fs::write(
        dir.join("install.sh"),
        "#!/bin/sh\necho marked > /marker.txt\n",
    )
    .expect("write install.sh");
    std::fs::write(dir.join("lib/helper.txt"), "helper\n").expect("write helper");
}

/// Every file under `dir` as (relative path, bytes).
fn files_of(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p
                    .strip_prefix(dir)
                    .expect("under dir")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, std::fs::read(&p).expect("read"));
            }
        }
    }
    out
}

fn registry_for(feature_dir: &Path) -> LocalRegistry {
    let mut content = RegistryContent::default();
    content.publish(
        "feat/marker",
        &package_feature(feature_dir).expect("package"),
    );
    LocalRegistry::start(content).expect("start")
}

#[test]
fn the_registry_serves_a_pullable_feature() {
    let src = tempfile::tempdir().expect("tempdir");
    write_feature(src.path());
    let registry = registry_for(src.path());
    let port = registry.port();
    assert_eq!(registry.host(), format!("localhost:{port}"));

    let base = http(port, "GET", "/v2/").expect("GET /v2/");
    assert_eq!(base.status, 200);

    // Manifest by TAG, as a client resolving `feat/marker:1` asks for it.
    let manifest = http(port, "GET", "/v2/feat/marker/manifests/1").expect("manifest");
    assert_eq!(manifest.status, 200);
    assert_eq!(manifest.headers["content-type"], MANIFEST_MEDIA_TYPE);
    assert_eq!(
        manifest.headers["docker-content-digest"],
        sha256_digest(&manifest.body),
        "the advertised digest must be the digest of the bytes served"
    );
    let doc: serde_json::Value = serde_json::from_slice(&manifest.body).expect("manifest json");
    let layer = &doc["layers"][0];
    assert_eq!(layer["mediaType"], LAYER_MEDIA_TYPE);
    let layer_digest = layer["digest"].as_str().expect("layer digest");

    // The same manifest by DIGEST, and HEAD answering without a body.
    let by_digest = http(
        port,
        "GET",
        &format!(
            "/v2/feat/marker/manifests/{}",
            manifest.headers["docker-content-digest"]
        ),
    )
    .expect("manifest by digest");
    assert_eq!(by_digest.body, manifest.body);
    let head = http(port, "HEAD", "/v2/feat/marker/manifests/1.0.0").expect("HEAD");
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty(), "HEAD carries no body");
    assert_eq!(
        head.headers["content-length"],
        manifest.body.len().to_string()
    );

    // Blob → untar → identical to the fixture directory.
    let blob = http(
        port,
        "GET",
        &format!("/v2/feat/marker/blobs/{layer_digest}"),
    )
    .expect("blob");
    assert_eq!(blob.status, 200);
    assert_eq!(sha256_digest(&blob.body), layer_digest);
    assert_eq!(layer["size"], blob.body.len());
    let mut unpacked = BTreeMap::new();
    let mut archive = tar::Archive::new(blob.body.as_slice());
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let header = entry.header().clone();
        assert_eq!(header.mtime().expect("mtime"), 0);
        assert_eq!(
            (header.uid().expect("uid"), header.gid().expect("gid")),
            (0, 0)
        );
        // The RAW name — `entry.path()` normalizes a leading `./` away.
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        assert!(path.starts_with("./"), "entries are `./`-relative: {path}");
        if header.entry_type().is_file() {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).expect("read entry");
            unpacked.insert(path.trim_start_matches("./").to_string(), bytes);
        }
    }
    assert_eq!(unpacked, files_of(src.path()));

    let tags = http(port, "GET", "/v2/feat/marker/tags/list").expect("tags");
    let tags: serde_json::Value = serde_json::from_slice(&tags.body).expect("tags json");
    assert_eq!(
        tags["tags"],
        serde_json::json!(["1", "1.0", "1.0.0", "latest"])
    );

    assert_eq!(
        http(port, "GET", "/v2/feat/nope/manifests/1")
            .unwrap()
            .status,
        404
    );
    assert_eq!(
        http(port, "GET", "/v2/feat/marker/manifests/2")
            .unwrap()
            .status,
        404
    );
    assert!(
        registry
            .requests()
            .contains(&"GET /v2/feat/marker/manifests/1".to_string()),
        "the request log records what was served: {:?}",
        registry.requests()
    );
}

#[test]
fn the_layer_is_byte_identical_across_packagings() {
    let a = tempfile::tempdir().expect("tempdir");
    write_feature(a.path());
    let first = feature_layer_tar(a.path()).expect("tar");
    assert_eq!(
        first,
        feature_layer_tar(a.path()).expect("tar"),
        "same tree twice"
    );

    // A second checkout of the same content, written later and with different modes: the
    // layer must not see either.
    std::thread::sleep(Duration::from_millis(1100));
    let b = tempfile::tempdir().expect("tempdir");
    write_feature(b.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            b.path().join("install.sh"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod");
    }
    assert_eq!(first, feature_layer_tar(b.path()).expect("tar"));
    assert_eq!(
        package_feature(a.path()).expect("a").manifest,
        package_feature(b.path()).expect("b").manifest,
        "and so is the manifest that names it"
    );

    // Break it and watch it change: one byte of content must move the layer.
    std::fs::write(b.path().join("lib/helper.txt"), "helper!\n").expect("edit");
    assert_ne!(first, feature_layer_tar(b.path()).expect("tar"));
}

#[test]
fn a_stopped_registry_refuses_and_restarts_on_the_same_port() {
    let src = tempfile::tempdir().expect("tempdir");
    write_feature(src.path());
    let registry = registry_for(src.path());
    let port = registry.port();

    // A keep-alive connection opened while serving — the shape a pooled client holds.
    let mut pooled = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    pooled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    write!(
        pooled,
        "GET /v2/ HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: keep-alive\r\n\r\n"
    )
    .expect("write");
    let mut first = [0u8; 15];
    pooled.read_exact(&mut first).expect("read status");
    assert_eq!(&first, b"HTTP/1.1 200 OK");

    registry.stop();
    assert!(!registry.is_serving());
    // Windows reports a refused loopback connect only after retrying the SYN for about
    // two seconds, so a 2 s bound expired first there and read as `TimedOut`. The bound
    // is generous so the assertion stays on the claim: a stopped registry REFUSES.
    let refused = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(10),
    );
    assert_eq!(
        refused
            .expect_err("a stopped registry must refuse, not accept")
            .kind(),
        std::io::ErrorKind::ConnectionRefused,
    );
    // The pooled connection was severed rather than left able to fetch.
    let _ = write!(
        pooled,
        "GET /v2/feat/marker/manifests/1 HTTP/1.1\r\nHost: x\r\n\r\n"
    );
    let mut rest = Vec::new();
    let _ = pooled.read_to_end(&mut rest);
    assert!(
        !String::from_utf8_lossy(&rest).contains(MANIFEST_MEDIA_TYPE),
        "a connection opened before the stop must not be served after it"
    );

    registry.stop(); // idempotent
    registry.ensure_serving().expect("re-serve");
    registry.ensure_serving().expect("a no-op while serving");
    assert_eq!(registry.port(), port, "the port is the registry's for life");
    assert_eq!(
        http(port, "GET", "/v2/feat/marker/manifests/1")
            .unwrap()
            .status,
        200
    );

    drop(registry);
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "dropping the registry stops it"
    );
}

#[test]
fn a_tls_client_is_refused_fast_not_left_waiting() {
    // A client that picks `https` for this host sends a ClientHello. A plain-HTTP server
    // must answer `400` and close, as a real one does, so the client fails on a protocol
    // error at once instead of waiting out its timeout.
    let src = tempfile::tempdir().expect("tempdir");
    write_feature(src.path());
    let registry = registry_for(src.path());
    let mut s = TcpStream::connect(("127.0.0.1", registry.port())).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    s.write_all(&[0x16, 0x03, 0x01, 0x00, 0x2a, 0x01])
        .expect("write");
    let mut reply = Vec::new();
    s.read_to_end(&mut reply)
        .expect("the server closes rather than hangs");
    assert!(
        reply.starts_with(b"HTTP/1.1 400 Bad Request"),
        "{}",
        String::from_utf8_lossy(&reply)
    );
}

#[test]
fn content_from_a_declaration_names_what_is_wrong() {
    let root = tempfile::tempdir().expect("tempdir");
    write_feature(&root.path().join("fx-feat/marker"));
    let mut decl = LocalRegistryDeclaration::default();
    decl.features
        .insert("feat/marker".into(), "fx-feat/marker".into());
    RegistryContent::from_declaration(&decl, root.path()).expect("a real Feature packages");

    decl.features
        .insert("feat/missing".into(), "fx-feat/absent".into());
    let err = RegistryContent::from_declaration(&decl, root.path()).expect_err("missing dir");
    assert!(
        err.contains("feat/missing") && err.contains("not a directory"),
        "{err}"
    );
}

/// The runner-level legs: a `bash` stub plays the CLI, so these need a Unix host.
#[cfg(unix)]
mod runner {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use parity_harness::HarnessError;
    use parity_harness::evidence::Outcome;
    use parity_harness::model::TestCase;
    use parity_harness::oracle::{OracleSource, VerifiedOracle};
    use parity_harness::runner::{RunConfig, run_case};

    /// The CLI stand-in. argv: `<subcommand> --workspace-folder <ws> --registry <host>`.
    /// Prints the workspace's `devcontainer.json`, then fetches the Feature manifest from
    /// the registry it was told about and prints the status line; exits 7 when the
    /// registry refuses the connection — i.e. when a Feature fetch would fail.
    const STUB: &str = r#"#!/usr/bin/env bash
ws="$3"; host="$5"; port="${host##*:}"
cat "$ws/.devcontainer/devcontainer.json"
echo
if exec 3<>"/dev/tcp/127.0.0.1/$port"; then
  printf 'GET /v2/feat/marker/manifests/1 HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n' "$host" >&3
  head -n1 <&3 | tr -d '\r'
  exit 0
fi
exit 7
"#;

    struct Fixture {
        root: tempfile::TempDir,
        fixtures: PathBuf,
        report: tempfile::TempDir,
        stub: PathBuf,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().expect("tempdir");
        let ws = root.path().join("fixtures/fx-ws/.devcontainer");
        std::fs::create_dir_all(&ws).expect("mkdir");
        std::fs::write(
            ws.join("devcontainer.json"),
            r#"{"image": "alpine:3.19", "features": {"${REGISTRY}/feat/marker:1": {}}}"#,
        )
        .expect("write config");
        super::write_feature(&root.path().join("fixtures/fx-feat/marker"));
        let stub = root.path().join("cli-stub");
        std::fs::write(&stub, STUB).expect("write stub");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Fixture {
            fixtures: root.path().join("fixtures"),
            root,
            report: tempfile::tempdir().expect("report dir"),
            stub,
        }
    }

    fn case(oracle_type: &str, stop_on_second: bool) -> TestCase {
        let doc = serde_json::json!({
            "id": "case-local-registry-probe",
            "behaviors": ["bhv-probe"],
            "oracleType": oracle_type,
            "localRegistry": { "features": { "feat/marker": "fx-feat/marker" } },
            "operations": [
                { "id": "op-1", "subcommand": "up", "fixtures": ["fx-ws"],
                  "argv": ["--workspace-folder", "${WORKSPACE}", "--registry", "${REGISTRY}"] },
                { "id": "op-2", "subcommand": "up", "stopRegistryBefore": stop_on_second,
                  "argv": ["--workspace-folder", "${WORKSPACE}", "--registry", "${REGISTRY}"] }
            ],
            "expected": [
                { "channel": "chan-exit-code", "operation": "op-1",
                  "assertion": { "equals": 0 } },
                { "channel": "chan-stdout", "operation": "op-1",
                  "assertion": { "contains": "\"<REGISTRY>/feat/marker:1\"" } },
                { "channel": "chan-stdout", "operation": "op-1",
                  "assertion": { "contains": "HTTP/1.1 200 OK" } },
                { "channel": "chan-exit-code", "operation": "op-2",
                  "assertion": { "equals": 7 } }
            ]
        });
        serde_json::from_value(doc).expect("a well-formed case")
    }

    fn cfg<'a>(f: &'a Fixture, oracle: Option<&'a VerifiedOracle>) -> RunConfig<'a> {
        RunConfig {
            deacon_path: &f.stub,
            oracle,
            fixtures_root: &f.fixtures,
            report_root: f.report.path(),
        }
    }

    fn committed_config(f: &Fixture) -> String {
        std::fs::read_to_string(
            f.root
                .path()
                .join("fixtures/fx-ws/.devcontainer/devcontainer.json"),
        )
        .expect("read committed config")
    }

    fn raw_stdout(report: &Path, op: &str, prefix: &str) -> String {
        let p = report.join(format!(
            "raw/conformance_runner/case-local-registry-probe__{op}/{prefix}.stdout"
        ));
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    #[tokio::test]
    async fn the_token_reaches_the_copy_and_the_stop_makes_the_fetch_fail() {
        let f = fixture();
        let verdict = run_case(&case("spec-expectation", true), &cfg(&f, None))
            .await
            .expect("the case runs");
        assert_eq!(
            verdict.overall,
            Outcome::Agree,
            "op-1 fetches through the substituted host; op-2 runs after the stop and is \
             refused: {:#?}",
            verdict.channels
        );
        // The CLI saw a real host, in the copy AND in argv; the evidence was normalized.
        let raw = raw_stdout(f.report.path(), "op-1", "deacon");
        assert!(
            raw.contains("\"localhost:") && !raw.contains("${REGISTRY}"),
            "the workspace copy carries the resolved host: {raw}"
        );
        // ...and the committed fixture still carries the token.
        assert!(committed_config(&f).contains("${REGISTRY}/feat/marker:1"));
    }

    #[tokio::test]
    async fn without_the_stop_the_same_case_fails() {
        // Perturb the INPUT: drop `stopRegistryBefore` and the second fetch succeeds, so the
        // assertion that it fails must now be violated. This is what proves the flag — not
        // some other failure — is what op-2 measures.
        let f = fixture();
        let verdict = run_case(&case("spec-expectation", false), &cfg(&f, None))
            .await
            .expect("the case runs");
        assert_eq!(verdict.overall, Outcome::Diverge, "{:#?}", verdict.channels);
        // Verdicts come back in declaration order; only the fourth (op-2's exit code)
        // may diverge.
        let diverging: Vec<_> = verdict
            .channels
            .iter()
            .enumerate()
            .filter(|(_, c)| c.outcome != Outcome::Agree)
            .map(|(i, c)| (i, c.channel.as_str()))
            .collect();
        assert_eq!(diverging, [(3, "chan-exit-code")]);
    }

    #[tokio::test]
    async fn a_differential_gives_the_second_side_the_registry_back_on_the_same_port() {
        // The deacon side stops the registry before its op-2. If the reference side did
        // NOT get it back, its op-1 would exit 7 and diverge; if it got it back on another
        // port, the two sides' raw outputs would name different hosts.
        let f = fixture();
        let oracle = VerifiedOracle {
            path: f.stub.clone(),
            source: OracleSource::Override,
            version: "0.0.0-stub".to_string(),
        };
        let verdict = run_case(&case("live-differential", true), &cfg(&f, Some(&oracle)))
            .await
            .expect("the case runs");
        assert_eq!(verdict.overall, Outcome::Agree, "{:#?}", verdict.channels);
        let host_in = |s: &str| {
            s.split('"')
                .find(|t| t.starts_with("localhost:"))
                .map(|t| t.split('/').next().unwrap_or(t).to_string())
        };
        let deacon = host_in(&raw_stdout(f.report.path(), "op-1", "deacon"));
        let oracle = host_in(&raw_stdout(f.report.path(), "op-1", "oracle"));
        assert!(deacon.is_some());
        assert_eq!(deacon, oracle, "both sides address one registry");
        assert!(committed_config(&f).contains("${REGISTRY}"));
    }

    #[tokio::test]
    async fn a_declared_feature_that_does_not_package_fails_loud() {
        let f = fixture();
        std::fs::remove_file(
            f.root
                .path()
                .join("fixtures/fx-feat/marker/devcontainer-feature.json"),
        )
        .expect("remove metadata");
        let err = run_case(&case("spec-expectation", true), &cfg(&f, None))
            .await
            .expect_err("a registry that cannot serve what it declares must not run the case");
        assert!(
            matches!(err, HarnessError::LocalRegistry { .. }),
            "expected a LocalRegistry error, got {err:?}"
        );
        assert!(
            err.to_string().contains("devcontainer-feature.json"),
            "{err}"
        );
    }
}

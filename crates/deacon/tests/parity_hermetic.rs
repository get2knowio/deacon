//! The HERMETIC parity lane: `spec-expectation` cases in the config-only resource
//! groups. No Docker daemon, no pinned oracle, no network — and since #544 the last of
//! those is ENFORCED by [`hermetic_lane_runs_without_a_network`], not merely promised
//! here.
//!
//! These cases compare deacon against an assertion DECLARED in the record, so nothing
//! external has to exist for them to mean something. That is what makes them the one
//! parity lane that can gate every pull request, in every profile.
//!
//! **A registry is a prerequisite like any other.** `driver::lane_of` used to derive a
//! lane from `oracleType` and `resourceGroup` alone — an axis encoding the reference and
//! the daemon, on which "reaches `ghcr.io`" could not be said. Six cases that resolve OCI
//! Features at case time therefore sat here, in the lane whose promise is no network,
//! passing only because CI had some (#544). A case declares `needsRegistry` and lands in
//! `parity_registry` instead; nothing about what such a case ASSERTS changed in the move,
//! and nothing about it should — re-laning is a laning change, not a coverage change.
//!
//! **Every platform CI runs, and the case data is what earned that** (#441). The lane was
//! gated to Linux because its records pinned LINUX-MEASURED output rather than deacon's
//! behavior: `case-doctor-structured-*` asserted `host_os.name: "linux"` — the RUNNER's
//! operating system, which deacon does not choose — and a `templates apply` case pinned a
//! POSIX file mode, an observable that does not exist off Unix. Both are now claims deacon
//! can actually satisfy anywhere (a present `host_os` OBJECT; presence and bytes, not
//! permissions). The remaining two were never case-data problems at all: git's autocrlf
//! rewrote the `templates apply` fixture bytes on a Windows checkout, fixed by pinning
//! `parity/fixtures/** -text` in `.gitattributes`, and `TokenMap::workspace` registered
//! ONE spelling of the workspace path while deacon reports the canonicalized one
//! (`\\?\` + 8.3 expansion on Windows, `/private/var` on macOS), fixed in the normalizer.
//!
//! Nothing here is platform-conditional: there is no per-platform expected value, no
//! `cfg`-gated case and no skip. That was the constraint — making the DATA name the host
//! would have rebuilt the case machinery this suite deleted, and keeping the gate would
//! have been better than that.
//!
//! **No skips.** A missing fixture, a CLI failure or a normalization failure FAILS with a
//! cause-specific message (constitution IV). The lane never has to *skip* a case it cannot
//! run, because a case it cannot run is by definition in another lane —
//! [`driver::lane_of`] decides that from what the case needs, and the selection is visible
//! rather than discovered at run time. A skip and a pass look identical in a report; a
//! non-selection is written down.
//!
//! Its siblings: `parity_registry` (a registry, still no daemon and no oracle),
//! `parity_docker` (Docker-backed, still no oracle) and
//! `parity_differential` (live against the pinned reference).

use std::path::PathBuf;
use std::sync::Arc;

use parity_harness::driver::{self, DriverConfig, Lane};
use parity_harness::load::Registry;
use parity_harness::model::ResourceGroup;
use parity_harness::{HarnessError, parity_root, report_root, workspace_root};

/// This binary's name — the report-fragment key.
const BINARY: &str = "parity_hermetic";

/// Fail with the error's cause-specific `Display` message (never `Debug`) so a
/// prereq/normalization failure reads as its remedy.
fn ff<T>(r: Result<T, HarnessError>) -> T {
    r.unwrap_or_else(|e| panic!("{e}"))
}

/// Drive one config-only resource group's hermetic cases end to end.
///
/// A group with no cases is NOT a silent skip: it still writes its fragment (which is what
/// proves the binary ran) and says so on stderr. The case set as a whole is still asserted
/// non-empty, so a loader that stopped finding cases fails loudly instead of passing by
/// driving nothing.
async fn drive(group: ResourceGroup) {
    assert!(
        !driver::needs_docker(group),
        "`{BINARY}` is hermetic; `{}` is Docker-backed and belongs to parity_docker",
        driver::group_slug(group)
    );

    let registry = Registry::load(&parity_root())
        .unwrap_or_else(|e| panic!("the parity case set must load: {e}"));
    assert!(
        !registry.cases.is_empty(),
        "expected the parity case set to hold cases to drive"
    );
    let cases = driver::cases_in_lane_and_group(&registry.cases, Lane::Hermetic, group);
    if cases.is_empty() {
        eprintln!(
            "note: no hermetic case declares resourceGroup `{}` yet",
            driver::group_slug(group)
        );
    }

    let cfg = Arc::new(DriverConfig {
        binary: BINARY.to_string(),
        deacon_path: PathBuf::from(env!("CARGO_BIN_EXE_deacon")),
        // No oracle, and that is not a degraded mode: a hermetic case's expectation is in
        // its own record. `Oracle::acquire()` used to run unconditionally here, which is
        // precisely why this lane could not exist — it failed on every machine without
        // `@devcontainers/cli` installed, over cases that never invoke it.
        oracle: None,
        fixtures_root: workspace_root().join("parity").join("fixtures"),
        report_root: report_root(),
    });

    let run = ff(driver::drive_group(Arc::clone(&cfg), cases, group).await);
    ff(driver::emit(&run));
    assert!(
        run.failures.is_empty(),
        "hermetic parity failure(s) in resource group `{}`:\n{}",
        driver::group_slug(group),
        run.failures.join("\n"),
    );
}

/// Resource group `none` — the config-only cases (`read-configuration`, `doctor`) that
/// need no special resource. This is the bulk of the hermetic set.
#[tokio::test]
async fn hermetic_group_none() {
    drive(ResourceGroup::None).await;
}

/// Resource group `fs-heavy` — significant filesystem work, still no Docker. Its own
/// driver function is what lets nextest place it in the `fs-heavy` test group
/// independently of the `none` cases (FR-077).
#[tokio::test]
async fn hermetic_group_fs_heavy() {
    drive(ResourceGroup::FsHeavy).await;
}

/// The lane's "no network" promise, ENFORCED (#544).
///
/// Re-runs this binary's own driver tests inside a fresh network namespace, so a
/// case that reaches out cannot resolve anything. Before this existed the promise lived in
/// the docstring above and nowhere else, and six registry-reaching cases drifted into the
/// lane and stayed — passing on every CI run that happened to have network, and waiting to
/// present as a transient with the signature of #454. A property asserted only in prose is
/// a property nobody is checking.
///
/// **Linux-only, and deliberately so.** `unshare(2)` and unprivileged user namespaces are
/// a Linux facility; this lane runs on macOS and Windows too since #441, where the guard
/// is NOT SELECTED rather than skipped — the `#[cfg]` is visible in the source, whereas a
/// runtime skip would report as a pass. The lane's hermeticity is a property of the CASE
/// DATA, which is identical on every platform, so checking it on one platform checks it
/// everywhere; what would not be acceptable is a platform silently believing it had been
/// checked.
///
/// **Never a silent skip at run time either.** If the host cannot create a network
/// namespace the guard FAILS with that cause named, exactly as every other prerequisite
/// failure in this suite does (constitution IV). "Could not verify" is not "verified".
///
/// **It does NOT map root, and that is load-bearing.** `unshare --map-root-user` writes
/// `/proc/self/uid_map`, which Ubuntu 24.04 denies to an unprivileged process: creating the
/// user namespace succeeds and the map write returns `EPERM`
/// (`kernel.apparmor_restrict_unprivileged_userns`). MEASURED on `ubuntu-latest`, the very
/// runner where this lane gates — `unshare: write failed /proc/self/uid_map: Operation not
/// permitted`. The namespace is what this guard needs; the mapping was only convenience, so
/// the child runs as the unmapped overflow uid (`nobody`) instead. It is given a writable
/// `HOME`, `TMPDIR` and report root under the world-writable temp dir for exactly that
/// reason — every path it must write is one `nobody` can create.
#[cfg(target_os = "linux")]
#[test]
fn hermetic_lane_runs_without_a_network() {
    use std::process::Command;

    /// This test's own name — the child selects everything BUT this, which is what keeps
    /// the re-exec from recursing. Kept next to the `--skip` that consumes it.
    const SELF: &str = "hermetic_lane_runs_without_a_network";
    /// The unprivileged way to get an empty network namespace: a user namespace supplies
    /// `CAP_SYS_ADMIN` inside it, which is what `--net` then requires. Deliberately WITHOUT
    /// `--map-root-user` — see the doc comment.
    const NS_ARGS: [&str; 2] = ["--user", "--net"];

    // Probe the facility separately from using it, so "this host cannot create a namespace"
    // cannot be misread as "a hermetic case reached the network". The two failures have
    // completely different remedies and must not share a message.
    let probe = Command::new("unshare")
        .args(NS_ARGS)
        .args(["--", "true"])
        .output();
    match probe {
        Err(e) => panic!(
            "the hermetic guard needs `unshare` (util-linux) to remove the network \
             namespace, and it could not be run: {e}. This is a MACHINERY failure, not a \
             parity divergence — install util-linux, or run this lane on a host that can \
             create namespaces. It is deliberately not a skip: a skip and a pass are \
             indistinguishable in a report."
        ),
        Ok(out) if !out.status.success() => panic!(
            "the hermetic guard could not create a user+network namespace \
             (`unshare {} --` exited {}): {}\nThis is a MACHINERY failure, not a parity \
             divergence — unprivileged user namespaces must be available \
             (`/proc/sys/user/max_user_namespaces` non-zero; on some distributions \
             `sysctl kernel.unprivileged_userns_clone=1`). It is deliberately not a skip.",
            NS_ARGS.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim(),
        ),
        Ok(_) => {}
    }

    // The child writes its own report fragments. Sharing `target/parity` with the outer
    // run would have two processes writing one path concurrently — nextest may schedule
    // this test alongside the drivers it re-runs. It must also be a path the UNMAPPED child
    // can create, so it is named under the world-writable temp dir and left to the child to
    // make, rather than created here (owner-only) and handed over.
    let scratch =
        std::env::temp_dir().join(format!("deacon-hermetic-guard-{}", std::process::id()));

    let self_exe = std::env::current_exe().expect("locate this test binary to re-exec it");
    let output = Command::new("unshare")
        .args(NS_ARGS)
        .arg("--")
        .arg(&self_exe)
        // Everything in this binary EXCEPT this test: a selection, not a skip. Running the
        // drivers themselves is the point — the guard must exercise the same case set the
        // lane does, or it would only be checking a copy of it.
        .args(["--skip", SELF, "--test-threads=1"])
        // The recording-proxy guard re-runs the drivers itself; running it in here too
        // would only repeat them, under a proxy the namespace cannot reach.
        .args(["--skip", "hermetic_lane_requests_no_real_host"])
        .env("DEACON_PARITY_REPORT_DIR", scratch.join("report"))
        .env("DEACON_CACHE_DIR", scratch.join("cache"))
        .env("HOME", scratch.join("home"))
        // The child must not inherit the host's runtime directory. It keeps the caller's
        // kernel uid, so it can still WRITE there, but it sits in a sibling user namespace
        // and so cannot JOIN rootless Podman's pause process. Podman treats a pause.pid it
        // cannot join as stale and deletes it (`TryJoinPauseProcess`); the next ordinary
        // `podman` then starts a second user namespace while `podman system service` (and
        // every Compose container it made) stays in the first. `doctor` cases in this lane
        // run `podman info`/`ps`/`compose`, so under DEACON_CONTAINER_RUNTIME=podman this
        // guard split the Podman lane's namespaces and failed unrelated Compose tests with
        // `crun: open /proc/<pid>/ns/mnt: Permission denied` and netavark `setns` errors
        // (#860). Named under `scratch` so the child can create it and it is removed below.
        .env("XDG_RUNTIME_DIR", scratch.join("run"))
        .env("TMPDIR", std::env::temp_dir())
        .output()
        .expect("re-exec this test binary inside the namespace");

    let _ = std::fs::remove_dir_all(&scratch);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "a `{BINARY}` case REACHED THE NETWORK. This lane promises none, gates every pull \
         request on a job with no registry token, and every case here compares deacon \
         against an assertion declared in its own record — so a case that needs `ghcr.io` \
         does not belong in it. Declare `\"needsRegistry\": true` on the case and it moves \
         to `parity_registry`, which runs on the jobs provisioned for a registry; do NOT \
         weaken what the case asserts to fit this lane.\n\
         (The re-run is unprivileged — an unmapped `nobody` — so on the rare failure that \
         names a permission rather than a registry, read it as machinery: every path the \
         child writes is redirected under {}.)\n\
         --- namespaced re-run stdout ---\n{stdout}\n\
         --- namespaced re-run stderr ---\n{stderr}",
        scratch.display(),
    );

    // A guard that selected nothing would pass forever. Assert it actually drove the
    // drivers rather than trusting an exit code that an empty selection also produces.
    assert!(
        stdout.contains("2 passed"),
        "the namespaced re-run reported no driver tests, so this guard checked nothing — \
         the `--skip {SELF}` selection is wrong or the lane's driver functions were \
         renamed.\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
    );
}

/// The lane's "no network" promise, enforced on ATTEMPTS rather than outcomes (#1052).
///
/// [`hermetic_lane_runs_without_a_network`] fails only when a case's RESULT changes
/// without a network. A case that reaches out and is indifferent to the answer passes it:
/// eleven `outdated` cases did exactly that, each asking `ghcr.io` for the `latest` tag of
/// every Feature and asserting only what the lockfile supplies, so the empty namespace
/// turned the request into a DNS failure the case never looked at. The request was still
/// made on every pull request, on every host with a network.
///
/// This guard re-runs the lane's drivers with every proxy variable pointed at a listener
/// this test owns, so each HTTP(S) request the case set makes is RECORDED, then refused,
/// and fails if any named a real host. Hosts the IETF reserves for exactly this
/// (`.invalid`, `.test`, `.example`, `.localhost`, `example.{com,net,org}`) and loopback
/// are allowed: a case that wants a deterministic unreachable registry names one of them.
///
/// It asserts nothing about the drivers' results: a refused proxy is not an absent
/// network, and a case that names a reserved host may well fail differently here than
/// under the namespace. Outcomes are the other guard's subject; this one only asks
/// whether anything tried to leave. It does assert that the drivers RAN, or an empty
/// selection would pass forever.
///
/// **Only clients that honour the proxy variables are seen** — deacon's own `reqwest`
/// client and `git` both do, which covers the registry and the Feature/Template fetch
/// paths. A raw socket that ignores them is what the namespace guard is for; the two are
/// complementary, not redundant. Linux-only for the same reason as its sibling: the case
/// data is identical on every platform, so checking it on one checks it everywhere.
#[cfg(target_os = "linux")]
#[test]
fn hermetic_lane_requests_no_real_host() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::Mutex;

    /// Both guards are skipped in the re-run: this one so it does not recurse, the
    /// namespace one because it re-runs the drivers itself.
    const SKIP: [&str; 2] = [
        "hermetic_lane_requests_no_real_host",
        "hermetic_lane_runs_without_a_network",
    ];
    const DRIVERS: [&str; 2] = ["hermetic_group_none", "hermetic_group_fs_heavy"];

    /// The host a proxy request names: `CONNECT host:port …` or `GET http://host/… …`.
    fn requested_host(request_line: &str) -> Option<String> {
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?;
        let target = parts.next()?;
        let authority = if method.eq_ignore_ascii_case("CONNECT") {
            target
        } else {
            let rest = target.split_once("://").map_or(target, |(_, rest)| rest);
            rest.split('/').next()?
        };
        let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
        let host = if let Some(bracketed) = authority.strip_prefix('[') {
            bracketed.split(']').next()?
        } else {
            authority
                .rsplit_once(':')
                .map_or(authority, |(host, _)| host)
        };
        Some(host.trim_end_matches('.').to_ascii_lowercase())
    }

    /// RFC 2606 / RFC 6761 names, and loopback.
    fn is_reserved(host: &str) -> bool {
        const SUFFIXES: [&str; 4] = ["invalid", "test", "example", "localhost"];
        const DOMAINS: [&str; 3] = ["example.com", "example.net", "example.org"];
        let tld = host.rsplit('.').next().unwrap_or(host);
        SUFFIXES.contains(&tld)
            || DOMAINS
                .iter()
                .any(|d| host == *d || host.ends_with(&format!(".{d}")))
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    assert!(is_reserved("some-registry.invalid") && is_reserved("invalid.example.com"));
    assert!(!is_reserved("ghcr.io") && !is_reserved("containers.dev"));
    assert_eq!(
        requested_host("CONNECT ghcr.io:443 HTTP/1.1").as_deref(),
        Some("ghcr.io")
    );
    assert_eq!(
        requested_host("GET http://user@a.invalid:80/x HTTP/1.1").as_deref(),
        Some("a.invalid")
    );

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the recording proxy");
    let proxy = format!(
        "http://{}",
        listener
            .local_addr()
            .expect("the recording proxy's address")
    );
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let seen = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let seen = Arc::clone(&seen);
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !buf.windows(2).any(|w| w == b"\r\n") && buf.len() < 8192 {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf);
                    let line = text.lines().next().unwrap_or_default().to_string();
                    seen.lock().unwrap_or_else(|p| p.into_inner()).push(line);
                    let _ =
                        stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                });
            }
        });
    }

    let scratch = std::env::temp_dir().join(format!(
        "deacon-hermetic-proxy-guard-{}",
        std::process::id()
    ));
    let self_exe = std::env::current_exe().expect("locate this test binary to re-exec it");
    let mut cmd = Command::new(&self_exe);
    for skip in SKIP {
        cmd.args(["--skip", skip]);
    }
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(var, &proxy);
    }
    let output = cmd
        .arg("--test-threads=1")
        // An ambient bypass list would let a host past the recorder unseen.
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .env("DEACON_PARITY_REPORT_DIR", scratch.join("report"))
        .env("DEACON_CACHE_DIR", scratch.join("cache"))
        .output()
        .expect("re-exec this test binary under the recording proxy");
    let _ = std::fs::remove_dir_all(&scratch);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for driver in DRIVERS {
        assert!(
            stdout.contains(&format!("test {driver} ...")),
            "the re-run under the recording proxy did not run `{driver}`, so this guard \
             checked nothing — the `--skip` selection is wrong or the lane's driver \
             functions were renamed.\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        );
    }

    let seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let leaks: Vec<&String> = seen
        .iter()
        .filter(|line| !requested_host(line).is_some_and(|host| is_reserved(&host)))
        .collect();
    assert!(
        leaks.is_empty(),
        "a `{BINARY}` case REQUESTED A REAL HOST, so this lane is not hermetic even if its \
         result happens not to depend on the answer. Declare `\"needsRegistry\": true` on \
         the case if its subject needs the registry (it moves to `parity_registry`), or \
         make it name a reserved host or no host at all if the request is incidental; do \
         NOT weaken what the case asserts to fit this lane.\n\
         requests: {leaks:#?}\n--- re-run stdout ---\n{stdout}\n--- re-run stderr ---\n{stderr}",
    );
}

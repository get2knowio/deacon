//! Hermetic guards for the repository's public documentation and example tree.
//!
//! These are not CLI tests; they live here (not in `cli.rs`) so they are easy to find and do
//! not recompile with every `cli.rs` change. No daemon, no network, so every profile runs them.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    // Content asserts are line-ending agnostic: a Windows checkout without a
    // `-text` pin would otherwise fail `cli_reference_is_fresh` on CRLF alone.
    raw.replace("\r\n", "\n")
}

/// The pinned reference-CLI version, from `parity/oracle.json` (never a literal here).
fn oracle_version() -> String {
    let doc: serde_json::Value =
        serde_json::from_str(&read("parity/oracle.json")).expect("parity/oracle.json is JSON");
    doc["version"]
        .as_str()
        .expect("parity/oracle.json has a string `version`")
        .to_string()
}

#[test]
fn public_docs_do_not_advertise_retired_pins() {
    let releases = "https://github.com/get2knowio/deacon/releases";
    let latest_stable = format!("{releases}/latest");
    let readme = read("README.md");
    assert!(
        !readme.contains("MSRV-1.82"),
        "README MSRV badge drifted back to 1.82"
    );
    assert!(
        !readme.contains("deacon-v0.2.0-"),
        "README download URL still names v0.2.0"
    );
    assert!(
        !readme.contains("While only pre-release builds are published"),
        "pre-release-only callout returned"
    );
    assert!(readme.contains("MSRV-1.95"));
    let manual_download = readme
        .split_once("### Manual Download\n")
        .expect("README has a Manual Download section")
        .1
        .split("\n### ")
        .next()
        .expect("Manual Download section has content");
    assert!(
        manual_download.contains(&format!("]({latest_stable})")),
        "README must link to the published stable release from Manual Download"
    );
    assert!(
        !manual_download.contains(&format!("{releases}/download/")),
        "README manual downloads must use the published release listing"
    );

    let pages = read("scripts/pages/index.html");
    assert!(!pages.contains("deacon-v0.2.0-"));
    assert!(!pages.contains("MSRV-1.82"));
    assert!(
        pages.contains(&format!("href=\"{latest_stable}\"")),
        "Pages must link to the published stable release"
    );

    let roadmap = read("docs/ROADMAP_TO_1.0.md");
    assert!(
        !roadmap.contains("Decided: supported"),
        "ROADMAP still calls Podman decided-supported"
    );
    assert!(
        !roadmap.contains("resolved: supported"),
        "ROADMAP still calls Podman resolved-supported"
    );

    let oracle = oracle_version();
    assert!(
        read("docs/PARITY.md").contains(&oracle),
        "docs/PARITY.md does not mention the pinned oracle {oracle} (parity/oracle.json)"
    );
}

#[test]
fn cli_reference_lists_core_commands_and_precedence() {
    let doc = read("docs/CLI_REFERENCE.md");
    for heading in [
        "## `up`",
        "## `build`",
        "## `exec`",
        "## `down`",
        "## `read-configuration`",
        "## `doctor`",
        "## Precedence",
        "## Extension limitations",
    ] {
        assert!(doc.contains(heading), "missing {heading}");
    }
    assert!(
        doc.contains("DEACON_LOG_LEVEL"),
        "env-backed flags should be rendered from clap"
    );
    assert!(
        doc.contains("**replaces** this base"),
        "override-config must be described as replacing the base, not as the last overlay"
    );
    assert!(
        doc.contains("highest config overlay"),
        "merge-config must be the highest config overlay"
    );
}

#[test]
fn cli_reference_is_fresh() {
    let on_disk = read("docs/CLI_REFERENCE.md");
    let rendered = deacon::cli_reference::render();
    assert!(
        on_disk == rendered,
        "docs/CLI_REFERENCE.md is stale relative to the clap definitions: run `make docs-cli-reference` and commit the result"
    );
}

#[test]
fn cli_reference_matches_real_help_shape() {
    let doc = deacon::cli_reference::render();
    assert!(
        doc.contains("Usage: deacon up [OPTIONS]"),
        "subcommand sections must carry the real bin name"
    );
    assert!(
        !doc.contains("Usage: up "),
        "an unbuilt clap tree leaked into the reference"
    );
    assert!(
        !doc.contains("## `config help`") && !doc.contains("## `help`"),
        "auto-generated help subcommands are noise"
    );
}

/// A template directory (it holds `devcontainer-template.json`) is copied into users'
/// projects by `templates apply`, so it must not carry a canary script. It is instead covered
/// by the sibling `templates-apply` canary, which has to name it. This exemption is
/// deliberately this narrow.
fn template_directory_is_covered(area: &Path, name: &str) -> bool {
    let canary = area.join("templates-apply/exec.sh");
    match fs::read_to_string(canary) {
        Ok(body) => body.contains(&format!("../{name}")) || body.contains(&format!("/{name}")),
        Err(_) => false,
    }
}

#[test]
fn every_example_has_an_exec_sh() {
    let examples = repo_root().join("examples");
    let mut missing = Vec::new();
    for area in fs::read_dir(&examples).expect("examples directory") {
        let area = area.expect("area entry").path();
        let area_name = area.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !area.is_dir() || area_name.starts_with('.') {
            continue;
        }
        for child in fs::read_dir(&area).expect("area listing") {
            let child = child.expect("example entry").path();
            let name = child.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !child.is_dir() || name.starts_with('.') {
                continue;
            }
            if child.join("exec.sh").is_file() {
                continue;
            }
            let is_template = child.join("devcontainer-template.json").is_file();
            if is_template && template_directory_is_covered(&area, name) {
                continue;
            }
            missing.push(format!("{area_name}/{name}"));
        }
    }
    assert!(
        missing.is_empty(),
        "examples without exec.sh (constitution IX: complete or delete): {missing:?}"
    );
}

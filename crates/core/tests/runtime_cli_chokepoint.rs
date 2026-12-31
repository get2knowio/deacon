//! Every spawn of the container-runtime binary goes through `runtime_cli`.
//!
//! `--docker-arg` (#813) puts global Docker CLI arguments — `-H <host>`,
//! `--context <name>` — ahead of the subcommand of every invocation. A spawn site
//! that builds its own `Command::new(<runtime path>)` drops them, and the drop is
//! SILENT: the invocation still runs, against whatever daemon the ambient
//! environment selects, which is exactly the one the user asked not to use. That
//! is how a single forgotten `docker tag` or `docker events` ends up acting on a
//! different engine from the rest of the command.
//!
//! So this test reads the product sources of both crates and fails on any
//! `Command::new(…)` that is not on the list below — programs that are NOT the
//! container runtime. A new spawn of the runtime must use
//! `deacon_core::runtime_cli::command` / `std_command` (or `CliRuntime::command`),
//! not be added here. An entry that no longer matches anything fails too, so the
//! list cannot rot into an exemption for code that has moved.
//!
//! Hermetic: reads source files off disk. No cargo, no network, no daemon.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `(file relative to the workspace root, the exact argument text, why it is not the runtime)`.
const NOT_THE_RUNTIME: &[(&str, &str, &str)] = &[
    (
        "crates/core/src/runtime_cli.rs",
        "program",
        "the chokepoint itself",
    ),
    ("crates/core/src/docker.rs", "\"stty\"", "terminal mode"),
    (
        "crates/core/src/start_event.rs",
        "\"kill\"",
        "test helper signalling a shim",
    ),
    (
        "crates/core/src/start_event.rs",
        "\"taskkill\"",
        "test helper signalling a shim",
    ),
    (
        "crates/core/src/container_markers.rs",
        "\"sh\"",
        "unit tests running the marker scripts in a host shell",
    ),
    (
        "crates/core/src/shell_session.rs",
        "\"sh\"",
        "unit test running the session protocol against a host shell",
    ),
    (
        "crates/core/src/container_env_probe.rs",
        "\"sh\"",
        "unit test running the shell-detection + probe script in a host shell",
    ),
    (
        "crates/core/src/oci/fetcher.rs",
        "\"bash\"",
        "host-side Feature script",
    ),
    (
        "crates/core/src/oci/credentials.rs",
        "&executable",
        "docker-credential-<helper> for OCI registry credentials",
    ),
    ("crates/core/src/dotfiles.rs", "\"git\"", "dotfiles clone"),
    (
        "crates/core/src/dotfiles.rs",
        "\"bash\"",
        "dotfiles install",
    ),
    ("crates/core/src/browser.rs", "&program", "browser opener"),
    (
        "crates/core/src/container_lifecycle.rs",
        "\"sh\"",
        "host-side initializeCommand",
    ),
    (
        "crates/core/src/container_lifecycle.rs",
        "&program",
        "host-side initializeCommand",
    ),
    (
        "crates/core/src/container_lifecycle.rs",
        "&args[0]",
        "host-side initializeCommand",
    ),
    (
        "crates/core/src/env_probe.rs",
        "shell_path",
        "host shell probe",
    ),
    ("crates/core/src/env_probe.rs", "\"id\"", "host uid/gid"),
    ("crates/core/src/lifecycle.rs", "\"cmd\"", "host shell"),
    ("crates/core/src/lifecycle.rs", "\"sh\"", "host shell"),
    (
        "crates/core/src/doctor.rs",
        "program",
        "doctor probes the DEFAULT runtime and refuses --docker-arg (cli.rs docker_arg_refusal)",
    ),
    (
        "crates/core/src/host_requirements.rs",
        "\"df\"",
        "disk space",
    ),
    (
        "crates/core/src/host_requirements.rs",
        "\"powershell\"",
        "host memory on Windows",
    ),
    (
        "crates/deacon/src/commands/up/forward.rs",
        "exe",
        "re-exec of deacon itself; forwards --docker-arg on its argv",
    ),
    (
        "crates/deacon/src/commands/build/mod.rs",
        "program",
        "the user's --scan command",
    ),
    (
        "crates/deacon/src/commands/shared/etc_profile.rs",
        "\"/bin/sh\"",
        "unit tests run the /etc/profile patch script under the host's /bin/sh",
    ),
    (
        "crates/deacon/src/commands/shared/etc_environment.rs",
        "\"/bin/sh\"",
        "unit tests run the /etc/environment + /etc/profile patch script under the host's /bin/sh",
    ),
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/core sits two levels below the workspace root")
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The argument text of every `Command::new(` call in `source`, comments excluded.
/// `ComposeCommand::new(` and the like are a different type and are skipped.
fn command_new_arguments(source: &str) -> Vec<String> {
    const NEEDLE: &str = "Command::new(";
    let mut found = Vec::new();
    // `split_inclusive` keeps each line's own terminator in its length, so the
    // offsets stay true on a CRLF checkout (Windows), where `lines()` plus a
    // fixed `+ 1` drifts one byte per line and slices the wrong text.
    for line_start in source.split_inclusive('\n').scan(0usize, |offset, raw| {
        let start = *offset;
        *offset += raw.len();
        Some((start, raw.trim_end_matches(['\n', '\r'])))
    }) {
        let (start, line) = line_start;
        let code = line.split("//").next().unwrap_or("");
        let mut search_from = 0;
        while let Some(rel) = code[search_from..].find(NEEDLE) {
            let at = search_from + rel;
            search_from = at + NEEDLE.len();
            let preceded_by_ident = code[..at]
                .chars()
                .last()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            if preceded_by_ident {
                continue;
            }
            // The argument may span lines; read balanced parentheses from the source.
            let arg_start = start + at + NEEDLE.len();
            let mut depth = 1usize;
            let mut end = arg_start;
            for (i, c) in source[arg_start..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = arg_start + i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            found.push(
                source[arg_start..end]
                    .trim()
                    .trim_end_matches(',')
                    .trim()
                    .to_string(),
            );
        }
    }
    found
}

#[test]
fn every_runtime_spawn_goes_through_runtime_cli() {
    let root = workspace_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates/core/src"), &mut files);
    rust_files(&root.join("crates/deacon/src"), &mut files);
    files.sort();

    let mut unused: BTreeMap<(&str, &str), &str> = NOT_THE_RUNTIME
        .iter()
        .map(|(file, arg, why)| ((*file, *arg), *why))
        .collect();
    let mut offenders = Vec::new();

    for path in &files {
        let rel = path
            .strip_prefix(&root)
            .expect("under the workspace root")
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        for arg in command_new_arguments(&source) {
            let allowed = NOT_THE_RUNTIME
                .iter()
                .find(|(file, allowed_arg, _)| *file == rel && *allowed_arg == arg);
            match allowed {
                Some((file, allowed_arg, _)) => {
                    unused.remove(&(*file, *allowed_arg));
                }
                None => offenders.push(format!("{rel}: Command::new({arg})")),
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "These spawn sites bypass `deacon_core::runtime_cli`, so a `--docker-arg` would be \
         silently dropped if the program is the container runtime. Build the command with \
         `runtime_cli::command(path, global_args)` / `CliRuntime::command()`; only if the \
         program is genuinely NOT the runtime, add it to NOT_THE_RUNTIME with the reason:\n{}",
        offenders.join("\n")
    );
    assert!(
        unused.is_empty(),
        "NOT_THE_RUNTIME entries that match no `Command::new` any more — remove them: {:?}",
        unused.keys().collect::<Vec<_>>()
    );
}

#[test]
fn the_scanner_sees_multi_line_and_skips_other_types() {
    let source = "let a = Command::new(\n    &self.path,\n);\n\
                  let b = ComposeCommand::new(x, y);\n\
                  // Command::new(\"commented\")\n\
                  let c = tokio::process::Command::new(f(\"x\"));\n";
    assert_eq!(command_new_arguments(source), ["&self.path", "f(\"x\")"]);
}

#[test]
fn command_new_arguments_reads_crlf_sources_at_the_right_offsets() {
    let lf = "let a = Command::new(\"x\");\nlet b = Command::new(\n    \"y\",\n);\n";
    let crlf = lf.replace('\n', "\r\n");
    let expected = vec!["\"x\"".to_string(), "\"y\"".to_string()];
    assert_eq!(command_new_arguments(lf), expected);
    assert_eq!(command_new_arguments(&crlf), expected);
}

//! Write `docs/CLI_REFERENCE.md` from the shipped clap `CommandFactory` tree.
//!
//! Regeneration: `make docs-cli-reference` (or `scripts/docs/generate-cli-reference.sh`).
//! Drift check: `make docs-check` (or pass `--check`). The rendering lives in
//! `deacon::cli_reference` so the freshness test shares it. Do not edit
//! `docs/CLI_REFERENCE.md` by hand.

use std::env;
use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut check = false;
    let mut out_path = "docs/CLI_REFERENCE.md".to_string();
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--check" => check = true,
            "--help" | "-h" => {
                eprintln!(
                    "usage: generate_cli_reference [--check] [PATH]\n\n\
                     Without --check, write the clap reference to PATH \
                     (default docs/CLI_REFERENCE.md).\n\
                     With --check, exit 1 when PATH differs from the rendered tree."
                );
                return ExitCode::SUCCESS;
            }
            other if other.starts_with('-') => {
                eprintln!("unknown flag: {other}");
                return ExitCode::from(2);
            }
            other => out_path = other.to_string(),
        }
    }

    let rendered = deacon::cli_reference::render();
    if check {
        match fs::read_to_string(&out_path) {
            Ok(on_disk) if on_disk.replace("\r\n", "\n") == rendered => {
                println!("{out_path} is up to date");
                ExitCode::SUCCESS
            }
            Ok(_) => {
                eprintln!(
                    "{out_path} is stale relative to the clap definitions: \
                     run `make docs-cli-reference` and commit the result"
                );
                ExitCode::from(1)
            }
            Err(err) => {
                eprintln!("failed to read {out_path}: {err}");
                ExitCode::from(1)
            }
        }
    } else {
        match fs::write(&out_path, rendered) {
            Ok(()) => {
                println!("wrote {out_path}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("failed to write {out_path}: {err}");
                ExitCode::from(1)
            }
        }
    }
}

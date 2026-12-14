//! Write `docs/CLI_REFERENCE.md` from the shipped clap `CommandFactory` tree.
//!
//! Regeneration: `make docs-cli-reference` (or `scripts/docs/generate-cli-reference.sh`).
//! The rendering lives in `deacon::cli_reference` so the freshness test shares it.
//! Do not edit `docs/CLI_REFERENCE.md` by hand.

use std::env;
use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    let out_path = env::args()
        .nth(1)
        .unwrap_or_else(|| "docs/CLI_REFERENCE.md".to_string());
    match fs::write(&out_path, deacon::cli_reference::render()) {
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

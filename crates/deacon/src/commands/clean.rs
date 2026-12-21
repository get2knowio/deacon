//! `deacon clean` — inspect and delete deacon-owned state.
//!
//! Default (no delete selector) is a dry run. Selectors are `--cache`,
//! `--forwarder-state`, `--lifecycle-markers`, and `--all-machine`. `--cache`
//! targets the cache deacon actually writes (`DEACON_CACHE_DIR`, else
//! `~/.deacon/cache`); `--user-data-folder` scopes only forwarder state and
//! lifecycle markers. The
//! command never removes containers, images, volumes, `settings.json`, or
//! `trusted_workspaces.json`.

use crate::cli::OutputFormat;
use crate::commands::shared::stdout_document::write_stdout_document;
use anyhow::{Context, Result, bail};
use deacon_core::cleanup::{CleanupReport, CleanupRequest};
use deacon_core::trust::user_data_root;
use std::io::{self, Write};
use std::path::PathBuf;

/// Inputs for `deacon clean`.
pub struct CleanArgs {
    pub user_data_folder: Option<PathBuf>,
    pub workspace_folder: Option<PathBuf>,
    pub dry_run: bool,
    pub cache: bool,
    pub forwarder_state: bool,
    pub lifecycle_markers: bool,
    pub all_machine: bool,
    pub output: OutputFormat,
}

/// Run `deacon clean`.
pub async fn run(args: CleanArgs) -> Result<()> {
    let output = args.output.clone();
    match run_inner(args).await {
        Ok(report) => match output {
            OutputFormat::Json => {
                let json =
                    serde_json::to_string(&report).context("Failed to serialize clean report")?;
                write_stdout_document(&json).context("Failed to write the clean report to stdout")
            }
            OutputFormat::Text => print_text(&report),
        },
        Err(err) => fail_json(output, err),
    }
}

async fn run_inner(args: CleanArgs) -> Result<CleanupReport> {
    if args.lifecycle_markers && args.workspace_folder.is_none() {
        bail!("--lifecycle-markers requires --workspace-folder");
    }
    let selected = args.cache || args.forwarder_state || args.lifecycle_markers || args.all_machine;
    let dry_run = args.dry_run || !selected;
    let user_data = user_data_root(args.user_data_folder.as_deref())
        .context("Failed to resolve user-data folder")?;
    let cache = args.cache || args.all_machine || !selected;
    // The cache is wherever deacon writes it (`DEACON_CACHE_DIR`, else
    // `~/.deacon/cache`), not `{--user-data-folder}/cache`: nothing writes
    // there. Resolved without creating it, so a dry run leaves no trace.
    let cache_dir = if cache {
        Some(
            deacon_core::progress::cache_dir_path()
                .context("Failed to resolve the cache directory")?,
        )
    } else {
        None
    };
    let request = CleanupRequest {
        user_data_folder: user_data,
        cache_dir,
        workspace_folder: args.workspace_folder.clone(),
        cache,
        forwarder_state: args.forwarder_state || args.all_machine || !selected,
        lifecycle_markers: args.lifecycle_markers || (!selected && args.workspace_folder.is_some()),
        dry_run,
    };
    tokio::task::spawn_blocking(move || deacon_core::cleanup::execute(&request))
        .await
        .context("clean task failed")?
        .map_err(anyhow::Error::from)
}

fn fail_json(output: OutputFormat, err: anyhow::Error) -> Result<()> {
    if matches!(output, OutputFormat::Json) {
        let message = err.to_string();
        let body = serde_json::json!({
            "outcome": "error",
            "message": message,
            "description": message,
        });
        if let Ok(json) = serde_json::to_string(&body) {
            // `err` is what the caller reports; a closed stdout must not
            // replace it with a panic (#867).
            if let Err(write_err) = write_stdout_document(&json) {
                tracing::warn!(error = %write_err, "could not write the JSON failure document to stdout");
            }
        }
    }
    Err(err)
}

fn print_text(report: &CleanupReport) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "dry-run: {}",
        if report.dry_run { "yes" } else { "no" }
    )
    .context("Failed to write clean report")?;
    if report.targets.is_empty() {
        writeln!(out, "targets: none").context("Failed to write clean report")?;
    }
    for target in &report.targets {
        writeln!(
            out,
            "target\t{:?}\t{}\t{}",
            target.kind, target.path, target.detail
        )
        .context("Failed to write clean report")?;
    }
    for path in &report.deleted {
        writeln!(out, "deleted\t{path}").context("Failed to write clean report")?;
    }
    for skip in &report.skipped {
        writeln!(out, "skipped\t{}\t{}", skip.path, skip.reason)
            .context("Failed to write clean report")?;
    }
    Ok(())
}

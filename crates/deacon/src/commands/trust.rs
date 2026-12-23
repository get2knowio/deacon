//! `deacon trust` — inspect and revoke persisted workspace trust.
//!
//! Reads and writes the same `{user_data_folder}/trusted_workspaces.json` store
//! as `--trust-workspace-persist`. Never executes host hooks and never adds a
//! trust entry.

use anyhow::{Context, Result};
use deacon_core::trust::{
    TrustError, TrustStore, check_workspace_trust, decision_to_result, load_trust_store,
    revoke_trusted_workspace, trust_store_path,
};
use std::path::PathBuf;

use crate::cli::{OutputFormat, TrustCommands};
use crate::commands::shared::stdout_document::write_stdout_document;

/// Inputs the trust subcommands need from the global CLI.
pub struct TrustRunArgs {
    pub command: TrustCommands,
    pub user_data_folder: Option<PathBuf>,
    pub trust_workspace: bool,
    pub trust_workspace_persist: bool,
    pub workspace_trust: Option<deacon_core::trust::WorkspaceTrustMode>,
}

/// Run `deacon trust`.
pub async fn run(args: TrustRunArgs) -> Result<()> {
    match args.command {
        TrustCommands::List { output } => list(args.user_data_folder.as_deref(), output).await,
        TrustCommands::Revoke { path, output } => {
            revoke(path, args.user_data_folder.as_deref(), output).await
        }
        TrustCommands::Check { path, output } => {
            check(
                path,
                args.user_data_folder.as_deref(),
                args.trust_workspace,
                args.trust_workspace_persist,
                args.workspace_trust,
                output,
            )
            .await
        }
    }
}

async fn list(user_data_folder: Option<&std::path::Path>, output: OutputFormat) -> Result<()> {
    let store = match load_store(user_data_folder).await {
        Ok(store) => store,
        Err(err) => return fail_json(output, err),
    };
    match output {
        OutputFormat::Json => {
            let json = serde_json::to_string(&store).context("Failed to serialize trust store")?;
            write_stdout_document(&json).context("Failed to write trust list")?;
        }
        OutputFormat::Text => {
            // Operator-facing stdout (not a diagnostic log). Write via
            // `writeln!` on stdout so this is not classified as cleartext
            // logging of the allowlist timestamp.
            use std::io::{self, Write};
            let mut out = io::stdout().lock();
            for entry in &store.workspaces {
                let when = entry.last_trusted_at_rfc3339();
                writeln!(out, "{}\t{when}", entry.path.display())
                    .context("Failed to write trust list")?;
            }
        }
    }
    Ok(())
}

async fn revoke(
    path: PathBuf,
    user_data_folder: Option<&std::path::Path>,
    output: OutputFormat,
) -> Result<()> {
    match revoke_trusted_workspace(&path, user_data_folder).await {
        Ok(()) => {
            let canon = deacon_core::trust::canonicalize_workspace(&path);
            match output {
                OutputFormat::Json => {
                    let body = serde_json::json!({
                        "revoked": true,
                        "path": canon,
                    });
                    let json = serde_json::to_string(&body)
                        .context("Failed to serialize revoke result")?;
                    write_stdout_document(&json).context("Failed to write revoke result")?;
                }
                OutputFormat::Text => {
                    write_stdout_document(&format!("revoked\t{}", canon.display()))
                        .context("Failed to write revoke result")?;
                }
            }
            Ok(())
        }
        Err(TrustError::NotFound { path }) => fail_json(
            output,
            anyhow::anyhow!("workspace `{}` is not in the trust store", path.display()),
        ),
        Err(e) => fail_json(
            output,
            anyhow::Error::from(e).context("Failed to revoke workspace trust"),
        ),
    }
}

async fn check(
    path: Option<PathBuf>,
    user_data_folder: Option<&std::path::Path>,
    trust_workspace: bool,
    trust_workspace_persist: bool,
    workspace_trust: Option<deacon_core::trust::WorkspaceTrustMode>,
    output: OutputFormat,
) -> Result<()> {
    let workspace = match path {
        Some(path) => path,
        None => match std::env::current_dir() {
            Ok(path) => path,
            Err(err) => {
                return fail_json(
                    output,
                    anyhow::Error::from(err).context("Failed to resolve current directory"),
                );
            }
        },
    };
    let policy = match deacon_core::trust::resolve_host_policy(
        trust_workspace,
        trust_workspace_persist,
        workspace_trust,
        user_data_folder,
    )
    .context("Failed to resolve workspace trust policy")
    {
        Ok(policy) => policy,
        Err(err) => return fail_json(output, err),
    };
    let mode = match &policy {
        deacon_core::trust::WorkspaceTrustPolicy::Off => "off",
        deacon_core::trust::WorkspaceTrustPolicy::AlwaysAllow => "trusted-by-flag",
        deacon_core::trust::WorkspaceTrustPolicy::Allowlist(_) => "allowlist",
        deacon_core::trust::WorkspaceTrustPolicy::Deny
        | deacon_core::trust::WorkspaceTrustPolicy::Prompt => "deny",
    };
    let decision = match check_workspace_trust(&workspace, policy)
        .await
        .context("Workspace trust check failed")
    {
        Ok(decision) => decision,
        Err(err) => return fail_json(output, err),
    };
    let canon = deacon_core::trust::canonicalize_workspace(&workspace);
    let allowed = decision_to_result(decision.clone()).is_ok();
    let reason = match &decision {
        deacon_core::trust::TrustDecision::Trusted => None,
        deacon_core::trust::TrustDecision::Denied { reason, .. } => Some(reason.clone()),
    };

    match output {
        OutputFormat::Json => {
            let body = serde_json::json!({
                "trusted": allowed,
                "path": canon,
                "reason": reason,
                "mode": mode,
            });
            let json = serde_json::to_string(&body).context("Failed to serialize trust check")?;
            write_stdout_document(&json).context("Failed to write trust check")?;
        }
        OutputFormat::Text => {
            if allowed {
                write_stdout_document(&format!("trusted\t{}", canon.display()))
                    .context("Failed to write trust check")?;
            }
        }
    }

    if allowed {
        Ok(())
    } else {
        decision_to_result(decision).map_err(anyhow::Error::from)
    }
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

async fn load_store(user_data_folder: Option<&std::path::Path>) -> Result<TrustStore> {
    let path = trust_store_path(user_data_folder).context("Failed to resolve trust store path")?;
    load_trust_store(&path)
        .await
        .with_context(|| format!("Failed to read trust store at {}", path.display()))
}

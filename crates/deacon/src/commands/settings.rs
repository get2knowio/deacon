//! `deacon settings` — read and write `{user_data_folder}/settings.json`.
//!
//! Machine-owner state only. This command never creates or modifies files in
//! the workspace. Writes take the settings advisory lock on a blocking thread.

use crate::cli::{OutputFormat, SettingsCommands};
use crate::commands::shared::stdout_document::write_stdout_document;
use anyhow::{Context, Result, bail};
use deacon_core::redaction::{RedactionConfig, redact_if_enabled};
use deacon_core::settings::Settings;
use serde_json::Value;
use std::io::{self, Write};
use std::path::PathBuf;

/// Inputs the settings subcommands need from the global CLI.
pub struct SettingsRunArgs {
    pub command: SettingsCommands,
    pub user_data_folder: Option<PathBuf>,
}

/// Run `deacon settings`.
pub async fn run(args: SettingsRunArgs) -> Result<()> {
    let folder = args.user_data_folder;
    match args.command {
        SettingsCommands::List { output } => list(folder, output).await,
        SettingsCommands::Get { key, output } => get(folder, key, output).await,
        SettingsCommands::Set { key, value } => set(folder, key, value).await,
        SettingsCommands::Reset { key, all, yes } => reset(folder, key, all, yes).await,
    }
}

async fn list(folder: Option<PathBuf>, output: OutputFormat) -> Result<()> {
    let settings = match Settings::load(folder.as_deref()) {
        Ok(settings) => settings,
        Err(err) => return fail(output, err.into()),
    };
    let redaction = RedactionConfig::default();
    match output {
        OutputFormat::Json => {
            let mut value = match serde_json::to_value(&settings) {
                Ok(value) => value,
                Err(err) => return fail(output, err.into()),
            };
            deacon_core::redaction::redact_json_if_enabled(&mut value, &redaction);
            let json = match serde_json::to_string_pretty(&value) {
                Ok(json) => json,
                Err(err) => return fail(output, err.into()),
            };
            write_stdout_document(&json).context("Failed to write settings list")?;
        }
        OutputFormat::Text => {
            let mut out = io::stdout().lock();
            write_authored(&mut out, "hostCa", settings.host_ca.as_deref(), &redaction)?;
            write_authored(&mut out, "browser", settings.browser.as_deref(), &redaction)?;
            if let Some(paths) = &settings.merge_config {
                let rendered = match serde_json::to_string(paths) {
                    Ok(rendered) => rendered,
                    Err(err) => return fail(output, err.into()),
                };
                write_line(&mut out, &format!("mergeConfig\t{rendered}"), &redaction)?;
            }
            write_authored(
                &mut out,
                "defaultProfile",
                settings.default_profile.as_deref(),
                &redaction,
            )?;
            if let Some(strict) = settings.strict {
                write_line(&mut out, &format!("strict\t{strict}"), &redaction)?;
            }
            if !settings.profiles.is_empty() {
                let names = settings
                    .profiles
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                write_line(&mut out, &format!("profiles\t{names}"), &redaction)?;
            }
            for (key, value) in &settings.extra {
                write_line(&mut out, &format!("{key}\t{value}"), &redaction)?;
            }
        }
    }
    Ok(())
}

fn write_authored(
    out: &mut impl Write,
    key: &str,
    value: Option<&str>,
    redaction: &RedactionConfig,
) -> Result<()> {
    if let Some(value) = value {
        write_line(out, &format!("{key}\t{value}"), redaction)?;
    }
    Ok(())
}

fn write_line(out: &mut impl Write, line: &str, redaction: &RedactionConfig) -> Result<()> {
    let line = redact_if_enabled(line, redaction);
    writeln!(out, "{line}").context("Failed to write settings list")
}

async fn get(folder: Option<PathBuf>, key: String, output: OutputFormat) -> Result<()> {
    let settings = match Settings::load(folder.as_deref()) {
        Ok(settings) => settings,
        Err(err) => return fail(output, err.into()),
    };
    match settings.get_value(&key) {
        Ok(value) => {
            let redaction = RedactionConfig::default();
            match output {
                OutputFormat::Json => {
                    let mut body = serde_json::json!({ "key": key, "value": value });
                    deacon_core::redaction::redact_json_if_enabled(&mut body, &redaction);
                    let json = match serde_json::to_string(&body) {
                        Ok(json) => json,
                        Err(err) => return fail(output, err.into()),
                    };
                    write_stdout_document(&json).context("Failed to write setting")?;
                }
                OutputFormat::Text => {
                    write_stdout_document(&redact_if_enabled(&render_value(&value), &redaction))
                        .context("Failed to write setting")?;
                }
            }
            Ok(())
        }
        Err(err) => fail(output, err.into()),
    }
}

async fn set(folder: Option<PathBuf>, key: String, value: String) -> Result<()> {
    let folder_for_task = folder.clone();
    let key_for_task = key.clone();
    let value_for_task = value.clone();
    let updated = tokio::task::spawn_blocking(move || {
        Settings::update(folder_for_task.as_deref(), |settings| {
            settings.set_key(&key_for_task, &value_for_task)
        })
    })
    .await
    .context("settings update task failed")?
    .context("Failed to update settings")?;
    let shown = updated
        .get_value(&key)
        .map(|value| render_value(&value))
        .unwrap_or_else(|_| value);
    let shown = redact_if_enabled(&shown, &RedactionConfig::default());
    write_stdout_document(&format!("set\t{key}\t{shown}"))
        .context("Failed to write settings result")?;
    Ok(())
}

async fn reset(folder: Option<PathBuf>, key: Option<String>, all: bool, yes: bool) -> Result<()> {
    if all && key.is_some() {
        bail!("pass either a key or --all, not both");
    }
    if all && !yes {
        bail!("`settings reset --all` requires --yes");
    }
    if all {
        let folder_for_task = folder.clone();
        tokio::task::spawn_blocking(move || Settings::reset_all(folder_for_task.as_deref()))
            .await
            .context("settings reset task failed")?
            .context("Failed to reset settings")?;
        write_stdout_document("reset\tall").context("Failed to write settings result")?;
        return Ok(());
    }
    let key = key.ok_or_else(|| anyhow::anyhow!("specify a key, or `--all --yes`"))?;
    let folder_for_task = folder.clone();
    let key_for_task = key.clone();
    tokio::task::spawn_blocking(move || {
        Settings::update(folder_for_task.as_deref(), |settings| {
            settings.reset_key(&key_for_task)
        })
    })
    .await
    .context("settings reset task failed")?
    .context("Failed to reset settings")?;
    write_stdout_document(&format!("reset\t{key}")).context("Failed to write settings result")?;
    Ok(())
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn fail(output: OutputFormat, err: anyhow::Error) -> Result<()> {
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

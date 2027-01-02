//! Configuration command implementation
//!
//! Implements the `deacon config` subcommand for configuration management
//! including advanced variable substitution preview and validation.

use anyhow::{Context, Result};
use serde_json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tracing::{debug, info};

use deacon_core::config::{ConfigLoader, DiscoveryResult};
use deacon_core::errors::{ConfigError, DeaconError};
use deacon_core::observability::{TimedSpan, config_resolve_span};
use deacon_core::redaction::{RedactionConfig, redact_if_enabled};
use deacon_core::secrets::SecretsCollection;
use deacon_core::variable::{SubstitutionContext, SubstitutionOptions};

use crate::cli::{ConfigCommands, OutputFormat};
use crate::commands::shared::stdout_document::write_stdout_document;

/// Config command arguments
#[derive(Debug, Clone)]
pub struct ConfigArgs {
    /// How a mistake the reference CLI tolerates in the configuration is treated
    /// (#916): tolerated with one warning by default, an error under `--strict`.
    pub strictness: deacon_core::strict::Strictness,
    pub command: ConfigCommands,
    pub workspace_folder: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    /// REPLACE base (`--override-config`): replaces the discovered config (#285).
    pub override_config_path: Option<PathBuf>,
    /// CLI `--merge-config` fragments deep-overlaid on the base (highest layer).
    pub cli_merge_paths: Vec<PathBuf>,
    pub secrets_files: Vec<PathBuf>,
    pub redaction_config: RedactionConfig,
}

/// Execute the config command
pub async fn execute_config(args: ConfigArgs) -> Result<()> {
    // Start standardized span for configuration resolution
    let timed_span = TimedSpan::new(config_resolve_span(
        args.workspace_folder.as_deref().unwrap_or(Path::new(".")),
    ));

    let result = {
        let _guard = timed_span.span().enter();

        info!("Starting config command execution");
        debug!("Config args: {:?}", args);

        match args.command {
            ConfigCommands::Substitute {
                dry_run,
                strict_substitution,
                max_depth,
                nested,
                output_format,
            } => {
                let substitute_args = ConfigSubstituteArgs {
                    strictness: args.strictness,
                    dry_run,
                    strict_substitution,
                    max_depth,
                    enable_nested: nested,
                    output_format,
                    workspace_folder: args.workspace_folder,
                    config_path: args.config_path,
                    override_config_path: args.override_config_path,
                    cli_merge_paths: args.cli_merge_paths,
                    secrets_files: args.secrets_files,
                    redaction_config: args.redaction_config.clone(),
                };
                execute_config_substitute(substitute_args).await
            }
        }
    };

    // Complete the timed span with duration
    timed_span.complete();
    result
}

/// Execute the config substitute command
#[derive(Debug)]
struct ConfigSubstituteArgs {
    strictness: deacon_core::strict::Strictness,
    dry_run: bool,
    strict_substitution: bool,
    max_depth: usize,
    enable_nested: bool,
    output_format: OutputFormat,
    workspace_folder: Option<PathBuf>,
    config_path: Option<PathBuf>,
    override_config_path: Option<PathBuf>,
    cli_merge_paths: Vec<PathBuf>,
    secrets_files: Vec<PathBuf>,
    redaction_config: RedactionConfig,
}

/// Execute the config substitute command
async fn execute_config_substitute(args: ConfigSubstituteArgs) -> Result<()> {
    info!("Starting config substitute command");

    // Determine workspace folder
    let workspace_folder = args.workspace_folder.as_deref().unwrap_or(Path::new("."));

    // Load secrets if provided
    let secrets = if !args.secrets_files.is_empty() {
        Some(SecretsCollection::load_from_files(&args.secrets_files)?)
    } else {
        None
    };

    // Base config selection (replace semantics for `--override-config`, #285):
    // the override file replaces `--config`/discovery outright; otherwise
    // `--config`; otherwise discovery. The CLI `--merge-config` fragments then
    // deep-overlay on top (highest precedence).
    let base_path = if let Some(override_path) = args.override_config_path.as_ref() {
        override_path.clone()
    } else if let Some(config_path) = args.config_path.as_ref() {
        config_path.clone()
    } else {
        match ConfigLoader::discover_config(workspace_folder).await? {
            DiscoveryResult::Single(path) => path,
            DiscoveryResult::Multiple(paths) => {
                let display_paths: Vec<String> = paths
                    .iter()
                    .map(|p| {
                        p.strip_prefix(workspace_folder)
                            .unwrap_or(p)
                            .to_string_lossy()
                            .to_string()
                    })
                    .collect();
                return Err(DeaconError::Config(ConfigError::MultipleConfigs {
                    paths: display_paths,
                })
                .into());
            }
            DiscoveryResult::None(default) => {
                return Err(DeaconError::Config(ConfigError::NotFound {
                    path: default.to_string_lossy().to_string(),
                })
                .into());
            }
        }
    };

    // The base resolves its `extends` chain, as the shared loader's does (#1120); each
    // `--merge-config` fragment is one document, as there.
    let base_config = ConfigLoader::load_with_extends(&base_path, args.strictness).await?;
    let mut configs = vec![base_config];
    // Deep-overlay each CLI `--merge-config` fragment in order (later wins).
    for merge_path in &args.cli_merge_paths {
        configs.push(ConfigLoader::load_from_path(merge_path, args.strictness).await?);
    }

    let merged = deacon_core::config::ConfigMerger::merge_documents(&configs);

    // Apply variable substitution with secrets and advanced options
    let (config, substitution_report) = {
        let mut substitution_context = SubstitutionContext::new(workspace_folder)?;
        if let Some(ref secrets) = secrets {
            for (key, value) in secrets.as_env_vars() {
                substitution_context
                    .local_env
                    .insert(key.clone(), value.clone());
            }
        }

        let substitution_options = SubstitutionOptions {
            max_depth: args.max_depth,
            strict: args.strict_substitution,
            enable_nested: args.enable_nested,
        };

        // Use advanced substitution with specified options
        let mut report = deacon_core::variable::SubstitutionReport::new();
        let substituted_config = merged.apply_variable_substitution_advanced(
            &substitution_context,
            &substitution_options,
            &mut report,
        )?;

        (substituted_config, report)
    };
    // The post-substitution checks every command that loads a configuration runs
    // (#1116 follow-up), on the configuration this command substituted.
    ConfigLoader::validate_substituted(&config, &base_path, args.strictness)?;

    // Prepare output data
    let output_data = ConfigSubstituteOutput {
        dry_run: args.dry_run,
        configuration: config,
        substitution_report: substitution_report.clone(),
        options: ConfigSubstituteOptions {
            strict_substitution: args.strict_substitution,
            max_depth: args.max_depth,
            enable_nested: args.enable_nested,
        },
    };

    // Output results based on format
    match args.output_format {
        OutputFormat::Json => {
            let mut json_output = serde_json::to_string_pretty(&output_data)?;
            // Apply redaction to JSON output
            json_output = redact_if_enabled(&json_output, &args.redaction_config);
            write_stdout_document(&json_output)
                .context("Failed to write the config substitute result to stdout")?;
        }
        OutputFormat::Text => {
            write_text_output(
                &mut io::stdout().lock(),
                &output_data,
                &args.redaction_config,
            )
            .context("Failed to write the config substitute result to stdout")?;
        }
    }

    // Summary logging
    info!(
        "Completed config substitute: dry_run={} substitutions={} unknown={} cycles={} passes={}",
        args.dry_run,
        substitution_report.replacements.len(),
        substitution_report.unknown_variables.len(),
        substitution_report.cycle_warnings.len(),
        substitution_report.passes
    );

    Ok(())
}

/// Output structure for config substitute command
#[derive(Debug, serde::Serialize)]
struct ConfigSubstituteOutput {
    dry_run: bool,
    configuration: deacon_core::config::DevContainerConfig,
    substitution_report: deacon_core::variable::SubstitutionReport,
    options: ConfigSubstituteOptions,
}

/// Options used for substitution
#[derive(Debug, serde::Serialize)]
struct ConfigSubstituteOptions {
    strict_substitution: bool,
    max_depth: usize,
    enable_nested: bool,
}

/// Write the text format output to `out`.
fn write_text_output(
    out: &mut impl Write,
    output: &ConfigSubstituteOutput,
    redaction_config: &RedactionConfig,
) -> io::Result<()> {
    writeln!(out, "Configuration Substitution Results")?;
    writeln!(out, "=================================")?;
    writeln!(out)?;

    if output.dry_run {
        writeln!(out, "Mode: DRY RUN (preview only)")?;
    } else {
        writeln!(out, "Mode: LIVE")?;
    }
    writeln!(out)?;

    writeln!(out, "Substitution Options:")?;
    writeln!(
        out,
        "  Strict mode: {}",
        if output.options.strict_substitution {
            "enabled"
        } else {
            "disabled"
        }
    )?;
    writeln!(out, "  Max depth: {}", output.options.max_depth)?;
    writeln!(
        out,
        "  Nested resolution: {}",
        if output.options.enable_nested {
            "enabled"
        } else {
            "disabled"
        }
    )?;
    writeln!(
        out,
        "  Passes performed: {}",
        output.substitution_report.passes
    )?;
    writeln!(out)?;

    writeln!(out, "Substitution Report:")?;
    if output.substitution_report.replacements.is_empty() {
        writeln!(out, "  No variables substituted")?;
    } else {
        writeln!(
            out,
            "  Variables substituted ({}):",
            output.substitution_report.replacements.len()
        )?;
        for (var, value) in &output.substitution_report.replacements {
            // Apply redaction to sensitive values
            let redacted_value = redact_if_enabled(value, redaction_config);
            // Truncate long values for readability
            let display_value = if redacted_value.len() > 50 {
                format!("{}...", &redacted_value[..47])
            } else {
                redacted_value
            };
            writeln!(out, "    {} -> {}", var, display_value)?;
        }
    }

    if !output.substitution_report.unknown_variables.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "  Unknown variables ({}):",
            output.substitution_report.unknown_variables.len()
        )?;
        for var in &output.substitution_report.unknown_variables {
            writeln!(out, "    {}", var)?;
        }
    }

    if !output.substitution_report.cycle_warnings.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "  Cycle warnings ({}):",
            output.substitution_report.cycle_warnings.len()
        )?;
        for warning in &output.substitution_report.cycle_warnings {
            writeln!(out, "    {}", warning)?;
        }
    }

    if !output.substitution_report.failed_variables.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "  Failed variables (strict mode) ({}):",
            output.substitution_report.failed_variables.len()
        )?;
        for var in &output.substitution_report.failed_variables {
            writeln!(out, "    {}", var)?;
        }
    }

    writeln!(out)?;
    writeln!(
        out,
        "Configuration Name: {}",
        output.configuration.name.as_deref().unwrap_or("(unnamed)")
    )?;
    writeln!(
        out,
        "Configuration Image: {}",
        output.configuration.image.as_deref().unwrap_or("(none)")
    )?;

    if output.dry_run {
        writeln!(out)?;
        writeln!(out, "This was a dry run. No changes were applied.")?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_config_substitute_basic() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "ubuntu:20.04",
            "workspaceFolder": "${localWorkspaceFolder}/src"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ConfigSubstituteArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            dry_run: true,
            strict_substitution: false,
            max_depth: 5,
            enable_nested: true,
            output_format: OutputFormat::Json,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            override_config_path: None,
            cli_merge_paths: vec![],
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
        };

        let result = execute_config_substitute(args).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_config_substitute_strict_mode() {
        let temp_dir = TempDir::new().unwrap();
        let config_path = temp_dir.path().join("devcontainer.json");

        let config_content = r#"{
            "name": "test-container",
            "image": "ubuntu:20.04",
            "workspaceFolder": "${unknownVariable}/src"
        }"#;

        fs::write(&config_path, config_content).unwrap();

        let args = ConfigSubstituteArgs {
            strictness: deacon_core::strict::Strictness::Strict,
            dry_run: true,
            strict_substitution: true,
            max_depth: 5,
            enable_nested: true,
            output_format: OutputFormat::Json,
            workspace_folder: Some(temp_dir.path().to_path_buf()),
            config_path: Some(config_path),
            override_config_path: None,
            cli_merge_paths: vec![],
            secrets_files: vec![],
            redaction_config: RedactionConfig::default(),
        };

        let result = execute_config_substitute(args).await;

        // Should fail in strict mode with unknown variable
        assert!(result.is_err());
    }
}

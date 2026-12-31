//! Templates command implementation
//!
//! Implements the `deacon templates` subcommands for pulling and applying
//! DevContainer templates. Follows the CLI specification for template management.

use crate::cli::TemplateCommands;
use crate::commands::shared::stdout_document::{write_stdout_document, write_stdout_text};
use anyhow::{Context, Result};
use deacon_core::oci::{TemplateRef, default_fetcher, default_fetcher_with_cache_dir};
use deacon_core::registry_parser::parse_registry_reference;
use deacon_core::templates::FeatureToAdd;
use std::path::PathBuf;
use tracing::{debug, info, instrument, warn};

/// Templates command arguments
#[derive(Debug, Clone)]
pub struct TemplatesArgs {
    pub command: TemplateCommands,
    /// The global `--workspace-folder`, only when it was typed on the command line.
    /// `templates apply` reads it as the target folder (the reference CLI's flag).
    pub workspace_folder: Option<PathBuf>,
    #[allow(dead_code)] // Reserved for future use
    pub config_path: Option<PathBuf>,
    /// `--strict` / `DEACON_STRICT`: `templates apply` copies no ownership from the
    /// template archive (#969).
    pub strictness: deacon_core::strict::Strictness,
}

/// Execute the templates command
#[instrument(level = "debug")]
pub async fn execute_templates(args: TemplatesArgs) -> Result<()> {
    match args.command {
        TemplateCommands::Pull { registry_ref, json } => {
            execute_templates_pull(&registry_ref, json).await
        }
        TemplateCommands::Apply {
            template,
            template_id,
            option,
            template_args,
            features,
            output,
            workspace_folder_short,
            tmp_dir,
            force,
            dry_run,
            omit_paths,
        } => {
            let request = ApplyRequest::resolve(ApplyInputs {
                template,
                template_id,
                option,
                template_args,
                features,
                output,
                workspace_folder_short,
                workspace_folder: args.workspace_folder,
                tmp_dir,
                force,
                dry_run,
                omit_paths,
                strict: args.strictness.is_strict(),
            })?;
            execute_templates_apply(request).await
        }
    }
}

/// `templates apply`'s inputs as parsed, in both spellings (deacon's and the reference
/// CLI's, #899).
#[derive(Debug, Clone, Default)]
struct ApplyInputs {
    template: Option<String>,
    template_id: Option<String>,
    option: Vec<String>,
    template_args: Option<String>,
    features: Option<String>,
    output: Option<String>,
    workspace_folder_short: Option<PathBuf>,
    workspace_folder: Option<PathBuf>,
    tmp_dir: Option<PathBuf>,
    force: bool,
    dry_run: bool,
    omit_paths: Option<String>,
    strict: bool,
}

/// One `templates apply` run, with every input validated and each pair of spellings
/// reduced to one value. Built before anything is fetched or written, so a malformed
/// argument fails without touching the network or the target folder — as the reference
/// CLI does.
#[derive(Debug, Clone, PartialEq)]
struct ApplyRequest {
    template: String,
    /// `(name, value)` from `--option` and `--template-args`, in that order.
    options: Vec<(String, String)>,
    features: Vec<FeatureToAdd>,
    output_dir: Option<PathBuf>,
    tmp_dir: Option<PathBuf>,
    force: bool,
    dry_run: bool,
    omit_paths: Vec<String>,
    /// Strict mode: write every file as the invoking user, copying no ownership from the
    /// template archive (#969).
    strict: bool,
}

impl ApplyRequest {
    fn resolve(inputs: ApplyInputs) -> Result<Self> {
        // clap's `template_source` group guarantees exactly one of the two.
        let template = match (inputs.template, inputs.template_id) {
            (Some(template), None) | (None, Some(template)) => template,
            (Some(_), Some(_)) => {
                anyhow::bail!(
                    "The template was given twice: pass it positionally or with --template-id, \
                     not both"
                )
            }
            (None, None) => {
                anyhow::bail!("No template given: pass it positionally or with --template-id")
            }
        };

        let targets: Vec<PathBuf> = [
            inputs.output.map(PathBuf::from),
            inputs.workspace_folder_short,
            inputs.workspace_folder,
        ]
        .into_iter()
        .flatten()
        .collect();
        if targets.len() > 1 {
            anyhow::bail!(
                "The target folder was given more than once: --output, --workspace-folder and \
                 -w name the same input, so give one of them"
            );
        }
        let output_dir = targets.into_iter().next();

        let mut options = parse_option_flags(&inputs.option)?;
        let from_json = parse_template_args(inputs.template_args.as_deref())?;
        for (name, value) in from_json {
            if options.iter().any(|(existing, _)| *existing == name) {
                anyhow::bail!(
                    "Template option '{name}' is given by both --option and --template-args; \
                     give it once"
                );
            }
            options.push((name, value));
        }

        Ok(Self {
            template,
            options,
            features: parse_features(inputs.features.as_deref())?,
            output_dir,
            tmp_dir: inputs.tmp_dir,
            force: inputs.force,
            dry_run: inputs.dry_run,
            omit_paths: parse_omit_paths(inputs.omit_paths.as_deref())?,
            strict: inputs.strict,
        })
    }
}

/// `--option key=value`, repeatable. A key given twice keeps its last value.
fn parse_option_flags(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut options: Vec<(String, String)> = Vec::with_capacity(raw.len());
    for option_str in raw {
        let Some((key, value)) = option_str.split_once('=') else {
            anyhow::bail!("Invalid option format '{option_str}'. Use key=value format.");
        };
        let (key, value) = (key.trim().to_string(), value.trim().to_string());
        options.retain(|(existing, _)| *existing != key);
        options.push((key, value));
    }
    Ok(options)
}

/// `--template-args`: a JSON (JSONC) object whose values are strings — the reference CLI's
/// shape (`templatesCLI/apply.ts`). Absent means no options.
fn parse_template_args(raw: Option<&str>) -> Result<Vec<(String, String)>> {
    const EXAMPLE: &str = r#"'{"imageVariant": "3.20"}'"#;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let value = deacon_core::jsonc::parse(raw).map_err(|e| {
        anyhow::anyhow!("Invalid --template-args ({e}). Provide a JSON object, e.g. {EXAMPLE}")
    })?;
    let Some(object) = value.as_object() else {
        anyhow::bail!(
            "Invalid --template-args: expected a JSON object of string values, got {}. \
             Provide e.g. {EXAMPLE}",
            json_type_name(&value)
        );
    };
    object
        .iter()
        .map(|(name, value)| match value.as_str() {
            Some(text) => Ok((name.clone(), text.to_string())),
            None => Err(anyhow::anyhow!(
                "Invalid --template-args: the value of '{name}' must be a string, got {}",
                json_type_name(value)
            )),
        })
        .collect()
}

/// `--features`: a JSON (JSONC) array of `{"id": "<ref>", "options": {…}}`, the reference
/// CLI's shape. Each entry needs a non-empty string `id`; `options`, when given, must be an
/// object. Absent means no Features.
fn parse_features(raw: Option<&str>) -> Result<Vec<FeatureToAdd>> {
    const EXAMPLE: &str = r#"'[{"id": "ghcr.io/devcontainers/features/git:1", "options": {}}]'"#;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let value = deacon_core::jsonc::parse(raw).map_err(|e| {
        anyhow::anyhow!("Invalid --features ({e}). Provide a JSON array, e.g. {EXAMPLE}")
    })?;
    let Some(items) = value.as_array() else {
        anyhow::bail!(
            "Invalid --features: expected a JSON array, got {}. Provide e.g. {EXAMPLE}",
            json_type_name(&value)
        );
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let id = item
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Invalid --features: entry {index} needs a non-empty string \"id\""
                    )
                })?;
            let options = match item.get("options") {
                None | Some(serde_json::Value::Null) => serde_json::json!({}),
                Some(options @ serde_json::Value::Object(_)) => options.clone(),
                Some(other) => anyhow::bail!(
                    "Invalid --features: the \"options\" of '{id}' must be an object, got {}",
                    json_type_name(other)
                ),
            };
            Ok(FeatureToAdd {
                id: id.to_string(),
                options,
            })
        })
        .collect()
}

fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// Execute templates pull command
#[instrument(level = "debug")]
async fn execute_templates_pull(registry_ref: &str, json: bool) -> Result<()> {
    debug!("Pulling template from registry reference: {}", registry_ref);

    // Parse registry reference
    let (registry_url, namespace, name, tag) = parse_registry_reference(registry_ref)?;
    let tag = tag.unwrap_or_else(|| "latest".to_string());

    let template_ref = TemplateRef::new(registry_url, namespace, name, Some(tag));

    info!("Pulling template: {}", template_ref.reference());

    // Create OCI client and fetch from registry
    let fetcher =
        default_fetcher().map_err(|e| anyhow::anyhow!("Failed to create OCI client: {}", e))?;

    let downloaded_template = fetcher
        .fetch_template(&template_ref)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to pull template: {}", e))?;

    if json {
        let result = serde_json::json!({
            "command": "pull",
            "status": "success",
            "digest": downloaded_template.digest,
            "message": format!(
                "Successfully pulled {} to {}",
                template_ref.reference(),
                downloaded_template.path.display()
            ),
            "cachePath": downloaded_template.path.to_string_lossy(),
        });
        write_stdout_document(&serde_json::to_string_pretty(&result)?)
            .context("Failed to write the pull result to stdout")?;
    } else {
        write_stdout_text(&format!(
            "Command: pull\nStatus: success\nDigest: {}\nCache Path: {}\nMessage: Successfully pulled {} to {}\n",
            downloaded_template.digest,
            downloaded_template.path.to_string_lossy(),
            template_ref.reference(),
            downloaded_template.path.display()
        ))
        .context("Failed to write the pull result to stdout")?;
    }

    Ok(())
}

/// Execute templates apply command
#[instrument(level = "debug")]
async fn execute_templates_apply(request: ApplyRequest) -> Result<()> {
    use deacon_core::templates::{ApplyOptions, apply_template, parse_template_metadata};
    use std::fs;
    use std::path::Path;

    let ApplyRequest {
        template,
        options,
        features,
        output_dir,
        tmp_dir,
        force,
        dry_run,
        omit_paths,
        strict,
    } = request;
    let template = template.as_str();

    debug!(
        "Applying template: {} with {} options, {} features, output: {:?}, force: {}, dry_run: {}",
        template,
        options.len(),
        features.len(),
        output_dir,
        force,
        dry_run
    );

    // Determine output directory (default to current directory)
    let output_dir = match output_dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };

    debug!("Output directory: {}", output_dir.display());

    // Check if template is a local path or registry reference
    let template_path = Path::new(template);
    // `ownership` is what the template's archive records; a local template directory has
    // no archive, so nothing to copy (the reference applies only registry templates).
    let (template_dir, metadata, ownership) = if template_path.exists() && template_path.is_dir() {
        // Local template directory
        debug!(
            "Using local template directory: {}",
            template_path.display()
        );
        if let Some(tmp_dir) = &tmp_dir {
            debug!(
                "--tmp-dir {} unused: a local template directory is applied in place",
                tmp_dir.display()
            );
        }
        let metadata_file = template_path.join("devcontainer-template.json");
        let metadata = parse_template_metadata(&metadata_file)
            .map_err(|e| anyhow::anyhow!("Failed to parse template metadata: {}", e))?;
        (template_path.to_path_buf(), metadata, None)
    } else {
        // Registry reference - fetch template first
        debug!("Fetching template from registry: {}", template);

        let (registry_url, namespace, name, tag) = parse_registry_reference(template)?;
        let template_ref = TemplateRef::new(registry_url, namespace, name, tag);

        // `--tmp-dir` replaces the shared cache as the place the template is downloaded
        // and extracted to (the reference CLI's `--tmp-dir`).
        let fetcher = match &tmp_dir {
            Some(dir) => default_fetcher_with_cache_dir(absolute_path(dir)?),
            None => default_fetcher(),
        }
        .map_err(|e| anyhow::anyhow!("Failed to create OCI client: {}", e))?;

        let downloaded_template = fetcher
            .fetch_template(&template_ref)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to fetch template: {}", e))?;

        let metadata_file = downloaded_template.path.join("devcontainer-template.json");
        let metadata = parse_template_metadata(&metadata_file)
            .map_err(|e| anyhow::anyhow!("Failed to parse template metadata: {}", e))?;

        (
            downloaded_template.path,
            metadata,
            Some(downloaded_template.ownership),
        )
    };

    let strictness = if strict {
        deacon_core::strict::Strictness::Strict
    } else {
        deacon_core::strict::Strictness::Reference
    };
    let option_values = resolve_option_values(&metadata, &options, strictness)?;

    // Create output directory if it doesn't exist (except in dry-run mode). Only now,
    // once the template has been found and its options validated, so a run that fails
    // leaves no empty folder behind.
    if !output_dir.exists() && !dry_run {
        fs::create_dir_all(&output_dir)?;
        info!("Created output directory: {}", output_dir.display());
    }

    // Log resolved options
    info!(
        "Template: {} ({})",
        metadata.id,
        metadata.name.as_deref().unwrap_or("No name")
    );
    for (key, value) in &option_values {
        debug!("Option '{}' = {:?}", key, value);
    }

    // Configure apply options
    let apply_options = ApplyOptions {
        options: option_values,
        overwrite: force,
        dry_run,
        omit_paths: omit_paths.clone(),
    };

    // Apply the template
    let result = apply_template(&template_dir, &output_dir, &apply_options)?;

    // Report results. A `--dry-run` preview is the output the user explicitly
    // asked for, so it goes to stdout as a result (matching the config
    // substitute dry-run) and stays visible at the quiet default log level. A
    // live apply reports progress via `info!` (quiet by default, like `up`).
    if dry_run {
        write_stdout_document(&format!(
            "DRY RUN: Would process {} files",
            result.files_processed
        ))
        .context("Failed to write the dry-run preview to stdout")?;
    } else {
        info!("Successfully processed {} files", result.files_processed);
    }

    if result.files_skipped > 0 {
        info!(
            "Skipped {} existing files (use --force to overwrite)",
            result.files_skipped
        );
    }

    // Show actions taken/planned
    for action in &result.actions {
        match action {
            deacon_core::templates::PlannedAction::CopyFile {
                src,
                dest,
                has_substitutions,
            } => {
                let action_str = if dry_run { "Would copy" } else { "Copied" };
                let subst_str = if *has_substitutions {
                    " (with variable substitution)"
                } else {
                    ""
                };
                if dry_run {
                    write_stdout_document(&format!(
                        "{} {} -> {}{}",
                        action_str,
                        src.display(),
                        dest.display(),
                        subst_str
                    ))
                    .context("Failed to write the dry-run preview to stdout")?;
                } else {
                    info!(
                        "{} {} -> {}{}",
                        action_str,
                        src.display(),
                        dest.display(),
                        subst_str
                    );
                }
            }
            deacon_core::templates::PlannedAction::SkipExistingFile { dest } => {
                info!("Skipped existing file: {}", dest.display());
            }
            deacon_core::templates::PlannedAction::OverwriteFile {
                src,
                dest,
                has_substitutions,
            } => {
                let action_str = if dry_run {
                    "Would overwrite"
                } else {
                    "Overwritten"
                };
                let subst_str = if *has_substitutions {
                    " (with variable substitution)"
                } else {
                    ""
                };
                if dry_run {
                    write_stdout_document(&format!(
                        "{} {} -> {}{}",
                        action_str,
                        src.display(),
                        dest.display(),
                        subst_str
                    ))
                    .context("Failed to write the dry-run preview to stdout")?;
                } else {
                    info!(
                        "{} {} -> {}{}",
                        action_str,
                        src.display(),
                        dest.display(),
                        subst_str
                    );
                }
            }
        }
    }

    // Show substitution summary
    if !result.substitution_report.replacements.is_empty() {
        debug!(
            "Variable substitutions made: {}",
            result.substitution_report.replacements.len()
        );
        for (var, value) in &result.substitution_report.replacements {
            debug!("  ${{{}}}: {}", var, value);
        }
    }

    if !result.substitution_report.unknown_variables.is_empty() {
        warn!(
            "Template options with no value were replaced with an empty string: {:?}",
            result.substitution_report.unknown_variables
        );
    }

    if !features.is_empty() {
        add_features_to_applied_config(&result, &output_dir, &features, dry_run).await?;
    }

    // Last, once every file is in its final form: hand what was written to the owners the
    // template's archive records, as the reference does when run as root (#969).
    if let (Some(ownership), false) = (&ownership, dry_run) {
        apply_archive_ownership(ownership, &result, &output_dir, &omit_paths, strict).await?;
    }

    info!(
        "Template application completed. Files processed: {}, skipped: {}",
        result.files_processed, result.files_skipped
    );

    // The reference CLI's result document: every file the apply wrote, relative to the
    // target and spelled `./<path>` with `/` separators. A dry run wrote nothing and has
    // already printed its preview.
    if !dry_run {
        write_stdout_document(&applied_files_document(&result, &output_dir)?)
            .context("Failed to write the applied files to stdout")?;
    }

    Ok(())
}

/// Resolve the option values for `metadata` from the `(name, value)` pairs the user gave,
/// then fill every option left unset from its declared default.
///
/// The reference CLI validates nothing here (`fetchTemplate`,
/// `spec-configuration/containerTemplatesOCI.ts`; #1036): every value the user gave is
/// substituted exactly as written, an option the template does not declare included,
/// and an unset option takes its declared `default` only when that default is truthy
/// (`if (_default)`), so a `false` or empty default leaves the placeholder empty. deacon
/// does the same and warns once per value the template would not accept.
///
/// Under `--strict`, two of those warnings are refusals, because the templates spec
/// forbids the value (`parity/spec/c95ffeed/devcontainer-templates.md`):
/// - a value outside a declared `enum`: "A strict list of allowed string values.
///   Free-form values are **not** allowed." (`optionId.enum`);
/// - a value other than `true`/`false` for a `boolean` option: "Valid types are
///   currently: `boolean`, `string`" (`optionId.type`).
///
/// An undeclared option and an option with neither a value nor a default only warn in
/// both modes: no spec sentence forbids them (`optionId.default` is optional and
/// nothing makes an option required).
fn resolve_option_values(
    metadata: &deacon_core::templates::TemplateMetadata,
    options: &[(String, String)],
    strictness: deacon_core::strict::Strictness,
) -> Result<std::collections::HashMap<String, deacon_core::features::OptionValue>> {
    use deacon_core::features::{FeatureOption, OptionValue};

    let mut option_values = std::collections::HashMap::new();
    for (key, value) in options {
        match metadata.options.get(key) {
            None => warn!(
                "Template option '{}' is not declared by the template (declared: {:?}); \
                 substituting it as given",
                key,
                metadata.options.keys().collect::<Vec<_>>()
            ),
            Some(FeatureOption::Boolean { .. }) => {
                if !matches!(value.to_lowercase().as_str(), "true" | "false") {
                    strictness.tolerate(format_args!(
                        "Invalid boolean value '{value}' for option '{key}'. Use 'true' or 'false'."
                    ))?;
                }
            }
            Some(FeatureOption::String { r#enum, .. }) => {
                if let Some(choices) = r#enum.as_ref().filter(|c| !c.contains(value)) {
                    strictness.tolerate(format_args!(
                        "Invalid value '{value}' for option '{key}'. Valid choices: {choices:?}"
                    ))?;
                }
            }
        }
        option_values.insert(key.clone(), OptionValue::String(value.clone()));
    }

    // Fill each unset option from a TRUTHY default, as the reference does.
    for (option_name, option_def) in &metadata.options {
        if option_values.contains_key(option_name) {
            continue;
        }
        match option_def.default_value() {
            Some(OptionValue::Boolean(false)) | None => {}
            Some(OptionValue::String(text)) if text.is_empty() => {}
            Some(default_value) => {
                option_values.insert(option_name.clone(), default_value);
            }
        }
    }
    Ok(option_values)
}

/// Add `--features` to the `devcontainer.json` this run applied (#899).
///
/// The reference CLI edits the first applied file whose path ends in `devcontainer.json`
/// and, when there is none, says so and still succeeds. deacon picks the first such file
/// in path order among the files THIS run wrote: a `devcontainer.json` that already
/// existed and was kept (no `--force`) is the user's, and is not edited.
async fn add_features_to_applied_config(
    result: &deacon_core::templates::ApplyResult,
    output_dir: &std::path::Path,
    features: &[FeatureToAdd],
    dry_run: bool,
) -> Result<()> {
    use deacon_core::templates::{PlannedAction, add_features_to_config_text};

    let is_config = |dest: &std::path::Path| {
        dest.strip_prefix(output_dir)
            .unwrap_or(dest)
            .to_string_lossy()
            .ends_with("devcontainer.json")
    };
    let mut written: Vec<&std::path::Path> = result
        .actions
        .iter()
        .filter_map(|action| match action {
            PlannedAction::CopyFile { dest, .. } | PlannedAction::OverwriteFile { dest, .. } => {
                Some(dest.as_path())
            }
            PlannedAction::SkipExistingFile { .. } => None,
        })
        .filter(|dest| is_config(dest))
        .collect();
    written.sort();

    let Some(target) = written.first() else {
        let kept = result.actions.iter().any(
            |action| matches!(action, PlannedAction::SkipExistingFile { dest } if is_config(dest)),
        );
        if kept {
            warn!(
                "Did not add {} Features: the template's devcontainer.json already exists in \
                 the target folder and was kept (use --force to overwrite it)",
                features.len()
            );
        } else {
            warn!("Could not find a devcontainer.json to apply selected Features onto.");
        }
        return Ok(());
    };

    if dry_run {
        return write_stdout_document(&format!(
            "Would add {} Features to {}",
            features.len(),
            target.display()
        ))
        .context("Failed to write the dry-run preview to stdout");
    }

    let text = tokio::fs::read_to_string(target)
        .await
        .with_context(|| format!("Failed to read {}", target.display()))?;
    let updated = add_features_to_config_text(&text, features)
        .with_context(|| format!("Failed to add Features to {}", target.display()))?;
    if updated != text {
        tokio::fs::write(target, updated)
            .await
            .with_context(|| format!("Failed to write {}", target.display()))?;
        info!(
            "Updated {} with {} Features",
            target.display(),
            features.len()
        );
    }
    Ok(())
}

/// Give the paths this run wrote the uid/gid the template's archive records, as the
/// reference CLI's extraction does when run as root, and warn each time it does (#969).
///
/// Nothing happens under `--strict`, when not running as root, or when the archive's
/// owner is already the invoking user — see
/// [`deacon_core::templates::ownership::plan_ownership_changes`].
async fn apply_archive_ownership(
    ownership: &deacon_core::templates::ownership::TemplateOwnership,
    result: &deacon_core::templates::ApplyResult,
    output_dir: &std::path::Path,
    omit_paths: &[String],
    strict: bool,
) -> Result<()> {
    use deacon_core::templates::ownership::{
        ProcessIds, apply_ownership_changes, ownership_warning, plan_ownership_changes,
    };

    let written: std::collections::HashSet<String> = written_relative_paths(result, output_dir)
        .into_iter()
        .collect();
    let ownership = ownership.clone();
    let output_dir = output_dir.to_path_buf();
    let omit_paths = omit_paths.to_vec();
    let changes = tokio::task::spawn_blocking(move || -> Result<_> {
        let changes = plan_ownership_changes(
            &ownership,
            &output_dir,
            &written,
            &omit_paths,
            ProcessIds::current(),
            strict,
            |path| {
                std::fs::symlink_metadata(path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            },
        );
        apply_ownership_changes(&changes)
            .context("Failed to give the applied files the template archive's owner")?;
        Ok((changes, output_dir))
    })
    .await
    .context("template ownership task failed")??;
    let (changes, output_dir) = changes;
    if let Some(message) = ownership_warning(&changes, &output_dir) {
        warn!("{message}");
    }
    Ok(())
}

/// The files `result` wrote, relative to `output_dir` and joined with `/`.
fn written_relative_paths(
    result: &deacon_core::templates::ApplyResult,
    output_dir: &std::path::Path,
) -> Vec<String> {
    result
        .actions
        .iter()
        .filter_map(|action| match action {
            deacon_core::templates::PlannedAction::CopyFile { dest, .. }
            | deacon_core::templates::PlannedAction::OverwriteFile { dest, .. } => Some(dest),
            deacon_core::templates::PlannedAction::SkipExistingFile { .. } => None,
        })
        .map(|dest| {
            let relative = dest.strip_prefix(output_dir).unwrap_or(dest);
            relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect()
}

/// `path` made absolute against the current directory, without resolving symlinks.
fn absolute_path(path: &std::path::Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()
        .context("Failed to read the current directory")?
        .join(path))
}

/// Parse `--omit-paths`. Absent (or empty, as the reference treats it) means omit
/// nothing. Present must be a JSON (JSONC) array of strings, which is the reference
/// CLI's shape (`templatesCLI/apply.ts`).
fn parse_omit_paths(raw: Option<&str>) -> Result<Vec<String>> {
    let Some(raw) = raw.filter(|raw| !raw.trim().is_empty()) else {
        return Ok(Vec::new());
    };
    let value = deacon_core::jsonc::parse(raw).map_err(|e| {
        anyhow::anyhow!(
            "Invalid --omit-paths argument ({e}). Provide a JSON array, e.g. [\".github/*\"]"
        )
    })?;
    let Some(items) = value.as_array() else {
        return Err(anyhow::anyhow!(
            "Invalid --omit-paths argument. Provide a JSON array, e.g. [\".github/*\", \"file.ts\"]"
        ));
    };
    let mut paths = Vec::with_capacity(items.len());
    for item in items {
        let Some(path) = item.as_str() else {
            return Err(anyhow::anyhow!(
                "Invalid --omit-paths entry {item}. Each entry must be a string."
            ));
        };
        paths.push(path.to_string());
    }
    Ok(paths)
}

/// `{"files":["./<path>", …]}`: the files a `templates apply` wrote, as the reference
/// CLI prints them. Kept files (no `--force`) were not written and are not listed;
/// the list is in path order, so it is the same on every filesystem.
fn applied_files_document(
    result: &deacon_core::templates::ApplyResult,
    output_dir: &std::path::Path,
) -> Result<String> {
    let mut files: Vec<String> = written_relative_paths(result, output_dir)
        .into_iter()
        .map(|relative| format!("./{relative}"))
        .collect();
    files.sort();
    serde_json::to_string(&serde_json::json!({ "files": files }))
        .context("Failed to serialize the applied files")
}

#[cfg(test)]
mod tests {
    use super::{
        ApplyInputs, ApplyRequest, parse_features, parse_omit_paths, parse_template_args,
        resolve_option_values,
    };
    use deacon_core::templates::FeatureToAdd;
    use std::path::PathBuf;

    /// The #1036 template: an `enum` string, a boolean, and a string with no default.
    fn options_metadata() -> deacon_core::templates::TemplateMetadata {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("devcontainer-template.json");
        std::fs::write(
            &path,
            r#"{ "id": "opts", "options": {
                "flavor": { "type": "string", "enum": ["a", "b"], "default": "a" },
                "flag":   { "type": "boolean", "default": true },
                "off":    { "type": "boolean", "default": false },
                "nodef":  { "type": "string", "proposals": ["x"] }
            } }"#,
        )
        .unwrap();
        deacon_core::templates::parse_template_metadata(&path).unwrap()
    }

    fn resolve(
        given: &[(&str, &str)],
        strictness: deacon_core::strict::Strictness,
    ) -> anyhow::Result<std::collections::HashMap<String, String>> {
        let given: Vec<(String, String)> = given
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let values = resolve_option_values(&options_metadata(), &given, strictness)?;
        Ok(values
            .into_iter()
            .map(|(k, v)| {
                let text = match v {
                    deacon_core::features::OptionValue::String(s) => s,
                    deacon_core::features::OptionValue::Boolean(b) => b.to_string(),
                    other => format!("{other:?}"),
                };
                (k, text)
            })
            .collect())
    }

    /// #1036: in the default mode every value is substituted as given, as the
    /// reference's `fetchTemplate` does, and only truthy defaults fill the rest.
    #[test]
    fn option_values_are_taken_as_given_by_default() {
        use deacon_core::strict::Strictness::Reference;
        let control = resolve(&[("nodef", "x")], Reference).unwrap();
        assert_eq!(control["flavor"], "a");
        assert_eq!(control["flag"], "true");
        assert_eq!(control["nodef"], "x");
        assert!(
            !control.contains_key("off"),
            "a false default fills nothing"
        );

        let undeclared = resolve(&[("nodef", "x"), ("extra", "zzz")], Reference).unwrap();
        assert_eq!(undeclared["extra"], "zzz");
        let out_of_enum = resolve(&[("flavor", "c")], Reference).unwrap();
        assert_eq!(out_of_enum["flavor"], "c");
        let non_boolean = resolve(&[("flag", "maybe")], Reference).unwrap();
        assert_eq!(non_boolean["flag"], "maybe");
        let nothing = resolve(&[], Reference).unwrap();
        assert!(
            !nothing.contains_key("nodef"),
            "substituted as the empty string"
        );
    }

    /// Under `--strict`, the two values the templates spec forbids are refused; an
    /// undeclared option and a missing value are not.
    #[test]
    fn strict_refuses_only_what_the_spec_forbids() {
        use deacon_core::strict::Strictness::Strict;
        let err = resolve(&[("flavor", "c")], Strict).unwrap_err();
        assert!(err.to_string().contains("Valid choices"), "{err}");
        let err = resolve(&[("flag", "maybe")], Strict).unwrap_err();
        assert!(err.to_string().contains("Invalid boolean value"), "{err}");

        assert_eq!(
            resolve(&[("extra", "zzz")], Strict).unwrap()["extra"],
            "zzz"
        );
        assert!(!resolve(&[], Strict).unwrap().contains_key("nodef"));
        assert_eq!(
            resolve(&[("flag", "FALSE")], Strict).unwrap()["flag"],
            "FALSE"
        );
    }

    fn inputs() -> ApplyInputs {
        ApplyInputs {
            template_id: Some("./tmpl".to_string()),
            ..ApplyInputs::default()
        }
    }

    #[test]
    fn template_args_merge_with_option_flags() {
        let request = ApplyRequest::resolve(ApplyInputs {
            option: vec!["a=1".to_string()],
            template_args: Some(r#"{"b": "2", /* JSONC */ "c": "3",}"#.to_string()),
            ..inputs()
        })
        .expect("merges");
        assert_eq!(
            request.options,
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string()),
                ("c".to_string(), "3".to_string()),
            ]
        );
        assert_eq!(request.template, "./tmpl");
    }

    #[test]
    fn an_option_named_by_both_flags_is_refused() {
        let err = ApplyRequest::resolve(ApplyInputs {
            option: vec!["a=1".to_string()],
            template_args: Some(r#"{"a": "1"}"#.to_string()),
            ..inputs()
        })
        .expect_err("named twice");
        assert!(
            err.to_string()
                .contains("both --option and --template-args"),
            "{err}"
        );
    }

    #[test]
    fn the_target_folder_comes_from_exactly_one_spelling() {
        for (output, short, global) in [
            (Some("o"), None, None),
            (None, Some("w"), None),
            (None, None, Some("g")),
        ] {
            let request = ApplyRequest::resolve(ApplyInputs {
                output: output.map(str::to_string),
                workspace_folder_short: short.map(PathBuf::from),
                workspace_folder: global.map(PathBuf::from),
                ..inputs()
            })
            .expect("one spelling");
            let want = output.or(short).or(global).map(PathBuf::from);
            assert_eq!(request.output_dir, want);
        }
        assert_eq!(ApplyRequest::resolve(inputs()).unwrap().output_dir, None);
        let err = ApplyRequest::resolve(ApplyInputs {
            output: Some("o".to_string()),
            workspace_folder: Some(PathBuf::from("g")),
            ..inputs()
        })
        .expect_err("two spellings");
        assert!(err.to_string().contains("more than once"), "{err}");
    }

    #[test]
    fn template_args_must_be_an_object_of_strings() {
        for (raw, needle) in [
            ("[1]", "expected a JSON object"),
            (r#"{"x": 1}"#, "'x' must be a string"),
            (r#"{"x": true}"#, "'x' must be a string"),
            ("{bad", "Invalid --template-args"),
        ] {
            let err = parse_template_args(Some(raw)).expect_err(raw);
            assert!(err.to_string().contains(needle), "{raw}: {err}");
        }
        assert!(parse_template_args(None).unwrap().is_empty());
        assert!(parse_template_args(Some("{}")).unwrap().is_empty());
    }

    #[test]
    fn features_need_an_id_and_object_options() {
        let parsed = parse_features(Some(
            r#"[{"id": "ghcr.io/x/a:1", "options": {"v": "1"}}, {"id": "ghcr.io/x/b:1"}]"#,
        ))
        .expect("valid");
        assert_eq!(
            parsed,
            vec![
                FeatureToAdd {
                    id: "ghcr.io/x/a:1".to_string(),
                    options: serde_json::json!({"v": "1"}),
                },
                FeatureToAdd {
                    id: "ghcr.io/x/b:1".to_string(),
                    options: serde_json::json!({}),
                },
            ]
        );
        for (raw, needle) in [
            ("{}", "expected a JSON array"),
            (r#"[{"options": {}}]"#, "needs a non-empty string \"id\""),
            (r#"[{"id": ""}]"#, "needs a non-empty string \"id\""),
            (r#"[{"id": "a", "options": []}]"#, "must be an object"),
        ] {
            let err = parse_features(Some(raw)).expect_err(raw);
            assert!(err.to_string().contains(needle), "{raw}: {err}");
        }
        assert!(parse_features(None).unwrap().is_empty());
    }

    #[test]
    fn omit_paths_empty_string_is_empty() {
        assert!(parse_omit_paths(Some("")).unwrap().is_empty());
    }

    #[test]
    fn omit_paths_absent_is_empty() {
        assert!(parse_omit_paths(None).unwrap().is_empty());
    }

    #[test]
    fn omit_paths_parses_a_json_array() {
        let paths = parse_omit_paths(Some(r#"[".github/*","file.ts"]"#)).unwrap();
        assert_eq!(paths, vec![".github/*", "file.ts"]);
    }

    #[test]
    fn omit_paths_rejects_a_non_array() {
        let err = parse_omit_paths(Some(r#""file.ts""#)).unwrap_err();
        assert!(err.to_string().contains("JSON array"));
    }
}

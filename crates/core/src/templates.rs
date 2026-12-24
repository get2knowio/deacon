//! DevContainer templates system
//!
//! This module handles template metadata parsing and application with variable substitution.
//! It supports the core template workflow defined in the CLI specification:
//! - Template metadata parsing from devcontainer-template.json
//! - File copying with variable substitution
//! - Dry-run mode for previewing changes
//! - Overwrite protection

use crate::errors::{Result, TemplateError};
use crate::features::{FeatureOption, OptionValue};
use crate::variable::{SubstitutionContext, SubstitutionReport, VariableSubstitution};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, info, instrument, warn};

/// Template metadata structure representing devcontainer-template.json
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateMetadata {
    /// Template identifier (required)
    pub id: String,

    /// Template version
    #[serde(default)]
    pub version: Option<String>,

    /// Human-readable name
    #[serde(default)]
    pub name: Option<String>,

    /// Template description
    #[serde(default)]
    pub description: Option<String>,

    /// Documentation URL
    #[serde(default, rename = "documentationURL")]
    pub documentation_url: Option<String>,

    /// License URL
    #[serde(default, rename = "licenseURL")]
    pub license_url: Option<String>,

    /// Template options (reusing FeatureOption for consistency)
    #[serde(default)]
    pub options: HashMap<String, FeatureOption>,

    /// Recommended features (raw, as specified in issue)
    #[serde(default)]
    pub recommended_features: Option<serde_json::Value>,

    /// File list (optional, added during packaging)
    #[serde(default)]
    pub files: Option<Vec<String>>,

    /// Supported platforms
    #[serde(default)]
    pub platforms: Option<Vec<String>>,

    /// Template publisher
    #[serde(default)]
    pub publisher: Option<String>,

    /// Search keywords
    #[serde(default)]
    pub keywords: Option<Vec<String>>,
}

impl TemplateMetadata {
    /// Validate the template metadata
    pub fn validate(&self) -> std::result::Result<(), TemplateError> {
        // Required field validation
        if self.id.is_empty() {
            return Err(TemplateError::Validation {
                message: "Template id is required and cannot be empty".to_string(),
            });
        }

        // Validate option defaults
        for (option_name, option_def) in &self.options {
            if let Some(default_value) = option_def.default_value() {
                if let Err(err) = option_def.validate_value(&default_value) {
                    return Err(TemplateError::Validation {
                        message: format!(
                            "Default value for option '{}' is invalid: {}",
                            option_name, err
                        ),
                    });
                }
            }
        }

        Ok(())
    }
}

/// Template application options
#[derive(Debug, Clone, Default)]
pub struct ApplyOptions {
    /// Template option values
    pub options: HashMap<String, OptionValue>,
    /// Allow overwriting existing files (default: false)
    pub overwrite: bool,
    /// Dry run mode - plan actions without executing (default: false)
    pub dry_run: bool,
    /// Paths inside the template to skip, in the reference `--omit-paths` shape.
    ///
    /// A directory is named with a trailing `/*` (`".github/*"`). Anything else is
    /// an exact file path. Matching is the reference's (`containerCollectionsOCI.ts`
    /// `getBlob`): the walked path uses `/` and drops one leading `./`, the omit
    /// entry is compared as given, and a directory prefix keeps the slash the
    /// `*` replaced (`".github/*"` omits `".github/…"`, not a `.github` component
    /// anywhere in the tree).
    pub omit_paths: Vec<String>,
}

/// Planned action for template application
#[derive(Debug, Clone, PartialEq)]
pub enum PlannedAction {
    /// Copy a file from source to destination
    CopyFile {
        src: PathBuf,
        dest: PathBuf,
        has_substitutions: bool,
    },
    /// Skip copying file because it already exists
    SkipExistingFile { dest: PathBuf },
    /// Overwrite existing file
    OverwriteFile {
        src: PathBuf,
        dest: PathBuf,
        has_substitutions: bool,
    },
}

/// Template application result
#[derive(Debug)]
pub struct ApplyResult {
    /// Actions that were planned/executed
    pub actions: Vec<PlannedAction>,
    /// Variable substitution report
    pub substitution_report: SubstitutionReport,
    /// Number of files processed
    pub files_processed: usize,
    /// Number of files skipped
    pub files_skipped: usize,
}

/// Parse template metadata from a devcontainer-template.json file
#[instrument(level = "debug")]
pub fn parse_template_metadata(path: &Path) -> Result<TemplateMetadata> {
    debug!("Parsing template metadata from: {}", path.display());

    // Check if file exists
    if !path.exists() {
        return Err(TemplateError::NotFound {
            path: path.display().to_string(),
        }
        .into());
    }

    // Read file content
    let content = fs::read_to_string(path).map_err(TemplateError::Io)?;

    // Parse JSON. A Template's option `default` is a STRING in the spec, also for a
    // `boolean` option (`"default": "false"`), so it is normalized before the typed
    // deserialization, which models a boolean default as a bool.
    let mut raw: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| TemplateError::Parsing {
            message: e.to_string(),
        })?;
    normalize_boolean_option_defaults(&mut raw)?;
    let metadata: TemplateMetadata =
        serde_json::from_value(raw).map_err(|e| TemplateError::Parsing {
            message: e.to_string(),
        })?;

    debug!(
        "Parsed template: id={}, name={:?}",
        metadata.id, metadata.name
    );

    // Log options
    for (option_name, option_def) in &metadata.options {
        debug!("Option '{}': {:?}", option_name, option_def);
    }

    // Validate metadata
    metadata.validate()?;

    Ok(metadata)
}

/// Turn a `boolean` option's string `default` (`"true"`/`"false"`) into a JSON bool.
///
/// The spec's devcontainer-templates document types `optionId.default` as a string for
/// every option type, and its own example declares `"type": "boolean"` with
/// `"default": "false"`; the published `ghcr.io/devcontainers/templates/*` follow it. A
/// JSON bool is accepted as well. Any other string is refused, naming the option, rather
/// than guessed at.
fn normalize_boolean_option_defaults(raw: &mut serde_json::Value) -> Result<()> {
    let Some(options) = raw
        .get_mut("options")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Ok(());
    };
    for (name, option) in options.iter_mut() {
        let Some(option) = option.as_object_mut() else {
            continue;
        };
        if option.get("type").and_then(serde_json::Value::as_str) != Some("boolean") {
            continue;
        }
        let Some(default) = option.get_mut("default") else {
            continue;
        };
        if let Some(text) = default.as_str() {
            let parsed = match text {
                "true" => true,
                "false" => false,
                other => {
                    return Err(TemplateError::Parsing {
                        message: format!(
                            "boolean option '{name}' declares default {other:?}; expected \"true\" or \"false\""
                        ),
                    }
                    .into());
                }
            };
            *default = serde_json::Value::Bool(parsed);
        }
    }
    Ok(())
}

/// One Feature to add to an applied Template's `devcontainer.json` (`templates apply
/// --features`).
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureToAdd {
    /// The Feature reference, used verbatim as the key under `features`.
    pub id: String,
    /// Its options object, written verbatim as the key's value (`{}` when none were given).
    pub options: serde_json::Value,
}

/// Add `features` to the JSONC text of a `devcontainer.json`, preserving everything else.
///
/// The reference CLI's edit (`templatesCLI/apply.ts` → `addFeatures`): a missing top-level
/// `features` object is created, then each Feature is set at `features.<id>` with its
/// options — appended after the existing entries, or replacing the value of an entry that
/// already names the same id. Comments and the rest of the document are left as they are.
pub fn add_features_to_config_text(text: &str, features: &[FeatureToAdd]) -> Result<String> {
    use jsonc_parser::ParseOptions;
    use jsonc_parser::cst::CstRootNode;

    let root =
        CstRootNode::parse(text, &ParseOptions::default()).map_err(|e| TemplateError::Parsing {
            message: format!("cannot parse the applied devcontainer.json: {e}"),
        })?;
    let Some(object) = root.object_value() else {
        return Err(TemplateError::Validation {
            message: "the applied devcontainer.json is not a JSON object, so no Features can be \
                      added to it"
                .to_string(),
        }
        .into());
    };
    let features_object = object.object_value_or_set("features");
    for feature in features {
        let value = cst_input_value(&feature.options);
        match features_object.get(&feature.id) {
            Some(existing) => existing.set_value(value),
            None => {
                features_object.append(&feature.id, value);
            }
        }
    }
    Ok(root.to_string())
}

/// A `serde_json::Value` as the CST's input value, keys in their original order.
fn cst_input_value(value: &serde_json::Value) -> jsonc_parser::cst::CstInputValue {
    use jsonc_parser::cst::CstInputValue;
    match value {
        serde_json::Value::Null => CstInputValue::Null,
        serde_json::Value::Bool(b) => CstInputValue::Bool(*b),
        serde_json::Value::Number(n) => CstInputValue::Number(n.to_string()),
        serde_json::Value::String(s) => CstInputValue::String(s.clone()),
        serde_json::Value::Array(items) => {
            CstInputValue::Array(items.iter().map(cst_input_value).collect())
        }
        serde_json::Value::Object(map) => CstInputValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), cst_input_value(v)))
                .collect(),
        ),
    }
}

/// Apply template from source directory to destination workspace
#[instrument(level = "info", skip(apply_options))]
pub fn apply_template(
    src_dir: &Path,
    dest_workspace: &Path,
    apply_options: &ApplyOptions,
) -> Result<ApplyResult> {
    info!(
        "Applying template from {} to {}",
        src_dir.display(),
        dest_workspace.display()
    );

    // Validate source directory exists
    if !src_dir.exists() {
        return Err(TemplateError::NotFound {
            path: src_dir.display().to_string(),
        }
        .into());
    }

    // Create substitution context for the destination workspace
    let mut context = SubstitutionContext::new(dest_workspace)?;

    // Add template options to substitution context
    if !apply_options.options.is_empty() {
        let template_options: HashMap<String, String> = apply_options
            .options
            .iter()
            .map(|(key, value)| (key.clone(), value.to_string()))
            .collect();
        context.template_options = Some(template_options);
    }

    let mut substitution_report = SubstitutionReport::new();

    // Plan actions by walking source directory
    let mut actions = Vec::new();
    let mut files_processed = 0;
    let mut files_skipped = 0;

    plan_template_application(
        src_dir,
        dest_workspace,
        src_dir,
        apply_options,
        &mut actions,
        &mut files_processed,
        &mut files_skipped,
    )?;

    info!(
        "Planned {} actions ({} files to process, {} files to skip)",
        actions.len(),
        files_processed,
        files_skipped
    );

    // Execute actions if not in dry run mode
    if !apply_options.dry_run {
        execute_planned_actions(&actions, &context, &mut substitution_report)?;
        info!("Template application completed successfully");
    } else {
        info!("Dry run completed - no files were modified");
    }

    Ok(ApplyResult {
        actions,
        substitution_report,
        files_processed,
        files_skipped,
    })
}

/// Separator-normalized relative path as `getBlob` compares it.
fn cleaned_relative(relative: &Path) -> String {
    let cleaned = relative.to_string_lossy().replace('\\', "/");
    cleaned.trim_start_matches("./").to_string()
}

/// Directory prefixes from `--omit-paths` entries ending in `/*`.
///
/// The reference drops only the trailing `*` (`slice(0, -1)`, so the slash
/// stays) and uses `startsWith` — `assets/*` becomes the prefix `assets/`.
fn directory_omit_prefixes(omit_paths: &[String]) -> Vec<String> {
    omit_paths
        .iter()
        .filter_map(|entry| {
            let entry = entry.replace('\\', "/");
            entry.strip_suffix("/*").map(|dir| format!("{dir}/"))
        })
        .collect()
}

/// Exact file paths from `--omit-paths` (entries that do not end in `/*`).
fn exact_omit_files(omit_paths: &[String]) -> Vec<String> {
    omit_paths
        .iter()
        .filter(|entry| !entry.replace('\\', "/").ends_with("/*"))
        .map(|entry| entry.replace('\\', "/"))
        .collect()
}

/// Whether a FILE path is covered by a reference-shaped `--omit-paths` entry.
///
/// Exact entries match only that file. `foo/*` omits every path under `foo/`.
/// The walked path is separator-normalized and loses one leading `./`; the omit
/// entry is not, which is `getBlob`'s comparison.
fn path_is_omitted(relative: &Path, omit_paths: &[String]) -> bool {
    if omit_paths.is_empty() {
        return false;
    }
    let cleaned = cleaned_relative(relative);
    if exact_omit_files(omit_paths)
        .iter()
        .any(|entry| entry == &cleaned)
    {
        return true;
    }
    directory_omit_prefixes(omit_paths)
        .iter()
        .any(|prefix| cleaned.starts_with(prefix))
}

/// Whether a DIRECTORY's entire tree is covered by a `dir/*` omit entry.
///
/// Exact omit entries never prune a directory tree — upstream checks each
/// archive member independently, so `--omit-paths '["assets"]'` still extracts
/// `assets/hello.md`. A `dir/*` entry, however, covers every child; skipping
/// recursion avoids creating an empty destination directory for that tree.
fn directory_tree_is_omitted(relative: &Path, omit_paths: &[String]) -> bool {
    let cleaned = cleaned_relative(relative);
    directory_omit_prefixes(omit_paths).iter().any(|prefix| {
        // `assets/*` → prefix `assets/`. The directory itself (`assets`) and
        // any nested path under it are fully covered.
        cleaned == prefix.trim_end_matches('/') || cleaned.starts_with(prefix)
    })
}

/// Recursively plan template application actions
#[instrument(level = "debug", skip_all)]
fn plan_template_application(
    current_src: &Path,
    dest_workspace: &Path,
    src_root: &Path,
    apply_options: &ApplyOptions,
    actions: &mut Vec<PlannedAction>,
    files_processed: &mut usize,
    files_skipped: &mut usize,
) -> Result<()> {
    let entries = fs::read_dir(current_src).map_err(TemplateError::Io)?;

    for entry in entries {
        let entry = entry.map_err(TemplateError::Io)?;
        let src_path = entry.path();

        // Calculate relative path from source root
        let relative_path =
            src_path
                .strip_prefix(src_root)
                .map_err(|_| TemplateError::Validation {
                    message: format!(
                        "Failed to calculate relative path for {}",
                        src_path.display()
                    ),
                })?;

        // Skip template metadata file
        if src_path.file_name() == Some(std::ffi::OsStr::new("devcontainer-template.json")) {
            debug!("Skipping template metadata file: {}", src_path.display());
            continue;
        }

        let dest_path = dest_workspace.join(relative_path);

        if src_path.is_dir() {
            // `dir/*` covers the whole tree — skip recursion and do not create
            // an empty destination directory. An exact omit of the directory
            // name alone does NOT prune children (upstream per-member filter).
            if directory_tree_is_omitted(relative_path, &apply_options.omit_paths) {
                debug!(
                    "Omitting template directory tree: {}",
                    relative_path.display()
                );
                *files_skipped += 1;
                continue;
            }

            plan_template_application(
                &src_path,
                dest_workspace,
                src_root,
                apply_options,
                actions,
                files_processed,
                files_skipped,
            )?;
        } else {
            if path_is_omitted(relative_path, &apply_options.omit_paths) {
                debug!("Omitting template path: {}", relative_path.display());
                *files_skipped += 1;
                continue;
            }

            // Create parents when a kept file needs them — never eagerly for a
            // directory whose children may all be omitted.
            if let Some(parent) = dest_path.parent() {
                if !parent.exists() && !apply_options.dry_run {
                    fs::create_dir_all(parent).map_err(TemplateError::Io)?;
                }
            }

            // Plan file copy action
            let action = if dest_path.exists() {
                if apply_options.overwrite {
                    *files_processed += 1;
                    PlannedAction::OverwriteFile {
                        src: src_path.clone(),
                        dest: dest_path,
                        has_substitutions: should_apply_substitution(&src_path),
                    }
                } else {
                    *files_skipped += 1;
                    PlannedAction::SkipExistingFile { dest: dest_path }
                }
            } else {
                *files_processed += 1;
                PlannedAction::CopyFile {
                    src: src_path.clone(),
                    dest: dest_path,
                    has_substitutions: should_apply_substitution(&src_path),
                }
            };

            actions.push(action);
        }
    }

    Ok(())
}

/// Execute planned actions
#[instrument(level = "debug", skip_all)]
fn execute_planned_actions(
    actions: &[PlannedAction],
    context: &SubstitutionContext,
    substitution_report: &mut SubstitutionReport,
) -> Result<()> {
    for action in actions {
        match action {
            PlannedAction::CopyFile {
                src,
                dest,
                has_substitutions,
            }
            | PlannedAction::OverwriteFile {
                src,
                dest,
                has_substitutions,
            } => {
                // Ensure destination directory exists
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(TemplateError::Io)?;
                }

                if *has_substitutions {
                    copy_file_with_substitution(src, dest, context, substitution_report)?;
                } else {
                    fs::copy(src, dest).map_err(TemplateError::Io)?;
                }

                debug!("Copied file: {} -> {}", src.display(), dest.display());
            }
            PlannedAction::SkipExistingFile { dest } => {
                debug!("Skipped existing file: {}", dest.display());
            }
        }
    }

    Ok(())
}

/// Copy file with variable substitution applied to text content
#[instrument(level = "debug", skip_all)]
fn copy_file_with_substitution(
    src: &Path,
    dest: &Path,
    context: &SubstitutionContext,
    substitution_report: &mut SubstitutionReport,
) -> Result<()> {
    // Read source file as string (assume text file for substitution)
    let content = fs::read_to_string(src).map_err(|e| {
        warn!(
            "Failed to read file as text for substitution: {} - {}",
            src.display(),
            e
        );
        TemplateError::Io(e)
    })?;

    // Apply variable substitution
    let substituted_content =
        VariableSubstitution::substitute_string(content.as_str(), context, substitution_report);

    // Write substituted content to destination
    fs::write(dest, substituted_content).map_err(TemplateError::Io)?;

    Ok(())
}

/// Determine if variable substitution should be applied to a file
/// For now, we apply substitution to common text file extensions
fn should_apply_substitution(path: &Path) -> bool {
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        matches!(
            extension.to_lowercase().as_str(),
            "json"
                | "yaml"
                | "yml"
                | "sh"
                | "bash"
                | "zsh"
                | "txt"
                | "md"
                | "dockerfile"
                | "conf"
                | "config"
                | "rs"
                | "py"
                | "js"
                | "ts"
        )
    } else {
        // Files without extension - check if they have common names that should be substituted
        if let Some(filename) = path.file_name().and_then(|name| name.to_str()) {
            matches!(
                filename.to_lowercase().as_str(),
                "dockerfile" | "makefile" | "readme" | ".gitignore" | ".dockerignore"
            )
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feature(id: &str, options: serde_json::Value) -> FeatureToAdd {
        FeatureToAdd {
            id: id.to_string(),
            options,
        }
    }

    /// `templates apply --features` on a configuration with no `features` object creates
    /// one at the end of the document and keeps its comments — byte-identical to what the
    /// reference CLI 0.93.0 wrote for `ghcr.io/devcontainers/templates/alpine` (#899).
    #[test]
    fn features_are_added_when_the_config_has_none() {
        let text = "// header\n{\n\t\"name\": \"x\",\n\t\"image\": \"alpine\"\n\n\t// \"features\": {},\n}\n";
        let out = add_features_to_config_text(
            text,
            &[feature(
                "ghcr.io/devcontainers/features/git:1",
                serde_json::json!({"version": "latest"}),
            )],
        )
        .expect("edits");
        assert_eq!(
            out,
            "// header\n{\n\t\"name\": \"x\",\n\t\"image\": \"alpine\",\n\t\"features\": {\n\t\t\"ghcr.io/devcontainers/features/git:1\": {\n\t\t\t\"version\": \"latest\"\n\t\t}\n\t}\n\n\t// \"features\": {},\n}\n"
        );
    }

    /// An existing `features` object gains the new entries after its own, and an entry
    /// that names an id already present REPLACES that entry's options, as the reference's
    /// `modify(["features", id], options)` does.
    #[test]
    fn features_are_appended_and_an_existing_id_is_replaced() {
        let text = "{\n\t\"features\": {\n\t\t\"a:1\": {\n\t\t\t\"x\": \"1\"\n\t\t}\n\t}\n}\n";
        let out = add_features_to_config_text(
            text,
            &[
                feature("b:1", serde_json::json!({"v": "2"})),
                feature("a:1", serde_json::json!({})),
            ],
        )
        .expect("edits");
        let parsed = crate::jsonc::parse(&out).expect("still JSONC");
        assert_eq!(
            parsed["features"],
            serde_json::json!({"a:1": {}, "b:1": {"v": "2"}})
        );
        let keys: Vec<&String> = parsed["features"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["a:1", "b:1"], "existing entry keeps its place");
    }

    #[test]
    fn features_cannot_be_added_to_a_non_object() {
        assert!(
            add_features_to_config_text("[]", &[feature("a:1", serde_json::json!({}))]).is_err()
        );
    }

    /// The spec types a Template option's `default` as a string, also for a boolean
    /// option (`"default": "false"`), and the published templates do so.
    #[test]
    fn a_boolean_option_default_may_be_the_spec_string_form() -> anyhow::Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("devcontainer-template.json");
        fs::write(
            &path,
            r#"{"id": "t", "options": {
                "a": {"type": "boolean", "default": "true"},
                "b": {"type": "boolean", "default": "false"},
                "c": {"type": "boolean", "default": true},
                "d": {"type": "string", "default": "true"}
            }}"#,
        )?;
        let metadata = parse_template_metadata(&path)?;
        let default = |name: &str| metadata.options[name].default_value();
        assert_eq!(default("a"), Some(OptionValue::Boolean(true)));
        assert_eq!(default("b"), Some(OptionValue::Boolean(false)));
        assert_eq!(default("c"), Some(OptionValue::Boolean(true)));
        assert_eq!(default("d"), Some(OptionValue::String("true".to_string())));

        fs::write(
            &path,
            r#"{"id": "t", "options": {"a": {"type": "boolean", "default": "yes"}}}"#,
        )?;
        let err = parse_template_metadata(&path).expect_err("not a boolean");
        assert!(err.to_string().contains("'a'"), "{err}");
        Ok(())
    }
    use tempfile::TempDir;

    #[test]
    fn test_parse_minimal_template_metadata() {
        let minimal_template = r#"
        {
            "id": "test-template"
        }
        "#;

        let temp_dir = TempDir::new().unwrap();
        let temp_path = temp_dir.path().join("devcontainer-template.json");
        std::fs::write(&temp_path, minimal_template).unwrap();

        let metadata = parse_template_metadata(&temp_path).unwrap();
        assert_eq!(metadata.id, "test-template");
        assert_eq!(metadata.name, None);
        assert_eq!(metadata.options.len(), 0);
        assert_eq!(metadata.files, None);
    }

    #[test]
    fn test_parse_template_with_options() {
        let template_with_options = r#"
        {
            "id": "test-template",
            "name": "Test Template",
            "description": "A test template",
            "documentationURL": "https://example.com/docs",
            "options": {
                "enableFeature": {
                    "type": "boolean",
                    "default": true,
                    "description": "Enable the feature"
                },
                "version": {
                    "type": "string",
                    "enum": ["latest", "stable"],
                    "default": "stable",
                    "description": "Version to install"
                }
            },
            "recommendedFeatures": {
                "ghcr.io/devcontainers/features/git:1": {}
            },
            "files": ["src/main.rs", "Dockerfile"]
        }
        "#;

        let temp_dir = TempDir::new().unwrap();
        let temp_path = temp_dir.path().join("devcontainer-template.json");
        std::fs::write(&temp_path, template_with_options).unwrap();

        let metadata = parse_template_metadata(&temp_path).unwrap();
        assert_eq!(metadata.id, "test-template");
        assert_eq!(metadata.name, Some("Test Template".to_string()));
        assert_eq!(metadata.options.len(), 2);
        assert!(metadata.recommended_features.is_some());
        assert_eq!(metadata.files.as_ref().unwrap().len(), 2);

        // Check boolean option
        let enable_option = metadata.options.get("enableFeature").unwrap();
        match enable_option {
            FeatureOption::Boolean { default, .. } => {
                assert_eq!(*default, Some(true));
            }
            _ => panic!("Expected boolean option"),
        }

        // Check string option with enum
        let version_option = metadata.options.get("version").unwrap();
        match version_option {
            FeatureOption::String {
                default, r#enum, ..
            } => {
                assert_eq!(*default, Some("stable".to_string()));
                assert_eq!(r#enum.as_ref().unwrap(), &vec!["latest", "stable"]);
            }
            _ => panic!("Expected string option"),
        }
    }

    #[test]
    fn test_parse_invalid_template_schema() {
        let invalid_template = r#"
        {
            "id": "",
            "options": {
                "badOption": {
                    "type": "string",
                    "enum": ["value1", "value2"],
                    "default": "invalid_default"
                }
            }
        }
        "#;

        // A test-owned TempDir, not NamedTempFile::new(): `.tmpXXXXXX` names in
        // the shared %TEMP% root can collide with a sibling test's delete-pending
        // file on Windows, which surfaces as PermissionDenied (os error 5) that
        // the tempfile crate does not retry (#540).
        let temp_dir = tempfile::TempDir::new().unwrap();
        let temp_path = temp_dir.path().join("devcontainer-template.json");
        std::fs::write(&temp_path, invalid_template).unwrap();

        let result = parse_template_metadata(&temp_path);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_nonexistent_file() {
        let result = parse_template_metadata(Path::new("/nonexistent/path/template.json"));
        assert!(result.is_err());

        if let Err(crate::errors::DeaconError::Template(TemplateError::NotFound { .. })) = result {
            // Expected
        } else {
            panic!("Expected NotFound error");
        }
    }

    #[test]
    fn test_apply_options_default() {
        let options = ApplyOptions::default();
        assert!(!options.overwrite);
        assert!(!options.dry_run);
        assert_eq!(options.options.len(), 0);
    }

    #[test]
    fn test_should_apply_substitution() {
        // Text files that should have substitution
        assert!(should_apply_substitution(Path::new("config.json")));
        assert!(should_apply_substitution(Path::new("docker-compose.yml")));
        assert!(should_apply_substitution(Path::new("script.sh")));
        assert!(should_apply_substitution(Path::new("README.md")));
        assert!(should_apply_substitution(Path::new("Dockerfile")));
        assert!(should_apply_substitution(Path::new("Makefile")));

        // Binary files that should not have substitution
        assert!(!should_apply_substitution(Path::new("image.png")));
        assert!(!should_apply_substitution(Path::new("binary.exe")));
        assert!(!should_apply_substitution(Path::new("data.bin")));
        assert!(!should_apply_substitution(Path::new("unknown")));
    }

    #[test]
    fn test_apply_template_dry_run() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");

        // Create template structure
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;

        // Create template metadata
        let metadata = r#"
        {
            "id": "test-template",
            "name": "Test Template"
        }
        "#;
        fs::write(src_dir.join("devcontainer-template.json"), metadata)?;

        // Create template files
        let dockerfile_content = "FROM ubuntu:20.04\nWORKDIR ${localWorkspaceFolder}";
        fs::write(src_dir.join("Dockerfile"), dockerfile_content)?;

        let readme_content = "# Project\nWorkspace: ${localWorkspaceFolder}";
        fs::write(src_dir.join("README.md"), readme_content)?;

        // Apply template in dry run mode
        let options = ApplyOptions {
            dry_run: true,
            ..Default::default()
        };

        let result = apply_template(&src_dir, &dest_dir, &options)?;

        // Check dry run results
        assert_eq!(result.files_processed, 2);
        assert_eq!(result.files_skipped, 0);
        assert_eq!(result.actions.len(), 2);

        // Verify no files were actually created
        assert!(!dest_dir.join("Dockerfile").exists());
        assert!(!dest_dir.join("README.md").exists());

        // Check actions
        for action in &result.actions {
            match action {
                PlannedAction::CopyFile {
                    src,
                    dest,
                    has_substitutions,
                } => {
                    assert!(src.exists());
                    assert!(!dest.exists());
                    // Should mark text files for substitution
                    if src.file_name().unwrap() == "Dockerfile"
                        || src.file_name().unwrap() == "README.md"
                    {
                        assert!(*has_substitutions);
                    }
                }
                _ => panic!("Expected CopyFile action in dry run"),
            }
        }

        Ok(())
    }

    #[test]
    fn test_apply_template_with_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");

        // Create template structure
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;

        // Create template metadata (should be excluded from copying)
        let metadata = r#"
        {
            "id": "test-template",
            "name": "Test Template"
        }
        "#;
        fs::write(src_dir.join("devcontainer-template.json"), metadata)?;

        // Create template files with variables
        let dockerfile_content = "FROM ubuntu:20.04\nWORKDIR ${localWorkspaceFolder}\nCOPY ${localWorkspaceFolder}/src .";
        fs::write(src_dir.join("Dockerfile"), dockerfile_content)?;

        let config_content = r#"{"workspaceFolder": "${localWorkspaceFolder}"}"#;
        fs::write(src_dir.join("config.json"), config_content)?;

        // Binary file (should be copied without substitution)
        fs::write(src_dir.join("binary.bin"), b"\x00\x01\x02\x03")?;

        // Apply template
        let options = ApplyOptions::default();
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        // Check results
        assert_eq!(result.files_processed, 3);
        assert_eq!(result.files_skipped, 0);
        assert!(result.substitution_report.has_substitutions());

        // Verify files were created and the workspace path was substituted in.
        // Match on the workspace dir's leaf component (unique temp name): it is
        // robust to Windows path canonicalization (the `\\?\` prefix / 8.3
        // short-name expansion that `SubstitutionContext` applies), which the full
        // path string is not.
        let dest_leaf = dest_dir.file_name().unwrap().to_string_lossy().to_string();
        let dockerfile = fs::read_to_string(dest_dir.join("Dockerfile"))?;
        assert!(dockerfile.contains(&dest_leaf));
        assert!(!dockerfile.contains("${localWorkspaceFolder}"));

        let config = fs::read_to_string(dest_dir.join("config.json"))?;
        assert!(config.contains(&dest_leaf));
        assert!(!config.contains("${localWorkspaceFolder}"));

        // Binary file should be unchanged
        let binary = fs::read(dest_dir.join("binary.bin"))?;
        assert_eq!(binary, b"\x00\x01\x02\x03");

        // Template metadata should not be copied
        assert!(!dest_dir.join("devcontainer-template.json").exists());

        Ok(())
    }

    #[test]
    fn test_apply_template_overwrite_protection() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");

        // Create template structure
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;

        // Create template files
        fs::write(src_dir.join("Dockerfile"), "FROM ubuntu:20.04")?;

        // Create existing file in destination
        fs::write(dest_dir.join("Dockerfile"), "FROM alpine:latest")?;

        // Apply template without overwrite
        let options = ApplyOptions::default();
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        // Check that existing file was not overwritten
        assert_eq!(result.files_processed, 0);
        assert_eq!(result.files_skipped, 1);

        let content = fs::read_to_string(dest_dir.join("Dockerfile"))?;
        assert_eq!(content, "FROM alpine:latest");

        // Apply template with overwrite
        let options = ApplyOptions {
            overwrite: true,
            ..Default::default()
        };
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        // Check that existing file was overwritten
        assert_eq!(result.files_processed, 1);
        assert_eq!(result.files_skipped, 0);

        let content = fs::read_to_string(dest_dir.join("Dockerfile"))?;
        assert_eq!(content, "FROM ubuntu:20.04");

        Ok(())
    }

    #[test]
    fn test_apply_template_subdirectories() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");

        // Create template structure with subdirectories
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;
        fs::create_dir_all(src_dir.join("src"))?;
        fs::create_dir_all(src_dir.join("config"))?;

        // Create template files in subdirectories
        fs::write(
            src_dir.join("src/main.rs"),
            "fn main() { /* ${localWorkspaceFolder} */ }",
        )?;
        fs::write(
            src_dir.join("config/app.conf"),
            "workspace=${localWorkspaceFolder}",
        )?;

        // Apply template
        let options = ApplyOptions::default();
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        // Check results
        assert_eq!(result.files_processed, 2);
        assert_eq!(result.files_skipped, 0);

        // Verify subdirectories and files were created
        assert!(dest_dir.join("src").is_dir());
        assert!(dest_dir.join("config").is_dir());
        assert!(dest_dir.join("src/main.rs").exists());
        assert!(dest_dir.join("config/app.conf").exists());

        // Verify substitution in subdirectory files. Match the workspace dir's
        // leaf component (robust to Windows path canonicalization).
        let dest_leaf = dest_dir.file_name().unwrap().to_string_lossy().to_string();
        let main_rs = fs::read_to_string(dest_dir.join("src/main.rs"))?;
        assert!(main_rs.contains(&dest_leaf));

        let app_conf = fs::read_to_string(dest_dir.join("config/app.conf"))?;
        assert!(app_conf.contains(&dest_leaf));

        Ok(())
    }

    #[test]
    fn test_apply_template_nonexistent_source() {
        let temp_dir = TempDir::new().unwrap();
        let nonexistent_src = temp_dir.path().join("nonexistent");
        let dest_dir = temp_dir.path().join("workspace");

        let options = ApplyOptions::default();
        let result = apply_template(&nonexistent_src, &dest_dir, &options);

        assert!(result.is_err());
        if let Err(crate::errors::DeaconError::Template(TemplateError::NotFound { .. })) = result {
            // Expected
        } else {
            panic!("Expected NotFound error");
        }
    }

    /// `--omit-paths` uses the reference's two shapes: an exact file, and a
    /// directory written with a trailing `/*`.
    #[test]
    fn test_apply_template_omit_paths() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");
        fs::create_dir_all(src_dir.join(".github/workflows"))?;
        fs::create_dir_all(src_dir.join("src"))?;
        fs::create_dir_all(src_dir.join("example-projects/exampleA/.github"))?;
        fs::create_dir_all(src_dir.join("example-projects/exampleB/.github"))?;
        fs::create_dir_all(&dest_dir)?;
        fs::write(src_dir.join("devcontainer-template.json"), r#"{"id":"t"}"#)?;
        fs::write(src_dir.join("keep.txt"), "keep")?;
        fs::write(src_dir.join("drop.txt"), "drop")?;
        fs::write(src_dir.join(".github/workflows/ci.yml"), "name: ci")?;
        fs::write(src_dir.join("src/main.rs"), "fn main() {}")?;
        fs::write(src_dir.join("example-projects/exampleA/a1.ts"), "a")?;
        fs::write(
            src_dir.join("example-projects/exampleA/.github/dependabot.yml"),
            "a",
        )?;
        fs::write(src_dir.join("example-projects/exampleB/b1.ts"), "b")?;
        fs::write(
            src_dir.join("example-projects/exampleB/.github/dependabot.yml"),
            "b",
        )?;

        let options = ApplyOptions {
            omit_paths: vec![
                "drop.txt".to_string(),
                ".github/*".to_string(),
                "example-projects/exampleA/*".to_string(),
            ],
            ..Default::default()
        };
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        assert!(dest_dir.join("keep.txt").is_file());
        assert!(dest_dir.join("src/main.rs").is_file());
        assert!(!dest_dir.join("drop.txt").exists());
        assert!(!dest_dir.join(".github/workflows/ci.yml").exists());
        // `exampleA/*` omits that tree, including a nested `.github`. The root
        // `.github/*` does not: `exampleB/.github` is a different prefix.
        assert!(!dest_dir.join("example-projects/exampleA/a1.ts").exists());
        assert!(
            !dest_dir
                .join("example-projects/exampleA/.github/dependabot.yml")
                .exists()
        );
        assert!(dest_dir.join("example-projects/exampleB/b1.ts").is_file());
        assert!(
            dest_dir
                .join("example-projects/exampleB/.github/dependabot.yml")
                .is_file()
        );
        assert!(result.files_processed >= 2);
        assert!(result.files_skipped >= 2);

        // The reference compares the omit entry as written. A leading `./` on
        // the entry does not match the walked path `drop.txt`.
        let dest_literal = temp_dir.path().join("literal");
        fs::create_dir_all(&dest_literal)?;
        let literal = ApplyOptions {
            omit_paths: vec!["./drop.txt".to_string(), "./.github/*".to_string()],
            ..Default::default()
        };
        apply_template(&src_dir, &dest_literal, &literal)?;
        assert!(dest_literal.join("drop.txt").is_file());
        assert!(dest_literal.join(".github/workflows/ci.yml").is_file());

        // Exact directory name is NOT a tree prune: `assets` leaves
        // `assets/hello.md`. `assets/*` omits the children and must not leave
        // an empty `assets/` directory behind.
        fs::create_dir_all(src_dir.join("assets"))?;
        fs::write(src_dir.join("assets/hello.md"), "hello")?;
        let dest_exact_dir = temp_dir.path().join("exact-dir");
        fs::create_dir_all(&dest_exact_dir)?;
        apply_template(
            &src_dir,
            &dest_exact_dir,
            &ApplyOptions {
                omit_paths: vec!["assets".to_string()],
                ..Default::default()
            },
        )?;
        assert!(
            dest_exact_dir.join("assets/hello.md").is_file(),
            "exact omit of a directory name must not drop its children"
        );

        let dest_star = temp_dir.path().join("star-dir");
        fs::create_dir_all(&dest_star)?;
        apply_template(
            &src_dir,
            &dest_star,
            &ApplyOptions {
                omit_paths: vec!["assets/*".to_string()],
                ..Default::default()
            },
        )?;
        assert!(!dest_star.join("assets/hello.md").exists());
        assert!(
            !dest_star.join("assets").exists(),
            "assets/* must not create an empty destination directory"
        );
        Ok(())
    }
}

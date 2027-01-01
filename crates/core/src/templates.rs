//! DevContainer templates system
//!
//! This module handles template metadata parsing and application with variable substitution.
//! It supports the core template workflow defined in the CLI specification:
//! - Template metadata parsing from devcontainer-template.json
//! - File copying with `${templateOption:…}` substitution
//! - Dry-run mode for previewing changes
//! - Overwrite protection

use crate::errors::{Result, TemplateError};
use crate::features::{FeatureOption, OptionValue};
use crate::variable::SubstitutionReport;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tracing::{debug, info, instrument, warn};

pub mod ownership;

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

    /// Template options (reusing FeatureOption for consistency), in declaration
    /// order — an [`indexmap::IndexMap`] like [`crate::features::FeatureMetadata::options`],
    /// so iteration (and anything reported from it) follows the document (#1100).
    #[serde(default)]
    pub options: indexmap::IndexMap<String, FeatureOption>,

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

    // Option values as the strings that replace `${templateOption:<id>}`. Nothing else
    // in a template file is substituted: `${localWorkspaceFolder}` and the other
    // configuration variables are resolved later, by whatever reads the configuration,
    // against wherever the workspace then is.
    let template_options: HashMap<String, String> = apply_options
        .options
        .iter()
        .map(|(key, value)| (key.clone(), value.to_string()))
        .collect();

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
        execute_planned_actions(&actions, &template_options, &mut substitution_report)?;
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

        // The template's own documentation stays with the template. The reference
        // CLI extracts with `README.md` and `NOTES.md` appended to the omit list as
        // EXACT paths, so only the copies at the template's root are left out; a
        // `docs/README.md` is still applied.
        if !src_path.is_dir() && is_root_template_doc(relative_path) {
            debug!(
                "Skipping template documentation: {}",
                relative_path.display()
            );
            continue;
        }

        let dest_path = dest_workspace.join(relative_path);

        // `DirEntry::file_type` does not follow a link. A symlink is judged by
        // where it resolves, and a directory link is never descended into, so a
        // link back up the tree (`loop -> .`) cannot multiply the walk.
        let file_type = entry.file_type().map_err(TemplateError::Io)?;
        if file_type.is_symlink() {
            match symlink_in_template(&src_path, src_root)? {
                SymlinkKind::File => {}
                SymlinkKind::Directory | SymlinkKind::Dangling => {
                    warn!(
                        "Not applying template symlink {}: it does not name a file in the template",
                        relative_path.display()
                    );
                    *files_skipped += 1;
                    continue;
                }
            }
        }

        if file_type.is_dir() {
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
            if !apply_options.dry_run {
                create_parents_like_source(&src_path, &dest_path)?;
            }

            // Plan file copy action
            let action = if dest_path.exists() {
                if apply_options.overwrite {
                    *files_processed += 1;
                    PlannedAction::OverwriteFile {
                        src: src_path.clone(),
                        dest: dest_path,
                        has_substitutions: has_template_option_placeholder(&src_path),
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
                    has_substitutions: has_template_option_placeholder(&src_path),
                }
            };

            actions.push(action);
        }
    }

    Ok(())
}

/// What a symlink in a template tree resolves to.
enum SymlinkKind {
    File,
    Directory,
    Dangling,
}

/// Resolve a template symlink, refusing one whose target leaves the template.
///
/// Extraction already refuses an archive whose links could escape, so this is
/// a second, independent check at the point where a link would be followed:
/// a template must never make deacon read a host file into the workspace. An
/// in-tree file link is applied as a copy of the file it names (the reference
/// CLI's node-tar would write the link itself).
fn symlink_in_template(link: &Path, src_root: &Path) -> Result<SymlinkKind> {
    let Ok(resolved) = fs::canonicalize(link) else {
        return Ok(SymlinkKind::Dangling);
    };
    let root = fs::canonicalize(src_root).map_err(TemplateError::Io)?;
    if !resolved.starts_with(&root) {
        return Err(TemplateError::Validation {
            message: format!(
                "Refusing to apply template symlink {}: its target is outside the template",
                link.display()
            ),
        }
        .into());
    }
    let meta = fs::metadata(&resolved).map_err(TemplateError::Io)?;
    Ok(if meta.is_dir() {
        SymlinkKind::Directory
    } else {
        SymlinkKind::File
    })
}

/// Execute planned actions
#[instrument(level = "debug", skip_all)]
fn execute_planned_actions(
    actions: &[PlannedAction],
    template_options: &HashMap<String, String>,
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
                create_parents_like_source(src, dest)?;

                if *has_substitutions {
                    copy_file_with_substitution(src, dest, template_options, substitution_report)?;
                } else {
                    let content = fs::read(src).map_err(TemplateError::Io)?;
                    write_like_source(src, dest, &content)?;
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

/// `${templateOption:<id>}`, spelled as the reference CLI matches it: optional
/// whitespace around a word-character id (`/\${templateOption:\s*(\w+?)\s*}/g`).
static TEMPLATE_OPTION_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{templateOption:\s*(\w+?)\s*\}")
        .expect("the templateOption placeholder pattern is a valid regex")
});

/// Whether a template file is one of the template's own root documents, which the
/// reference CLI never applies (`README.md`, `NOTES.md`).
fn is_root_template_doc(relative: &Path) -> bool {
    matches!(
        cleaned_relative(relative).as_str(),
        "README.md" | "NOTES.md"
    )
}

/// Whether a template file holds a `${templateOption:…}` placeholder to substitute.
///
/// The reference substitutes in every file it extracts. A file that is not UTF-8 text
/// cannot hold a placeholder deacon would rewrite, and is copied byte for byte.
fn has_template_option_placeholder(path: &Path) -> bool {
    fs::read(path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|text| TEMPLATE_OPTION_PLACEHOLDER.is_match(&text))
}

/// Replace every `${templateOption:<id>}` in `text` with that option's value, or with
/// the empty string when the option has no value (the reference CLI's `r[s] || ""`).
/// Every other `${…}` is left exactly as written.
pub fn substitute_template_options(
    text: &str,
    template_options: &HashMap<String, String>,
    report: &mut SubstitutionReport,
) -> String {
    TEMPLATE_OPTION_PLACEHOLDER
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let name = format!("templateOption:{}", &caps[1]);
            match template_options.get(&caps[1]) {
                Some(value) => {
                    report.replacements.insert(name, value.clone());
                    value.clone()
                }
                None => {
                    if !report.unknown_variables.contains(&name) {
                        report.unknown_variables.push(name);
                    }
                    String::new()
                }
            }
        })
        .into_owned()
}

/// Copy a text file with its `${templateOption:…}` placeholders substituted.
#[instrument(level = "debug", skip_all)]
fn copy_file_with_substitution(
    src: &Path,
    dest: &Path,
    template_options: &HashMap<String, String>,
    substitution_report: &mut SubstitutionReport,
) -> Result<()> {
    let content = fs::read_to_string(src).map_err(|e| {
        warn!(
            "Failed to read file as text for substitution: {} - {}",
            src.display(),
            e
        );
        TemplateError::Io(e)
    })?;

    let substituted = substitute_template_options(&content, template_options, substitution_report);
    write_like_source(src, dest, substituted.as_bytes())?;

    Ok(())
}

/// Create every missing ancestor of `dest` with the mode of the matching ancestor
/// of `src`, filtered by the process umask.
///
/// That is what the reference CLI's extraction does: node-tar `mkdir`s each
/// directory with the archive entry's mode and no `chmod` of its own, so the
/// kernel applies the umask (`Unpack`, `devContainersSpecCLI.js`; #977). The
/// template cache holds the archive's modes (tar-rs applies them unmasked), so
/// the source directory's mode IS the archive's. `create_dir_all` would use
/// `0777 & ~umask` instead — `775` under umask `002`, where the reference
/// writes `755`.
fn create_parents_like_source(src: &Path, dest: &Path) -> Result<()> {
    let mut missing = Vec::new();
    let (mut src_dir, mut dest_dir) = (src.parent(), dest.parent());
    while let (Some(s), Some(d)) = (src_dir, dest_dir) {
        if d.as_os_str().is_empty() || d.exists() {
            break;
        }
        missing.push((s, d));
        src_dir = s.parent();
        dest_dir = d.parent();
    }
    if let (None, Some(d)) = (src_dir, dest_dir) {
        // The source ran out of ancestors first (cannot happen for a
        // template-relative path); create the rest the ordinary way.
        fs::create_dir_all(d).map_err(TemplateError::Io)?;
    }
    for (s, d) in missing.into_iter().rev() {
        create_dir_like(s, d)?;
    }
    Ok(())
}

#[cfg(unix)]
fn create_dir_like(src: &Path, dest: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let mode = fs::metadata(src)
        .map_err(TemplateError::Io)?
        .permissions()
        .mode()
        & 0o7777;
    match fs::DirBuilder::new().mode(mode).create(dest) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(TemplateError::Io(e).into()),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn create_dir_like(_src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest).map_err(TemplateError::Io)?;
    Ok(())
}

/// Write `content` to `dest`, creating it with `src`'s mode filtered by the process
/// umask, as node-tar's `open(path, flags, entry.mode)` does (#977). An existing
/// `dest` keeps its own mode, as `open` leaves it.
#[cfg(unix)]
fn write_like_source(src: &Path, dest: &Path, content: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = fs::metadata(src)
        .map_err(TemplateError::Io)?
        .permissions()
        .mode()
        & 0o7777;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(dest)
        .map_err(TemplateError::Io)?;
    file.write_all(content).map_err(TemplateError::Io)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_like_source(_src: &Path, dest: &Path, content: &[u8]) -> Result<()> {
    fs::write(dest, content).map_err(TemplateError::Io)?;
    Ok(())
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

    /// The reference CLI's placeholder: optional whitespace around a word-character id
    /// (`/\${templateOption:\s*(\w+?)\s*}/g`). A missing option becomes the empty
    /// string (`r[s] || ""`), and nothing else in the text is touched.
    #[test]
    fn template_option_placeholders_follow_the_reference_spelling() {
        let options: HashMap<String, String> = [("flavor".to_string(), "bookworm".to_string())]
            .into_iter()
            .collect();
        let mut report = SubstitutionReport::new();
        let text = "a=${templateOption:flavor} b=${templateOption: flavor } \
                    c=${templateOption:missing} d=${localWorkspaceFolder} e=${templateOption:a-b}";
        let out = substitute_template_options(text, &options, &mut report);
        assert_eq!(
            out,
            "a=bookworm b=bookworm \
                    c= d=${localWorkspaceFolder} e=${templateOption:a-b}"
        );
        assert_eq!(report.unknown_variables, vec!["templateOption:missing"]);
        assert_eq!(
            report
                .replacements
                .get("templateOption:flavor")
                .map(String::as_str),
            Some("bookworm")
        );
    }

    /// #977: under umask `002`, applied directories and files take the template's
    /// own modes (filtered by the umask), as the reference's node-tar extraction
    /// does — `755`/`644`, not `create_dir_all`'s and `fs::write`'s `775`/`664`.
    /// An executable templated file keeps its execute bit.
    ///
    /// Sets the process umask, which is safe under nextest (one process per test).
    #[cfg(unix)]
    #[test]
    fn applied_files_keep_the_template_modes_under_umask_002() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let set = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m));

        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");
        fs::create_dir_all(src_dir.join(".devcontainer"))?;
        fs::create_dir_all(src_dir.join(".github"))?;
        fs::create_dir_all(&dest_dir)?;
        fs::write(src_dir.join("devcontainer-template.json"), r#"{"id": "t"}"#)?;
        fs::write(
            src_dir.join(".devcontainer/devcontainer.json"),
            r#"{"name": "${templateOption:flavor}"}"#,
        )?;
        fs::write(
            src_dir.join(".devcontainer/run.sh"),
            "echo ${templateOption:flavor}\n",
        )?;
        fs::write(src_dir.join(".github/dependabot.yml"), "version: 2\n")?;
        for d in [".devcontainer", ".github"] {
            set(&src_dir.join(d), 0o755)?;
        }
        set(&src_dir.join(".devcontainer/devcontainer.json"), 0o644)?;
        set(&src_dir.join(".devcontainer/run.sh"), 0o755)?;
        set(&src_dir.join(".github/dependabot.yml"), 0o644)?;

        let previous = nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o002));
        let mut options = ApplyOptions::default();
        options
            .options
            .insert("flavor".to_string(), OptionValue::String("x".to_string()));
        let applied = apply_template(&src_dir, &dest_dir, &options);
        nix::sys::stat::umask(previous);
        applied?;

        assert_eq!(mode(&dest_dir.join(".devcontainer")), 0o755);
        assert_eq!(mode(&dest_dir.join(".github")), 0o755);
        assert_eq!(
            mode(&dest_dir.join(".devcontainer/devcontainer.json")),
            0o644
        );
        assert_eq!(mode(&dest_dir.join(".devcontainer/run.sh")), 0o755);
        assert_eq!(mode(&dest_dir.join(".github/dependabot.yml")), 0o644);
        assert_eq!(
            fs::read_to_string(dest_dir.join(".devcontainer/devcontainer.json"))?,
            r#"{"name": "x"}"#
        );
        Ok(())
    }

    #[test]
    fn test_apply_template_dry_run() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;

        fs::write(
            src_dir.join("devcontainer-template.json"),
            r#"{"id": "test-template", "name": "Test Template"}"#,
        )?;
        fs::write(
            src_dir.join("Dockerfile"),
            "FROM debian:${templateOption:flavor}\nWORKDIR ${localWorkspaceFolder}",
        )?;
        fs::write(src_dir.join("config.json"), r#"{"name": "plain"}"#)?;

        let options = ApplyOptions {
            dry_run: true,
            ..Default::default()
        };
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        assert_eq!(result.files_processed, 2);
        assert_eq!(result.files_skipped, 0);
        assert_eq!(result.actions.len(), 2);
        assert!(!dest_dir.join("Dockerfile").exists());
        assert!(!dest_dir.join("config.json").exists());

        // Only a file with a `${templateOption:…}` placeholder is marked for
        // substitution; `${localWorkspaceFolder}` alone would not mark it.
        for action in &result.actions {
            match action {
                PlannedAction::CopyFile {
                    src,
                    dest,
                    has_substitutions,
                } => {
                    assert!(src.exists());
                    assert!(!dest.exists());
                    let is_dockerfile = src.file_name() == Some(std::ffi::OsStr::new("Dockerfile"));
                    assert_eq!(*has_substitutions, is_dockerfile, "{}", src.display());
                }
                other => panic!("Expected CopyFile action in dry run, got {other:?}"),
            }
        }

        Ok(())
    }

    /// Only `${templateOption:…}` is substituted (#908): `${localWorkspaceFolder}` stays
    /// as written, because whatever later reads the configuration resolves it against
    /// wherever the workspace then is. The template's root `README.md`/`NOTES.md` and
    /// its metadata are not applied, and a binary file is copied byte for byte.
    #[test]
    fn test_apply_template_with_substitution() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");
        fs::create_dir_all(&src_dir)?;
        fs::create_dir_all(&dest_dir)?;

        fs::write(
            src_dir.join("devcontainer-template.json"),
            r#"{"id": "test-template", "name": "Test Template"}"#,
        )?;
        fs::write(
            src_dir.join("Dockerfile"),
            "FROM debian:${templateOption:flavor}\nWORKDIR ${localWorkspaceFolder}",
        )?;
        fs::write(
            src_dir.join("config.json"),
            r#"{"workspaceFolder": "${localWorkspaceFolder}", "flavor": "${templateOption:flavor}"}"#,
        )?;
        fs::write(
            src_dir.join("README.md"),
            "# Template ${localWorkspaceFolder}",
        )?;
        fs::write(
            src_dir.join("NOTES.md"),
            "${LOCAL_WORKSPACE_FOLDER//\\\\/\\/}",
        )?;
        fs::write(src_dir.join("binary.bin"), b"\x00\x01\x02\x03")?;

        let options = ApplyOptions {
            options: [(
                "flavor".to_string(),
                OptionValue::String("bookworm".to_string()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        assert_eq!(result.files_processed, 3);
        assert_eq!(result.files_skipped, 0);
        assert!(result.substitution_report.unknown_variables.is_empty());

        assert_eq!(
            fs::read_to_string(dest_dir.join("Dockerfile"))?,
            "FROM debian:bookworm\nWORKDIR ${localWorkspaceFolder}"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("config.json"))?,
            r#"{"workspaceFolder": "${localWorkspaceFolder}", "flavor": "bookworm"}"#
        );
        assert_eq!(fs::read(dest_dir.join("binary.bin"))?, b"\x00\x01\x02\x03");
        assert!(!dest_dir.join("README.md").exists());
        assert!(!dest_dir.join("NOTES.md").exists());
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
        fs::create_dir_all(src_dir.join("src"))?;
        fs::create_dir_all(src_dir.join("docs"))?;
        fs::create_dir_all(&dest_dir)?;

        fs::write(
            src_dir.join("src/main.rs"),
            "fn main() { /* ${templateOption:greeting} ${localWorkspaceFolder} */ }",
        )?;
        // Only the ROOT README.md/NOTES.md are the template's own documents; the
        // reference omits them as exact paths, so a nested one is applied.
        fs::write(
            src_dir.join("docs/README.md"),
            "docs for ${templateOption:greeting}",
        )?;

        let options = ApplyOptions {
            options: [(
                "greeting".to_string(),
                OptionValue::String("hello".to_string()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let result = apply_template(&src_dir, &dest_dir, &options)?;

        assert_eq!(result.files_processed, 2);
        assert_eq!(result.files_skipped, 0);
        assert_eq!(
            fs::read_to_string(dest_dir.join("src/main.rs"))?,
            "fn main() { /* hello ${localWorkspaceFolder} */ }"
        );
        assert_eq!(
            fs::read_to_string(dest_dir.join("docs/README.md"))?,
            "docs for hello"
        );

        Ok(())
    }

    /// A template symlink whose target is outside the template is refused and
    /// the host file is not copied; an in-tree file link is applied as the file,
    /// and a directory link (here a loop back to the root) is not descended.
    #[cfg(unix)]
    #[test]
    fn template_symlinks_never_read_outside_the_template() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let secret = temp_dir.path().join("secret.txt");
        fs::write(&secret, "host secret")?;
        let src_dir = temp_dir.path().join("template");
        let dest_dir = temp_dir.path().join("workspace");
        fs::create_dir_all(src_dir.join("lib"))?;
        fs::create_dir_all(&dest_dir)?;
        fs::write(src_dir.join("lib/real.txt"), "in tree")?;
        std::os::unix::fs::symlink("lib/real.txt", src_dir.join("alias.txt"))?;
        std::os::unix::fs::symlink("..", src_dir.join("lib/loop"))?;

        let result = apply_template(&src_dir, &dest_dir, &ApplyOptions::default())?;
        assert_eq!(result.files_processed, 2);
        assert_eq!(result.files_skipped, 1);
        assert_eq!(fs::read_to_string(dest_dir.join("alias.txt"))?, "in tree");
        assert!(!dest_dir.join("lib/loop").exists());

        std::os::unix::fs::symlink(&secret, src_dir.join("leak.txt"))?;
        let other = temp_dir.path().join("workspace2");
        fs::create_dir_all(&other)?;
        let err = apply_template(&src_dir, &other, &ApplyOptions::default()).unwrap_err();
        assert!(err.to_string().contains("leak.txt"), "{err}");
        assert!(!other.join("leak.txt").exists());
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

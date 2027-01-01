//! Strict-mode checks on resolved Features (#916).
//!
//! The reference CLI checks none of these. In default mode each finding is one
//! warning on stderr and nothing else changes: the same options are exported,
//! the same Feature installs (or fails to, as it always did). Under `--strict` /
//! `DEACON_STRICT` a finding the spec forbids is an error, raised at resolution
//! — before any build.
//!
//! - [`check_feature_options`] (#1026): a user's option values against the
//!   options the Feature declares.
//! - [`check_local_feature_layout`] (#1027): a local Feature's folder name
//!   against its `id`, and the folder's `install.sh`.

use std::path::Path;

use crate::features::{FeatureMetadata, OptionValue, OptionsForm, ResolvedFeature};
use crate::strict::{StrictViolation, Strictness};

/// The Feature's declared option ids, in declaration order, for a message.
fn declared_options(metadata: &FeatureMetadata) -> String {
    if metadata.options.is_empty() {
        "the Feature declares no options".to_string()
    } else {
        format!(
            "declared: {}",
            metadata
                .options
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Check the options `feature` was requested with against the options its
/// metadata declares (#1026).
///
/// For each declared option the user set, in declaration order, the value goes
/// through [`crate::features::FeatureOption::validate_value`]:
///
/// - a value outside a declared `enum` — "A strict list of allowed string
///   values. Free-form values are **not** allowed." (`devcontainer-features.md`,
///   `optionId.enum`);
/// - a value whose JSON type is not the declared `type` — "Valid types are
///   currently: `boolean`, `string`" (`optionId.type`), and "An option's value
///   can be provided as either a `string` or `boolean`, and should match what is
///   expected by the Feature" (§Referencing a Feature).
///
/// Each is tolerated through [`Strictness::tolerate`]: one warning in default
/// mode, an error under strict mode.
///
/// The string shorthand (`"…/go": "1.18"`) is "mapped to an option called
/// `version`" (§Referencing a Feature) and is checked as that option. A bare
/// `true`/`false` or number is not a form the spec defines and is not checked.
///
/// An option id the Feature does not declare is a WARNING in both modes, the
/// rule `templates apply` already follows for an undeclared Template option: no
/// spec sentence forbids one, and an `install.sh` may read an environment
/// variable it never declared as an option. The reference exports it, and so
/// does deacon.
///
/// Options that `dependsOn` injects are checked the same way: the dependency is
/// a [`ResolvedFeature`] with its own metadata and the options its dependent
/// wrote for it. `feature.source` names the Feature in every message.
pub fn check_feature_options(
    feature: &ResolvedFeature,
    strictness: Strictness,
) -> Result<(), StrictViolation> {
    let metadata = &feature.metadata;
    let label = &feature.source;

    let shorthand = match &feature.options_form {
        OptionsForm::String(value) => Some(OptionValue::String(value.clone())),
        _ => None,
    };

    for (option_id, option) in &metadata.options {
        let (value, how) = match (&shorthand, feature.options.get(option_id)) {
            (Some(value), _) if option_id == "version" => (value, " (the string shorthand)"),
            (None, Some(value)) => (value, ""),
            _ => continue,
        };
        if let Err(problem) = option.validate_value(value) {
            strictness.tolerate(format_args!(
                "Feature '{label}': option `{option_id}`{how}: {problem}"
            ))?;
        }
    }

    if let Some(OptionValue::String(value)) = &shorthand {
        if !metadata.options.contains_key("version") {
            tracing::warn!(
                "Feature '{label}': the string shorthand {} sets option `version`, which the \
                 Feature does not declare ({}); it has no effect",
                serde_json::Value::String(value.clone()),
                declared_options(metadata)
            );
        }
    }

    // Undeclared ids, sorted: the authored options are held unordered.
    let mut undeclared: Vec<&str> = feature
        .options
        .keys()
        .map(String::as_str)
        .filter(|id| !metadata.options.contains_key(*id))
        .collect();
    undeclared.sort_unstable();
    for option_id in undeclared {
        tracing::warn!(
            "Feature '{label}': unknown option `{option_id}` ({}); it is passed to the \
             Feature's install.sh as given",
            declared_options(metadata)
        );
    }
    Ok(())
}

/// Check a local Feature's folder against the spec's rules for locally
/// referenced Features (#1027), once its `devcontainer-feature.json` is parsed.
///
/// `parity/spec/c95ffeed/devcontainer-features-distribution.md`, §Locally
/// Referenced Features:
///
/// - "The sub-folder name **must** match the Feature's `id` field." Compared
///   exactly: the spec asks for a lowercase id (`devcontainer-features.md`,
///   `id`) but does not make the comparison case-insensitive. The folder name is
///   the last component of the path AS WRITTEN (`feature_id`), the name the
///   reference takes the Feature's id from (`path.basename(userFeatureId)`).
/// - "The local Feature's sub-folder **must** contain at least a
///   `devcontainer-feature.json` file and `install.sh` entrypoint script".
///   (The metadata file is already required in both modes.)
///
/// Each is tolerated through [`Strictness::tolerate`]. In default mode a missing
/// `install.sh` still fails later, inside the build, exactly as before.
pub fn check_local_feature_layout(
    feature_id: &str,
    feature_dir: &Path,
    metadata: &FeatureMetadata,
    strictness: Strictness,
) -> Result<(), StrictViolation> {
    let folder = Path::new(feature_id)
        .file_name()
        .or_else(|| feature_dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if folder != metadata.id {
        let declared = if metadata.id.is_empty() {
            "declares no id".to_string()
        } else {
            format!("declares id '{}'", metadata.id)
        };
        strictness.tolerate(format_args!(
            "Local Feature '{feature_id}': its folder is named '{folder}' but \
             devcontainer-feature.json {declared}; the folder name must match the id \
             (devcontainer-features-distribution.md, Locally Referenced Features)"
        ))?;
    }
    if !feature_dir.join("install.sh").is_file() {
        strictness.tolerate(format_args!(
            "Local Feature '{feature_id}': the folder has no install.sh; a local Feature \
             must contain devcontainer-feature.json and an install.sh entrypoint script \
             (devcontainer-features-distribution.md, Locally Referenced Features)"
        ))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::options_from_json;

    fn feature(
        source: &str,
        declared: serde_json::Value,
        authored: serde_json::Value,
    ) -> ResolvedFeature {
        ResolvedFeature {
            id: source.to_string(),
            source: source.to_string(),
            options: options_from_json(&authored),
            options_form: OptionsForm::of(&authored),
            metadata: serde_json::from_value(serde_json::json!({
                "id": "tool",
                "options": declared,
            }))
            .expect("metadata parses"),
        }
    }

    fn tool_options() -> serde_json::Value {
        serde_json::json!({
            "flag": {"type": "boolean"},
            "channel": {"type": "string", "enum": ["stable", "beta"]},
            "version": {"type": "string", "proposals": ["latest"]},
        })
    }

    const REF: &str = "ghcr.io/example/features/tool:1";

    /// Run `f` under a subscriber capturing WARN lines.
    fn warnings<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .finish();
        let result = tracing::subscriber::with_default(subscriber, f);
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        (result, out.lines().map(str::to_string).collect())
    }

    #[test]
    fn valid_options_pass_in_both_modes_without_a_warning() {
        let f = feature(
            REF,
            tool_options(),
            serde_json::json!({"flag": true, "channel": "beta", "version": "3.12"}),
        );
        for mode in [Strictness::Reference, Strictness::Strict] {
            let (result, lines) = warnings(|| check_feature_options(&f, mode));
            assert!(result.is_ok());
            assert!(lines.is_empty(), "{lines:?}");
        }
    }

    #[test]
    fn default_mode_warns_once_per_finding_in_declaration_order() {
        let f = feature(
            REF,
            tool_options(),
            serde_json::json!({"verison": "3.12", "channel": "nightly", "flag": "yes"}),
        );
        let (result, lines) = warnings(|| check_feature_options(&f, Strictness::Reference));
        assert!(result.is_ok());
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains(
            "Feature 'ghcr.io/example/features/tool:1': option `flag`: expected a boolean, found the string \"yes\""
        ));
        assert!(lines[1].contains(
            "Feature 'ghcr.io/example/features/tool:1': option `channel`: \"nightly\" is not one of \"stable\", \"beta\""
        ));
        assert!(lines[2].contains(
            "Feature 'ghcr.io/example/features/tool:1': unknown option `verison` (declared: flag, channel, version)"
        ));
    }

    #[test]
    fn strict_mode_rejects_an_enum_miss() {
        let f = feature(
            REF,
            tool_options(),
            serde_json::json!({"channel": "nightly"}),
        );
        let err = check_feature_options(&f, Strictness::Strict).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Feature 'ghcr.io/example/features/tool:1': option `channel`: \"nightly\" is not one of \
             \"stable\", \"beta\" (rejected because strict mode is on: --strict / DEACON_STRICT)"
        );
    }

    #[test]
    fn strict_mode_rejects_a_type_mismatch_and_a_number() {
        let f = feature(REF, tool_options(), serde_json::json!({"flag": "yes"}));
        let err = check_feature_options(&f, Strictness::Strict).unwrap_err();
        assert!(
            err.message
                .ends_with("option `flag`: expected a boolean, found the string \"yes\"")
        );

        let f = feature(REF, tool_options(), serde_json::json!({"version": 3.12}));
        let err = check_feature_options(&f, Strictness::Strict).unwrap_err();
        assert!(
            err.message
                .ends_with("option `version`: expected a string, found the number 3.12")
        );
    }

    /// An undeclared id is a warning in BOTH modes: no spec sentence forbids it.
    #[test]
    fn an_undeclared_option_only_warns_even_under_strict() {
        let f = feature(REF, tool_options(), serde_json::json!({"verison": "3.12"}));
        let (result, lines) = warnings(|| check_feature_options(&f, Strictness::Strict));
        assert!(result.is_ok());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("unknown option `verison`"), "{lines:?}");

        let bare = feature(REF, serde_json::json!({}), serde_json::json!({"x": "1"}));
        let (_, lines) = warnings(|| check_feature_options(&bare, Strictness::Strict));
        assert!(
            lines[0].contains("(the Feature declares no options)"),
            "{lines:?}"
        );
    }

    /// Control: `proposals` accept a free-form value under strict mode.
    #[test]
    fn a_free_form_value_for_a_proposals_option_passes_under_strict() {
        let f = feature(
            REF,
            tool_options(),
            serde_json::json!({"version": "not-proposed"}),
        );
        assert!(check_feature_options(&f, Strictness::Strict).is_ok());
    }

    #[test]
    fn the_string_shorthand_is_checked_as_the_version_option() {
        let declared = serde_json::json!({"version": {"type": "string", "enum": ["1.0"]}});
        let f = feature(REF, declared.clone(), serde_json::json!("2.0"));
        let err = check_feature_options(&f, Strictness::Strict).unwrap_err();
        assert!(
            err.message.ends_with(
                "option `version` (the string shorthand): \"2.0\" is not one of \"1.0\""
            ),
            "{err}"
        );
        assert!(
            check_feature_options(
                &feature(REF, declared, serde_json::json!("1.0")),
                Strictness::Strict
            )
            .is_ok()
        );

        // No `version` option: the shorthand has no effect, a warning in both modes.
        let f = feature(
            REF,
            serde_json::json!({"flag": {"type": "boolean"}}),
            serde_json::json!("2.0"),
        );
        let (result, lines) = warnings(|| check_feature_options(&f, Strictness::Strict));
        assert!(result.is_ok());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("sets option `version`, which the Feature does not declare"));
    }

    /// The check reads options and reports; the options themselves are untouched,
    /// so the environment `build_environment_variables` exports is unchanged.
    #[test]
    fn checking_leaves_the_options_as_authored() {
        let f = feature(
            REF,
            tool_options(),
            serde_json::json!({"flag": "yes", "verison": "3"}),
        );
        let before = f.options.clone();
        let _ = warnings(|| check_feature_options(&f, Strictness::Reference));
        assert_eq!(f.options, before);
    }

    fn local_feature(dir: &Path, id: &str, install: bool) -> FeatureMetadata {
        std::fs::create_dir_all(dir).unwrap();
        if install {
            std::fs::write(dir.join("install.sh"), "#!/bin/sh\n").unwrap();
        }
        serde_json::from_value(serde_json::json!({"id": id})).unwrap()
    }

    #[test]
    fn a_conforming_local_feature_passes_in_both_modes() {
        let ws = tempfile::TempDir::new().unwrap();
        let dir = ws.path().join("my-tool");
        let metadata = local_feature(&dir, "my-tool", true);
        for mode in [Strictness::Reference, Strictness::Strict] {
            let (result, lines) =
                warnings(|| check_local_feature_layout("./my-tool", &dir, &metadata, mode));
            assert!(result.is_ok());
            assert!(lines.is_empty(), "{lines:?}");
        }
    }

    #[test]
    fn a_folder_named_otherwise_than_the_id_warns_or_is_rejected() {
        let ws = tempfile::TempDir::new().unwrap();
        let dir = ws.path().join("my-tool");
        let metadata = local_feature(&dir, "mytool", true);
        let (result, lines) = warnings(|| {
            check_local_feature_layout("./my-tool", &dir, &metadata, Strictness::Reference)
        });
        assert!(result.is_ok());
        assert_eq!(lines.len(), 1, "{lines:?}");
        let err = check_local_feature_layout("./my-tool", &dir, &metadata, Strictness::Strict)
            .unwrap_err();
        assert!(err.message.starts_with(
            "Local Feature './my-tool': its folder is named 'my-tool' but devcontainer-feature.json \
             declares id 'mytool'; the folder name must match the id"
        ));

        // Exact comparison: case differs, still a finding.
        let upper = local_feature(&dir, "My-Tool", true);
        assert!(check_local_feature_layout("./my-tool", &dir, &upper, Strictness::Strict).is_err());
    }

    #[test]
    fn a_folder_without_install_sh_warns_or_is_rejected() {
        let ws = tempfile::TempDir::new().unwrap();
        let dir = ws.path().join("my-tool");
        let metadata = local_feature(&dir, "my-tool", false);
        let (result, lines) = warnings(|| {
            check_local_feature_layout("./my-tool/", &dir, &metadata, Strictness::Reference)
        });
        assert!(result.is_ok());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("the folder has no install.sh"));
        let err = check_local_feature_layout("./my-tool/", &dir, &metadata, Strictness::Strict)
            .unwrap_err();
        assert!(
            err.message
                .starts_with("Local Feature './my-tool/': the folder has no install.sh")
        );

        // A directory named install.sh is not the entrypoint script.
        std::fs::create_dir(dir.join("install.sh")).unwrap();
        assert!(
            check_local_feature_layout("./my-tool", &dir, &metadata, Strictness::Strict).is_err()
        );
    }
}

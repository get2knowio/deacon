//! Strict mode: how deacon treats a mistake the reference CLI tolerates (#916).
//!
//! **Default ([`Strictness::Reference`])**: deacon's observable behaviour —
//! stdout, exit code and the files it writes — matches the reference CLI
//! (`@devcontainers/cli`, the pinned oracle). Where the reference silently
//! accepts or drops a mistake, deacon does the same and prints ONE warning line
//! on stderr naming the problem, so the tolerance is never silent.
//!
//! **Strict ([`Strictness::Strict`])**: that warning becomes an error and the
//! run exits non-zero — a stricter reading of the specification.
//!
//! A behaviour site calls [`Strictness::tolerate`] at the point where the
//! reference tolerates a mistake:
//!
//! ```
//! use deacon_core::strict::Strictness;
//!
//! // Default mode: warns once on stderr (via tracing) and carries on.
//! assert!(Strictness::Reference
//!     .tolerate("`forwardPorts` must be an array; ignoring it")
//!     .is_ok());
//!
//! // Strict mode: the same message becomes an error.
//! let err = Strictness::Strict
//!     .tolerate("`forwardPorts` must be an array")
//!     .unwrap_err();
//! assert!(err.to_string().contains("`forwardPorts` must be an array"));
//! ```
//!
//! **Source boundary**: the mode comes from the `--strict` flag, the
//! `DEACON_STRICT` environment variable, or the `strict` key in
//! `{user_data_folder}/settings.json` — machine-owner sources only, never the
//! workspace (the same rule as the trust gate and host-CA injection; see
//! `SECURITY.md`). Security checks (for example a control manifest that cannot
//! be read) are NOT routed through here: they fail in both modes.

use thiserror::Error;

/// How deacon treats a mistake the reference CLI tolerates (#916).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strictness {
    /// Match the reference CLI: tolerate the mistake and warn once on stderr.
    #[default]
    Reference,
    /// Reject the mistake with an error (`--strict` / `DEACON_STRICT`).
    Strict,
}

impl Strictness {
    /// `true` for [`Strictness::Strict`].
    pub fn is_strict(self) -> bool {
        matches!(self, Strictness::Strict)
    }

    /// Default mode: emit ONE `tracing::warn!` line with `message` and return
    /// `Ok(())`. Strict mode: return `Err(StrictViolation { message })`.
    pub fn tolerate(self, message: impl std::fmt::Display) -> Result<(), StrictViolation> {
        match self {
            Strictness::Reference => {
                tracing::warn!("{message}");
                Ok(())
            }
            Strictness::Strict => Err(StrictViolation {
                message: message.to_string(),
            }),
        }
    }

    /// Resolve the mode from its machine-owner sources.
    ///
    /// Precedence: `flag` (`--strict`, or `DEACON_STRICT` — clap folds the
    /// environment into the flag, so the flag beats the variable) > `setting`
    /// (the `strict` key in `{user_data_folder}/settings.json`) > the default
    /// [`Strictness::Reference`].
    ///
    /// `flag` is `Option<bool>` so an explicit `DEACON_STRICT=false` can turn
    /// off a `"strict": true` setting for one run; `None` means neither the flag
    /// nor the variable was given. Never pass a workspace-sourced value.
    pub fn resolve(flag: Option<bool>, setting: Option<bool>) -> Self {
        if flag.or(setting).unwrap_or(false) {
            Strictness::Strict
        } else {
            Strictness::Reference
        }
    }
}

/// The mode installed for this process by [`Strictness::install_for_invocation`].
static INVOCATION: std::sync::OnceLock<Strictness> = std::sync::OnceLock::new();

impl Strictness {
    /// Make this the mode that deep, shared machinery reads when the value was
    /// not threaded to it — today the Feature fetcher, which every
    /// Feature-resolving command builds (#1012), and the OCI registry client
    /// (#1087). Set once, by the CLI, right
    /// after it resolves the mode; a second call is ignored. The same pattern as
    /// `OciAuthPolicy::install_for_invocation`.
    pub fn install_for_invocation(self) {
        let _ = INVOCATION.set(self);
    }

    /// The installed mode, or [`Strictness::Reference`] when none was.
    pub fn invocation() -> Self {
        INVOCATION.get().copied().unwrap_or_default()
    }
}

/// Resolve the mode for one invocation from its machine-owner sources (#916).
///
/// `explicit` is the CLI-tier value — `--strict` or `DEACON_STRICT`, already
/// folded by clap — and `None` when neither was given. Below it comes the
/// `strict` key in `{user_data_folder}/settings.json`, then the default
/// [`Strictness::Reference`]. A settings file that cannot be parsed is an
/// error (a typo must not silently leave strict mode off), except when the
/// flag or variable already decided the mode.
///
/// Never pass a workspace-sourced value: a repository must not be able to
/// relax or tighten its own checks.
pub fn resolve_strictness(
    explicit: Option<bool>,
    user_data_folder: Option<&std::path::Path>,
) -> crate::errors::Result<Strictness> {
    if let Some(flag) = explicit {
        return Ok(Strictness::resolve(Some(flag), None));
    }
    let setting = crate::settings::Settings::load(user_data_folder)?.strict;
    Ok(Strictness::resolve(None, setting))
}

/// A mistake the reference CLI tolerates, rejected because strict mode is on.
#[derive(Debug, Error)]
#[error("{message} (rejected because strict mode is on: --strict / DEACON_STRICT)")]
pub struct StrictViolation {
    /// What was wrong — the same text default mode prints as its warning.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_reference() {
        assert_eq!(Strictness::default(), Strictness::Reference);
        assert!(!Strictness::Reference.is_strict());
        assert!(Strictness::Strict.is_strict());
    }

    #[test]
    fn reference_mode_tolerates() {
        assert!(Strictness::Reference.tolerate("a mistake").is_ok());
    }

    #[test]
    fn strict_mode_rejects_with_the_message() {
        let err = Strictness::Strict.tolerate("bad `features`").unwrap_err();
        assert_eq!(err.message, "bad `features`");
        assert_eq!(
            err.to_string(),
            "bad `features` (rejected because strict mode is on: --strict / DEACON_STRICT)"
        );
    }

    #[test]
    fn reference_mode_warns_exactly_once() {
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
        tracing::subscriber::with_default(subscriber, || {
            Strictness::Reference.tolerate("the one warning").unwrap();
            let _ = Strictness::Strict.tolerate("never logged");
        });
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 1, "expected one line, got {out:?}");
        assert!(lines[0].contains("WARN"), "{out:?}");
        assert!(lines[0].contains("the one warning"), "{out:?}");
    }

    #[test]
    fn resolve_strictness_reads_the_setting_and_lets_the_flag_win() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(
            resolve_strictness(None, Some(dir.path())).unwrap(),
            Strictness::Reference
        );
        std::fs::write(dir.path().join("settings.json"), r#"{"strict": true}"#).unwrap();
        assert_eq!(
            resolve_strictness(None, Some(dir.path())).unwrap(),
            Strictness::Strict
        );
        assert_eq!(
            resolve_strictness(Some(false), Some(dir.path())).unwrap(),
            Strictness::Reference
        );
        std::fs::write(dir.path().join("settings.json"), "{not json").unwrap();
        assert!(resolve_strictness(None, Some(dir.path())).is_err());
        assert_eq!(
            resolve_strictness(Some(true), Some(dir.path())).unwrap(),
            Strictness::Strict
        );
    }

    #[test]
    fn resolve_precedence() {
        // Default.
        assert_eq!(Strictness::resolve(None, None), Strictness::Reference);
        // Setting applies when nothing else is given.
        assert_eq!(Strictness::resolve(None, Some(true)), Strictness::Strict);
        assert_eq!(
            Strictness::resolve(None, Some(false)),
            Strictness::Reference
        );
        // Flag/env beats the setting in both directions.
        assert_eq!(
            Strictness::resolve(Some(true), Some(false)),
            Strictness::Strict
        );
        assert_eq!(
            Strictness::resolve(Some(false), Some(true)),
            Strictness::Reference
        );
    }
}

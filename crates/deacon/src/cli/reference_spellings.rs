//! The option spellings the reference CLI's yargs parser accepts and clap does not (#983).
//!
//! The reference declares every subcommand's options once in
//! `src/spec-node/devContainersSpecCLI.ts` and lets yargs' defaults supply the rest:
//!
//! - **camel-case expansion** — `--skip-feature-auto-mapping` is also
//!   `--skipFeatureAutoMapping`;
//! - **booleans take an optional `true`/`false`** — `--push`, `--push true`,
//!   `--push=false`;
//! - **boolean negation** — `--no-push` is `--push false`.
//!
//! The reference's own test suite and the wrappers written against it use all three, so
//! deacon accepts them too. Two halves, because clap can express only one of them:
//!
//! - [`ReferenceSpellings::reference_spellings`] registers each camelCase name as a HIDDEN
//!   alias on the command tree, so `--help` and `docs/CLI_REFERENCE.md` are unchanged;
//! - [`normalize_args`] rewrites the boolean spellings into the one clap already parses,
//!   walking the arguments with the same command tree so it knows, per subcommand, which
//!   names are booleans and which options consume the next argument. It stops at `--` and
//!   at a positional that starts a trailing command (`exec <cmd> …`), so nothing meant for
//!   the container command is ever rewritten.
//!
//! A boolean that deacon declares as a plain switch (`ArgAction::SetTrue`) has no spelling
//! for "explicitly false"; `--flag false`, `--flag=false` and `--no-flag` therefore DROP the
//! switch, leaving it at its default. A boolean deacon declares with a value
//! (`ArgAction::Set`, e.g. `--mount-workspace-git-root`, default `true`) takes the value as
//! written, and its bare form means `true`, as in yargs.

use std::ffi::OsString;

use clap::{Arg, ArgAction, Command};

/// Builder extension applied from `Cli`'s `#[command(...)]` attribute.
pub(crate) trait ReferenceSpellings {
    /// Register the camelCase spelling of every kebab-case long option as a hidden alias,
    /// on this command and every subcommand.
    fn reference_spellings(self) -> Self;
}

impl ReferenceSpellings for Command {
    fn reference_spellings(self) -> Self {
        add_camel_case_aliases(self)
    }
}

/// `skip-feature-auto-mapping` → `skipFeatureAutoMapping`, the way yargs-parser's
/// `camelCase` spells it. `None` when the name has no `-` (it is its own camelCase).
pub(crate) fn camel_case(kebab: &str) -> Option<String> {
    if !kebab.contains('-') {
        return None;
    }
    let mut out = String::with_capacity(kebab.len());
    let mut upper_next = false;
    for ch in kebab.chars() {
        if ch == '-' {
            upper_next = !out.is_empty();
            continue;
        }
        if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    (out != kebab).then_some(out)
}

fn add_camel_case_aliases(mut cmd: Command) -> Command {
    // Every long name already taken on this command, so an alias can never shadow one.
    let taken: Vec<String> = cmd
        .get_arguments()
        .flat_map(|arg| {
            arg.get_long()
                .into_iter()
                .chain(arg.get_all_aliases().unwrap_or_default())
                .map(str::to_string)
        })
        .collect();
    // `mut_args` edits each argument where it stands; `mut_arg` would move it to the end
    // and reorder `--help` and `docs/CLI_REFERENCE.md`.
    cmd = cmd.mut_args(|arg| {
        let camel: Vec<String> = arg
            .get_long()
            .into_iter()
            .chain(arg.get_all_aliases().unwrap_or_default())
            .filter_map(camel_case)
            .filter(|c| !taken.contains(c))
            .collect();
        if camel.is_empty() {
            arg
        } else {
            arg.aliases(camel)
        }
    });
    // Edit subcommands in place: `Command::mut_subcommand` re-appends the child and so
    // reorders `get_subcommands()` (and with it `docs/CLI_REFERENCE.md`).
    for sub in cmd.get_subcommands_mut() {
        let taken = std::mem::take(sub);
        *sub = add_camel_case_aliases(taken);
    }
    cmd
}

/// How a boolean option is declared in deacon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoolKind {
    /// `ArgAction::SetTrue`: a switch, no value.
    Switch,
    /// `ArgAction::Set` with a `bool` value: `--flag <true|false>`.
    Valued,
}

fn bool_kind(arg: &Arg) -> Option<BoolKind> {
    match arg.get_action() {
        ArgAction::SetTrue => Some(BoolKind::Switch),
        ArgAction::Set if arg.get_value_parser().type_id() == std::any::TypeId::of::<bool>() => {
            Some(BoolKind::Valued)
        }
        _ => None,
    }
}

fn find_long<'a>(cmd: &'a Command, name: &str) -> Option<&'a Arg> {
    cmd.get_arguments().find(|arg| {
        arg.get_long() == Some(name) || arg.get_all_aliases().is_some_and(|a| a.contains(&name))
    })
}

fn find_short(cmd: &Command, short: char) -> Option<&Arg> {
    cmd.get_arguments().find(|arg| {
        arg.get_short() == Some(short)
            || arg
                .get_all_short_aliases()
                .is_some_and(|a| a.contains(&short))
    })
}

fn find_subcommand<'a>(cmd: &'a Command, name: &str) -> Option<&'a Command> {
    cmd.get_subcommands()
        .find(|sub| sub.get_name() == name || sub.get_all_aliases().any(|a| a == name))
}

/// Does a positional on `cmd` swallow everything after it (`exec <cmd> [args…]`)?
fn has_trailing_positional(cmd: &Command) -> bool {
    cmd.get_positionals()
        .any(|arg| arg.is_trailing_var_arg_set() || arg.is_last_set())
}

/// Parse a boolean value the way yargs does for a boolean option: only `true`/`false`.
fn bool_value(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The argument(s) that say `long` is `value`, for a boolean of `kind`.
fn spell(kind: BoolKind, long: &str, value: bool, out: &mut Vec<OsString>) {
    match (kind, value) {
        (BoolKind::Switch, true) => out.push(format!("--{long}").into()),
        // A switch has no "explicitly false" spelling; false is its default.
        (BoolKind::Switch, false) => {}
        (BoolKind::Valued, value) => out.push(format!("--{long}={value}").into()),
    }
}

/// Rewrite the reference's boolean spellings into the ones `cmd` parses. `cmd` must be the
/// built command tree (globals propagated), and `args` includes the binary name.
pub(crate) fn normalize_args(cmd: &Command, args: Vec<OsString>) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len());
    let mut iter = args.into_iter();
    if let Some(bin) = iter.next() {
        out.push(bin);
    }
    let mut current = cmd;
    let mut rest: Vec<OsString> = iter.collect();
    rest.reverse(); // pop from the end = take the next argument
    while let Some(token) = rest.pop() {
        // Anything that is not UTF-8 is a value, never one of our option names.
        let Some(text) = token.to_str().map(str::to_string) else {
            out.push(token);
            continue;
        };
        if text == "--" {
            out.push(token);
            break;
        }
        if let Some(long) = text.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if let Some(arg) = find_long(current, name) {
                let canonical = arg.get_long().unwrap_or(name).to_string();
                if let Some(kind) = bool_kind(arg) {
                    let value = match inline {
                        Some(value) => bool_value(value),
                        None => match rest.last().and_then(|next| next.to_str()) {
                            Some(next) if bool_value(next).is_some() => {
                                let next = bool_value(next);
                                rest.pop();
                                next
                            }
                            _ => Some(true),
                        },
                    };
                    match value {
                        Some(value) => spell(kind, &canonical, value, &mut out),
                        // Not a boolean value: leave it for clap to reject as written.
                        None => out.push(token),
                    }
                    continue;
                }
                out.push(token);
                if inline.is_none() && arg.get_action().takes_values() {
                    if let Some(value) = rest.pop() {
                        out.push(value);
                    }
                }
                continue;
            }
            // `--no-<flag>`: yargs' negation, unless `no-<flag>` is itself an option
            // (`--no-cache` is), which the lookup above already took.
            if let Some(base) = name.strip_prefix("no-") {
                if let Some((arg, kind)) =
                    find_long(current, base).and_then(|arg| bool_kind(arg).map(|k| (arg, k)))
                {
                    if inline.is_none() {
                        let canonical = arg.get_long().unwrap_or(base).to_string();
                        spell(kind, &canonical, false, &mut out);
                        continue;
                    }
                }
            }
            out.push(token);
            continue;
        }
        if let Some(shorts) = text.strip_prefix('-').filter(|s| !s.is_empty()) {
            out.push(token);
            // `-w path`: a short option that takes a value consumes the next argument
            // when the value is not attached (`-wpath`).
            let mut chars = shorts.chars();
            if let (Some(first), None) = (chars.next(), chars.next()) {
                if find_short(current, first).is_some_and(|arg| arg.get_action().takes_values()) {
                    if let Some(value) = rest.pop() {
                        out.push(value);
                    }
                }
            }
            continue;
        }
        // A positional: a subcommand name descends; anything else may start a trailing
        // command, after which nothing is ours to rewrite.
        if let Some(sub) = find_subcommand(current, &text) {
            current = sub;
            out.push(token);
            continue;
        }
        out.push(token);
        if has_trailing_positional(current) {
            break;
        }
    }
    rest.reverse();
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camel_case_matches_yargs() {
        assert_eq!(
            camel_case("skip-feature-auto-mapping").as_deref(),
            Some("skipFeatureAutoMapping")
        );
        assert_eq!(
            camel_case("workspace-folder").as_deref(),
            Some("workspaceFolder")
        );
        assert_eq!(camel_case("push"), None);
    }
}

//! The keep-alive a dev container is started with, exactly as the reference CLI writes it.
//!
//! A dev container must stay up long enough for lifecycle commands and `exec` to attach, and
//! `docker stop` must still end it promptly. The reference starts every container with the
//! same short `/bin/sh` script (`@devcontainers/cli` 0.93.0):
//!
//! ```sh
//! echo Container started
//! trap "exit 0" 15
//! <one line per Feature entrypoint>
//! exec "$@"
//! while sleep 1 & wait $!; do :; done
//! ```
//!
//! - `echo Container started` is what `docker logs` shows first.
//! - `trap "exit 0" 15` turns SIGTERM into a clean exit 0. The loop backgrounds `sleep` and
//!   `wait`s on it because a shell cannot run a trap while a foreground child runs; `wait`
//!   returns as soon as the signal arrives (the reference's own comment, `singleContainer.ts:390`).
//! - The Feature entrypoints run one per line, in order, before the user's process.
//! - `exec "$@"` hands the container to whatever follows the script's `-` (`$0`): the image's
//!   entrypoint and command when the command is not overridden, else nothing, and the loop
//!   keeps the container alive.
//!
//! The single-container form is [`single_container_cmd`] (`singleContainer.ts:384-390`), and
//! the Compose override's `entrypoint:` line is [`compose_entrypoint_line`]
//! (`dockerCompose.ts:556-562`), which renders the same script with Compose's `$$` escape.
//! Both are pinned byte for byte by this module's tests.

use crate::strict::Strictness;

/// The `--entrypoint` the reference gives every single container (`singleContainer.ts:385`).
pub const SINGLE_CONTAINER_ENTRYPOINT: &str = "/bin/sh";

/// The keep-alive script run by `/bin/sh -c`, with `entrypoints` one per line
/// (`singleContainer.ts:386-390`; with none the line is empty, as the reference's
/// `customEntrypoints.join('\n')` leaves it).
pub fn single_container_script(entrypoints: &[String]) -> String {
    format!(
        "echo Container started\ntrap \"exit 0\" 15\n{}\nexec \"$@\"\nwhile sleep 1 & wait $!; do :; done",
        entrypoints.join("\n")
    )
}

/// The command a single container is created with, after `--entrypoint /bin/sh`:
/// `-c <script> -`, then `user_args` (`singleContainer.ts:386-396`). `user_args` is the
/// image's `Entrypoint` followed by its `Cmd` when `overrideCommand` is `false`, and empty
/// otherwise.
pub fn single_container_cmd(entrypoints: &[String], user_args: &[String]) -> Vec<String> {
    let mut cmd = vec![
        "-c".to_string(),
        single_container_script(entrypoints),
        "-".to_string(),
    ];
    cmd.extend(user_args.iter().cloned());
    cmd
}

/// The `entrypoint:` line of the Compose override, rendered as the reference renders it
/// (`dockerCompose.ts` 0.93.0, `generateFeaturesComposeOverrideContent`, :558-562):
///
/// ```text
///     entrypoint: ["/bin/sh", "-c", "echo Container started\n
/// trap \"exit 0\" 15\n
/// <entrypoints joined by `\n` + line break>\n
/// exec \"$$@\"\n
/// while sleep 1 & wait $$!; do :; done", "-", <user entrypoint, each JSON-quoted>]
/// ```
///
/// The scalar is a double-quoted YAML string spanning lines: each `\n` escape is a newline
/// and each real line break folds to a space, so the shell receives the script with a space
/// after every newline (harmless indentation). `$` is doubled because Compose interpolates
/// the document. Each `user_entrypoint` argument is JSON-quoted (`JSON.stringify`) and is
/// passed through as the caller has it.
///
/// The Feature entrypoints are where `strictness` matters. The reference inserts them raw,
/// so Compose interpolates a `$` in one and a `"` or `\` ends or escapes the scalar — the
/// Compose container then runs different text from the single container, which receives the
/// entrypoint verbatim. [`Strictness::Reference`] reproduces that; [`Strictness::Strict`]
/// escapes each one (`$` doubled, `\` and `"` escaped, control characters as YAML escapes)
/// so Compose delivers what the Feature wrote, as the single-container path does.
pub fn compose_entrypoint_line(
    entrypoints: &[String],
    user_entrypoint: &[String],
    strictness: Strictness,
) -> String {
    let entrypoint_lines: Vec<String> = entrypoints
        .iter()
        .map(|ep| {
            if strictness.is_strict() {
                escape_in_double_quoted_scalar(ep)
            } else {
                ep.clone()
            }
        })
        .collect();
    let mut line = String::from(
        "    entrypoint: [\"/bin/sh\", \"-c\", \"echo Container started\\n\ntrap \\\"exit 0\\\" 15\\n\n",
    );
    line.push_str(&entrypoint_lines.join("\\n\n"));
    line.push_str("\\n\nexec \\\"$$@\\\"\\n\nwhile sleep 1 & wait $$!; do :; done\", \"-\"");
    for arg in user_entrypoint {
        line.push_str(", ");
        line.push_str(&json_quote(arg));
    }
    line.push_str("]\n");
    line
}

/// The ONE default-mode warning for Feature entrypoints that the reference's raw insertion
/// changes on the Compose path (a `$`, `"`, `\` or control character), recommending
/// `--strict`; `None` when there is none. Counts only: an entrypoint can carry substituted
/// values.
pub fn compose_entrypoint_warning(entrypoints: &[String]) -> Option<String> {
    let changed = entrypoints
        .iter()
        .filter(|ep| {
            ep.chars()
                .any(|c| matches!(c, '$' | '"' | '\\') || c.is_control())
        })
        .count();
    if changed == 0 {
        return None;
    }
    let (noun, verb) = if changed == 1 {
        ("entrypoint", "contains")
    } else {
        ("entrypoints", "contain")
    };
    Some(format!(
        "{changed} Feature {noun} {verb} `$`, `\"`, `\\` or a control character: on the Docker \
         Compose path it is written into the override as the reference CLI writes it, so \
         Compose interpolates or unescapes it. Use --strict (or DEACON_STRICT=1) to run it as \
         written."
    ))
}

/// `JSON.stringify` of a string. serde_json escapes exactly what JavaScript does for any
/// valid Unicode string (`"`, `\`, and C0 controls; `\b\f\n\r\t` by name).
fn json_quote(value: &str) -> String {
    serde_json::Value::String(value.to_string()).to_string()
}

/// `value` escaped for the inside of a double-quoted YAML scalar that Compose interpolates:
/// the shell then receives `value` itself.
fn escape_in_double_quoted_scalar(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '$' => out.push_str("$$"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// Byte for byte the reference's single-container keep-alive, `singleContainer.ts`
    /// 0.93.0 :384-390:
    ///
    /// ```ts
    /// const cmd = ['-c', `echo Container started
    /// trap "exit 0" 15
    /// ${customEntrypoints.join('\n')}
    /// exec "$@"
    /// while sleep 1 & wait $!; do :; done`, '-'];
    /// ```
    #[test]
    fn single_container_cmd_is_the_references_without_entrypoints() {
        assert_eq!(
            single_container_cmd(&[], &[]),
            s(&[
                "-c",
                "echo Container started\ntrap \"exit 0\" 15\n\nexec \"$@\"\nwhile sleep 1 & wait $!; do :; done",
                "-",
            ])
        );
    }

    /// Feature entrypoints land one per line between the trap and `exec "$@"`, verbatim;
    /// with `overrideCommand: false` the image's Entrypoint then Cmd follow the `-`
    /// (`singleContainer.ts` :391-396).
    #[test]
    fn single_container_cmd_places_entrypoints_and_user_args_as_the_reference_does() {
        assert_eq!(
            single_container_cmd(
                &s(&["/usr/local/share/docker-init.sh", "/a b/$HOME"]),
                &s(&["/docker-entrypoint.sh", "nginx", "-g", "daemon off;"]),
            ),
            s(&[
                "-c",
                "echo Container started\ntrap \"exit 0\" 15\n/usr/local/share/docker-init.sh\n/a b/$HOME\nexec \"$@\"\nwhile sleep 1 & wait $!; do :; done",
                "-",
                "/docker-entrypoint.sh",
                "nginx",
                "-g",
                "daemon off;",
            ])
        );
    }

    /// Byte for byte the reference's Compose override line, `dockerCompose.ts` 0.93.0
    /// :558-562 (the TypeScript template, with `\\n` a literal backslash-n and the line
    /// breaks real):
    ///
    /// ```ts
    ///     entrypoint: ["/bin/sh", "-c", "echo Container started\\n
    /// trap \\"exit 0\\" 15\\n
    /// ${customEntrypoints.join('\\n\n')}\\n
    /// exec \\"$$@\\"\\n
    /// while sleep 1 & wait $$!; do :; done", "-"${userEntrypoint.map(a => `, ${JSON.stringify(a)}`).join('')}]
    /// ```
    #[test]
    fn compose_entrypoint_line_is_the_references_without_entrypoints() {
        assert_eq!(
            compose_entrypoint_line(&[], &[], Strictness::Reference),
            "    entrypoint: [\"/bin/sh\", \"-c\", \"echo Container started\\n\n\
             trap \\\"exit 0\\\" 15\\n\n\
             \\n\n\
             exec \\\"$$@\\\"\\n\n\
             while sleep 1 & wait $$!; do :; done\", \"-\"]\n"
        );
    }

    #[test]
    fn compose_entrypoint_line_places_entrypoints_and_user_entrypoint_as_the_reference_does() {
        assert_eq!(
            compose_entrypoint_line(
                &s(&["/a.sh", "/b.sh"]),
                &s(&["tini", "--", "say \"hi\""]),
                Strictness::Reference,
            ),
            "    entrypoint: [\"/bin/sh\", \"-c\", \"echo Container started\\n\n\
             trap \\\"exit 0\\\" 15\\n\n\
             /a.sh\\n\n\
             /b.sh\\n\n\
             exec \\\"$$@\\\"\\n\n\
             while sleep 1 & wait $$!; do :; done\", \"-\", \"tini\", \"--\", \"say \\\"hi\\\"\"]\n"
        );
    }

    #[test]
    fn compose_entrypoint_warning_counts_only_what_raw_insertion_changes() {
        assert_eq!(compose_entrypoint_warning(&s(&["/a.sh", "/b c.sh"])), None);
        let one = compose_entrypoint_warning(&s(&["/a.sh", "/x/$HOME.sh"])).expect("warns");
        assert!(one.starts_with("1 Feature entrypoint contains"), "{one}");
        assert!(one.contains("--strict"), "{one}");
        let two = compose_entrypoint_warning(&s(&["\"q\"", "a\\b"])).expect("warns");
        assert!(two.starts_with("2 Feature entrypoints contain"), "{two}");
    }

    /// The reference inserts a Feature entrypoint raw; `--strict` escapes it so the shell
    /// receives what the Feature wrote.
    #[test]
    fn compose_feature_entrypoints_are_escaped_only_under_strict() {
        let ep = s(&["/init.sh \"$X\" \\"]);
        let reference = compose_entrypoint_line(&ep, &[], Strictness::Reference);
        assert!(
            reference.contains("15\\n\n/init.sh \"$X\" \\\\n\nexec"),
            "{reference}"
        );
        let strict = compose_entrypoint_line(&ep, &[], Strictness::Strict);
        assert!(
            strict.contains("15\\n\n/init.sh \\\"$$X\\\" \\\\\\n\nexec"),
            "{strict}"
        );
    }
}

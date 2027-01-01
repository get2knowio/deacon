//! THE single equivalence definition (research D7, FR-019).
//!
//! There is exactly ONE normalization per comparison type here — [`config`],
//! [`merged_config`], and [`container_state`] — replacing the three divergent
//! copies the harness carried before (a Rust key-allowlist plus two Python
//! `prune` implementations). For configuration output the **prune semantics**
//! win: unwrap the reference's `{configuration}` wrapper, drop `configFilePath`,
//! prune nulls / empty containers, and sanitize dynamic ids — a full-shape
//! compare with documented pruning, not a permissive allowlist that would ignore
//! divergences in every unlisted key. Every function returns `Result`; a
//! normalization failure is a hard [`HarnessError::Normalization`], never a
//! fallback to raw comparison.
//!
//! # Single-module guarantee (FR-019, T041 audit)
//!
//! This module is the ONLY place equivalence is defined for the whole harness.
//! The residual-duplication audit (T041) verifies that no second implementation
//! survives anywhere in the repository:
//! - the retired Rust key-allowlist `extract_core_config` exists nowhere (it was
//!   deleted, not kept "because it was stable" — an allowlist silently ignores
//!   divergences in every unlisted key);
//! - the blanket config `prune` and `sanitize_dynamic_values`/`replace_hex12` helpers
//!   are GONE (023 T062/T063, research D3): `prune` removed every null/empty value at
//!   every depth plus `configFilePath`, and `replace_hex12` rewrote any 12-char hex run
//!   anywhere. They were replaced by the named, enumerated, justified rules
//!   `drop_absent_optional` (itself retired: #398 on `configuration`, #916 on
//!   `mergedConfiguration`) and [`devcontainer_id_token`]. (The unrelated
//!   `core::port_forward::registry::prune`, which reaps dead daemon records, is not
//!   normalization.);
//! - the three Python corpus runners that carried duplicate `prune` copies were
//!   deleted in T030 — no `fixtures/**` script normalizes output;
//! - the resolved-configuration rule chain is ONE function,
//!   [`config_document_rules`], shared by the legacy `config`/`merged_config` entry
//!   points and the declarative `chan-structured-output` channel.
//!
//! Cross-runner equivalence is proven by `tests/normalize_consistency.rs`
//! (SC-005): the same output pair yields the same verdict regardless of which
//! runner calls in, and `merged_config` agrees with `config` on the shared block.
//! Any new comparison type MUST be added here, never re-implemented in a runner.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::HarnessError;
use crate::evidence::{NormalizedChannelEvidence, RawChannelEvidence};
use crate::exec::Side;

// ===========================================================================
// Declarative conformance runner: THE single channel-normalization entry point
// and its named, field-specific rules (022-conformance-runner, D6, T042/T043).
//
// Named rules — `path_token`, `label_semantic`, `mount_source_canonical`,
// `path_env_segmented`, `null_preserving` — REPLACE the T011 pass-through. Each rule
// REWRITES or CANONICALIZES; NONE blanket-removes env vars, labels, mount sources,
// entrypoints, commands, or networks (FR-029). The null/empty/default distinction is
// preserved (FR-025). This is the ONLY normalizer (Constitution VIII).
// ===========================================================================

/// The normalizer version, recorded in snapshot provenance and participating in
/// staleness (FR-030). It is bumped whenever ANY named normalization rule changes so a
/// snapshot recorded under an older normalizer replays as stale (data-model §7).
///
/// SINGLE SOURCE OF TRUTH: re-exported from [`crate::provenance`] so the
/// snapshot provenance (conformance, the lower crate) and this normalizer never drift.
/// `"1"` was the T011 pass-through; `"2"` is the US3 named-rule normalizer. The runner
/// stamps it into the verdict report (`VerdictReport::new`) and the refresh bin records
/// it into `Provenance.normalizerVersion`; staleness compares the recorded value
/// against it (T032).
pub use crate::provenance::NORMALIZER_VERSION;

/// The FINITE, ENUMERATED properties inside which [`devcontainer_id_token`] applies its
/// hex rewrite (023 T063) — the fields a substituted `${devcontainerId}` can reach.
///
/// Everywhere else a devcontainer-id-shaped run is left alone, so two genuinely
/// different digests can no longer be collapsed to one token and mask a divergence.
pub const DEVCONTAINER_ID_FIELDS: &[&str] = &[
    "containerEnv",
    "mounts",
    "name",
    "remoteEnv",
    "runArgs",
    "workspaceMount",
];

/// The `<WORKSPACE>` / `<PROJECT>` path token substitution context for `path_token`
/// (FR-024).
///
/// Each `(path, token)` pair rewrites occurrences of an absolute temp path to a stable
/// token so evidence is portable across machines/recordings. Substitutions are applied
/// longest-path-first so a nested path tokenizes before its parent.
#[derive(Debug, Clone, Default)]
pub struct TokenMap {
    subs: Vec<(String, String)>,
}

impl TokenMap {
    /// An empty token map (no substitutions).
    pub fn new() -> TokenMap {
        TokenMap::default()
    }

    /// A token map that rewrites the workspace path to `<WORKSPACE>` — in EVERY spelling
    /// the operating system admits for it, not only the one the harness happens to hold.
    ///
    /// A CLI does not have to echo back the path string it was handed. deacon's
    /// `SubstitutionContext::new` canonicalizes `--workspace-folder` before
    /// `${localWorkspaceFolder}` resolves, so the path in its output can be a DIFFERENT
    /// STRING naming the same directory:
    ///
    /// - Windows canonicalization returns the `\\?\` verbatim form and expands 8.3 short
    ///   names, so a workspace under the runner's `C:\Users\RUNNER~1\AppData\Local\Temp`
    ///   comes back as `\\?\C:\Users\runneradmin\AppData\Local\Temp\…` — which does not
    ///   contain the harness's spelling as a substring at all, so the single-spelling map
    ///   tokenized nothing and `case-readconfig-substitution-object-fields` diverged at
    ///   `configuration.build.args.WS` (#441).
    /// - macOS `$TMPDIR` lives under `/var/folders/…`, and `/var` is a symlink, so the
    ///   canonical form is `/private/var/folders/…`. Same failure mode, latent.
    ///
    /// So the map registers the path as given, its canonical form, and (on Windows) that
    /// canonical form with the verbatim prefix stripped, since deacon is free to present
    /// either. This is [`path_token`] doing what it already claims — rewriting the temp
    /// workspace path to a stable token — over the full set of names for one directory.
    /// It is NOT a separator munge: nothing rewrites `\` to `/`, and a path that is not
    /// this workspace is untouched.
    ///
    /// Every spelling maps to the SAME token, so the map cannot hide a difference between
    /// two distinct directories; it can only stop reporting one directory under two names.
    pub fn workspace(workspace: &Path) -> TokenMap {
        let mut m = TokenMap::new();
        for spelling in path_spellings(workspace) {
            m.insert(spelling, "<WORKSPACE>");
        }
        m
    }

    /// **Rule `workspace_basename_token`** — [`TokenMap::workspace`] plus the workspace
    /// directory's BASENAME → `<WORKSPACE_NAME>` (024 Phase 4).
    ///
    /// Each side of a differential runs in its OWN isolated temp workspace, so a config
    /// with no explicit `workspaceFolder` yields a container path derived from the
    /// basename — `/workspaces/deacon-conf-aaa` on deacon's side versus
    /// `/workspaces/deacon-conf-bbb` on the reference's. The full-path substitution
    /// cannot reach those: the container-side path contains only the basename, never the
    /// host path. Without this rule EVERY container-state comparison would report a mount
    /// destination divergence that is purely an artifact of the isolation the runner
    /// itself imposes.
    ///
    /// Rewrite, never delete. Because [`path_token`] rewrites object KEYS as well as
    /// values, mount destinations keyed by the container path normalize on both sides;
    /// the same substitution also reaches a bind mount's `sourceTail` (the host workspace
    /// directory's leaf component). Scoped to `chan-container-state` (the registry rule's
    /// declared scope) — the plain [`TokenMap::workspace`] is used everywhere else, so no
    /// other channel's evidence changes meaning.
    pub fn workspace_with_basename(workspace: &Path) -> TokenMap {
        let mut m = TokenMap::workspace(workspace);
        if let Some(name) = workspace.file_name().and_then(|s| s.to_str()) {
            m.insert(name, "<WORKSPACE_NAME>");
        }
        m
    }

    /// Add a `(path → token)` substitution. Empty paths are ignored.
    pub fn insert(&mut self, path: impl Into<String>, token: impl Into<String>) {
        let path = path.into();
        if path.is_empty() {
            return;
        }
        self.subs.push((path, token.into()));
        // Longest path first: a nested path must tokenize before its parent prefix.
        self.subs.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    }

    /// Apply every substitution to `s` (rewrite, never delete).
    fn apply(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (path, token) in &self.subs {
            if out.contains(path.as_str()) {
                out = out.replace(path.as_str(), token);
            }
        }
        out
    }
}

/// The Windows verbatim path prefix `std::fs::canonicalize` returns. Stripping it from a
/// string is a no-op on every other platform, so this needs no `cfg`.
const WINDOWS_VERBATIM_PREFIX: &str = r"\\?\";

/// Every string spelling of `path` a CLI might present: as given, canonicalized, and the
/// canonical form without the Windows verbatim prefix. Deduplicated, so the common case
/// (an already-canonical Linux temp path) yields exactly one entry. An uncanonicalizable
/// path — deleted, or never created — contributes only its literal spelling rather than
/// failing: the caller is building a normalization map, not validating the filesystem.
///
/// See [`TokenMap::workspace`] for why the alternates matter.
pub(crate) fn path_spellings(path: &Path) -> Vec<String> {
    let mut out = vec![path.to_string_lossy().into_owned()];
    if let Ok(canonical) = path.canonicalize() {
        let canonical = canonical.to_string_lossy().into_owned();
        if let Some(stripped) = canonical.strip_prefix(WINDOWS_VERBATIM_PREFIX) {
            out.push(stripped.to_string());
        }
        out.push(canonical);
    }
    out.sort();
    out.dedup();
    out
}

/// **Rule `path_token`** (FR-024): rewrite temp workspace/project paths to stable tokens
/// in every string within `value`, recursively (object keys AND values, array
/// elements). Rewrite, NEVER delete; structure, null, and empty are preserved.
pub fn path_token(value: &Value, tokens: &TokenMap) -> Value {
    match value {
        Value::String(s) => Value::String(tokens.apply(s)),
        Value::Array(items) => Value::Array(items.iter().map(|v| path_token(v, tokens)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (tokens.apply(k), path_token(v, tokens)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// **Rule `null_preserving`** (FR-025): the channel normalizer NEVER prunes
/// null / missing / empty / defaulted fields (unlike the config `prune`). This named
/// rule is identity on the value — it exists so the preservation guarantee is explicit
/// and auditable wherever the contract lists it. Only a named rule may ever collapse a
/// specific field; nothing is dropped implicitly.
pub fn null_preserving(value: &Value) -> Value {
    value.clone()
}

/// The token every side's Feature staging directory is rewritten to.
const DST_FOLDER_TOKEN: &str = "<DST_FOLDER>";

/// The document key carrying the resolved Feature sets.
const FEATURES_CONFIGURATION: &str = "featuresConfiguration";

/// **Rule `feature_staging_dir_token`** (#439, action `rewrite`, scope
/// `channel:chan-structured-output` `field:/featuresConfiguration`): the directory a CLI
/// stages Feature content into is rewritten to [`DST_FOLDER_TOKEN`] wherever it appears
/// inside `featuresConfiguration`.
///
/// The two sides' staging directories differ BY CONSTRUCTION and neither is a property of
/// the configuration being read: the reference derives
/// `/tmp/devcontainercli-vscode/container-features/<cli version>-<epoch ms>`, which differs
/// from ITSELF run to run, while deacon derives a path from the workspace hash. Comparing
/// the values reports a difference every run and says nothing about behavior.
///
/// The prefix is read from the document rather than pattern-matched, which is what keeps
/// the rule vendor-neutral: whatever a side put in `dstFolder` is what gets rewritten,
/// including its appearance as the prefix of every `features[].cachePath`
/// (`<dstFolder>/<consecutiveId>`). The per-feature suffix is untouched, so a `cachePath`
/// naming the wrong feature still diverges.
///
/// Rewrite, NEVER delete. The key's PRESENCE is still compared on both sides — which is
/// the whole point: deacon omitted `dstFolder`, `cachePath` and eleven sibling fields
/// entirely (#439), and a rule that dropped them would have hidden exactly the defect this
/// one exists to let through.
pub fn feature_staging_dir_token(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return value.clone();
    };
    let Some(features_configuration) = map.get(FEATURES_CONFIGURATION) else {
        return value.clone();
    };
    let dst_folder = features_configuration
        .get("dstFolder")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let Some(dst_folder) = dst_folder else {
        return value.clone();
    };
    let mut tokens = TokenMap::new();
    tokens.insert(dst_folder, DST_FOLDER_TOKEN);
    let mut out = map.clone();
    out.insert(
        FEATURES_CONFIGURATION.to_string(),
        path_token(features_configuration, &tokens),
    );
    Value::Object(out)
}

/// **Rule `label_semantic`** (FR-026): parse container labels into a canonical
/// key/value object so labels compare SEMANTICALLY, not as opaque strings. Accepts an
/// object (`{k: v}`) or a Docker-style array of `"k=v"` strings and yields an object.
/// NEVER blanket-removes a label (FR-029) — every label is preserved.
pub fn label_semantic(labels: &Value) -> Value {
    match labels {
        Value::Array(items) => {
            let mut map = Map::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    let (k, v) = s.split_once('=').unwrap_or((s, ""));
                    map.insert(k.to_string(), Value::String(v.to_string()));
                }
            }
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// **Rule `mount_source_canonical`** (FR-027): path-substitute each mount `source`
/// before compare, so two mounts that differ ONLY by a temp path compare equal. Given a
/// mounts array `[{ source, target, ... }]`, rewrites each `source` via the token map.
/// NEVER removes a mount (FR-029).
pub fn mount_source_canonical(mounts: &Value, tokens: &TokenMap) -> Value {
    match mounts {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|m| match m {
                    Value::Object(obj) => {
                        let mut obj = obj.clone();
                        if let Some(src) = obj.get("source").and_then(Value::as_str) {
                            obj.insert("source".to_string(), Value::String(tokens.apply(src)));
                        }
                        Value::Object(obj)
                    }
                    other => path_token(other, tokens),
                })
                .collect(),
        ),
        other => path_token(other, tokens),
    }
}

/// **Rule `path_env_segmented`** (FR-028): compare a PATH-like value SEGMENT-WISE, not as
/// one string. Accepts a `:`-joined string OR an array of segments and yields an array
/// of (path-tokenized) segments, so equality compares element-by-element. The optional
/// executable probe (resolving which segment holds the invoked executable) is a seam for
/// the injected-process channel (US5, FR-028) — the segmentation itself is the rule's
/// core and is what US3 needs; no US3 channel requires the probe.
pub fn path_env_segmented(path_value: &Value, tokens: &TokenMap) -> Value {
    let segments: Vec<Value> = match path_value {
        Value::String(s) => s
            .split(':')
            .map(|seg| Value::String(tokens.apply(seg)))
            .collect(),
        Value::Array(items) => items
            .iter()
            .map(|v| match v.as_str() {
                Some(seg) => Value::String(tokens.apply(seg)),
                None => path_token(v, tokens),
            })
            .collect(),
        other => return path_token(other, tokens),
    };
    Value::Array(segments)
}

/// **Rule `user_default_root`, declarative half** (024 US5, action `canonicalize`, scope
/// `channel:chan-container-state` `field:/user` + `field:/userSpec/name`): an EMPTY
/// container user is spelled `root`.
///
/// Docker records "the image's default user" as the empty string, and both CLIs mean the
/// same thing by it — but they do not always write the same one. Measured at oracle 0.87.0
/// over a Feature-extended image: deacon leaves `Config.User` empty, the reference's
/// generated Dockerfile sets `USER root`, and the two containers run as the same user.
/// Comparing the raw spelling reports a difference with no observable consequence, which
/// RULES.md places out of scope entirely.
///
/// It CANONICALIZES —
/// nothing is removed, a genuinely non-root user still compares, and the rewrite is
/// confined to the exact value `""` on two named fields.
fn default_user_root(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return value.clone();
    };
    let mut out = map.clone();
    if let Some(Value::String(user)) = map.get("user") {
        if user.is_empty() {
            out.insert("user".to_string(), Value::String("root".to_string()));
        }
    }
    if let Some(Value::Object(spec)) = map.get("userSpec") {
        let mut spec = spec.clone();
        if matches!(spec.get("name"), None | Some(Value::Null))
            && spec.get("uid") == Some(&Value::Null)
        {
            spec.insert("name".to_string(), Value::String("root".to_string()));
        }
        out.insert("userSpec".to_string(), Value::Object(spec));
    }
    Value::Object(out)
}

/// THE single channel-normalization entry point for the declarative runner
/// (Constitution VIII — one normalizer). Applies the per-channel named rules
/// (contract observer-channel.md) to a channel's [`RawChannelEvidence`], yielding
/// [`NormalizedChannelEvidence`]. `present` is preserved verbatim — a not-captured
/// channel (`present:false`) stays distinct from a captured-empty value (FR-018) — and
/// nothing is blanket-removed (FR-029).
pub fn normalize_channel(
    channel: &str,
    raw: &RawChannelEvidence,
    tokens: &TokenMap,
    side: Side,
) -> NormalizedChannelEvidence {
    debug_assert_eq!(
        channel, raw.channel,
        "normalize_channel: `channel` must match the evidence's channel"
    );
    NormalizedChannelEvidence {
        channel: raw.channel.clone(),
        operation: raw.operation.clone(),
        present: raw.present,
        value: apply_channel_rules(channel, &raw.value, tokens, side),
    }
}

/// The token map a channel's normalization runs under — the ONE place the per-channel
/// token policy lives (Constitution VIII: channel-specific normalization belongs in the
/// normalizer, not in the runner).
///
/// `chan-container-state` and `chan-structured-output` additionally tokenize the
/// workspace BASENAME (`workspace_basename_token`), because both carry container-side
/// paths derived from the per-side temp workspace name. Every other channel gets the
/// plain full-path map.
///
/// `chan-structured-output` joined them when the first case ran `read-configuration`
/// after an `up` (#636's `case-readconfig-upstream-containerenv-resolved-against-container`).
/// Its result document carries a `workspace` block — `workspaceFolder`
/// (`/workspaces/<basename>`) and `workspaceMount`'s `target` — which the full-path map
/// cannot reach, because the container-side path contains only the basename and never the
/// host path. That is the identical artifact this rule was written for, on a second
/// channel: two isolated temp workspaces, two different basenames, a difference the runner
/// itself imposed.
///
/// It cannot mask anything on the hermetic cases that make up the rest of the channel's
/// users: those run BOTH sides against the same committed fixture directory, so the
/// basename is one string and rewriting it is symmetric. And it cannot hide a structural
/// difference even where the basenames differ — the rewrite replaces the leaf only, so
/// `/workspace/<TOKEN>` and `/workspaces/<TOKEN>` still compare unequal, which is the
/// [#273](https://github.com/get2knowio/deacon/issues/273) regression `chan-container-state`
/// relies on this same rule to keep catching.
///
/// **Rule `image_tag_token`.** When the case built into a runner-assigned tag
/// (`--image-name ${IMAGE_TAG}`), that tag rewrites to `<IMAGE_TAG>`. The tag is unique per
/// case run AND per side — it has to be, or the second side's build would overwrite the
/// first — so without this every build's reported `imageName` would differ by construction
/// and no case could assert the tag it asked for. Rewritten, never dropped: an operation
/// that reported NO image name still differs from one that reported the tag.
pub fn tokens_for_channel(channel: &str, workspace: &Path, image_tag: Option<&str>) -> TokenMap {
    let mut m = if matches!(
        channel,
        crate::model::CHAN_CONTAINER_STATE | crate::model::CHAN_STRUCTURED_OUTPUT
    ) {
        TokenMap::workspace_with_basename(workspace)
    } else {
        TokenMap::workspace(workspace)
    };
    if let Some(tag) = image_tag {
        m.insert(tag, "<IMAGE_TAG>");
        // The reported name is sometimes the bare repository, without the `:latest` the
        // runner appends — tokenize that too so both forms land on the same token.
        if let Some(repo) = tag.strip_suffix(":latest") {
            m.insert(repo, "<IMAGE_TAG>");
        }
    }
    m
}

/// `registry_host_token`: rewrite a case-local registry's host (`localhost:<port>`, #882) to
/// `<REGISTRY>` in every channel, in both spellings a CLI could echo it in (`localhost` and
/// the `127.0.0.1` it resolves to).
///
/// Rewrite, never delete: a Feature id such as `localhost:41234/feat/marker:1` survives as
/// `<REGISTRY>/feat/marker:1`, so a difference in WHICH Feature or tag a side reports is
/// still a difference. Both sides of a differential share one registry and therefore one
/// port, so this changes nothing side-to-side; it makes evidence stable run-to-run, where
/// the ephemeral port would otherwise make every capture unique.
pub fn register_registry_host(tokens: &mut TokenMap, host: &str) {
    tokens.insert(host, crate::local_registry::REGISTRY_NORMALIZED);
    if let Some(port) = host.strip_prefix("localhost:") {
        tokens.insert(
            format!("127.0.0.1:{port}"),
            crate::local_registry::REGISTRY_NORMALIZED,
        );
    }
}

/// Apply the named rules the contract lists for `channel` (observer-channel.md). An
/// unknown channel is identity (never blanket-removed).
fn apply_channel_rules(channel: &str, value: &Value, tokens: &TokenMap, side: Side) -> Value {
    use crate::model::{
        CHAN_CONTAINER_STATE, CHAN_EXIT_CODE, CHAN_FILE_CONTENT, CHAN_FILESYSTEM, CHAN_IMAGE,
        CHAN_INJECTED_PROCESS, CHAN_PROCESS_GRAPH, CHAN_STDERR, CHAN_STDOUT,
        CHAN_STRUCTURED_OUTPUT, CHAN_TEMPORAL,
    };
    match channel {
        // No rule: an exit code carries no path/label/PATH content.
        CHAN_EXIT_CODE => value.clone(),
        CHAN_STDOUT | CHAN_STDERR => path_token(value, tokens),
        // The resolved-configuration document: the SAME named rule chain the legacy
        // `config`/`merged_config` entry points apply, so the two comparison paths
        // share ONE definition of equivalence (constitution VIII, 023 T062).
        // `feature_staging_dir_token` runs on the path-tokenized document so both sides'
        // `dstFolder` is already workspace-normalized before it becomes the token source.
        CHAN_STRUCTURED_OUTPUT => config_document_rules(
            &feature_staging_dir_token(&path_token(value, tokens)),
            side,
            DocumentBlock::Wrapper,
        ),
        CHAN_FILE_CONTENT => null_preserving(&path_token(value, tokens)),
        CHAN_FILESYSTEM => path_token(value, tokens),
        CHAN_IMAGE => normalize_image(value, tokens),
        CHAN_PROCESS_GRAPH => normalize_process_graph(value, tokens),
        CHAN_INJECTED_PROCESS => normalize_injected_process(value, tokens),
        CHAN_TEMPORAL => null_preserving(value),
        // `chan-container-state`: `workspace_basename_token` (carried by the token map
        // from `tokens_for_channel`) + `path_token` over the whole snapshot — object KEYS
        // included, so mount destinations keyed by the container-side workspace path
        // normalize on both sides — then `container_hostname_token` (024 US5: the one
        // variable two containers can never agree on, REWRITTEN rather than deleted with
        // `PATH` and `HOME` alongside it) and `null_preserving`. NOTHING is removed:
        // env, labels, entrypoint, cmd and networks are emitted verbatim and any
        // characterized difference is covered by a scoped, backed `allowedDifference`.
        CHAN_CONTAINER_STATE => null_preserving(&compose_override_file_token(&default_user_root(
            &container_hostname_token(&path_token(value, tokens)),
        ))),
        _ => value.clone(),
    }
}

/// `chan-image`: `label_semantic` on the `labels` field, `path_token` elsewhere,
/// `null_preserving` overall.
fn normalize_image(value: &Value, tokens: &TokenMap) -> Value {
    let mut v = path_token(value, tokens);
    if let Value::Object(obj) = &mut v {
        if let Some(labels) = obj.get("labels") {
            let semantic = label_semantic(labels);
            obj.insert("labels".to_string(), semantic);
        }
    }
    null_preserving(&v)
}

/// `chan-process-graph`: `mount_source_canonical` on `mounts`, `path_token` elsewhere.
fn normalize_process_graph(value: &Value, tokens: &TokenMap) -> Value {
    let mut v = value.clone();
    if let Value::Object(obj) = &mut v {
        if let Some(mounts) = obj.get("mounts") {
            let canonical = mount_source_canonical(mounts, tokens);
            obj.insert("mounts".to_string(), canonical);
        }
    }
    path_token(&v, tokens)
}

/// `chan-injected-process`: `path_env_segmented` on `path`, `path_token` + `null_preserving`.
fn normalize_injected_process(value: &Value, tokens: &TokenMap) -> Value {
    let mut v = value.clone();
    if let Value::Object(obj) = &mut v {
        if let Some(path) = obj.get("path") {
            let segmented = path_env_segmented(path, tokens);
            obj.insert("path".to_string(), segmented);
        }
    }
    null_preserving(&path_token(&v, tokens))
}

// ===========================================================================
// Configuration normalization (Tier 1 / Tier 1b)
// ===========================================================================

/// Normalize `read-configuration` output for comparison: unwrap the reference's
/// `{configuration}` wrapper, then apply the SAME named rule chain the declarative
/// `chan-structured-output` channel applies ([`config_document_rules`]).
///
/// `prune` is gone (023 T062, research D3). It removed every null, empty object, empty
/// array and empty string ANYWHERE in the document, plus `configFilePath`
/// unconditionally — an unbounded removal set that hid a deacon-only field simply for
/// being empty, and hid `configFilePath` outright. Its successor, `drop_absent_optional`
/// (a finite, enumerated key list), is retired too (#398, #916): deacon now emits what
/// the reference emits on both blocks, so nothing is elided and every field surfaces.
pub fn config(case: &str, raw: &str, side: Side) -> Result<Value, HarnessError> {
    let v = parse(case, raw)?;
    let inner = match &v {
        Value::Object(o) => match o.get("configuration") {
            Some(c @ Value::Object(_)) => c.clone(),
            _ => v.clone(),
        },
        _ => v.clone(),
    };
    Ok(config_document_rules(
        &inner,
        side,
        DocumentBlock::Configuration,
    ))
}

/// Normalize the `mergedConfiguration` block (Tier 1b): the same named rule chain
/// applied to that block. A non-object top-level is a normalization failure.
pub fn merged_config(case: &str, raw: &str, side: Side) -> Result<Value, HarnessError> {
    let v = parse(case, raw)?;
    let block = match &v {
        Value::Object(o) => o
            .get("mergedConfiguration")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new())),
        _ => {
            return Err(HarnessError::Normalization {
                case: case.to_string(),
                cause: "top-level output is not a JSON object".to_string(),
            });
        }
    };
    Ok(config_document_rules(&block, side, DocumentBlock::Merged))
}

/// Which resolved-configuration block a normalization is being applied to.
///
/// The blocks used to be normalized differently: the retired `drop_absent_optional`
/// elided empty values on `mergedConfiguration` only (024 US5, #398). Since #916 the two
/// share one rule chain and nothing is elided on either; the parameter stays so a
/// block-specific rule, should one ever be needed, has somewhere to go.
///
/// [`DocumentBlock::Wrapper`] is the whole CLI document, where each block is resolved by
/// its own key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentBlock {
    /// The `configuration` block (or a document already unwrapped to it).
    Configuration,
    /// The `mergedConfiguration` block (or a document already unwrapped to it).
    Merged,
    /// The whole CLI document, carrying `configuration` and/or `mergedConfiguration`.
    Wrapper,
}

/// THE named rule chain for a resolved-configuration document — the SINGLE definition
/// shared by the legacy [`config`] / [`merged_config`] entry points and the declarative
/// `chan-structured-output` channel (constitution VIII: one normalizer, not two).
///
/// In order: [`devcontainer_id_token`] (rewrite), then [`null_preserving`] — which is
/// identity and exists to state, at the end of the chain, that NOTHING is removed.
///
/// **`drop_absent_optional` is gone (#916).** It elided an enumerated set of keys whose
/// value carried no information (`null`, `[]`, `{}`, `""`), because deacon once
/// serialized every modeled optional unconditionally. #398 retired it on
/// `configuration`, once deacon emitted exactly the keys the author wrote. It survived on
/// `mergedConfiguration` because the reference SYNTHESIZES `containerEnv` / `remoteEnv` /
/// `portsAttributes` as `{}` there and deacon omitted them; #916 made deacon emit them
/// (and the reference's computed `hostRequirements`), so the compensation had nothing
/// left to compensate — and a compensation kept past its defect hides the next one.
pub fn config_document_rules(value: &Value, _side: Side, _block: DocumentBlock) -> Value {
    null_preserving(&devcontainer_id_token(value))
}

/// **Rule `devcontainer_id_token`** (023 T063, action `rewrite`, scope
/// `field:/configuration` + `field:/mergedConfiguration`).
///
/// Rewrites the literal `${devcontainerId}` template token to `<ID>` everywhere, and a
/// substituted devcontainer id to `<ID>` **only inside the enumerated
/// [`DEVCONTAINER_ID_FIELDS`]** — the properties a substituted devcontainer id can
/// legitimately reach.
///
/// The retired `replace_hex12` rewrote ANY 12-char lowercase-hex run in ANY string in
/// the document. Applied to both sides it could not manufacture a false pass on equal
/// inputs, but it could — and this is the defect research D3 names — collapse two
/// GENUINELY DIFFERENT hex values (a short digest, a hash, a hex-looking identifier) to
/// the same token and mask a real divergence. Scoping the rewrite to the fields that
/// actually carry a devcontainer id removes that blast radius; the literal-token rewrite
/// is an exact string match and was never open-ended.
///
/// **The id's SHAPE changed with #670** and this rule followed it: deacon now computes
/// the spec's own value — 52 base-32 digits over `0-9a-v` — where it used to emit a
/// 12-character BLAKE3 hex prefix. Two consequences worth stating, because they pull in
/// opposite directions:
///
/// - The rewrite is no longer hiding a DIFFERENCE. The two CLIs now produce the same id
///   byte for byte, so a differential that compared the raw values would pass. What the
///   rewrite still buys is ASSERTABILITY: a `spec-expectation` case cannot hardcode an
///   id derived from the machine's own workspace path, so `<ID>` is how it names one.
/// - Collapsing risk went DOWN rather than up. A 52-character run confined to the
///   base-32 alphabet is far harder to hit by accident than a 12-character hex one, and
///   the enumerated-field scope still bounds it.
///
/// **Distinct ids keep distinct tokens (#938).** Each DISTINCT id value in the document —
/// the unresolved `${devcontainerId}` template counting as one value — gets its own
/// token, numbered by first appearance in a key-SORTED walk: `<ID>` for the first,
/// `<ID2>`, `<ID3>`, … after it. A document with one id value, which is every document
/// the suite produced before #938, normalizes exactly as it always did. What the
/// numbering adds is the one relation a per-side id CAN be compared on: whether two
/// fields of the same document carry the SAME id. A single token for every id made a
/// `read-configuration` that reported the hash of an empty label set next to the id the
/// container's own `containerEnv` carried look identical to one that reported the same id
/// twice — both became `<ID>` and `<ID>`. The walk is sorted so the numbering follows the
/// document's content and never the order a CLI emitted its keys in.
pub fn devcontainer_id_token(value: &Value) -> Value {
    // Two passes over the same traversal: number the distinct id values first, then
    // rewrite each one to its own token.
    let mut distinct: Vec<String> = Vec::new();
    collect_ids(value, false, &mut distinct);
    rewrite_ids(value, false, &distinct)
}

/// The template token as it appears unresolved.
const DEVCONTAINER_ID_LITERAL: &str = "${devcontainerId}";

/// The token for the `index`-th distinct id value of a document: `<ID>` for the first,
/// so every document holding a single id value normalizes exactly as it always has, then
/// `<ID2>`, `<ID3>`, ….
fn id_token(index: usize) -> String {
    if index == 0 {
        "<ID>".to_string()
    } else {
        format!("<ID{}>", index + 1)
    }
}

/// The id-value occurrences in `input`, left to right: the unresolved literal anywhere,
/// and a 52-digit base-32 run only when `in_id_field`. Returns `(start, len, value)` in
/// CHAR offsets.
fn id_occurrences(input: &str, in_id_field: bool) -> Vec<(usize, usize, String)> {
    let chars: Vec<char> = input.chars().collect();
    let literal: Vec<char> = DEVCONTAINER_ID_LITERAL.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i..].starts_with(&literal) {
            found.push((i, literal.len(), DEVCONTAINER_ID_LITERAL.to_string()));
            i += literal.len();
        } else if in_id_field
            && i + DEVCONTAINER_ID_DIGITS <= chars.len()
            && chars[i..i + DEVCONTAINER_ID_DIGITS]
                .iter()
                .all(|c| matches!(c, '0'..='9' | 'a'..='v'))
        {
            found.push((
                i,
                DEVCONTAINER_ID_DIGITS,
                chars[i..i + DEVCONTAINER_ID_DIGITS].iter().collect(),
            ));
            i += DEVCONTAINER_ID_DIGITS;
        } else {
            i += 1;
        }
    }
    found
}

/// Object keys in SORTED order, so the numbering depends on the document's content and
/// never on the order a CLI happened to emit its keys in.
fn sorted_entries(map: &serde_json::Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<(&String, &Value)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
}

/// Numbering pass: record each distinct id value at its first appearance.
fn collect_ids(value: &Value, in_id_field: bool, distinct: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            for (_, _, id) in id_occurrences(s, in_id_field) {
                if !distinct.contains(&id) {
                    distinct.push(id);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_ids(item, in_id_field, distinct);
            }
        }
        Value::Object(map) => {
            for (k, v) in sorted_entries(map) {
                let inside = in_id_field || DEVCONTAINER_ID_FIELDS.contains(&k.as_str());
                collect_ids(v, inside, distinct);
            }
        }
        _ => {}
    }
}

/// Recursive worker: `in_id_field` is true once we are inside one of
/// [`DEVCONTAINER_ID_FIELDS`], which is where the digit-run rewrite applies.
fn rewrite_ids(value: &Value, in_id_field: bool, distinct: &[String]) -> Value {
    match value {
        Value::String(s) => Value::String(tokenize_devcontainer_id(s, in_id_field, distinct)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| rewrite_ids(v, in_id_field, distinct))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let inside = in_id_field || DEVCONTAINER_ID_FIELDS.contains(&k.as_str());
                    (k.clone(), rewrite_ids(v, inside, distinct))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn parse(case: &str, raw: &str) -> Result<Value, HarnessError> {
    serde_json::from_str(raw.trim()).map_err(|e| HarnessError::Normalization {
        case: case.to_string(),
        cause: format!("output is not valid JSON: {e}"),
    })
}

/// Length of a substituted `${devcontainerId}`: 52 base-32 digits
/// (`devcontainer-id-variable.md:44-68`).
const DEVCONTAINER_ID_DIGITS: usize = 52;

/// Rewrite each id occurrence in `input` — the unresolved literal anywhere, a contiguous
/// 52-digit base-32 run inside an id field — to the token its value was numbered with
/// (char-safe).
///
/// Deliberately NOT named `replace_hex12` any more: that name belonged to the retired
/// BLANKET rule that applied this to every string in the document (023 T063). This is
/// the same mechanism confined to [`DEVCONTAINER_ID_FIELDS`] by
/// [`devcontainer_id_token`], and the name says so — a scoped helper reading as a
/// document-wide replacement is how the blanket behavior would creep back.
///
/// The alphabet is `0-9a-v`, which is what JavaScript's `BigInt.toString(32)` emits and
/// therefore what both CLIs produce (#670). It is NOT RFC 4648 base32.
fn tokenize_devcontainer_id(input: &str, in_id_field: bool, distinct: &[String]) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    for (start, len, id) in id_occurrences(input, in_id_field) {
        out.extend(&chars[cursor..start]);
        let index = distinct.iter().position(|d| *d == id).unwrap_or(0);
        out.push_str(&id_token(index));
        cursor = start + len;
    }
    out.extend(&chars[cursor..]);
    out
}

// ===========================================================================
// Container observable-state normalization (observable-state parity)
//
// Ported verbatim (semantics-preserving) from the sole prior implementation in
// crates/deacon/tests/parity_utils.rs (L488–981): noise-env subtraction,
// intentional-label-prefix subtraction, compose project-prefix stripping, and
// user normalization. The KNOWN_* const classifier lists are intentionally NOT
// ported — divergence classification moves to the waiver system (US2).
// ===========================================================================

/// **Rule `container_hostname_token`** (024 US5, T123, action `rewrite`, scope
/// `channel:chan-container-state`): rewrite a container-id-shaped `HOSTNAME` value to
/// `<CONTAINER_HOSTNAME>`.
///
/// Docker defaults a container's hostname to its own 12-character short id, so two
/// containers created by two CLIs from the same configuration ALWAYS disagree here, for a
/// reason that says nothing about either CLI. The retired `drop_noise_env` rule handled
/// this by deleting the variable outright — along with `PATH` and `HOME`, which carry real
/// information.
///
/// Rewrite, never delete, and only when the value LOOKS like a container id: a hostname
/// the configuration actually set (`runArgs: ["--hostname", "dev"]`) is not 12 hex
/// characters, so it is left alone and compared. Applied to the `env` array entry and the
/// derived `envMap` value, which are two encodings of the same observation.
fn container_hostname_token(value: &Value) -> Value {
    fn is_container_id(v: &str) -> bool {
        v.len() == 12 && v.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    }
    const TOKEN: &str = "<CONTAINER_HOSTNAME>";

    let Value::Object(map) = value else {
        return value.clone();
    };
    let mut out = map.clone();
    if let Some(Value::Array(items)) = map.get("env") {
        out.insert(
            "env".to_string(),
            Value::Array(
                items
                    .iter()
                    .map(
                        |item| match item.as_str().and_then(|s| s.strip_prefix("HOSTNAME=")) {
                            Some(v) if is_container_id(v) => {
                                Value::String(format!("HOSTNAME={TOKEN}"))
                            }
                            _ => item.clone(),
                        },
                    )
                    .collect(),
            ),
        );
    }
    if let Some(Value::Object(env_map)) = map.get("envMap") {
        let mut env_map = env_map.clone();
        if let Some(Value::String(v)) = env_map.get("HOSTNAME") {
            if is_container_id(v) {
                env_map.insert("HOSTNAME".to_string(), Value::String(TOKEN.to_string()));
            }
        }
        out.insert("envMap".to_string(), Value::Object(env_map));
    }
    Value::Object(out)
}

/// The Compose label that records the files a project was composed from.
const COMPOSE_CONFIG_FILES_LABEL: &str = "com.docker.compose.project.config_files";

/// The token every side's persisted Compose override folder is rewritten to.
const COMPOSE_OVERRIDE_DIR_TOKEN: &str = "<COMPOSE_OVERRIDE_DIR>";

/// **Rule `compose_override_file_token`** (#1080, action `rewrite`, scope
/// `channel:chan-container-state` `field:labels.com.docker.compose.project.config_files`):
/// each entry of the label naming one of a CLI's persisted override files,
/// `<folder>/docker-compose/docker-compose.devcontainer.<kind>-<epoch ms>[-<uuid>].yml`,
/// is rewritten to `<COMPOSE_OVERRIDE_DIR>/docker-compose.devcontainer.<kind>-<ID>.yml`.
///
/// Both CLIs persist their overrides under these names and pass them by path, so Compose
/// records them in the label. The folder is the side's own temp dir (the runner gives each
/// side a private `TMPDIR`) and the rest of the name is a clock reading plus, for the start
/// override, a random UUID: the reference's own label differs from ITSELF run to run.
///
/// Rewrite, never delete: the number of entries, their order and each one's KIND (`build`
/// or `containerFeatures`) are still compared, so a side that composes with one override
/// fewer — or with the project's own files in another order — still diverges. Entries that
/// are not an override file (the workspace's own Compose files) are left as `path_token`
/// made them.
fn compose_override_file_token(value: &Value) -> Value {
    fn rewrite(entry: &str) -> String {
        const PREFIX: &str = "docker-compose.devcontainer.";
        let file_name = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
        let Some(rest) = file_name
            .strip_prefix(PREFIX)
            .and_then(|r| r.strip_suffix(".yml"))
        else {
            return entry.to_string();
        };
        let Some((kind, id)) = rest.split_once('-') else {
            return entry.to_string();
        };
        let in_override_dir = entry
            .strip_suffix(file_name)
            .and_then(|dir| dir.strip_suffix(['/', '\\']))
            .is_some_and(|dir| dir.ends_with("docker-compose"));
        if !in_override_dir || !id.starts_with(|c: char| c.is_ascii_digit()) {
            return entry.to_string();
        }
        format!("{COMPOSE_OVERRIDE_DIR_TOKEN}/{PREFIX}{kind}-<ID>.yml")
    }

    let Value::Object(map) = value else {
        return value.clone();
    };
    let Some(Value::Object(labels)) = map.get("labels") else {
        return value.clone();
    };
    let Some(Value::String(files)) = labels.get(COMPOSE_CONFIG_FILES_LABEL) else {
        return value.clone();
    };
    let rewritten = files.split(',').map(rewrite).collect::<Vec<_>>().join(",");
    let mut labels = labels.clone();
    labels.insert(
        COMPOSE_CONFIG_FILES_LABEL.to_string(),
        Value::String(rewritten),
    );
    let mut out = map.clone();
    out.insert("labels".to_string(), Value::Object(labels));
    Value::Object(out)
}

/// Normalized single-mount state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountState {
    pub mount_type: String,
    pub ro: bool,
    /// Normalized source descriptor for REPORTING only (bind: leaf component;
    /// volume: name with compose-project prefix stripped). NOT compared.
    pub source_tail: String,
}

/// Normalized snapshot of a container's observable state.
///
/// `Serialize` (camelCase, ordered maps/sets) is what the declarative
/// `chan-container-state` observer emits: the observer DELEGATES to
/// [`container_state`] rather than re-deriving any of this, so the legacy comparison and
/// the declarative channel read one definition of container state (Constitution VIII).
/// `BTreeMap`/`BTreeSet` give byte-stable field ordering for free.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSnapshot {
    /// destination -> mount state
    pub mounts: BTreeMap<String, MountState>,
    /// `KEY=VALUE` entries, noise keys removed
    pub env: BTreeSet<String>,
    /// Every label, VERBATIM (024 Phase 4). The retired `strip_intentional_labels` rule
    /// removed four label NAMESPACES by prefix — a category, not an enumerated set, so
    /// any label a future release added under `devcontainer.` / `com.docker.` /
    /// `desktop.` / `dev.containers.` would have vanished from the comparison silently
    /// (FR-021). Identity/bookkeeping labels the two CLIs stamp differently are now
    /// characterized where a reader can see them — a scoped, backed `allowedDifference`
    /// on the case — rather than elided inside the normalizer.
    pub labels: BTreeMap<String, String>,
    pub user: String,
    pub working_dir: String,
    /// `Config.ExposedPorts` keys (image `EXPOSE` + declared), e.g. `3000/tcp`.
    pub exposed_ports: BTreeSet<String>,
    /// `HostConfig.PortBindings` keys actually PUBLISHED to the host.
    pub published_ports: BTreeSet<String>,
    /// The container process shape: the keep-alive/entrypoint wrapper each CLI installs.
    ///
    /// This was recorded as "a keep-alive detail with NO observable behavioral
    /// difference … intentional, characterized divergence (#290)". **That was wrong, and
    /// the claim is what hid the defect.** deacon ran a foreground
    /// `sleep infinity || tail -f /dev/null` as PID 1, which cannot service SIGTERM, so
    /// `docker stop` waited the full 10s grace period and then SIGKILLed the container:
    /// 10,258 ms versus the reference CLI's 215 ms, exit 137 versus exit 0. Measured the
    /// first time a declarative case actually COMPARED this field (024) — the retired
    /// state comparison captured it and skipped it, on the strength of the same
    /// assumption.
    /// deacon now uses the same `trap` + background + `wait` shape, and both paths stop in
    /// ~200 ms.
    ///
    /// The lesson generalizes: "captured but not compared, because it cannot matter" is a
    /// claim about behavior, and an uncompared field is exactly where such a claim never
    /// gets tested.
    ///
    /// EMITTED on `chan-container-state` and therefore COMPARED (024 Phase 4). The retired
    /// state comparison documented it as "captured but NOT diffed" — an undeclared
    /// non-comparison, invisible to anyone reading the case. A declarative case declares
    /// the tolerance instead, so the elision is visible, backed and stale-checked.
    pub entrypoint: Vec<String>,
    /// The container command — see [`StateSnapshot::entrypoint`] (#290): emitted and
    /// compared, with any characterized difference declared on the case.
    pub cmd: Vec<String>,
    /// Network names (compose-project prefix normalized) — emitted and compared; the
    /// project name itself is compared through `composeProjectResources.project`.
    pub networks: BTreeSet<String>,
}

/// Build a normalized snapshot from a single `docker inspect` object. Pure —
/// unit-testable without Docker. A missing `Config` object is a normalization
/// failure (never a silent empty snapshot).
pub fn container_state(case: &str, raw: &Value) -> Result<StateSnapshot, HarnessError> {
    if raw.get("Config").and_then(Value::as_object).is_none() {
        return Err(HarnessError::Normalization {
            case: case.to_string(),
            cause: format!("docker inspect object has no Config object; got: {raw}"),
        });
    }

    let project = raw["Config"]["Labels"]["com.docker.compose.project"]
        .as_str()
        .unwrap_or("")
        .to_string();

    let mut mounts = BTreeMap::new();
    if let Some(arr) = raw["Mounts"].as_array() {
        for m in arr {
            let dest = m["Destination"].as_str().unwrap_or("").to_string();
            if dest.is_empty() {
                continue;
            }
            let mount_type = m["Type"].as_str().unwrap_or("").to_string();
            let ro = !m["RW"].as_bool().unwrap_or(true);
            let source_tail = if mount_type == "volume" {
                strip_project_prefix(m["Name"].as_str().unwrap_or(""), &project)
            } else if mount_type == "bind" {
                Path::new(m["Source"].as_str().unwrap_or(""))
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                String::new()
            };
            mounts.insert(
                dest,
                MountState {
                    mount_type,
                    ro,
                    source_tail,
                },
            );
        }
    }

    // Env VERBATIM (024 US5, T123). `drop_noise_env` used to subtract five variables
    // HERE, at capture, which also stripped them from the declarative
    // `chan-container-state` evidence (this function is what that observer delegates to)
    // — including `PATH`, the field FR-050 exists to compare. The rule retired with the
    // legacy comparison it was written for; capture now removes nothing.
    let env = str_array(&raw["Config"]["Env"]).into_iter().collect();

    // Labels VERBATIM (024 Phase 4): the `strip_intentional_labels` prefix-drop is
    // retired. Capture removes nothing; a characterized identity-label difference is
    // declared on the case that compares it, never elided here.
    let labels = raw["Config"]["Labels"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default();

    let exposed_ports = raw["Config"]["ExposedPorts"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();

    let published_ports = raw["HostConfig"]["PortBindings"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(_, v)| v.as_array().is_some_and(|a| !a.is_empty()))
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();

    let networks = raw["NetworkSettings"]["Networks"]
        .as_object()
        .map(|o| {
            o.keys()
                .map(|k| strip_project_prefix(k, &project))
                .collect()
        })
        .unwrap_or_default();

    Ok(StateSnapshot {
        mounts,
        env,
        labels,
        user: raw["Config"]["User"].as_str().unwrap_or("").to_string(),
        working_dir: raw["Config"]["WorkingDir"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        exposed_ports,
        published_ports,
        entrypoint: str_array(&raw["Config"]["Entrypoint"]),
        cmd: str_array(&raw["Config"]["Cmd"]),
        networks,
    })
}

fn str_array(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// **Rule `compose_project_prefix`** (registered in 024 US5, T123, action `rewrite`,
/// scope `channel:chan-container-state`): strip a Compose project's `<project>_` prefix
/// from a network or volume name so two CLIs that derive different project names still
/// compare on the resource.
///
/// It was applied here since the observable-state port and was NOT in the rule registry —
/// an unregistered rewrite is exactly what V24 exists to make impossible to miss, and its
/// effect (discarding the project identity with no trace in the evidence) was invisible.
/// It is registered now, and the derived `composeProjectResources` field records the
/// project name it stripped, so the rewrite is auditable from the snapshot alone.
fn strip_project_prefix(name: &str, project: &str) -> String {
    if !project.is_empty() {
        if let Some(rest) = name.strip_prefix(&format!("{project}_")) {
            return rest.to_string();
        }
    }
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::model::{
        CHAN_EXIT_CODE, CHAN_IMAGE, CHAN_INJECTED_PROCESS, CHAN_PROCESS_GRAPH, CHAN_STDOUT,
        CHAN_STRUCTURED_OUTPUT,
    };

    fn raw(channel: &str, value: Value) -> RawChannelEvidence {
        RawChannelEvidence {
            channel: channel.to_string(),
            operation: "op-1".to_string(),
            present: true,
            value,
        }
    }

    /// The observable paths on which two normalized configuration documents differ,
    /// reached through the SAME comparison the runner uses
    /// ([`crate::compare::verdict_differential`]) rather than a second differ written
    /// for the tests.
    ///
    /// The ranked `diff`/`summarize` pair this replaced classified each difference as
    /// `ref-only` / `deacon-only` / `value`. The declarative comparison names the
    /// diverging PATH instead and leaves the two sides' values in the preserved
    /// evidence, so the class is read off the evidence rather than stamped on the
    /// verdict. What must not be lost is that a one-sided difference is reported in
    /// BOTH directions — a comparison that treated the reference as the truth would
    /// drop deacon-only keys, which is the failure FR-020 names.
    fn diverging_paths(deacon: &Value, reference: &Value) -> Vec<String> {
        use crate::compare::{Tolerances, verdict_differential};
        use crate::evidence::{NormalizedChannelEvidence, Outcome};
        use crate::model::CHAN_STRUCTURED_OUTPUT;

        let side = |value: &Value| NormalizedChannelEvidence {
            channel: CHAN_STRUCTURED_OUTPUT.to_string(),
            operation: "op-read".to_string(),
            present: true,
            value: value.clone(),
        };
        let no_tolerances = Tolerances::new(&[], &[]);
        let mut consumed = std::collections::HashSet::new();
        let verdict = verdict_differential(
            CHAN_STRUCTURED_OUTPUT,
            &side(deacon),
            &side(reference),
            &no_tolerances,
            &mut consumed,
        );
        let prefix = format!("{CHAN_STRUCTURED_OUTPUT}.");
        match verdict.outcome {
            Outcome::Agree => Vec::new(),
            Outcome::Diverge => verdict
                .detail
                .as_ref()
                .and_then(|d| d.get("divergingPaths"))
                .and_then(Value::as_array)
                .expect("a differential divergence names its paths")
                .iter()
                .map(|p| {
                    p.as_str()
                        .expect("a diverging path is a string")
                        .strip_prefix(&prefix)
                        .unwrap_or_else(|| p.as_str().expect("a diverging path is a string"))
                        .to_string()
                })
                .collect(),
            other => panic!("unexpected outcome with no tolerances declared: {other:?}"),
        }
    }

    // -- T039: path_token rewrites (never deletes); null states distinct; no removal ---

    #[test]
    fn path_token_rewrites_temp_paths_to_a_stable_token_without_deleting() {
        let tokens = TokenMap::workspace(std::path::Path::new("/tmp/ws-abc"));
        let value = json!({
            "rootFolderPath": "/tmp/ws-abc",
            "mount": "source=/tmp/ws-abc/proj,target=/w",
            "nested": ["/tmp/ws-abc/x", "/unrelated/y"],
            "null_val": null, "empty_str": "", "empty_arr": [], "empty_obj": {}
        });
        let out = path_token(&value, &tokens);
        assert_eq!(out["rootFolderPath"], json!("<WORKSPACE>"));
        assert_eq!(out["mount"], json!("source=<WORKSPACE>/proj,target=/w"));
        assert_eq!(out["nested"][0], json!("<WORKSPACE>/x"));
        assert_eq!(out["nested"][1], json!("/unrelated/y"), "rewrite is scoped");
        // The four null states remain DISTINCT and PRESENT (FR-025) — none deleted.
        assert_eq!(out["null_val"], Value::Null);
        assert_eq!(out["empty_str"], json!(""));
        assert_eq!(out["empty_arr"], json!([]));
        assert_eq!(out["empty_obj"], json!({}));
        let obj = out.as_object().unwrap();
        for k in ["null_val", "empty_str", "empty_arr", "empty_obj"] {
            assert!(obj.contains_key(k), "field {k} must not be dropped");
        }
    }

    /// #441: the CLI may present the workspace under a name the harness never typed —
    /// deacon canonicalizes `--workspace-folder` before `${localWorkspaceFolder}` resolves.
    /// A symlinked spelling is the portable stand-in for Windows' `\\?\` + 8.3 expansion:
    /// same mechanism (canonicalization returns a different string for one directory), and
    /// creatable on any Unix. Both spellings must reach `<WORKSPACE>`.
    #[cfg(unix)]
    #[test]
    fn workspace_tokenizes_the_canonical_spelling_too() {
        let real = tempfile::tempdir().expect("tempdir");
        let link_parent = tempfile::tempdir().expect("tempdir");
        let link = link_parent.path().join("ws-link");
        std::os::unix::fs::symlink(real.path(), &link).expect("symlink");

        // The harness holds the SYMLINKED spelling; deacon would report the canonical one.
        let tokens = TokenMap::workspace(&link);
        let canonical = real.path().canonicalize().expect("canonicalize");
        let value = json!({
            "asGiven": link.to_string_lossy(),
            "asCanonicalized": format!("{}/x", canonical.display()),
        });
        let out = path_token(&value, &tokens);
        assert_eq!(out["asGiven"], json!("<WORKSPACE>"));
        assert_eq!(
            out["asCanonicalized"],
            json!("<WORKSPACE>/x"),
            "the canonical spelling names the same directory and must tokenize"
        );
    }

    /// The verbatim-prefix handling is Windows-shaped but the code path is unconditional,
    /// so assert the two invariants that hold everywhere. (1) The literal spelling the
    /// caller passed always survives, including for a path that does not exist, where
    /// canonicalization can contribute nothing — a normalization map is not a filesystem
    /// validator. (2) A verbatim spelling is never registered ALONE: deacon may present
    /// either form, so `\\?\C:\…` and `C:\…` are both registered or neither is. On Unix
    /// (2) is vacuous; on Windows it is the whole fix.
    #[test]
    fn path_spellings_keep_the_literal_and_pair_the_verbatim_form() {
        let missing = std::path::Path::new("/definitely/not/a/real/path-441");
        assert_eq!(
            path_spellings(missing),
            vec!["/definitely/not/a/real/path-441".to_string()]
        );

        let real = tempfile::tempdir().expect("tempdir");
        let spellings = path_spellings(real.path());
        assert!(
            spellings.contains(&real.path().to_string_lossy().into_owned()),
            "the spelling the caller passed must survive: {spellings:?}"
        );
        for s in &spellings {
            if let Some(stripped) = s.strip_prefix(WINDOWS_VERBATIM_PREFIX) {
                assert!(
                    spellings.iter().any(|o| o == stripped),
                    "a verbatim spelling must be paired with its plain twin: {spellings:?}"
                );
            }
        }
    }

    #[test]
    fn normalize_channel_preserves_present_false() {
        let not_captured = RawChannelEvidence {
            channel: CHAN_STRUCTURED_OUTPUT.to_string(),
            operation: "op-1".to_string(),
            present: false,
            value: Value::Null,
        };
        let out = normalize_channel(
            CHAN_STRUCTURED_OUTPUT,
            &not_captured,
            &TokenMap::new(),
            Side::Deacon,
        );
        assert!(
            !out.present,
            "present:false (not captured) is preserved (FR-018)"
        );
    }

    #[test]
    fn no_channel_blanket_removes_env_labels_mounts_entrypoint_command_networks() {
        let tokens = TokenMap::new();
        // Image: labels + env + entrypoint all survive normalization.
        let img = raw(
            CHAN_IMAGE,
            json!({ "labels": {"a":"1"}, "env": ["A=1"], "entrypoint": ["/bin/sh"] }),
        );
        let n = normalize_channel(CHAN_IMAGE, &img, &tokens, Side::Deacon);
        assert!(n.value.get("labels").is_some() && n.value.get("env").is_some());
        assert!(
            n.value.get("entrypoint").is_some(),
            "entrypoint not removed"
        );
        // Process graph: mounts + networks + volumes survive.
        let graph = raw(
            CHAN_PROCESS_GRAPH,
            json!({ "mounts": [{"source":"/s","target":"/t"}], "networks": ["n"], "volumes": ["v"] }),
        );
        let g = normalize_channel(CHAN_PROCESS_GRAPH, &graph, &tokens, Side::Deacon);
        assert_eq!(g.value["mounts"].as_array().unwrap().len(), 1);
        assert!(g.value.get("networks").is_some() && g.value.get("volumes").is_some());
        // Injected process: env + command survive.
        let inj = raw(
            CHAN_INJECTED_PROCESS,
            json!({ "env": {"A":"1"}, "command": ["run"], "path": "/usr/bin:/bin" }),
        );
        let i = normalize_channel(CHAN_INJECTED_PROCESS, &inj, &tokens, Side::Deacon);
        assert!(i.value.get("env").is_some() && i.value.get("command").is_some());
    }

    #[test]
    fn image_tag_token_makes_two_sides_build_output_comparable() {
        // The two sides build into DIFFERENT tags by construction (a shared tag would have
        // the second build overwrite the first), so their reported image names can only be
        // compared through the token.
        let deacon = tokens_for_channel(
            CHAN_STRUCTURED_OUTPUT,
            Path::new("/tmp/deacon-conf-aaa"),
            Some("dcr-1-0-img:latest"),
        );
        let reference = tokens_for_channel(
            CHAN_STRUCTURED_OUTPUT,
            Path::new("/tmp/deacon-conf-bbb"),
            Some("dcr-1-1-img:latest"),
        );
        let out = |t: &TokenMap, tag: &str| {
            normalize_channel(
                CHAN_STRUCTURED_OUTPUT,
                &raw(CHAN_STRUCTURED_OUTPUT, json!({ "imageName": [tag] })),
                t,
                Side::Deacon,
            )
            .value
        };
        assert_eq!(
            out(&deacon, "dcr-1-0-img:latest"),
            out(&reference, "dcr-1-1-img:latest"),
            "per-side build tags compare equal once tokenized"
        );
        assert_eq!(
            out(&deacon, "dcr-1-0-img:latest")["imageName"][0],
            "<IMAGE_TAG>"
        );
        // The bare repository (no `:latest`) lands on the same token, so a CLI that reports
        // one form and a CLI that reports the other still compare equal.
        assert_eq!(out(&deacon, "dcr-1-0-img")["imageName"][0], "<IMAGE_TAG>");
        // Rewritten, never dropped: an operation that reported NO name still differs.
        assert_ne!(
            out(&deacon, "dcr-1-0-img:latest"),
            normalize_channel(
                CHAN_STRUCTURED_OUTPUT,
                &raw(CHAN_STRUCTURED_OUTPUT, json!({ "imageName": [] })),
                &deacon,
                Side::Deacon,
            )
            .value
        );
    }

    #[test]
    fn image_tag_token_is_absent_when_the_case_built_no_image() {
        // No tag → the map is exactly the workspace map, so no existing channel's
        // normalization changes meaning.
        let with_none = tokens_for_channel(CHAN_STDOUT, Path::new("/tmp/ws"), None);
        let plain = TokenMap::workspace(Path::new("/tmp/ws"));
        assert_eq!(
            with_none.apply("dcr-1-0-img:latest /tmp/ws"),
            plain.apply("dcr-1-0-img:latest /tmp/ws")
        );
    }

    // -- T040: label_semantic / mount_source_canonical / path_env_segmented ------------

    #[test]
    fn label_semantic_parses_and_compares_key_value() {
        let as_array = label_semantic(&json!(["k1=v1", "k2=v2"]));
        let as_object = json!({ "k1": "v1", "k2": "v2" });
        assert_eq!(
            as_array, as_object,
            "labels compare semantically, not as strings"
        );
        // Already-object labels pass through unchanged; nothing removed.
        assert_eq!(label_semantic(&as_object), as_object);
    }

    #[test]
    fn mount_source_canonical_makes_temp_path_mounts_equal() {
        let mut tokens = TokenMap::new();
        tokens.insert("/tmp/ws-abc", "<WORKSPACE>");
        tokens.insert("/tmp/ws-def", "<WORKSPACE>");
        let a = mount_source_canonical(
            &json!([{ "source": "/tmp/ws-abc/proj", "target": "/w" }]),
            &tokens,
        );
        let b = mount_source_canonical(
            &json!([{ "source": "/tmp/ws-def/proj", "target": "/w" }]),
            &tokens,
        );
        assert_eq!(
            a, b,
            "two mounts differing only by temp path compare equal (FR-027)"
        );
        assert_eq!(a[0]["source"], json!("<WORKSPACE>/proj"));
    }

    #[test]
    fn path_env_segmented_compares_segment_wise() {
        let tokens = TokenMap::new();
        let out = path_env_segmented(&json!("/usr/local/bin:/usr/bin:/bin"), &tokens);
        assert_eq!(out, json!(["/usr/local/bin", "/usr/bin", "/bin"]));
        // An array PATH normalizes to the same segmented form → segment-wise equality.
        let from_array =
            path_env_segmented(&json!(["/usr/local/bin", "/usr/bin", "/bin"]), &tokens);
        assert_eq!(out, from_array);
    }

    #[test]
    fn normalize_channel_applies_per_channel_rules() {
        let tokens = TokenMap::workspace(std::path::Path::new("/tmp/ws"));
        // structured-output: paths tokenized, structure preserved.
        let s = normalize_channel(
            CHAN_STRUCTURED_OUTPUT,
            &raw(
                CHAN_STRUCTURED_OUTPUT,
                json!({ "root": "/tmp/ws", "keep": null }),
            ),
            &tokens,
            Side::Deacon,
        );
        assert_eq!(s.value["root"], json!("<WORKSPACE>"));
        assert_eq!(s.value["keep"], Value::Null, "null preserved");
        // exit-code: no rule (a number is untouched).
        let e = normalize_channel(
            CHAN_EXIT_CODE,
            &raw(CHAN_EXIT_CODE, json!(0)),
            &tokens,
            Side::Deacon,
        );
        assert_eq!(e.value, json!(0));
        // stdout: path_token on the string.
        let o = normalize_channel(
            CHAN_STDOUT,
            &raw(CHAN_STDOUT, json!("at /tmp/ws/x")),
            &tokens,
            Side::Deacon,
        );
        assert_eq!(o.value, json!("at <WORKSPACE>/x"));
    }

    #[test]
    fn normalizer_version_is_bumped_for_named_rules() {
        assert_eq!(
            NORMALIZER_VERSION, "11",
            "#1080 added `compose_override_file_token`: the persisted Compose override files \
             a container's `config_files` label names compare by kind and position, not by \
             folder and clock reading. A change to what \"equal\" means, so every \
             recorded snapshot must go stale and be re-reviewed"
        );
    }

    /// The rule REWRITES the two sides' incomparable staging paths onto one token while
    /// leaving the per-feature suffix — and the KEYS — intact. Perturbing the suffix must
    /// still diverge, or the rule would be excusing more than it was written for.
    #[test]
    fn feature_staging_dir_token_makes_two_sides_staging_paths_comparable() {
        let doc = |root: &str, leaf: &str| {
            json!({
                "configuration": { "image": "alpine" },
                "featuresConfiguration": {
                    "dstFolder": root,
                    "featureSets": [{
                        "features": [{ "id": "go", "cachePath": format!("{root}/{leaf}"),
                                       "consecutiveId": leaf }]
                    }]
                }
            })
        };
        let out = |v: &Value| {
            normalize_channel(
                CHAN_STRUCTURED_OUTPUT,
                &raw(CHAN_STRUCTURED_OUTPUT, v.clone()),
                &TokenMap::new(),
                Side::Deacon,
            )
            .value
        };

        let deacon = out(&doc("/tmp/deacon-features-abc12345/features", "go_0"));
        let reference = out(&doc(
            "/tmp/devcontainercli-vscode/container-features/0.87.0-1785708951326",
            "go_0",
        ));
        assert_eq!(deacon, reference, "only the staging root differed");
        assert_eq!(
            deacon["featuresConfiguration"]["dstFolder"],
            json!("<DST_FOLDER>"),
            "rewritten, not deleted — the key must still be there to compare"
        );
        assert_eq!(
            deacon["featuresConfiguration"]["featureSets"][0]["features"][0]["cachePath"],
            json!("<DST_FOLDER>/go_0"),
            "the per-feature suffix survives the prefix rewrite"
        );

        // Break it: a different staged directory name is a real difference.
        let other = out(&doc(
            "/tmp/devcontainercli-vscode/container-features/0.87.0-1785708951326",
            "go_1",
        ));
        assert_ne!(deacon, other, "the rule must not excuse a differing suffix");
    }

    fn config_files_state(files: &str) -> Value {
        json!({ "labels": { "com.docker.compose.project.config_files": files, "other": "x" } })
    }

    /// #1080: two sides' persisted override files compare equal however their folders and
    /// clock readings differ, while the project's own files are left alone.
    #[test]
    fn compose_override_file_token_makes_two_sides_override_files_comparable() {
        let reference = compose_override_file_token(&config_files_state(
            "<WORKSPACE>/.devcontainer/docker-compose.yml,\
             /tmp/x/tmp-reference/devcontainercli-u/docker-compose/docker-compose.devcontainer.build-1798672445381.yml,\
             /tmp/x/tmp-reference/devcontainercli-u/docker-compose/docker-compose.devcontainer.containerFeatures-1798672445884-8d313ebb-9637-482c-bb14-9f0683711741.yml",
        ));
        let deacon = compose_override_file_token(&config_files_state(
            "<WORKSPACE>/.devcontainer/docker-compose.yml,\
             /tmp/x/tmp-deacon/devcontainercli-u/docker-compose/docker-compose.devcontainer.build-1798672458000.yml,\
             /tmp/x/tmp-deacon/devcontainercli-u/docker-compose/docker-compose.devcontainer.containerFeatures-1798672458185-6f2a2dc9-99d3-4cdc-b6c9-0029c8dd0f5e.yml",
        ));
        assert_eq!(reference, deacon);
        assert_eq!(
            reference["labels"]["com.docker.compose.project.config_files"],
            "<WORKSPACE>/.devcontainer/docker-compose.yml,\
             <COMPOSE_OVERRIDE_DIR>/docker-compose.devcontainer.build-<ID>.yml,\
             <COMPOSE_OVERRIDE_DIR>/docker-compose.devcontainer.containerFeatures-<ID>.yml"
        );
        assert_eq!(
            reference["labels"]["other"], "x",
            "other labels are untouched"
        );
    }

    /// The rule rewrites names, never the set: a side composing with one override fewer
    /// (the reference writes a build override where deacon writes none), or delivering one
    /// on stdin, still diverges.
    #[test]
    fn compose_override_file_token_keeps_the_file_set_compared() {
        let with_build = compose_override_file_token(&config_files_state(
            "/w/docker-compose.yml,/t/docker-compose/docker-compose.devcontainer.build-1.yml,\
             /t/docker-compose/docker-compose.devcontainer.containerFeatures-2-u.yml",
        ));
        let without_build = compose_override_file_token(&config_files_state(
            "/w/docker-compose.yml,/t/docker-compose/docker-compose.devcontainer.containerFeatures-2-u.yml",
        ));
        let stdin = compose_override_file_token(&config_files_state("/w/docker-compose.yml,-"));
        assert_ne!(with_build, without_build);
        assert_ne!(without_build, stdin);
        assert_eq!(
            stdin["labels"]["com.docker.compose.project.config_files"],
            "/w/docker-compose.yml,-"
        );
        // A file merely NAMED like an override, outside a `docker-compose` folder, is the
        // author's own and is compared as written.
        let authored = config_files_state("/w/docker-compose.devcontainer.build-1.yml");
        assert_eq!(compose_override_file_token(&authored), authored);
        // No labels, or no such label: identity.
        let bare = json!({ "env": [] });
        assert_eq!(compose_override_file_token(&bare), bare);
    }

    /// A document with no `featuresConfiguration` (or one whose `dstFolder` is absent —
    /// exactly the pre-#439 deacon output) is left untouched, so the omission itself is
    /// still reported rather than normalized away.
    #[test]
    fn feature_staging_dir_token_is_identity_without_a_dst_folder() {
        let without_block = json!({ "configuration": { "image": "alpine" } });
        assert_eq!(
            feature_staging_dir_token(&without_block),
            without_block,
            "no featuresConfiguration: nothing to tokenize"
        );

        let without_dst = json!({
            "featuresConfiguration": { "featureSets": [{ "features": [{ "id": "go" }] }] }
        });
        assert_eq!(
            feature_staging_dir_token(&without_dst),
            without_dst,
            "an omitted dstFolder must stay omitted, not become the token"
        );
        assert_ne!(
            feature_staging_dir_token(&without_dst),
            feature_staging_dir_token(&json!({
                "featuresConfiguration": {
                    "dstFolder": "/tmp/x",
                    "featureSets": [{ "features": [{ "id": "go" }] }]
                }
            })),
            "present-vs-absent is exactly the difference #439 closed; it must still show"
        );
    }

    #[test]
    fn container_state_captures_every_label_verbatim() {
        // The retired `strip_intentional_labels` removed four label NAMESPACES by prefix.
        // Capture now removes NOTHING: an identity label both CLIs stamp differently is
        // characterized on the case that compares it, where a reader can see it.
        let snap = container_state(
            "labels",
            &json!({
                "Config": {
                    "User": "",
                    "Labels": {
                        "devcontainer.local_folder": "/tmp/ws",
                        "com.docker.compose.project": "p",
                        "desktop.docker.io/x": "1",
                        "dev.containers.id": "abc",
                        "org.opencontainers.image.title": "demo"
                    }
                }
            }),
        )
        .expect("snapshot");
        assert_eq!(
            snap.labels.len(),
            5,
            "every label survives capture: {:?}",
            snap.labels
        );
        for key in [
            "devcontainer.local_folder",
            "com.docker.compose.project",
            "desktop.docker.io/x",
            "dev.containers.id",
        ] {
            assert!(
                snap.labels.contains_key(key),
                "{key} must NOT be dropped by the normalizer"
            );
        }
    }

    /// The same rule on `chan-structured-output`, which joined its scope for #636's
    /// case — the first to run `read-configuration` after an `up`, and so the first whose
    /// result document carries the `workspace` block's container-side paths.
    ///
    /// Both halves matter. The two sides must normalize EQUAL despite different temp
    /// basenames, and a structural difference must still survive the rewrite — a leaf
    /// token cannot be allowed to paper over `/workspace/` versus `/workspaces/`, which
    /// is the #273 regression the rule's original channel depends on it to keep catching.
    #[test]
    fn workspace_basename_token_reaches_the_structured_output_workspace_block() {
        use crate::model::CHAN_STRUCTURED_OUTPUT;
        let document = |name: &str, root: &str| {
            json!({
                "workspace": {
                    "workspaceFolder": format!("{root}/{name}"),
                    "workspaceMount": format!("type=bind,source=/tmp/{name},target={root}/{name}")
                }
            })
        };
        let normalized = |name: &str, root: &str| {
            apply_channel_rules(
                CHAN_STRUCTURED_OUTPUT,
                &document(name, root),
                &tokens_for_channel(
                    CHAN_STRUCTURED_OUTPUT,
                    Path::new(&format!("/tmp/{name}")),
                    None,
                ),
                Side::Deacon,
            )
        };

        let a = normalized("deacon-conf-aaa", "/workspaces");
        let b = normalized("deacon-conf-bbb", "/workspaces");
        assert_eq!(
            a, b,
            "two isolated temp workspaces must normalize equal on this channel"
        );
        assert_eq!(
            a["workspace"]["workspaceFolder"],
            json!("/workspaces/<WORKSPACE_NAME>"),
            "the basename is TOKENIZED, not removed: {a}"
        );

        // A CLI mounting at `/workspace/<name>` instead of `/workspaces/<name>` still
        // diverges — the rewrite replaces the leaf, never the path around it.
        assert_ne!(
            normalized("deacon-conf-aaa", "/workspace"),
            b,
            "a structural mount-root difference must survive the basename token"
        );
    }

    #[test]
    fn workspace_basename_token_normalizes_two_different_temp_workspaces() {
        // The whole point: each side runs in its OWN temp workspace, so the container
        // path derived from the basename differs. `TokenMap::workspace` alone cannot
        // reach it (the container path never contains the host path), so the two sides
        // would diverge on a mount KEY that is an artifact of the runner's isolation.
        use crate::model::CHAN_CONTAINER_STATE;
        let state = |name: &str| {
            json!({
                "mounts": { format!("/workspaces/{name}"): { "mountType": "bind", "ro": false, "sourceTail": name } },
                "workspaceBindTargets": [format!("/workspaces/{name}")]
            })
        };
        let a = apply_channel_rules(
            CHAN_CONTAINER_STATE,
            &state("deacon-conf-aaa"),
            &tokens_for_channel(
                CHAN_CONTAINER_STATE,
                Path::new("/tmp/deacon-conf-aaa"),
                None,
            ),
            Side::Deacon,
        );
        let b = apply_channel_rules(
            CHAN_CONTAINER_STATE,
            &state("deacon-conf-bbb"),
            &tokens_for_channel(
                CHAN_CONTAINER_STATE,
                Path::new("/tmp/deacon-conf-bbb"),
                None,
            ),
            Side::Deacon,
        );
        assert_eq!(a, b, "two temp workspaces must normalize equal");
        assert_eq!(
            a["workspaceBindTargets"],
            json!(["/workspaces/<WORKSPACE_NAME>"]),
            "the basename is TOKENIZED, not removed: {a}"
        );

        // Only this channel gets the basename token — no other channel's meaning changes.
        let plain = tokens_for_channel(CHAN_STDOUT, Path::new("/tmp/deacon-conf-aaa"), None);
        assert_eq!(
            path_token(&json!("/workspaces/deacon-conf-aaa"), &plain),
            json!("/workspaces/deacon-conf-aaa"),
            "chan-stdout keeps the plain full-path token map"
        );
    }

    #[test]
    fn config_unwraps_configuration_wrapper() {
        let wrapped = r#"{ "configuration": { "name": "x" }, "configFilePath": "/p" }"#;
        let bare = r#"{ "name": "x" }"#;
        assert_eq!(
            config("w", wrapped, Side::Deacon).unwrap(),
            config("b", bare, Side::Deacon).unwrap(),
            "the reference's {{configuration}} wrapper must be unwrapped to match deacon's bare output"
        );
    }

    #[test]
    fn dynamic_id_token_rewrites_the_literal_everywhere() {
        // The literal `${devcontainerId}` is an EXACT string match, never a pattern, so
        // it is safe to rewrite anywhere.
        let raw = r#"{ "a": "id-${devcontainerId}-x", "name": "n-${devcontainerId}" }"#;
        let n = config("dyn", raw, Side::Deacon).unwrap();
        assert_eq!(n["a"], json!("id-<ID>-x"));
        assert_eq!(n["name"], json!("n-<ID>"));
    }

    /// #938: two DIFFERENT ids in one document keep different tokens, so a side that
    /// reports a wrong id next to the right one no longer equals a side that reports the
    /// right one twice. One id value — however often it appears — is still `<ID>`.
    #[test]
    fn distinct_ids_in_one_document_keep_distinct_tokens() {
        const UP: &str = "197b0sdidita7591vsrges0lq146kcebi393cspt29g1bvjom43r";
        const EMPTY_SET: &str = "0h0jduhlbcr7h88kdb8muvk697kkvd7s47v7fq1h1g30uoealvsa";

        let agreeing = config(
            "same",
            &format!(r#"{{ "name": "n-{UP}", "remoteEnv": {{ "CID": "{UP}", "DID": "{UP}" }} }}"#),
            Side::Oracle,
        )
        .unwrap();
        assert_eq!(
            agreeing,
            json!({ "name": "n-<ID>", "remoteEnv": { "CID": "<ID>", "DID": "<ID>" } })
        );

        let disagreeing = config(
            "different",
            &format!(
                r#"{{ "name": "n-{EMPTY_SET}", "remoteEnv": {{ "CID": "{UP}", "DID": "{EMPTY_SET}" }} }}"#
            ),
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            disagreeing,
            json!({ "name": "n-<ID>", "remoteEnv": { "CID": "<ID2>", "DID": "<ID>" } }),
            "numbered in key-sorted order: `name` sorts before `remoteEnv`, so its value \
             is the first one seen"
        );
        assert_ne!(agreeing, disagreeing);
    }

    /// The unresolved template counts as a value of its own, so a side that left the
    /// token literal next to a resolved id is distinguishable from one that resolved
    /// both — and a document holding ONLY the template is still `<ID>`, as before.
    #[test]
    fn the_unresolved_template_is_numbered_as_its_own_value() {
        const UP: &str = "197b0sdidita7591vsrges0lq146kcebi393cspt29g1bvjom43r";
        let mixed = config(
            "mixed",
            &format!(r#"{{ "remoteEnv": {{ "CID": "{UP}", "DID": "${{devcontainerId}}" }} }}"#),
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            mixed,
            json!({ "remoteEnv": { "CID": "<ID>", "DID": "<ID2>" } })
        );

        let literal_only = config(
            "literal",
            r#"{ "remoteEnv": { "DID": "${devcontainerId}" }, "x": "${devcontainerId}" }"#,
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            literal_only,
            json!({ "remoteEnv": { "DID": "<ID>" }, "x": "<ID>" })
        );
    }

    /// The numbering follows content, not emission order: the same document with its
    /// keys in a different order normalizes identically.
    #[test]
    fn id_numbering_does_not_depend_on_key_order() {
        const A: &str = "197b0sdidita7591vsrges0lq146kcebi393cspt29g1bvjom43r";
        const B: &str = "0h0jduhlbcr7h88kdb8muvk697kkvd7s47v7fq1h1g30uoealvsa";
        let one = config(
            "one",
            &format!(r#"{{ "remoteEnv": {{ "X": "{A}", "Y": "{B}" }} }}"#),
            Side::Deacon,
        )
        .unwrap();
        let other = config(
            "other",
            &format!(r#"{{ "remoteEnv": {{ "Y": "{B}", "X": "{A}" }} }}"#),
            Side::Oracle,
        )
        .unwrap();
        assert_eq!(one, other);
    }

    #[test]
    fn hex_rewrite_is_confined_to_the_enumerated_id_fields() {
        // 023 T063: the retired `replace_hex12` rewrote ANY 12-char lowercase-hex run in
        // ANY string, which could collapse two genuinely different digests to one token
        // and mask a divergence. It now applies ONLY inside DEVCONTAINER_ID_FIELDS.
        //
        // The SHAPE it matches changed with #670: a substituted `${devcontainerId}` is
        // now the spec's 52 base-32 digits, not a 12-character hex prefix. The scoping
        // claim below is unchanged and is the reason this test exists — but note the
        // rule is no longer hiding a DIFFERENCE between the two CLIs, which now agree
        // on the value; it buys assertability for cases that cannot hardcode a
        // machine-derived id.
        const ID: &str = "0uhonu0v70vmigpqqrkg1kqr7ohoam9veqjrfaqt8darhei1toib";
        let raw = format!(
            r#"{{
            "mounts": [ "source=vol_{ID}_tail,target=/d,type=volume" ],
            "customizations": {{ "vscode": {{ "digest": "{ID}" }} }}
        }}"#
        );
        let n = config("dyn", &raw, Side::Deacon).unwrap();
        assert_eq!(
            n["mounts"][0],
            json!("source=vol_<ID>_tail,target=/d,type=volume"),
            "a devcontainer id inside `mounts` is still tokenized"
        );
        assert_eq!(
            n["customizations"]["vscode"]["digest"],
            json!(ID),
            "an id-shaped value OUTSIDE the enumerated fields is left alone, so two \
             different digests still compare unequal"
        );

        // A 12-char hex run is no longer an id and must survive even INSIDE an id
        // field — the shape narrowed, so the blast radius did too.
        let hex = config(
            "hex",
            r#"{ "mounts": [ "source=vol_0123456789ab_tail,target=/d,type=volume" ] }"#,
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            hex["mounts"][0],
            json!("source=vol_0123456789ab_tail,target=/d,type=volume"),
            "12 hex characters are not a devcontainer id any more"
        );

        // The masking the narrow rule prevents: two DIFFERENT digests outside the id
        // fields must still diverge.
        let a = config(
            "a",
            &format!(r#"{{ "customizations": {{ "d": "{ID}" }} }}"#),
            Side::Deacon,
        )
        .unwrap();
        let b = config(
            "b",
            r#"{ "customizations": { "d": "1og6o4ofpm4echrl8crv0sf9g2btg2i0hgiq83563kvr5k3cfn27" } }"#,
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            diverging_paths(&a, &b),
            vec!["customizations.d".to_string()],
            "distinct digests must not collapse"
        );
    }

    #[test]
    fn normalization_failure_on_invalid_json() {
        let err = config("bad", "{ not json", Side::Deacon).expect_err("must fail");
        assert!(matches!(err, HarnessError::Normalization { .. }));
        // merged_config on a non-object also fails, not falls back.
        assert!(matches!(
            merged_config("arr", "[1,2,3]", Side::Deacon),
            Err(HarnessError::Normalization { .. })
        ));
    }

    #[test]
    fn merged_config_extracts_block() {
        // Nothing is elided from the extracted block, empty or null (#916 deleted
        // `drop_absent_optional`, the rule that used to drop `image: null` here).
        let raw = r#"{ "configuration": {"name":"x"}, "mergedConfiguration": { "onCreateCommand": "echo hi", "empty": {}, "image": null } }"#;
        let n = merged_config("m", raw, Side::Deacon).unwrap();
        assert_eq!(
            n,
            json!({ "onCreateCommand": "echo hi", "empty": {}, "image": null })
        );
    }

    #[test]
    fn every_one_sided_difference_is_reported_in_both_directions() {
        // FR-020: a key only the reference emits and a key only deacon emits are BOTH
        // findings. A comparison that treated the reference as the truth would report
        // the first and drop the second, and a deacon-only key is either a genuine
        // extension or a genuine over-emission — never noise.
        let deacon = json!({ "name": "x", "extra": 1 });
        let reference = json!({ "name": "y", "dropped": 2 });
        assert_eq!(
            diverging_paths(&deacon, &reference),
            vec![
                "dropped".to_string(), // reference-only
                "extra".to_string(),   // deacon-only
                "name".to_string(),    // same key, differing value
            ],
            "all three differences are reported, ordered deterministically by path"
        );
        // Deterministic regardless of which side is passed first.
        let mut swapped = diverging_paths(&reference, &deacon);
        swapped.sort();
        assert_eq!(
            swapped,
            vec![
                "dropped".to_string(),
                "extra".to_string(),
                "name".to_string()
            ]
        );
    }

    #[test]
    fn an_absent_optional_diverges_on_the_merged_block_too() {
        // #916: `mergedConfiguration` is compared as emitted. deacon now synthesizes the
        // computed empties the reference does, so an absent value on one side against an
        // omission on the other is a real difference there as well — the elision that
        // used to hide it would hide the next deacon gap on that block.
        let a = merged_config(
            "a",
            r#"{ "mergedConfiguration": { "name": "x", "containerEnv": {} } }"#,
            Side::Deacon,
        )
        .unwrap();
        let b = merged_config(
            "b",
            r#"{ "mergedConfiguration": { "name": "x" } }"#,
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(diverging_paths(&a, &b), vec!["containerEnv".to_string()]);
    }

    #[test]
    fn an_absent_enumerated_optional_still_diverges_on_the_configuration_block() {
        // #398: the `configuration` block is an ECHO, so an authored `"image": null` is
        // the author's and must be compared against the side that wrote no `image` at
        // all. Eliding it is what made those two documents indistinguishable (FR-055).
        let a = config("a", r#"{ "name": "x", "image": null }"#, Side::Deacon).unwrap();
        let b = config("b", r#"{ "name": "x" }"#, Side::Deacon).unwrap();
        assert_eq!(diverging_paths(&a, &b), vec!["image".to_string()]);
    }

    #[test]
    fn an_absent_key_not_on_the_enumerated_list_still_diverges() {
        // The whole safety property of retiring `prune` (023 T062): an unlisted key is
        // COMPARED even when empty, so a newly added property cannot vanish silently.
        let a = config(
            "a",
            r#"{ "name": "x", "someNewProperty": null }"#,
            Side::Deacon,
        )
        .unwrap();
        let b = config("b", r#"{ "name": "x" }"#, Side::Deacon).unwrap();
        assert_eq!(
            diverging_paths(&a, &b),
            vec!["someNewProperty".to_string()],
            "an unlisted key deacon emits and the reference does not is a finding"
        );
    }

    #[test]
    fn a_populated_enumerated_optional_is_always_compared() {
        // The value guard: the rule elides an ABSENT `appPort`, never a populated one.
        let a = config("a", r#"{ "appPort": [3000] }"#, Side::Deacon).unwrap();
        let b = config("b", r#"{ }"#, Side::Deacon).unwrap();
        assert_eq!(diverging_paths(&a, &b), vec!["appPort".to_string()]);
    }

    #[test]
    fn config_file_path_is_no_longer_dropped() {
        // `prune` removed `configFilePath` unconditionally; it is now a compared value,
        // so the reference emitting it and deacon not is REPORTED (research D3).
        let deacon = config("a", r#"{ "name": "x" }"#, Side::Deacon).unwrap();
        let reference = config(
            "b",
            r#"{ "name": "x", "configFilePath": "/w/.devcontainer/devcontainer.json" }"#,
            Side::Deacon,
        )
        .unwrap();
        assert_eq!(
            diverging_paths(&deacon, &reference),
            vec!["configFilePath".to_string()]
        );
    }

    #[test]
    fn container_state_missing_config_is_normalization_error() {
        let err = container_state("nostate", &json!({ "Mounts": [] })).expect_err("must fail");
        assert!(matches!(err, HarnessError::Normalization { .. }));
    }

    #[test]
    fn container_state_captures_every_env_var_verbatim() {
        let inspect = json!({
            "Config": {
                "Env": ["PATH=/bin", "FOO=bar", "HOME=/root"],
                "Labels": {
                    "devcontainer.local_folder": "/ws",
                    "com.docker.compose.project": "proj",
                    "my.app.tier": "web"
                },
                "User": "",
                "WorkingDir": "/workspace"
            },
            "Mounts": [
                { "Destination": "/workspace", "Type": "bind", "RW": true, "Source": "/tmp/abc/ws" }
            ]
        });
        let snap = container_state("state", &inspect).expect("snapshot");
        // 024 US5 (T123): CAPTURE removes NOTHING. `drop_noise_env` used to subtract five
        // variables here, which also removed them from the declarative
        // `chan-container-state` evidence — `PATH` among them, the field FR-050 exists to
        // compare.
        assert!(snap.env.contains("FOO=bar"));
        assert!(snap.env.contains("PATH=/bin"));
        assert!(snap.env.contains("HOME=/root"));
        // EVERY label is kept — the app label AND the CLI-namespaced ones (024 Phase 4;
        // see `container_state_captures_every_label_verbatim`).
        assert_eq!(
            snap.labels.get("my.app.tier").map(String::as_str),
            Some("web")
        );
        assert!(snap.labels.contains_key("devcontainer.local_folder"));
        assert!(snap.labels.contains_key("com.docker.compose.project"));
        // Bind mount source reported as leaf only.
        assert_eq!(snap.mounts["/workspace"].source_tail, "ws");
    }

    /// The `container_hostname_token` rewrite (024 US5, T123): a container-id-shaped
    /// hostname is TOKENIZED, a configured one is compared.
    #[test]
    fn container_hostname_is_tokenized_only_when_it_looks_like_a_container_id() {
        let state = |host: &str| {
            json!({
                "env": [format!("HOSTNAME={host}"), "FOO=bar".to_string()],
                "envMap": { "HOSTNAME": host, "FOO": "bar" },
            })
        };
        let a = container_hostname_token(&state("0123456789ab"));
        let b = container_hostname_token(&state("fedcba987654"));
        assert_eq!(
            a, b,
            "two container short ids compare equal after the rewrite"
        );
        assert_eq!(a["envMap"]["HOSTNAME"], json!("<CONTAINER_HOSTNAME>"));
        assert_eq!(
            a["env"],
            json!(["HOSTNAME=<CONTAINER_HOSTNAME>", "FOO=bar"]),
            "the array encoding is rewritten too, and no entry is removed"
        );

        let configured = container_hostname_token(&state("my-dev-box"));
        assert_eq!(
            configured["envMap"]["HOSTNAME"],
            json!("my-dev-box"),
            "a hostname the configuration set is not 12 hex characters and is compared"
        );
    }

    // The following four cases preserve the pure-differ coverage that previously
    // lived in `crates/deacon/tests/integration_state_diff.rs` (deleted when its
    // sole dependency, `parity_utils.rs`, was removed). The classifier-branch
    // tests from that file are intentionally NOT ported — divergence
    // classification moves to the waiver system (US2), not this module.

    #[test]
    fn container_state_strips_compose_project_prefix_on_volume_source_tail() {
        let inspect = json!({
            "Config": {
                "Labels": { "com.docker.compose.project": "deacon_1_2" },
                "User": ""
            },
            "Mounts": [
                { "Type": "volume", "Name": "deacon_1_2_feat-probe-vol",
                  "Source": "/var/lib/docker/volumes/x/_data", "Destination": "/feat-mnt", "RW": true }
            ]
        });
        let snap = container_state("vol", &inspect).expect("snapshot");
        // The project prefix is stripped from the reporting source tail so it is
        // comparable to upstream's differently-prefixed volume name.
        assert_eq!(
            snap.mounts.get("/feat-mnt").map(|m| m.source_tail.as_str()),
            Some("feat-probe-vol")
        );
    }

    /// Capture keeps the whole of both sides. The retired state comparison that once read
    /// this snapshot deliberately did NOT compare bind mount SOURCES (a
    /// per-workspace temp path differs by construction); the declarative
    /// `chan-container-state` channel captures the source's leaf and lets a case declare
    /// a tolerance for it, so the elision is visible and stale-checked rather than
    /// hard-coded into the comparison.
    #[test]
    fn container_state_captures_mounts_env_and_the_bind_source_leaf() {
        let deacon = container_state(
            "d",
            &json!({
                "Config": { "Env": ["FOO=bar"], "User": "" },
                "Mounts": [ { "Type": "bind", "Source": "/tmp/ws-a", "Destination": "/workspace", "RW": true } ]
            }),
        )
        .unwrap();
        let upstream = container_state(
            "u",
            &json!({
                "Config": { "Env": ["FOO=bar", "SECRET=1"], "User": "" },
                "Mounts": [
                    { "Type": "bind", "Source": "/tmp/ws-b", "Destination": "/workspace", "RW": true },
                    { "Type": "volume", "Name": "up_data", "Source": "/x", "Destination": "/data", "RW": true }
                ]
            }),
        )
        .unwrap();
        // The mount and the env var present on only one side are both captured, so a
        // comparison can see them.
        assert!(!deacon.mounts.contains_key("/data"));
        assert!(upstream.mounts.contains_key("/data"));
        assert!(!deacon.env.contains("SECRET=1"));
        assert!(upstream.env.contains("SECRET=1"));
        // The bind source is captured as its LEAF, so the two per-workspace temp paths
        // are comparable without being identical.
        assert_eq!(deacon.mounts["/workspace"].source_tail, "ws-a");
        assert_eq!(upstream.mounts["/workspace"].source_tail, "ws-b");
    }

    #[test]
    fn container_state_captures_published_ports() {
        let with_port = container_state(
            "w",
            &json!({
                "Config": { "Env": [], "User": "" },
                "HostConfig": { "PortBindings": { "3000/tcp": [{ "HostIp": "", "HostPort": "3000" }] } }
            }),
        )
        .unwrap();
        let without_port = container_state(
            "wo",
            &json!({
                "Config": { "Env": [], "User": "" },
                "HostConfig": { "PortBindings": {} }
            }),
        )
        .unwrap();
        assert!(with_port.published_ports.contains("3000/tcp"));
        assert!(without_port.published_ports.is_empty());
    }
}

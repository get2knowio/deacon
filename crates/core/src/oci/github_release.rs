//! Deprecated GitHub Releases Features (#1012).
//!
//! A `features` key of the form `<owner>/<repo>/<feature>[@<tag>]` whose first
//! segment is not a registry host is resolved by the reference CLI from the
//! repository's GitHub Releases. This module ports that download from
//! `containerFeaturesConfiguration.ts` (`fetchFeatures`,
//! `askGitHubApiForTarballUri`, `fetchContentsAtTarballUri`,
//! `applyFeatureConfigToFeature`, `parseDevContainerFeature_v1Impl`) at 0.93.0:
//!
//! - With `GITHUB_TOKEN` set, the release API (`apiUri`) is asked first, with
//!   `Authorization: Bearer <token>`, for the `<feature>.tgz` asset, else the
//!   `devcontainer-features.tgz` one; a failed API request fails the Feature.
//! - Then, always, the unauthenticated downloads, in order:
//!   `<unauthenticatedUri>/<feature>.tgz` (a v2 Feature) and
//!   `<unauthenticatedUri>/devcontainer-features.tgz` (a v1 collection).
//! - The first URL that answers with a non-empty archive that extracts wins. A
//!   `devcontainer-feature.json` at its root makes it a v2 Feature; otherwise
//!   its `devcontainer-features.json` must list the Feature (v1).
//! - When nothing answers: `Failed to fetch tarball for … after attempting N
//!   possibilities.`
//!
//! **Security.** These archives carry no digest, so nothing — the lockfile
//! included, which the reference never writes for them — can pin their
//! content. Every request is HTTPS, made only to `github.com` and
//! `api.github.com` (plus the HTTPS hosts GitHub redirects a download to), a
//! redirect to anything but HTTPS is refused, and the token is attached only to
//! requests for those two hosts (reqwest also drops it on a cross-host
//! redirect). `--strict` refuses the form before any of this runs.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use crate::errors::{FeatureError, Result};
use crate::feature_ref::{GithubReleaseFeatureRef, V1_RELEASE_ASSET_NAME};
use crate::features::{FeatureMetadata, migrate_legacy_vscode_properties, parse_feature_metadata};

use super::fetcher::{EXTRACTION_COUNTER, publish_cache_entry, unpack_tar_filtered};
use super::types::DownloadedFeature;

/// The v2 Feature metadata file.
pub const V2_FEATURE_METADATA_FILE: &str = "devcontainer-feature.json";

/// The v1 collection metadata file (`V1_DEVCONTAINER_FEATURES_FILE_NAME`).
pub const V1_FEATURES_METADATA_FILE: &str = "devcontainer-features.json";

/// The env file a v1 collection's `install.sh` sources.
pub const V1_FEATURES_ENV_FILE: &str = "devcontainer-features.env";

/// Hosts the GitHub token may be sent to.
const TOKEN_HOSTS: &[&str] = &["github.com", "api.github.com"];

/// A failed GitHub request. A non-2xx answer reads `HTTP <code>: <reason>`, the
/// spelling the reference's own `request` helper rejects with.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ReleaseHttpError {
    /// The HTTP status, when the server answered.
    pub status: Option<u16>,
    /// What went wrong.
    pub message: String,
}

impl ReleaseHttpError {
    /// A non-2xx answer: `HTTP 404: Not Found`.
    pub fn from_status(code: u16, reason: &str) -> Self {
        Self {
            status: Some(code),
            message: format!("HTTP {code}: {reason}"),
        }
    }

    /// A request that never got an answer.
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
        }
    }
}

/// The HTTP surface the GitHub Releases download needs: one GET.
#[async_trait::async_trait]
pub trait ReleaseHttp: Send + Sync {
    /// GET `url` with `headers`, returning the body of a 2xx answer.
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> std::result::Result<Bytes, ReleaseHttpError>;
}

/// May a redirect go to `url`? Only over HTTPS: a release download redirects to
/// GitHub's asset CDN, and nothing a release serves should arrive in clear text.
pub(crate) fn redirect_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
}

/// May the GitHub token be attached to a request for `url`?
pub(crate) fn token_allowed(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .filter(|u| u.scheme() == "https")
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| TOKEN_HOSTS.contains(&host.as_str()))
}

/// The production [`ReleaseHttp`]: HTTPS-only reqwest with deacon's trust roots
/// (the host trust store and `DEACON_CUSTOM_CA_BUNDLE`, as for registries).
pub struct ReqwestReleaseHttp {
    client: reqwest::Client,
}

impl ReqwestReleaseHttp {
    /// Build the client.
    pub fn new() -> Result<Self> {
        let roots =
            super::client::extra_root_certificates().map_err(|e| FeatureError::Download {
                message: format!("Failed to load trust roots for GitHub Releases: {e}"),
            })?;
        let mut builder = reqwest::Client::builder()
            .https_only(true)
            .user_agent(concat!("deacon/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(super::client::DEFAULT_CONNECT_TIMEOUT)
            .timeout(super::client::DEFAULT_TOTAL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    attempt.error("too many redirects")
                } else if !redirect_allowed(attempt.url()) {
                    let refused = attempt.url().to_string();
                    attempt.error(format!("refusing a redirect to a non-HTTPS URL: {refused}"))
                } else {
                    attempt.follow()
                }
            }));
        for root in roots {
            builder = builder.add_root_certificate(root);
        }
        let client = builder.build().map_err(|e| FeatureError::Download {
            message: format!("Failed to build the GitHub Releases client: {e}"),
        })?;
        Ok(Self { client })
    }
}

#[async_trait::async_trait]
impl ReleaseHttp for ReqwestReleaseHttp {
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> std::result::Result<Bytes, ReleaseHttpError> {
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request
            .send()
            .await
            .map_err(|e| ReleaseHttpError::transport(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(ReleaseHttpError::from_status(
                status.as_u16(),
                status.canonical_reason().unwrap_or(""),
            ));
        }
        super::client::read_body_capped(response, super::client::MAX_RESPONSE_BODY_BYTES)
            .await
            .map_err(ReleaseHttpError::transport)
    }
}

/// The part of the release API answer the reference reads.
#[derive(Debug, serde::Deserialize)]
struct ReleaseInfo {
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, serde::Deserialize)]
struct ReleaseAsset {
    name: String,
    #[serde(default)]
    url: Option<String>,
}

/// Is the archive gzip-compressed? The reference's `tar.x` detects this the same
/// way; a release may ship either.
fn is_gzip(data: &[u8]) -> bool {
    data.starts_with(&[0x1f, 0x8b])
}

/// The reference's extraction filter: no top-level dot entries (`./.git`,
/// `./.github`, `./.`) and not the archive itself. It matches the raw header
/// path, so it applies to `./`-prefixed members only, as the reference's does.
fn skip_member(raw_path: &[u8]) -> bool {
    raw_path.starts_with(b"./.") || raw_path == format!("./{V1_RELEASE_ASSET_NAME}").as_bytes()
}

/// The most a gzip-compressed release archive may decompress to, in bytes (1 GiB).
///
/// The decoded archive is held in memory, so without a bound a small gzip bomb
/// exhausts it. No real Feature archive comes near this.
const MAX_DECOMPRESSED_ARCHIVE_BYTES: u64 = 1 << 30;

/// Decompress a gzip stream, refusing one that decodes to more than `limit` bytes.
/// At most `limit + 1` bytes are ever decoded.
fn gunzip_capped(data: &[u8], limit: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(limit.saturating_add(1))
        .read_to_end(&mut decoded)
        .map_err(|e| FeatureError::Extraction {
            message: format!("Failed to decompress the release archive: {e}"),
        })?;
    if decoded.len() as u64 > limit {
        return Err(FeatureError::Extraction {
            message: format!(
                "The release archive decompresses to more than the {limit}-byte limit"
            ),
        }
        .into());
    }
    Ok(decoded)
}

/// Unpack a downloaded archive into `dest`.
fn unpack_release_archive(data: &[u8], dest: &Path) -> Result<()> {
    if is_gzip(data) {
        let decoded = gunzip_capped(data, MAX_DECOMPRESSED_ARCHIVE_BYTES)?;
        unpack_tar_filtered(&decoded, dest, skip_member)
    } else {
        unpack_tar_filtered(data, dest, skip_member)
    }
}

/// Which metadata layout an extracted release archive has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseFeatureLayout {
    /// `devcontainer-feature.json` at the root: an ordinary (v2) Feature.
    V2,
    /// `devcontainer-features.json` at the root: a v1 collection.
    V1,
}

impl ReleaseFeatureLayout {
    /// The layout of an extracted directory, if it has either metadata file. A
    /// v2 file wins, as in `applyFeatureConfigToFeature`.
    pub fn of(dir: &Path) -> Option<Self> {
        if dir.join(V2_FEATURE_METADATA_FILE).is_file() {
            Some(Self::V2)
        } else if dir.join(V1_FEATURES_METADATA_FILE).is_file() {
            Some(Self::V1)
        } else {
            None
        }
    }

    fn marker(self) -> &'static str {
        match self {
            Self::V2 => V2_FEATURE_METADATA_FILE,
            Self::V1 => V1_FEATURES_METADATA_FILE,
        }
    }
}

/// Find `feature_id` in a v1 collection's `devcontainer-features.json`.
pub fn v1_feature_entry(dir: &Path, feature_id: &str) -> Result<serde_json::Value> {
    let path = dir.join(V1_FEATURES_METADATA_FILE);
    let content = std::fs::read_to_string(&path).map_err(FeatureError::Io)?;
    let collection: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| FeatureError::Parsing {
            message: format!("{}: {e}", path.display()),
        })?;
    collection
        .get("features")
        .and_then(serde_json::Value::as_array)
        .and_then(|features| {
            features
                .iter()
                .find(|f| f.get("id").and_then(serde_json::Value::as_str) == Some(feature_id))
        })
        .cloned()
        .ok_or_else(|| {
            FeatureError::Parsing {
                message: format!(
                    "Failed to find feature '{feature_id}' in provided v1 metadata file"
                ),
            }
            .into()
        })
}

/// Read the Feature's metadata from an extracted release archive.
fn read_release_metadata(
    dir: &Path,
    layout: ReleaseFeatureLayout,
    feature_id: &str,
) -> Result<FeatureMetadata> {
    let metadata = match layout {
        ReleaseFeatureLayout::V2 => parse_feature_metadata(&dir.join(V2_FEATURE_METADATA_FILE))?,
        ReleaseFeatureLayout::V1 => {
            let mut entry = v1_feature_entry(dir, feature_id)?;
            migrate_legacy_vscode_properties(&mut entry, false);
            serde_json::from_value::<FeatureMetadata>(entry).map_err(|e| FeatureError::Parsing {
                message: e.to_string(),
            })?
        }
    };
    metadata.validate()?;
    Ok(metadata)
}

/// Extract `data` into a fresh staging directory under `cache_dir`, read its
/// metadata, and publish it at `<cache_dir>/github-release-<digest>`.
///
/// `Ok(None)` when the archive does not extract — the reference then tries the
/// next URL. `Err` when it extracts but is not the Feature: the reference fails
/// the Feature there without trying further URLs.
pub(crate) fn stage_release_archive(
    data: &[u8],
    digest_hex: &str,
    user_feature_id: &str,
    feature_id: &str,
    cache_prefix: &str,
    cache_dir: &Path,
) -> Result<Option<(PathBuf, FeatureMetadata)>> {
    std::fs::create_dir_all(cache_dir).map_err(|e| FeatureError::Extraction {
        message: format!("Failed to create cache directory: {e}"),
    })?;
    let staging = cache_dir.join(format!(
        ".staging-gh-{}-{}-{}",
        std::process::id(),
        EXTRACTION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    ));
    if let Err(e) = unpack_release_archive(data, &staging) {
        debug!(error = %e, "release archive did not extract");
        let _ = std::fs::remove_dir_all(&staging);
        return Ok(None);
    }
    let parse_failure = |detail: String| -> crate::errors::DeaconError {
        FeatureError::Parsing {
            message: format!(
                "Failed to parse feature '{user_feature_id}'. Please check your devcontainer.json 'features' attribute. ({detail})"
            ),
        }
        .into()
    };
    let Some(layout) = ReleaseFeatureLayout::of(&staging) else {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(parse_failure(format!(
            "Failed to find {V1_FEATURES_METADATA_FILE} metadata file (v1)"
        )));
    };
    let metadata = match read_release_metadata(&staging, layout, feature_id) {
        Ok(metadata) => metadata,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(parse_failure(e.to_string()));
        }
    };
    let dest = cache_dir.join(format!("{cache_prefix}-{}", &digest_hex[..16]));
    if let Err(e) = publish_cache_entry(&staging, &dest, layout.marker(), cache_dir) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    Ok(Some((dest, metadata)))
}

/// Download a GitHub Releases Feature the way the reference does (see the
/// module docs) and extract it under `cache_dir`.
///
/// The returned [`DownloadedFeature`] carries the archive's `sha256:` digest in
/// `digest` and an EMPTY `manifest_digest`: there is no manifest, and nothing
/// may record this Feature in a lockfile.
pub async fn fetch_github_release_feature(
    http: &dyn ReleaseHttp,
    feature: &GithubReleaseFeatureRef,
    github_token: Option<&str>,
    cache_dir: &Path,
) -> Result<DownloadedFeature> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut tarball_uris: Vec<String> = Vec::new();

    if let Some(token) = github_token.filter(|t| !t.is_empty()) {
        info!("GITHUB_TOKEN available. Attempting to fetch via GH API.");
        let auth = vec![("Authorization".to_string(), format!("Bearer {token}"))];
        let api_uri = feature.api_uri();
        let body = http
            .get(&api_uri, &auth)
            .await
            .map_err(|e| FeatureError::Download {
                message: format!(
                    "Failed to fetch feature '{}': {e} ({api_uri})",
                    feature.user_feature_id
                ),
            })?;
        let release: ReleaseInfo =
            serde_json::from_slice(&body).map_err(|e| FeatureError::Download {
                message: format!("Unexpected answer from {api_uri}: {e}"),
            })?;
        let v2 = feature.v2_asset_name();
        let asset = release.assets.iter().find(|a| a.name == v2).or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name == V1_RELEASE_ASSET_NAME)
        });
        match asset
            .and_then(|a| a.url.clone())
            .filter(|url| token_allowed(url))
        {
            Some(url) => tarball_uris.push(url),
            None => warn!(
                "Failed to generate authenticated tarball URI for provided feature, despite a GitHub token present"
            ),
        }
        headers.extend(auth);
        headers.push(("Accept".to_string(), "application/octet-stream".to_string()));
    }

    tarball_uris.extend(feature.unauthenticated_asset_uris());

    for uri in &tarball_uris {
        // Every URL here is on a GitHub host; the token is checked per URL anyway.
        let request_headers: Vec<(String, String)> = headers
            .iter()
            .filter(|(name, _)| name != "Authorization" || token_allowed(uri))
            .cloned()
            .collect();
        info!("Fetching tarball at {uri}");
        let data = match http.get(uri, &request_headers).await {
            Ok(data) if !data.is_empty() => data,
            Ok(_) => {
                debug!("Did not receive a response from tarball download URI: {uri}");
                continue;
            }
            Err(e) => {
                debug!("Caught failure when fetching from URI '{uri}': {e}");
                continue;
            }
        };
        let digest_hex = crate::hex::lower_hex(Sha256::digest(&data));
        let feature_ref = feature.clone();
        let cache = cache_dir.to_path_buf();
        let staged_digest = digest_hex.clone();
        let staged = tokio::task::spawn_blocking(move || {
            stage_release_archive(
                &data,
                &staged_digest,
                &feature_ref.user_feature_id,
                &feature_ref.id,
                "github-release",
                &cache,
            )
        })
        .await
        .map_err(|e| FeatureError::Extraction {
            message: format!("release archive extraction join error: {e}"),
        })??;
        if let Some((path, metadata)) = staged {
            debug!("Succeeded fetching {uri}");
            return Ok(DownloadedFeature {
                path,
                metadata,
                digest: format!("sha256:{digest_hex}"),
                manifest_digest: String::new(),
            });
        }
    }

    Err(FeatureError::Download {
        message: format!(
            "(!) Failed to fetch tarball for '{}' after attempting {} possibilities.",
            feature.user_feature_id,
            tarball_uris.len()
        ),
    }
    .into())
}

/// The reference's `getSafeId`: non-word characters become `_`, a leading run of
/// digits and underscores collapses to one `_`, then uppercase.
pub fn safe_id(s: &str) -> String {
    let replaced: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = replaced.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_');
    let out = if trimmed.len() < replaced.len() {
        format!("_{trimmed}")
    } else {
        replaced
    };
    out.to_uppercase()
}

fn js_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

/// The `devcontainer-features.env` lines the reference writes for one v1
/// Feature (`getFeatureEnvVariables` for `internalVersion !== '2'`, plus the
/// `_TARGETPATH` line its per-Feature write adds).
///
/// `entry` is the Feature's object in `devcontainer-features.json`; `authored`
/// is the value written in the `features` map (`true`, a string, or an object).
/// A falsy value installs nothing, so it produces no lines, as in the reference.
pub fn v1_feature_env_lines(
    entry: &serde_json::Value,
    authored: &serde_json::Value,
    staging_dir_name: &str,
) -> Vec<String> {
    let truthy = match authored {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Null => false,
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => true,
    };
    if !truthy {
        return Vec::new();
    }
    let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or_default();
    let id_safe = safe_id(id);
    let options = entry.get("options").and_then(|v| v.as_object());
    let has_version_option = options.is_some_and(|o| o.contains_key("version"));

    // `getFeatureValueObject`: the declared defaults, overlaid by the authored
    // object, or by a string as the `version` option when there is one.
    let mut values: Vec<(String, serde_json::Value)> = Vec::new();
    let mut set = |key: &str, value: serde_json::Value| {
        if let Some(slot) = values.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            values.push((key.to_string(), value));
        }
    };
    if let Some(options) = options {
        for (name, definition) in options {
            if let Some(default) = definition.get("default") {
                set(name, default.clone());
            }
        }
    }
    match authored {
        serde_json::Value::Object(map) => {
            for (name, value) in map {
                set(name, value.clone());
            }
        }
        other if has_version_option => set("version", other.clone()),
        _ => {}
    }

    let mut lines: Vec<String> = values
        .iter()
        .map(|(name, value)| {
            format!(
                "_BUILD_ARG_{id_safe}_{}=\"{}\"",
                safe_id(name),
                js_string(value)
            )
        })
        .collect();
    lines.push(format!("_BUILD_ARG_{id_safe}=true"));
    if let Some(build_arg) = entry.get("buildArg").and_then(|v| v.as_str()) {
        let main = if has_version_option {
            values
                .iter()
                .find(|(k, _)| k == "version")
                .map(|(_, v)| js_string(v))
                .unwrap_or_else(|| "undefined".to_string())
        } else {
            "true".to_string()
        };
        lines.push(format!("{build_arg}={main}"));
    }
    lines.push(format!(
        "_BUILD_ARG_{id_safe}_TARGETPATH=/usr/local/devcontainer-features/{staging_dir_name}"
    ));
    lines
}

/// Write `devcontainer-features.env` into a staged v1 collection, which its
/// `install.sh` sources. A no-op for a directory that is not a v1 collection.
pub fn write_v1_feature_env(
    staged_dir: &Path,
    feature_id: &str,
    authored: &serde_json::Value,
) -> Result<()> {
    if ReleaseFeatureLayout::of(staged_dir) != Some(ReleaseFeatureLayout::V1) {
        return Ok(());
    }
    let entry = v1_feature_entry(staged_dir, feature_id)?;
    let dir_name = staged_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lines = v1_feature_env_lines(&entry, authored, &dir_name);
    std::fs::write(staged_dir.join(V1_FEATURES_ENV_FILE), lines.join("\n"))
        .map_err(|e| FeatureError::Io(e).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature_ref::parse_github_release_feature_id;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// One recorded request: URL and headers.
    type Recorded = (String, Vec<(String, String)>);

    /// Serves canned answers and records every request.
    #[derive(Default)]
    struct FakeGithub {
        answers: HashMap<String, std::result::Result<Vec<u8>, u16>>,
        requests: Mutex<Vec<Recorded>>,
    }

    impl FakeGithub {
        fn with(mut self, url: &str, answer: std::result::Result<Vec<u8>, u16>) -> Self {
            self.answers.insert(url.to_string(), answer);
            self
        }
        fn urls(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|(u, _)| u.clone())
                .collect()
        }
        fn headers_for(&self, url: &str) -> Vec<(String, String)> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .find(|(u, _)| u == url)
                .map(|(_, h)| h.clone())
                .unwrap_or_default()
        }
    }

    #[async_trait::async_trait]
    impl ReleaseHttp for FakeGithub {
        async fn get(
            &self,
            url: &str,
            headers: &[(String, String)],
        ) -> std::result::Result<Bytes, ReleaseHttpError> {
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), headers.to_vec()));
            match self.answers.get(url) {
                Some(Ok(body)) => Ok(Bytes::from(body.clone())),
                Some(Err(code)) => Err(ReleaseHttpError::from_status(*code, "Not Found")),
                None => Err(ReleaseHttpError::from_status(404, "Not Found")),
            }
        }
    }

    fn tar_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            // `append_data` refuses a `./` prefix; write the name raw like a
            // `tar -C dir .` archive does.
            let name = path.as_bytes();
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            builder.append(&header, content.as_bytes()).unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// A gzip bomb: a few hundred compressed bytes that decode to far more than
    /// the limit. It is refused, and decoding stops at the limit.
    #[test]
    fn a_release_archive_decompressing_past_the_limit_is_refused() {
        let bomb = gzip(&vec![0u8; 1 << 20]);
        assert!(
            bomb.len() < 4096,
            "the fixture must be a small compressed body"
        );
        let err = gunzip_capped(&bomb, 64 * 1024).unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err}");
    }

    #[test]
    fn a_release_archive_within_the_limit_decompresses_whole() {
        let data = b"tar bytes".repeat(100);
        assert_eq!(
            gunzip_capped(&gzip(&data), data.len() as u64).unwrap(),
            data
        );
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    const V1_COLLECTION_JSON: &str = r#"{"features":[{"id":"helloworld","name":"My First Feature","options":{"greeting":{"type":"string","default":"hey1"}},"extensions":["ms.ext"]}]}"#;

    fn v1_collection() -> Vec<u8> {
        tar_of(&[
            ("./devcontainer-features.json", V1_COLLECTION_JSON),
            ("./install.sh", "#!/bin/bash\necho hi\n"),
            ("./.git/HEAD", "ref: refs/heads/main\n"),
            ("./devcontainer-features.tgz", "self"),
        ])
    }

    fn helloworld() -> GithubReleaseFeatureRef {
        parse_github_release_feature_id("codspace/myfeatures/helloworld").unwrap()
    }

    const LATEST_V2: &str =
        "https://github.com/codspace/myfeatures/releases/latest/download/helloworld.tgz";
    const LATEST_V1: &str =
        "https://github.com/codspace/myfeatures/releases/latest/download/devcontainer-features.tgz";

    #[tokio::test]
    async fn a_v1_collection_is_fetched_after_the_v2_asset_misses() {
        let cache = tempfile::TempDir::new().unwrap();
        let http = FakeGithub::default().with(LATEST_V1, Ok(gzip(&v1_collection())));
        let downloaded = fetch_github_release_feature(&http, &helloworld(), None, cache.path())
            .await
            .unwrap();
        assert_eq!(
            http.urls(),
            vec![LATEST_V2.to_string(), LATEST_V1.to_string()]
        );
        assert_eq!(downloaded.metadata.id, "helloworld");
        assert!(downloaded.metadata.options.contains_key("greeting"));
        // `extensions` migrated into `customizations.vscode`, as `updateFromOldProperties`.
        assert_eq!(
            downloaded.metadata.customizations.as_ref().unwrap()["vscode"]["extensions"][0],
            "ms.ext"
        );
        assert!(downloaded.digest.starts_with("sha256:"));
        assert!(downloaded.manifest_digest.is_empty(), "nothing to lock");
        assert!(downloaded.path.join("install.sh").is_file());
        // The reference's filter: no top-level dot entries, not the archive itself.
        assert!(!downloaded.path.join(".git").exists());
        assert!(!downloaded.path.join("devcontainer-features.tgz").exists());
        assert_eq!(
            ReleaseFeatureLayout::of(&downloaded.path),
            Some(ReleaseFeatureLayout::V1)
        );
    }

    #[tokio::test]
    async fn an_uncompressed_tar_is_accepted() {
        let cache = tempfile::TempDir::new().unwrap();
        let http = FakeGithub::default().with(LATEST_V1, Ok(v1_collection()));
        let downloaded = fetch_github_release_feature(&http, &helloworld(), None, cache.path())
            .await
            .unwrap();
        assert_eq!(downloaded.metadata.id, "helloworld");
    }

    #[tokio::test]
    async fn a_v2_asset_wins_and_stops_the_search() {
        let cache = tempfile::TempDir::new().unwrap();
        let v2 = tar_of(&[
            (
                "./devcontainer-feature.json",
                r#"{"id":"helloworld","version":"1.2.3"}"#,
            ),
            ("./install.sh", "#!/bin/sh\n"),
        ]);
        let http = FakeGithub::default().with(LATEST_V2, Ok(gzip(&v2)));
        let downloaded = fetch_github_release_feature(&http, &helloworld(), None, cache.path())
            .await
            .unwrap();
        assert_eq!(http.urls(), vec![LATEST_V2.to_string()]);
        assert_eq!(downloaded.metadata.version.as_deref(), Some("1.2.3"));
    }

    #[tokio::test]
    async fn a_tag_downloads_from_that_release() {
        let cache = tempfile::TempDir::new().unwrap();
        let feature =
            parse_github_release_feature_id("codspace/myfeatures/helloworld@v0.0.8").unwrap();
        let v1 = "https://github.com/codspace/myfeatures/releases/download/v0.0.8/devcontainer-features.tgz";
        let http = FakeGithub::default().with(v1, Ok(v1_collection()));
        fetch_github_release_feature(&http, &feature, None, cache.path())
            .await
            .unwrap();
        assert_eq!(
            http.urls()[0],
            "https://github.com/codspace/myfeatures/releases/download/v0.0.8/helloworld.tgz"
        );
    }

    #[tokio::test]
    async fn nothing_found_fails_with_the_reference_wording() {
        let cache = tempfile::TempDir::new().unwrap();
        let http = FakeGithub::default();
        let err = fetch_github_release_feature(&http, &helloworld(), None, cache.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Failed to fetch tarball"), "{err}");
        assert!(err.contains("after attempting 2 possibilities"), "{err}");
        assert!(err.contains("codspace/myfeatures/helloworld"), "{err}");
    }

    #[tokio::test]
    async fn a_collection_without_the_feature_fails_without_trying_further() {
        let cache = tempfile::TempDir::new().unwrap();
        let feature = parse_github_release_feature_id("codspace/myfeatures/other").unwrap();
        let v2 = "https://github.com/codspace/myfeatures/releases/latest/download/other.tgz";
        let v1 = "https://github.com/codspace/myfeatures/releases/latest/download/devcontainer-features.tgz";
        let http = FakeGithub::default().with(v1, Ok(v1_collection()));
        let err = fetch_github_release_feature(&http, &feature, None, cache.path())
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(http.urls(), vec![v2.to_string(), v1.to_string()]);
        assert!(
            err.contains("Failed to parse feature 'codspace/myfeatures/other'"),
            "{err}"
        );
        assert!(
            err.contains("Failed to find feature 'other' in provided v1 metadata file"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn an_archive_that_does_not_extract_moves_on_to_the_next_url() {
        let cache = tempfile::TempDir::new().unwrap();
        let http = FakeGithub::default()
            .with(LATEST_V2, Ok(b"<html>not a tarball</html>".to_vec()))
            .with(LATEST_V1, Ok(v1_collection()));
        let downloaded = fetch_github_release_feature(&http, &helloworld(), None, cache.path())
            .await
            .unwrap();
        assert_eq!(downloaded.metadata.id, "helloworld");
    }

    #[tokio::test]
    async fn a_token_asks_the_api_first_and_is_sent_only_to_github_hosts() {
        let cache = tempfile::TempDir::new().unwrap();
        let api = "https://api.github.com/repos/codspace/myfeatures/releases/latest";
        let asset = "https://api.github.com/repos/codspace/myfeatures/releases/assets/42";
        let release = serde_json::json!({"assets": [
            {"name": "devcontainer-features.tgz", "url": asset},
        ]});
        let http = FakeGithub::default()
            .with(api, Ok(release.to_string().into_bytes()))
            .with(asset, Ok(v1_collection()));
        fetch_github_release_feature(&http, &helloworld(), Some("s3cret"), cache.path())
            .await
            .unwrap();
        assert_eq!(http.urls(), vec![api.to_string(), asset.to_string()]);
        let api_headers = http.headers_for(api);
        assert!(api_headers.contains(&("Authorization".into(), "Bearer s3cret".into())));
        let asset_headers = http.headers_for(asset);
        assert!(asset_headers.contains(&("Authorization".into(), "Bearer s3cret".into())));
        assert!(asset_headers.contains(&("Accept".into(), "application/octet-stream".into())));
    }

    #[tokio::test]
    async fn an_api_asset_url_off_github_is_never_used() {
        let cache = tempfile::TempDir::new().unwrap();
        let api = "https://api.github.com/repos/codspace/myfeatures/releases/latest";
        let release = serde_json::json!({"assets": [
            {"name": "helloworld.tgz", "url": "https://evil.example/asset"},
        ]});
        let http = FakeGithub::default()
            .with(api, Ok(release.to_string().into_bytes()))
            .with(LATEST_V1, Ok(v1_collection()));
        fetch_github_release_feature(&http, &helloworld(), Some("s3cret"), cache.path())
            .await
            .unwrap();
        assert!(!http.urls().iter().any(|u| u.contains("evil.example")));
    }

    #[tokio::test]
    async fn a_failed_api_request_fails_the_feature_with_the_http_status() {
        let cache = tempfile::TempDir::new().unwrap();
        let http = FakeGithub::default();
        let err = fetch_github_release_feature(&http, &helloworld(), Some("t"), cache.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("HTTP 404: Not Found"), "{err}");
    }

    /// An OCI client that records every URL it is asked for and answers 404.
    #[derive(Default, Clone)]
    struct RecordingRegistry(std::sync::Arc<Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl crate::oci::HttpClient for RecordingRegistry {
        async fn get(
            &self,
            url: &str,
        ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
            self.0.lock().unwrap().push(url.to_string());
            Err("HTTP 404: Not Found".into())
        }
        async fn get_with_headers(
            &self,
            url: &str,
            _headers: HashMap<String, String>,
        ) -> std::result::Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
            self.get(url).await
        }
        async fn get_with_headers_and_response(
            &self,
            url: &str,
            _headers: HashMap<String, String>,
        ) -> std::result::Result<crate::oci::HttpResponse, Box<dyn std::error::Error + Send + Sync>>
        {
            self.0.lock().unwrap().push(url.to_string());
            Err("HTTP 404: Not Found".into())
        }
        async fn head(
            &self,
            url: &str,
            _headers: HashMap<String, String>,
        ) -> std::result::Result<u16, Box<dyn std::error::Error + Send + Sync>> {
            self.0.lock().unwrap().push(url.to_string());
            Ok(404)
        }
    }

    fn fetcher_with(
        registry: RecordingRegistry,
        github: std::sync::Arc<FakeGithub>,
        cache: &Path,
        strictness: crate::strict::Strictness,
    ) -> crate::oci::FeatureFetcher<RecordingRegistry> {
        crate::oci::FeatureFetcher::with_retry_config(
            registry,
            cache.to_path_buf(),
            crate::retry::RetryConfig::new(
                0,
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
                crate::retry::JitterStrategy::FullJitter,
            ),
        )
        .with_github_releases(github, None)
        .with_strictness(strictness)
    }

    #[tokio::test]
    async fn a_github_release_id_never_asks_a_registry() {
        let cache = tempfile::TempDir::new().unwrap();
        let registry = RecordingRegistry::default();
        let github =
            std::sync::Arc::new(FakeGithub::default().with(LATEST_V1, Ok(v1_collection())));
        let fetcher = fetcher_with(
            registry.clone(),
            github.clone(),
            cache.path(),
            crate::strict::Strictness::Reference,
        );
        let source =
            crate::feature_ref::classify_remote_feature_id("codspace/myfeatures/helloworld")
                .unwrap();
        let downloaded = fetcher.fetch_remote_feature(&source, None).await.unwrap();
        assert_eq!(downloaded.metadata.id, "helloworld");
        assert!(registry.0.lock().unwrap().is_empty(), "no OCI request");
        assert_eq!(github.urls().len(), 2);
    }

    #[tokio::test]
    async fn a_registry_id_without_a_manifest_never_falls_back_to_github_releases() {
        let cache = tempfile::TempDir::new().unwrap();
        let registry = RecordingRegistry::default();
        let github = std::sync::Arc::new(FakeGithub::default());
        let fetcher = fetcher_with(
            registry.clone(),
            github.clone(),
            cache.path(),
            crate::strict::Strictness::Reference,
        );
        let source =
            crate::feature_ref::classify_remote_feature_id("ghcr.io/owner/feature").unwrap();
        assert!(fetcher.fetch_remote_feature(&source, None).await.is_err());
        assert!(
            !registry.0.lock().unwrap().is_empty(),
            "the registry was asked"
        );
        assert!(github.urls().is_empty(), "no GitHub Releases fallback");
    }

    #[tokio::test]
    async fn strict_mode_refuses_before_any_request_and_cites_the_spec() {
        let cache = tempfile::TempDir::new().unwrap();
        let registry = RecordingRegistry::default();
        let github =
            std::sync::Arc::new(FakeGithub::default().with(LATEST_V1, Ok(v1_collection())));
        let fetcher = fetcher_with(
            registry.clone(),
            github.clone(),
            cache.path(),
            crate::strict::Strictness::Strict,
        );
        let source =
            crate::feature_ref::classify_remote_feature_id("codspace/myfeatures/helloworld")
                .unwrap();
        let err = fetcher
            .fetch_remote_feature(&source, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("devcontainer-features.md:53"), "{err}");
        assert!(err.contains("devcontainer-lockfile.md:32"), "{err}");
        assert!(err.contains("strict mode is on"), "{err}");
        assert!(github.urls().is_empty());
        assert!(registry.0.lock().unwrap().is_empty());
        // `acknowledge` (the no-download path) refuses the same way.
        let crate::feature_ref::RemoteFeatureSource::GithubRelease(release) = source else {
            unreachable!()
        };
        assert!(fetcher.acknowledge_github_release(&release).is_err());
    }

    #[test]
    fn token_and_redirect_rules() {
        assert!(token_allowed(
            "https://github.com/a/b/releases/latest/download/x.tgz"
        ));
        assert!(token_allowed(
            "https://API.github.com/repos/a/b/releases/latest"
        ));
        assert!(!token_allowed("http://github.com/a"));
        assert!(!token_allowed("https://objects.githubusercontent.com/x"));
        assert!(!token_allowed("https://github.com.evil.example/x"));
        assert!(redirect_allowed(
            &reqwest::Url::parse("https://release-assets.githubusercontent.com/x").unwrap()
        ));
        assert!(!redirect_allowed(
            &reqwest::Url::parse("http://github.com/x").unwrap()
        ));
    }

    #[test]
    fn safe_id_matches_the_reference() {
        assert_eq!(safe_id("helloworld"), "HELLOWORLD");
        assert_eq!(safe_id("my-feature.x"), "MY_FEATURE_X");
        assert_eq!(safe_id("1abc"), "_ABC");
        assert_eq!(safe_id("__1x"), "_X");
    }

    #[test]
    fn v1_env_lines_carry_defaults_authored_values_and_the_target_path() {
        let entry: serde_json::Value = serde_json::from_str(
            r#"{"id":"helloworld","options":{"greeting":{"type":"string","default":"hey1"}}}"#,
        )
        .unwrap();
        let lines = v1_feature_env_lines(
            &entry,
            &serde_json::json!({"greeting": "howdy"}),
            "helloworld_1",
        );
        assert_eq!(
            lines,
            vec![
                r#"_BUILD_ARG_HELLOWORLD_GREETING="howdy""#.to_string(),
                "_BUILD_ARG_HELLOWORLD=true".to_string(),
                "_BUILD_ARG_HELLOWORLD_TARGETPATH=/usr/local/devcontainer-features/helloworld_1"
                    .to_string(),
            ]
        );
        let defaults = v1_feature_env_lines(&entry, &serde_json::json!(true), "helloworld_0");
        assert_eq!(defaults[0], r#"_BUILD_ARG_HELLOWORLD_GREETING="hey1""#);
        assert!(v1_feature_env_lines(&entry, &serde_json::json!(false), "x").is_empty());
    }

    #[test]
    fn v1_env_lines_honor_build_arg_and_a_version_string() {
        let entry: serde_json::Value = serde_json::from_str(
            r#"{"id":"node","buildArg":"NODE_VERSION","options":{"version":{"type":"string","default":"lts"}}}"#,
        )
        .unwrap();
        let lines = v1_feature_env_lines(&entry, &serde_json::json!("18"), "node_0");
        assert!(
            lines.contains(&r#"_BUILD_ARG_NODE_VERSION="18""#.to_string()),
            "{lines:?}"
        );
        assert!(lines.contains(&"NODE_VERSION=18".to_string()), "{lines:?}");
    }

    #[test]
    fn the_env_file_is_written_only_into_a_v1_collection() {
        let dir = tempfile::TempDir::new().unwrap();
        let staged = dir.path().join("helloworld_0");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join(V1_FEATURES_METADATA_FILE), V1_COLLECTION_JSON).unwrap();
        write_v1_feature_env(
            &staged,
            "helloworld",
            &serde_json::json!({"greeting": "howdy"}),
        )
        .unwrap();
        let env = std::fs::read_to_string(staged.join(V1_FEATURES_ENV_FILE)).unwrap();
        assert!(
            env.contains(r#"_BUILD_ARG_HELLOWORLD_GREETING="howdy""#),
            "{env}"
        );

        let v2 = dir.path().join("v2_0");
        std::fs::create_dir_all(&v2).unwrap();
        std::fs::write(v2.join(V2_FEATURE_METADATA_FILE), r#"{"id":"v2"}"#).unwrap();
        write_v1_feature_env(&v2, "v2", &serde_json::json!(true)).unwrap();
        assert!(!v2.join(V1_FEATURES_ENV_FILE).exists());
    }
}

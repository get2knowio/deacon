//! Features referenced by a direct `https://` tarball URL (#992).
//!
//! The spec makes this a distribution form of its own
//! (`devcontainer-features-distribution.md`, "Directly referencing a tarball"),
//! and the reference CLI resolves it as a `direct-tarball` source. This module
//! ports that download from `containerFeaturesConfiguration.ts` at 0.93.0
//! (`fetchFeatures`, `fetchContentsAtTarballUri`, `applyFeatureConfigToFeature`):
//!
//! - ONE GET of the tarball URL (`tarballUri`), with `Authorization: Bearer
//!   $GITHUB_TOKEN` when the URL is on GitHub.
//! - Its `sha256` is the Feature's `computedDigest`: the lockfile `integrity`,
//!   with the URL itself as `resolved`.
//! - When the lockfile records an `integrity` for the URL, a download with any
//!   other digest is refused. The reference swallows that into the generic
//!   `(!) Failed to fetch tarball for … after attempting 1 possibilities.`, so
//!   deacon reports the same sentence and says why on stderr.
//! - The archive is extracted with the reference's filter and read like a
//!   GitHub Releases archive: `devcontainer-feature.json`, else a v1
//!   `devcontainer-features.json` listing the Feature.
//!
//! **Security.** HTTPS only, redirects to anything but HTTPS refused (the
//! client is [`ReqwestReleaseHttp`](super::github_release::ReqwestReleaseHttp)),
//! and the token goes only to `github.com` / `api.github.com` by exact host — the
//! reference's `startsWith('https://github.com')` would also send it to
//! `https://github.com.example`, which deacon does not.

use std::path::Path;

use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use crate::errors::{FeatureError, Result};
use crate::feature_ref::DirectTarballFeatureRef;

use super::github_release::{ReleaseHttp, stage_release_archive, token_allowed};
use super::types::DownloadedFeature;

/// The cache-entry prefix of an extracted direct tarball.
const CACHE_PREFIX: &str = "direct-tarball";

/// Download and extract a direct tarball Feature.
///
/// `expected_integrity` is the lockfile's `integrity` for the tarball URL, when
/// it records one. The returned [`DownloadedFeature`] carries the archive's
/// `sha256:` digest in both `digest` and `manifest_digest` — the latter is what
/// the lockfile writers record as `integrity`.
pub async fn fetch_direct_tarball_feature(
    http: &dyn ReleaseHttp,
    feature: &DirectTarballFeatureRef,
    expected_integrity: Option<&str>,
    github_token: Option<&str>,
    cache_dir: &Path,
) -> Result<DownloadedFeature> {
    let uri = feature.tarball_uri.as_str();
    let failure = || -> crate::errors::DeaconError {
        FeatureError::Download {
            message: format!(
                "(!) Failed to fetch tarball for '{}' after attempting 1 possibilities.",
                feature.user_feature_id
            ),
        }
        .into()
    };

    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(token) = github_token.filter(|t| !t.is_empty() && token_allowed(uri)) {
        headers.push(("Authorization".to_string(), format!("Bearer {token}")));
    }

    info!("Fetching tarball at {uri}");
    let data = match http.get(uri, &headers).await {
        Ok(data) if !data.is_empty() => data,
        Ok(_) => {
            debug!("Did not receive a response from tarball download URI: {uri}");
            return Err(failure());
        }
        Err(e) => {
            warn!("Caught failure when fetching from URI '{uri}': {e}");
            return Err(failure());
        }
    };

    let digest_hex = crate::hex::lower_hex(Sha256::digest(&data));
    let computed = format!("sha256:{digest_hex}");
    if let Some(expected) = expected_integrity {
        if computed != expected {
            warn!(
                "Digest did not match for {uri}: the lockfile records {expected}, the download is {computed}."
            );
            return Err(failure());
        }
    }

    let cache = cache_dir.to_path_buf();
    let user_feature_id = feature.user_feature_id.clone();
    let feature_id = feature.id.clone();
    let staged_digest = digest_hex.clone();
    let staged = tokio::task::spawn_blocking(move || {
        stage_release_archive(
            &data,
            &staged_digest,
            &user_feature_id,
            &feature_id,
            CACHE_PREFIX,
            &cache,
        )
    })
    .await
    .map_err(|e| FeatureError::Extraction {
        message: format!("tarball extraction join error: {e}"),
    })??;

    match staged {
        Some((path, metadata)) => {
            debug!("Succeeded fetching {uri}");
            Ok(DownloadedFeature {
                path,
                metadata,
                digest: computed.clone(),
                manifest_digest: computed,
            })
        }
        None => {
            debug!("The tarball at {uri} did not extract");
            Err(failure())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature_ref::parse_direct_tarball_feature_id;
    use crate::oci::ReleaseHttpError;
    use bytes::Bytes;
    use std::sync::Mutex;

    /// One GET as the fake saw it: the URL and the headers sent.
    type Request = (String, Vec<(String, String)>);

    /// Serves one body for every GET and records what was asked.
    struct OneBody {
        body: Bytes,
        requests: Mutex<Vec<Request>>,
    }

    #[async_trait::async_trait]
    impl ReleaseHttp for OneBody {
        async fn get(
            &self,
            url: &str,
            headers: &[(String, String)],
        ) -> std::result::Result<Bytes, ReleaseHttpError> {
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), headers.to_vec()));
            Ok(self.body.clone())
        }
    }

    fn feature_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, content) in [
            (
                "./devcontainer-feature.json",
                &br#"{"id":"D","version":"2.0.0","dependsOn":{"ghcr.io/x/y/e":{}}}"#[..],
            ),
            ("./install.sh", &b"#!/bin/sh\necho hi\n"[..]),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, content).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn reference() -> DirectTarballFeatureRef {
        parse_direct_tarball_feature_id(
            "https://github.com/o/r/releases/download/0.0.2/devcontainer-feature-D.tgz",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn downloads_extracts_and_reports_the_archive_digest() {
        let tar = feature_tar();
        let expected = format!("sha256:{}", crate::hex::lower_hex(Sha256::digest(&tar)));
        let http = OneBody {
            body: Bytes::from(tar),
            requests: Mutex::default(),
        };
        let cache = tempfile::tempdir().unwrap();
        let feature = reference();
        let downloaded =
            fetch_direct_tarball_feature(&http, &feature, None, Some("tok"), cache.path())
                .await
                .unwrap();
        assert_eq!(downloaded.manifest_digest, expected);
        assert_eq!(downloaded.metadata.version.as_deref(), Some("2.0.0"));
        assert!(downloaded.metadata.depends_on.contains_key("ghcr.io/x/y/e"));
        assert!(downloaded.path.join("install.sh").is_file());
        let requests = http.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, feature.tarball_uri);
        assert_eq!(
            requests[0].1,
            vec![("Authorization".to_string(), "Bearer tok".to_string())]
        );
    }

    #[tokio::test]
    async fn a_lockfile_integrity_the_download_does_not_have_fails_the_feature() {
        let http = OneBody {
            body: Bytes::from(feature_tar()),
            requests: Mutex::default(),
        };
        let cache = tempfile::tempdir().unwrap();
        let pin = format!("sha256:{}", "1".repeat(64));
        let err = fetch_direct_tarball_feature(&http, &reference(), Some(&pin), None, cache.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Failed to fetch tarball for") && err.contains("1 possibilities"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn the_token_is_not_sent_to_another_host() {
        let http = OneBody {
            body: Bytes::from(feature_tar()),
            requests: Mutex::default(),
        };
        let cache = tempfile::tempdir().unwrap();
        let feature = parse_direct_tarball_feature_id(
            "https://github.com.example/devcontainer-feature-D.tgz",
        )
        .unwrap();
        fetch_direct_tarball_feature(&http, &feature, None, Some("tok"), cache.path())
            .await
            .unwrap();
        assert!(http.requests.lock().unwrap()[0].1.is_empty());
    }
}

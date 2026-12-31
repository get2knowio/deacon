//! The Compose override files `up` and `build` layer over a workspace's own Compose
//! files, persisted on disk the way the reference CLI persists them (#1080).
//!
//! The reference writes each override it generates into
//! `<persistedFolder>/docker-compose/` and passes it to Compose with `-f <path>`
//! (`spec-node/dockerCompose.ts`, `buildAndExtendDockerCompose` and
//! `writeFeaturesComposeOverrideFile`). `persistedFolder` is `--user-data-folder`, or
//! the CLI's temp cache folder when none is given (`devContainers.ts:153`,
//! `getCacheFolder`). Two kinds of file exist:
//!
//! - the BUILD override, `docker-compose.devcontainer.build-<ms>.yml`, which carries
//!   what deacon adds to the service's build (the Feature layer, the
//!   `devcontainer.metadata` label);
//! - the START override, `docker-compose.devcontainer.containerFeatures-<ms>-<uuid>.yml`,
//!   which carries what deacon adds to the service's container (mounts, environment,
//!   labels, the keep-alive entrypoint).
//!
//! Because both are passed by path, Compose records them in the primary container's
//! `com.docker.compose.project.config_files` label, and a later `up` that finds the
//! container stopped reads that label and reuses the two files instead of rendering
//! new ones ([`overrides_to_reuse`], the reference's `checkForPersistedFile`).

use std::path::{Path, PathBuf};

use tracing::{debug, info};

use crate::errors::{Result, StateError};

/// The file-name prefix of the build override.
pub const BUILD_OVERRIDE_PREFIX: &str = "docker-compose.devcontainer.build";

/// The file-name prefix of the start override.
pub const START_OVERRIDE_PREFIX: &str = "docker-compose.devcontainer.containerFeatures";

/// The label in which Compose records the files a project was composed from,
/// comma-separated, in the order they were given.
pub const LABEL_COMPOSE_CONFIG_FILES: &str = "com.docker.compose.project.config_files";

/// The name of the reference's temp cache folder (`getCacheFolder`), used when no
/// `--user-data-folder` is given. Scoped to the user the way deacon scopes every
/// stable name under the shared temp dir (#841).
const CACHE_FOLDER_PREFIX: &str = "devcontainercli";

/// The subfolder of the persisted folder the override files live in.
const COMPOSE_SUBFOLDER: &str = "docker-compose";

/// The subfolder of the persisted folder an `image:` service's Feature build uses
/// as its (empty) build context.
const EMPTY_CONTEXT_SUBFOLDER: &str = "empty-folder";

/// Where the override files of one invocation are persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideFolder {
    root: PathBuf,
    /// The root is the per-user folder under the shared temp dir, which must be
    /// checked as private before anything is written into it.
    shared_temp: bool,
}

impl OverrideFolder {
    /// `--user-data-folder` when given, else `<temp dir>/devcontainercli-<user>`.
    /// Resolved only; nothing is created until a file is written.
    pub fn for_user_data_folder(user_data_folder: Option<&Path>) -> Self {
        match user_data_folder {
            Some(folder) => Self {
                root: folder.to_path_buf(),
                shared_temp: false,
            },
            None => Self {
                root: crate::state::user_scoped_temp_dir(CACHE_FOLDER_PREFIX),
                shared_temp: true,
            },
        }
    }

    /// The directory the override files are written into:
    /// `<persisted folder>/docker-compose`.
    pub fn compose_dir(&self) -> PathBuf {
        self.root.join(COMPOSE_SUBFOLDER)
    }

    /// The empty build context an `image:` service extended with Features is built
    /// over: `<persisted folder>/empty-folder`, created if missing. The reference's
    /// `getEmptyContextFolder` (`spec-node/utils.ts`), which its build override names
    /// as `context:` when the service has no `build:` of its own (#1082).
    pub async fn empty_context_dir(&self) -> Result<PathBuf> {
        if self.shared_temp {
            crate::state::ensure_private_temp_dir(&self.root)?;
        }
        let dir = self.root.join(EMPTY_CONTEXT_SUBFOLDER);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|source| StateError::Io {
                path: dir.clone(),
                source,
            })?;
        Ok(dir)
    }

    /// Write a build override and return its path.
    pub async fn write_build_override(&self, content: &str) -> Result<PathBuf> {
        self.write(
            &override_file_name(BUILD_OVERRIDE_PREFIX, now_ms(), None),
            content,
        )
        .await
    }

    /// Write a start override and return its path.
    pub async fn write_start_override(&self, content: &str) -> Result<PathBuf> {
        let unique = random_uuid();
        self.write(
            &override_file_name(START_OVERRIDE_PREFIX, now_ms(), Some(&unique)),
            content,
        )
        .await
    }

    async fn write(&self, file_name: &str, content: &str) -> Result<PathBuf> {
        if self.shared_temp {
            crate::state::ensure_private_temp_dir(&self.root)?;
        }
        let dir = self.compose_dir();
        create_private_dir(&dir).await?;
        let path = dir.join(file_name);
        // Written beside its final name and renamed into place, so Compose (or a
        // reattach reading it later) never sees a half-written document.
        let staging = dir.join(format!(".{file_name}.{}.tmp", fastrand::u64(..)));
        write_private_file(&staging, content).await?;
        if let Err(source) = tokio::fs::rename(&staging, &path).await {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(StateError::Io {
                path: path.clone(),
                source,
            }
            .into());
        }
        debug!(path = %path.display(), "Wrote Compose override file");
        Ok(path)
    }
}

/// The start override carries the service's `environment:`, which can hold values
/// resolved from the host (`${localEnv:GH_TOKEN}`), so the folder and its files are
/// readable by their owner alone. The folder's NAME is the reference CLI's, and an
/// existing one may have been left at 0755 by it, or sit under a `--user-data-folder`
/// nothing else checks: the mode is set on the folder every time, not only on create.
async fn create_private_dir(dir: &Path) -> Result<()> {
    let io = |source| StateError::Io {
        path: dir.to_path_buf(),
        source,
    };
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir).await.map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(io)?;
    }
    Ok(())
}

/// A new file the owner alone can read (0600 on Unix), never one that existed.
async fn write_private_file(path: &Path, content: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;

    let io = |source| StateError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await.map_err(io)?;
    file.write_all(content.as_bytes()).await.map_err(io)?;
    file.flush().await.map_err(io)?;
    Ok(())
}

/// `<prefix>-<ms>.yml`, or `<prefix>-<ms>-<unique>.yml`: the reference names the
/// build override by timestamp alone and the start override by timestamp and a
/// random UUID.
pub fn override_file_name(prefix: &str, epoch_ms: u128, unique: Option<&str>) -> String {
    match unique {
        Some(unique) => format!("{prefix}-{epoch_ms}-{unique}.yml"),
        None => format!("{prefix}-{epoch_ms}.yml"),
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

/// A random version-4 UUID in its canonical hyphenated form, as `randomUUID()` gives.
fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    for byte in &mut bytes {
        *byte = fastrand::u8(..);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// What a container's `config_files` label says about one persisted override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistedOverride {
    /// The label names no file with the prefix.
    NotInLabel,
    /// The label names this file, and it no longer exists.
    Missing(PathBuf),
    /// The label names this file, and it exists.
    Present(PathBuf),
}

/// The first file in a `config_files` label value whose path contains `prefix`, as
/// the reference finds it (`files.find(f => f.indexOf(prefix) > -1)`).
pub fn override_in_config_files(config_files: &str, prefix: &str) -> Option<PathBuf> {
    config_files
        .split(',')
        .find(|file| file.contains(prefix))
        .map(PathBuf::from)
}

/// [`override_in_config_files`], then whether that file is still on disk: the
/// reference's `checkForPersistedFile`.
pub async fn check_persisted_override(config_files: &str, prefix: &str) -> PersistedOverride {
    let Some(file) = override_in_config_files(config_files, prefix) else {
        debug!("The container's Compose file set names no file prefixed with {prefix}");
        return PersistedOverride::NotInLabel;
    };
    let is_file = tokio::fs::metadata(&file)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false);
    if is_file {
        info!("Restoring {} from persisted storage", file.display());
        PersistedOverride::Present(file)
    } else {
        info!("Expected {} to exist, but it did not", file.display());
        PersistedOverride::Missing(file)
    }
}

/// The override files a reattach composes with, in order, or `None` when they must
/// be rendered again.
///
/// The reference's rule (`dockerCompose.ts`, `startContainer`): the start override is
/// always required, and the build override is required only when the label names
/// one — an `image:` service without Features was never given one.
pub fn overrides_to_reuse(
    build: &PersistedOverride,
    start: &PersistedOverride,
) -> Option<Vec<PathBuf>> {
    let PersistedOverride::Present(start) = start else {
        return None;
    };
    let mut files = Vec::with_capacity(2);
    match build {
        PersistedOverride::Present(build) => files.push(build.clone()),
        PersistedOverride::NotInLabel => {}
        PersistedOverride::Missing(_) => return None,
    }
    files.push(start.clone());
    Some(files)
}

/// [`check_persisted_override`] for both prefixes, then [`overrides_to_reuse`], over a
/// container's `config_files` label (absent when Compose did not create it).
pub async fn persisted_overrides_for_reattach(config_files: Option<&str>) -> Option<Vec<PathBuf>> {
    let config_files = config_files.unwrap_or_default();
    let build = check_persisted_override(config_files, BUILD_OVERRIDE_PREFIX).await;
    let start = check_persisted_override(config_files, START_OVERRIDE_PREFIX).await;
    overrides_to_reuse(&build, &start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn override_files_and_their_folder_are_private_even_under_an_open_folder() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        // What the reference CLI leaves behind: the same folder, at 0755.
        let compose = tmp.path().join("docker-compose");
        std::fs::create_dir(&compose).unwrap();
        std::fs::set_permissions(&compose, std::fs::Permissions::from_mode(0o755)).unwrap();

        let folder = OverrideFolder::for_user_data_folder(Some(tmp.path()));
        let start = folder.write_start_override("services: {}\n").await.unwrap();
        let build = folder.write_build_override("services: {}\n").await.unwrap();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&compose), 0o700);
        assert_eq!(mode(&start), 0o600);
        assert_eq!(mode(&build), 0o600);
    }

    #[test]
    fn file_names_follow_the_reference() {
        assert_eq!(
            override_file_name(BUILD_OVERRIDE_PREFIX, 1_700_000_000_123, None),
            "docker-compose.devcontainer.build-1700000000123.yml"
        );
        assert_eq!(
            override_file_name(START_OVERRIDE_PREFIX, 1_700_000_000_123, Some("abc")),
            "docker-compose.devcontainer.containerFeatures-1700000000123-abc.yml"
        );
    }

    #[test]
    fn random_uuid_is_a_version_4_uuid() {
        let uuid = random_uuid();
        let parts: Vec<&str> = uuid.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('4'), "the version nibble is 4");
        assert!(
            matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
            "the variant bits are 10"
        );
        assert_ne!(uuid, random_uuid());
    }

    /// The reference's `getEmptyContextFolder`: `<persistedFolder>/empty-folder`,
    /// beside (not inside) the `docker-compose` folder (#1082).
    #[tokio::test]
    async fn the_empty_context_is_the_references_empty_folder() {
        let data = tempfile::tempdir().unwrap();
        let folder = OverrideFolder::for_user_data_folder(Some(data.path()));
        let dir = folder.empty_context_dir().await.unwrap();
        assert_eq!(dir, data.path().join("empty-folder"));
        assert!(dir.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // Idempotent: a second build reuses the folder.
        assert_eq!(folder.empty_context_dir().await.unwrap(), dir);
    }

    #[test]
    fn the_folder_is_the_user_data_folder_when_given() {
        let folder = OverrideFolder::for_user_data_folder(Some(Path::new("/data")));
        assert_eq!(folder.compose_dir(), Path::new("/data/docker-compose"));
        let fallback = OverrideFolder::for_user_data_folder(None);
        assert!(
            fallback
                .compose_dir()
                .starts_with(std::env::temp_dir().join(""))
        );
        let name = fallback
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        assert!(name.starts_with(CACHE_FOLDER_PREFIX), "{name}");
    }

    const LABEL: &str = "/ws/.devcontainer/docker-compose.yml,\
/u/docker-compose/docker-compose.devcontainer.build-1.yml,\
/u/docker-compose/docker-compose.devcontainer.containerFeatures-2-x.yml";

    #[test]
    fn the_label_is_searched_by_prefix() {
        assert_eq!(
            override_in_config_files(LABEL, BUILD_OVERRIDE_PREFIX),
            Some(PathBuf::from(
                "/u/docker-compose/docker-compose.devcontainer.build-1.yml"
            ))
        );
        assert_eq!(
            override_in_config_files(LABEL, START_OVERRIDE_PREFIX),
            Some(PathBuf::from(
                "/u/docker-compose/docker-compose.devcontainer.containerFeatures-2-x.yml"
            ))
        );
        assert_eq!(
            override_in_config_files("/ws/docker-compose.yml,-", START_OVERRIDE_PREFIX),
            None
        );
        assert_eq!(override_in_config_files("", BUILD_OVERRIDE_PREFIX), None);
    }

    fn present(p: &str) -> PersistedOverride {
        PersistedOverride::Present(PathBuf::from(p))
    }

    fn missing(p: &str) -> PersistedOverride {
        PersistedOverride::Missing(PathBuf::from(p))
    }

    #[test]
    fn both_present_are_reused_build_first() {
        assert_eq!(
            overrides_to_reuse(&present("/b"), &present("/s")),
            Some(vec![PathBuf::from("/b"), PathBuf::from("/s")])
        );
    }

    #[test]
    fn a_start_file_alone_is_reused_when_the_label_names_no_build_file() {
        assert_eq!(
            overrides_to_reuse(&PersistedOverride::NotInLabel, &present("/s")),
            Some(vec![PathBuf::from("/s")])
        );
    }

    #[test]
    fn a_missing_file_named_by_the_label_means_render_again() {
        assert_eq!(overrides_to_reuse(&missing("/b"), &present("/s")), None);
        assert_eq!(overrides_to_reuse(&present("/b"), &missing("/s")), None);
        assert_eq!(
            overrides_to_reuse(&present("/b"), &PersistedOverride::NotInLabel),
            None
        );
        assert_eq!(
            overrides_to_reuse(
                &PersistedOverride::NotInLabel,
                &PersistedOverride::NotInLabel
            ),
            None
        );
    }

    #[tokio::test]
    async fn written_files_are_found_again_through_the_label() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = OverrideFolder::for_user_data_folder(Some(tmp.path()));
        let build = folder.write_build_override("services: {}\n").await.unwrap();
        let start = folder.write_start_override("services: {}\n").await.unwrap();
        assert_eq!(build.parent(), Some(folder.compose_dir().as_path()));
        let names: Vec<String> = std::fs::read_dir(folder.compose_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(std::fs::read_to_string(&start).unwrap(), "services: {}\n");

        let label = format!(
            "/ws/docker-compose.yml,{},{}",
            build.display(),
            start.display()
        );
        assert_eq!(
            persisted_overrides_for_reattach(Some(&label)).await,
            Some(vec![build.clone(), start.clone()])
        );

        std::fs::remove_file(&start).unwrap();
        assert_eq!(persisted_overrides_for_reattach(Some(&label)).await, None);
        assert_eq!(persisted_overrides_for_reattach(None).await, None);
    }
}

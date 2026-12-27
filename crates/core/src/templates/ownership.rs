//! File ownership for `templates apply` (#969).
//!
//! **What the reference does.** The reference CLI extracts a template's archive straight
//! into the target folder with `node-tar`'s `extract`, passing no ownership option. That
//! library's default is `preserveOwner = (process.getuid() === 0)`: run as root, every
//! extracted entry whose recorded uid/gid differs from the process's is `chown`ed to the
//! uid/gid recorded in the archive — the scaffolded files, the directories the archive
//! lists, and, because published templates carry a `./` entry, the target folder itself.
//! Run as any other user nothing is chowned and everything belongs to the invoking user.
//! Directories the archive does not list (parents `mkdir` creates on the way) are not
//! chowned, and neither is anything the archive's filter omitted.
//!
//! **What deacon does.** Default mode matches that, and warns every time it hands a path
//! to another account, because the account that owns the publisher's uid on this host can
//! then edit `devcontainer.json` — whose `initializeCommand` runs on the host. Strict mode
//! (`--strict` / `DEACON_STRICT`) keeps every file owned by the invoking user and copies no
//! ownership. See `SECURITY.md`.
//!
//! deacon extracts the archive into a shared cache and copies from there, so the owners
//! are read from the archive's headers at extraction time ([`TemplateOwnership::from_tar`])
//! and stored beside the cached tree; [`plan_ownership_changes`] then decides, purely, what
//! to chown, and [`apply_ownership_changes`] does it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::errors::{Result, TemplateError};

/// Files the reference always leaves out of an extraction, as EXACT archive paths
/// (`devcontainer-template.json` plus the `README.md` / `NOTES.md` it appends).
const REFERENCE_DEFAULT_OMITS: [&str; 3] = ["devcontainer-template.json", "README.md", "NOTES.md"];

/// The owner one archive entry records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveOwner {
    /// The entry's path as the reference's extraction filter sees it: `\` turned into
    /// `/` and ONE leading `./` dropped. A directory keeps its trailing `/`; the archive's
    /// own `./` entry — the target folder — is the empty string.
    pub path: String,
    /// Whether the entry is a directory.
    pub directory: bool,
    /// The uid recorded in the entry's header.
    pub uid: u32,
    /// The gid recorded in the entry's header.
    pub gid: u32,
}

/// Every owner a template archive records, in archive order. An entry whose header
/// records no readable uid/gid is left out: nothing is ever chowned for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateOwnership {
    /// One record per archive entry.
    pub entries: Vec<ArchiveOwner>,
}

impl TemplateOwnership {
    /// Read the owner of every entry in an (uncompressed) template archive.
    pub fn from_tar(layer: &[u8]) -> Result<Self> {
        let mut archive = tar::Archive::new(std::io::Cursor::new(layer));
        let entries = archive.entries().map_err(|e| TemplateError::Parsing {
            message: format!("cannot read the template archive: {e}"),
        })?;
        let mut owners = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| TemplateError::Parsing {
                message: format!("cannot read a template archive entry: {e}"),
            })?;
            let header = entry.header();
            let raw = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            // A header whose uid/gid field is blank or not a number records no owner;
            // `node-tar` reads it as `undefined` and never chowns that entry.
            let (Some(uid), Some(gid)) = (recorded_id(header.uid()), recorded_id(header.gid()))
            else {
                continue;
            };
            let directory = header.entry_type().is_dir();
            owners.push(ArchiveOwner {
                path: filter_path(&raw),
                directory,
                uid,
                gid,
            });
        }
        Ok(Self { entries: owners })
    }
}

/// A uid/gid header field as a number, or `None` when it records none.
fn recorded_id(field: std::io::Result<u64>) -> Option<u32> {
    field.ok().and_then(|v| u32::try_from(v).ok())
}

/// An archive path as the reference's filter compares it:
/// `y.replace(/\\/g, "/").replace(/^\.\//, "")`.
fn filter_path(raw: &str) -> String {
    let slashed = raw.replace('\\', "/");
    match slashed.strip_prefix("./") {
        Some(rest) => rest.to_string(),
        None => slashed,
    }
}

/// Whether the reference's extraction filter omits the archive path `path` (in
/// [`filter_path`] form): an exact entry from the default list or `--omit-paths`, or a
/// `dir/*` entry whose `dir/` prefix it starts with.
fn omitted_by_reference_filter(path: &str, omit_paths: &[String]) -> bool {
    if REFERENCE_DEFAULT_OMITS.contains(&path) {
        return true;
    }
    omit_paths
        .iter()
        .any(|entry| match entry.strip_suffix('*') {
            Some(prefix) if entry.ends_with("/*") => path.starts_with(prefix),
            _ => entry == path,
        })
}

/// The invoking process's real uid and gid — what `node-tar` compares against
/// (`process.getuid()` / `process.getgid()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessIds {
    pub uid: u32,
    pub gid: u32,
}

impl ProcessIds {
    /// This process's ids, or `None` where the platform has no uids (Windows), which the
    /// reference treats as "not root".
    pub fn current() -> Option<Self> {
        #[cfg(unix)]
        {
            Some(Self {
                uid: nix::unistd::getuid().as_raw(),
                gid: nix::unistd::getgid().as_raw(),
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// One path to hand to the owner its archive entry records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnershipChange {
    /// The path in the target folder.
    pub path: PathBuf,
    /// The archive entry's path, in [`ArchiveOwner::path`] form (`""` = the target folder).
    pub archive_path: String,
    pub uid: u32,
    pub gid: u32,
}

/// Decide which paths `templates apply` hands to the archive's owners.
///
/// Empty when `strict`, when the process is not root (or has no uid), and for every entry
/// whose recorded uid AND gid already equal the process's — `node-tar`'s own test. Otherwise:
///
/// - a FILE entry is chowned when deacon wrote it in this run (`written`, in
///   [`ArchiveOwner::path`] form) — a file deacon left in place is not touched;
/// - a DIRECTORY entry the reference's filter does not omit is chowned when it exists
///   under `target` as a real directory (`is_dir`; a symlink does not count), whether or
///   not deacon created it — the reference chowns a directory the archive lists even when
///   it was already there, the target folder (`./`) included.
///
/// Other entry kinds (symlinks, devices) are left alone: deacon does not reproduce them.
pub fn plan_ownership_changes(
    ownership: &TemplateOwnership,
    target: &Path,
    written: &HashSet<String>,
    omit_paths: &[String],
    process: Option<ProcessIds>,
    strict: bool,
    is_dir: impl Fn(&Path) -> bool,
) -> Vec<OwnershipChange> {
    let Some(process) = process else {
        return Vec::new();
    };
    if strict || process.uid != 0 {
        return Vec::new();
    }
    let mut changes = Vec::new();
    for entry in &ownership.entries {
        if entry.uid == process.uid && entry.gid == process.gid {
            continue;
        }
        let relative = entry.path.trim_end_matches('/');
        let path = if relative.is_empty() {
            target.to_path_buf()
        } else {
            target.join(relative)
        };
        let chown = if entry.directory {
            !omitted_by_reference_filter(&entry.path, omit_paths) && is_dir(&path)
        } else {
            written.contains(relative)
        };
        if chown {
            changes.push(OwnershipChange {
                path,
                archive_path: entry.path.clone(),
                uid: entry.uid,
                gid: entry.gid,
            });
        }
    }
    changes
}

/// Hand each path to its owner, without following symlinks (`lchown`).
///
/// A failure fails the run, as a failed `chown` fails the reference's extraction.
pub fn apply_ownership_changes(changes: &[OwnershipChange]) -> Result<()> {
    for change in changes {
        #[cfg(unix)]
        std::os::unix::fs::lchown(&change.path, Some(change.uid), Some(change.gid)).map_err(
            |e| TemplateError::Application {
                message: format!(
                    "cannot give {} to uid {} gid {}: {e}",
                    change.path.display(),
                    change.uid,
                    change.gid
                ),
            },
        )?;
        #[cfg(not(unix))]
        {
            // `plan_ownership_changes` plans nothing without a uid, so there is never
            // anything to do here.
            let _ = change;
        }
    }
    Ok(())
}

/// The one warning `templates apply` prints whenever it applied `changes` (none when the
/// list is empty): which uid/gid the files were given, why that matters, and the switch
/// that keeps them the invoking user's.
pub fn ownership_warning(changes: &[OwnershipChange], target: &Path) -> Option<String> {
    if changes.is_empty() {
        return None;
    }
    // Distinct owners in first-seen order, with how many paths each received.
    let mut owners: Vec<((u32, u32), usize)> = Vec::new();
    for change in changes {
        match owners
            .iter_mut()
            .find(|(ids, _)| *ids == (change.uid, change.gid))
        {
            Some((_, count)) => *count += 1,
            None => owners.push(((change.uid, change.gid), 1)),
        }
    }
    let given = owners
        .iter()
        .map(|((uid, gid), count)| {
            let noun = if *count == 1 { "path" } else { "paths" };
            format!("uid {uid} gid {gid} ({count} {noun})")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let folder = if changes.iter().any(|c| c.archive_path.is_empty()) {
        format!(", including the target folder {}", target.display())
    } else {
        String::new()
    };
    let uids = owners
        .iter()
        .map(|((uid, _), _)| uid.to_string())
        .collect::<Vec<_>>();
    let uids = dedup_join(&uids);
    Some(format!(
        "templates apply ran as root, so the applied files were given the owner recorded in \
         the template archive, as the reference CLI does: {given}{folder}. Any host account \
         with uid {uids} can now edit the applied devcontainer.json, whose initializeCommand \
         runs on this host. Use --strict (or DEACON_STRICT=1) to keep the files owned by the \
         invoking user."
    ))
}

/// `a`, `a or b`, `a, b or c` over the distinct values, in order.
fn dedup_join(values: &[String]) -> String {
    let mut distinct: Vec<&str> = Vec::new();
    for v in values {
        if !distinct.contains(&v.as_str()) {
            distinct.push(v);
        }
    }
    match distinct.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_string(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(path: &str, directory: bool, uid: u32, gid: u32) -> ArchiveOwner {
        ArchiveOwner {
            path: path.to_string(),
            directory,
            uid,
            gid,
        }
    }

    /// The shape `ghcr.io/devcontainers/templates/alpine:3` was measured to have.
    fn alpine_like() -> TemplateOwnership {
        TemplateOwnership {
            entries: vec![
                owner("", true, 1001, 1001),
                owner(".devcontainer/", true, 1001, 1001),
                owner(".github/", true, 1001, 1001),
                owner("NOTES.md", false, 1001, 1001),
                owner("README.md", false, 1001, 1001),
                owner("devcontainer-template.json", false, 1001, 1001),
                owner(".devcontainer/devcontainer.json", false, 1001, 1001),
                owner(".github/dependabot.yml", false, 1001, 1001),
            ],
        }
    }

    fn written(paths: &[&str]) -> HashSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    const ROOT: Option<ProcessIds> = Some(ProcessIds { uid: 0, gid: 0 });

    fn plan(
        ownership: &TemplateOwnership,
        written_paths: &[&str],
        omit: &[&str],
        process: Option<ProcessIds>,
        strict: bool,
    ) -> Vec<String> {
        let omit: Vec<String> = omit.iter().map(|s| s.to_string()).collect();
        plan_ownership_changes(
            ownership,
            Path::new("/ws"),
            &written(written_paths),
            &omit,
            process,
            strict,
            |_| true,
        )
        .into_iter()
        .map(|c| format!("{}={}:{}", c.archive_path, c.uid, c.gid))
        .collect()
    }

    #[test]
    fn root_default_mode_matches_the_reference() {
        let got = plan(
            &alpine_like(),
            &[".devcontainer/devcontainer.json", ".github/dependabot.yml"],
            &[],
            ROOT,
            false,
        );
        assert_eq!(
            got,
            vec![
                "=1001:1001",
                ".devcontainer/=1001:1001",
                ".github/=1001:1001",
                ".devcontainer/devcontainer.json=1001:1001",
                ".github/dependabot.yml=1001:1001",
            ]
        );
    }

    #[test]
    fn strict_mode_chowns_nothing() {
        let got = plan(
            &alpine_like(),
            &[".devcontainer/devcontainer.json"],
            &[],
            ROOT,
            true,
        );
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn non_root_chowns_nothing_in_either_mode() {
        let user = Some(ProcessIds {
            uid: 1000,
            gid: 1000,
        });
        for strict in [false, true] {
            let got = plan(
                &alpine_like(),
                &[".devcontainer/devcontainer.json"],
                &[],
                user,
                strict,
            );
            assert!(got.is_empty(), "strict={strict}: {got:?}");
        }
        // No uid at all (Windows) is "not root".
        assert!(
            plan(
                &alpine_like(),
                &[".devcontainer/devcontainer.json"],
                &[],
                None,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn an_archive_owned_by_the_invoking_user_needs_nothing() {
        let mut ownership = alpine_like();
        for e in &mut ownership.entries {
            e.uid = 0;
            e.gid = 0;
        }
        assert!(
            plan(
                &ownership,
                &[".devcontainer/devcontainer.json"],
                &[],
                ROOT,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn only_a_differing_uid_or_gid_is_chowned() {
        let ownership = TemplateOwnership {
            entries: vec![
                owner("same", false, 0, 0),
                owner("gid-only", false, 0, 50),
                owner("uid-only", false, 7, 0),
            ],
        };
        let got = plan(
            &ownership,
            &["same", "gid-only", "uid-only"],
            &[],
            ROOT,
            false,
        );
        assert_eq!(got, vec!["gid-only=0:50", "uid-only=7:0"]);
    }

    #[test]
    fn a_file_deacon_did_not_write_is_left_alone() {
        let got = plan(
            &alpine_like(),
            &[".github/dependabot.yml"],
            &[],
            ROOT,
            false,
        );
        assert!(
            !got.iter()
                .any(|c| c.starts_with(".devcontainer/devcontainer.json"))
        );
        assert!(got.contains(&".github/dependabot.yml=1001:1001".to_string()));
    }

    #[test]
    fn an_omitted_directory_is_not_chowned() {
        let got = plan(
            &alpine_like(),
            &[".devcontainer/devcontainer.json"],
            &[".github/*"],
            ROOT,
            false,
        );
        assert!(!got.iter().any(|c| c.starts_with(".github/")), "{got:?}");
        // An exact omit of the directory name does not match the `dir/` archive path.
        let got = plan(
            &alpine_like(),
            &[".devcontainer/devcontainer.json"],
            &[".github"],
            ROOT,
            false,
        );
        assert!(got.contains(&".github/=1001:1001".to_string()), "{got:?}");
    }

    #[test]
    fn a_directory_that_does_not_exist_or_is_a_symlink_is_skipped() {
        let changes = plan_ownership_changes(
            &alpine_like(),
            Path::new("/ws"),
            &HashSet::new(),
            &[],
            ROOT,
            false,
            |p| p == Path::new("/ws"),
        );
        let paths: Vec<_> = changes.iter().map(|c| c.archive_path.as_str()).collect();
        assert_eq!(paths, vec![""]);
    }

    #[test]
    fn filter_path_drops_one_leading_dot_slash() {
        assert_eq!(filter_path("./"), "");
        assert_eq!(filter_path("./a/b"), "a/b");
        assert_eq!(filter_path("././a"), "./a");
        assert_eq!(filter_path("a\\b"), "a/b");
        assert_eq!(filter_path(".github/"), ".github/");
    }

    #[test]
    fn from_tar_reads_each_entry_owner() {
        let mut builder = tar::Builder::new(Vec::new());
        let mut dir = tar::Header::new_gnu();
        dir.set_entry_type(tar::EntryType::Directory);
        dir.set_path("./").unwrap();
        dir.set_size(0);
        dir.set_mode(0o755);
        dir.set_uid(4242);
        dir.set_gid(4343);
        dir.set_cksum();
        builder.append(&dir, std::io::empty()).unwrap();
        let mut file = tar::Header::new_gnu();
        file.set_path("./.devcontainer/devcontainer.json").unwrap();
        file.set_size(2);
        file.set_mode(0o644);
        file.set_uid(1001);
        file.set_gid(1002);
        file.set_cksum();
        builder.append(&file, &b"{}"[..]).unwrap();
        let bytes = builder.into_inner().unwrap();

        let ownership = TemplateOwnership::from_tar(&bytes).unwrap();
        assert_eq!(
            ownership.entries,
            vec![
                owner("", true, 4242, 4343),
                owner(".devcontainer/devcontainer.json", false, 1001, 1002),
            ]
        );
    }

    #[test]
    fn an_entry_recording_no_owner_is_never_chowned() {
        // A fresh GNU header leaves the uid/gid fields blank, as some packers do.
        let mut builder = tar::Builder::new(Vec::new());
        let mut file = tar::Header::new_gnu();
        file.set_path("devcontainer-template.json").unwrap();
        file.set_size(2);
        file.set_mode(0o644);
        file.set_cksum();
        builder.append(&file, &b"{}"[..]).unwrap();
        let bytes = builder.into_inner().unwrap();
        assert_eq!(
            TemplateOwnership::from_tar(&bytes).unwrap(),
            TemplateOwnership::default()
        );
    }

    #[test]
    fn warning_names_the_owner_the_risk_and_strict() {
        let changes = vec![
            OwnershipChange {
                path: PathBuf::from("/ws"),
                archive_path: String::new(),
                uid: 1001,
                gid: 1001,
            },
            OwnershipChange {
                path: PathBuf::from("/ws/.devcontainer/devcontainer.json"),
                archive_path: ".devcontainer/devcontainer.json".into(),
                uid: 1001,
                gid: 1001,
            },
        ];
        let text = ownership_warning(&changes, Path::new("/ws")).unwrap();
        assert_eq!(
            text,
            "templates apply ran as root, so the applied files were given the owner recorded \
             in the template archive, as the reference CLI does: uid 1001 gid 1001 (2 paths), \
             including the target folder /ws. Any host account with uid 1001 can now edit the \
             applied devcontainer.json, whose initializeCommand runs on this host. Use --strict \
             (or DEACON_STRICT=1) to keep the files owned by the invoking user."
        );
        assert_eq!(ownership_warning(&[], Path::new("/ws")), None);
    }

    #[test]
    fn warning_lists_every_distinct_owner() {
        let change = |uid, gid| OwnershipChange {
            path: PathBuf::from("/ws/x"),
            archive_path: "x".into(),
            uid,
            gid,
        };
        let text = ownership_warning(
            &[change(1001, 1001), change(1002, 50), change(1001, 1001)],
            Path::new("/ws"),
        )
        .unwrap();
        assert!(
            text.contains("uid 1001 gid 1001 (2 paths), uid 1002 gid 50 (1 path)."),
            "{text}"
        );
        assert!(text.contains("with uid 1001 or 1002 can"), "{text}");
        assert!(!text.contains("target folder"), "{text}");
    }
}

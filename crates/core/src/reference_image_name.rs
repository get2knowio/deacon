//! The reference CLI's per-workspace image name, `vsc-<folder>-<sha256>`.
//!
//! The reference names the images it builds for a workspace after the workspace itself:
//! `getFolderImageName` (`spec-node/utils.ts`, the minified `Qs` in
//! `dist/spec-node/devContainersSpecCLI.js` at oracle 0.93.0) is
//!
//! ```text
//! toDockerImageName(`vsc-${path.basename(cwd)}-${sha256hex(cwd)}`)
//! ```
//!
//! where `cwd` is `path.resolve(process.cwd(), --workspace-folder)` (or the process's own
//! cwd when the flag is absent). deacon adopts that name for exactly one image: the
//! Feature-extended image of a Compose `image:` service, where the reference's generated
//! override writes `image: vsc-<folder>-<hash>` with no suffix and no tag. Sharing it is
//! what lets the reference reuse a stopped container deacon created for such a service
//! (#265): on reuse it re-derives this name and `docker inspect`s it, so an image named
//! anything else reads as missing and it tries to `docker pull` a local-only name.
//!
//! # Which spelling of the path is hashed
//!
//! The path as [`absolutize`](crate::workspace::absolutize) spells it — absolute, `.`/`..`
//! collapsed lexically, repeated and trailing separators dropped, symlinks NOT resolved —
//! which is what node's `path.resolve` produces. MEASURED against the reference at 0.93.0:
//! `./ws/`, `ws/../ws` and `<dir>//ws` all hash as `<dir>/ws`, and a symlink hashes as the
//! link's own path, not its target.
//!
//! It is deliberately NOT [`label_path::for_path`](crate::label_path::for_path). That one
//! lowercases a Windows drive letter because the reference's
//! `normalizeDevContainerLabelPath` does, but that normalization is applied to label values
//! only; this hash is taken over `path.resolve`'s output, which keeps the drive letter as
//! the user typed it (`C:\ws` and `c:\ws` name two different images in the reference).

use std::path::Path;

use sha2::{Digest, Sha256};

/// The reference's image name for the workspace at `workspace_folder`:
/// `vsc-<basename>-<sha256 of the absolutized path>`, passed through
/// [`sanitize_image_name`]. No tag, so the runtime reads it as `:latest`.
///
/// ```
/// use deacon_core::reference_image_name::workspace_image_name;
/// use std::path::Path;
///
/// let name = workspace_image_name(Path::new("/home/me/My Project"));
/// assert!(name.starts_with("vsc-myproject-"));
/// assert_eq!(name.len(), "vsc-myproject-".len() + 64);
/// ```
pub fn workspace_image_name(workspace_folder: &Path) -> String {
    let resolved = crate::workspace::absolutize(workspace_folder);
    let path = resolved.to_string_lossy();
    let basename = resolved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let hash = crate::hex::lower_hex(Sha256::digest(path.as_bytes()));
    sanitize_image_name(&format!("vsc-{basename}-{hash}"))
}

/// A port of the reference's `toDockerImageName`:
///
/// ```text
/// name.toLowerCase()
///     .replace(/[^a-z0-9\._-]+/g, '')
///     .replace(/(\.[\._-]|_[\.-]|__[\._-]|-+[\._])[\._-]*/g, (_, a) => a.substr(0, a.length - 1))
/// ```
///
/// Lowercase, drop everything outside `[a-z0-9._-]`, then collapse a run of separators
/// that Docker would reject into the run's leading part. The second pass is reproduced
/// match-for-match, alternation order included, rather than approximated.
pub fn sanitize_image_name(name: &str) -> String {
    // JS `toLowerCase` lowercases non-ASCII too, but every non-ASCII character is removed
    // by the filter that follows, so ASCII lowercasing gives the same result.
    let kept: Vec<u8> = name
        .bytes()
        .map(|b| b.to_ascii_lowercase())
        .filter(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        .collect();

    let is_sep = |b: u8| matches!(b, b'.' | b'_' | b'-');
    let at = |i: usize| kept.get(i).copied();
    let mut out = Vec::with_capacity(kept.len());
    let mut i = 0;
    while i < kept.len() {
        // Length of the capture group matched at `i`, trying the alternatives in order.
        let group = match kept[i] {
            b'.' if at(i + 1).is_some_and(is_sep) => Some(2),
            b'_' if matches!(at(i + 1), Some(b'.' | b'-')) => Some(2),
            b'_' if at(i + 1) == Some(b'_') && at(i + 2).is_some_and(is_sep) => Some(3),
            b'-' => {
                // `-+` is greedy, and backtracking cannot help: a shorter run is followed
                // by another `-`, which `[\._]` rejects.
                let run = kept[i..].iter().take_while(|&&b| b == b'-').count();
                matches!(at(i + run), Some(b'.' | b'_')).then_some(run + 1)
            }
            _ => None,
        };
        match group {
            Some(len) => {
                out.extend_from_slice(&kept[i..i + len - 1]);
                let mut end = i + len;
                while at(end).is_some_and(is_sep) {
                    end += 1;
                }
                i = end;
            }
            None => {
                out.push(kept[i]);
                i += 1;
            }
        }
    }
    // Only ASCII bytes survive the filter.
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every expectation here was MEASURED by evaluating the reference's own
    /// `toDockerImageName` (`U6`, extracted verbatim from the oracle 0.93.0 bundle) over
    /// the input, not derived from the port.
    #[test]
    fn sanitize_matches_the_reference_function() {
        for (input, expected) in [
            ("vsc-MixedCase_WS-abc", "vsc-mixedcase_ws-abc"),
            ("vsc-with space-abc", "vsc-withspace-abc"),
            ("vsc-ünïcode-ws-abc", "vsc-ncode-ws-abc"),
            ("vsc-a._b--.c__x-abc", "vsc-a.b--c__x-abc"),
            ("vsc-a..b-abc", "vsc-a.b-abc"),
            ("vsc-a_.-_b-abc", "vsc-a_b-abc"),
            ("vsc-a__.b-abc", "vsc-a__b-abc"),
            ("vsc-a___b-abc", "vsc-a__b-abc"),
            ("vsc-a__b-abc", "vsc-a__b-abc"),
            ("vsc-.hidden-abc", "vsc-hidden-abc"),
            ("vsc---_x-abc", "vsc---x-abc"),
            ("vsc---abc", "vsc---abc"),
            ("vsc--abc", "vsc--abc"),
            ("vsc-a.-b-abc", "vsc-a.b-abc"),
            ("vsc-x_-y-abc", "vsc-x_y-abc"),
            ("vsc-ws.-abc", "vsc-ws.abc"),
            ("vsc-ws_-abc", "vsc-ws_abc"),
            ("VSC-Ä$%&()[]{}!-abc", "vsc--abc"),
            ("vsc-a-_-_.b-abc", "vsc-a-b-abc"),
            ("vsc-__-abc", "vsc-abc"),
            ("vsc-_._-abc", "vsc-abc"),
        ] {
            assert_eq!(sanitize_image_name(input), expected, "input: {input:?}");
        }
    }

    /// The whole name, MEASURED by evaluating the reference's own `getFolderImageName`
    /// (`Qs`) over `path.resolve(<input>)`. The same rule produced the images a real
    /// `devcontainer up` built for a Compose `image:` service with a Feature under
    /// mixed-case, space, unicode and separator-run workspace names.
    #[cfg(unix)]
    #[test]
    fn workspace_image_name_matches_the_reference() {
        for (path, expected) in [
            (
                "/workspaces/MixedCase_WS",
                "vsc-mixedcase_ws-d03b30257f9d3f41d22c695f28b50c8216edd40bce0244975e5276a1d69e72b2",
            ),
            (
                "/workspaces/with space",
                "vsc-withspace-045ac7e7b3de1c03d8e289fad13df7aabfc705c6fb3aecd8defc06b977b6275f",
            ),
            (
                "/workspaces/ünïcode-ws",
                "vsc-ncode-ws-55d9762a89084febd566d8b18f83dc9837483fdb09464c504ee5e205b4359953",
            ),
            (
                "/workspaces/a._b--.c__x",
                "vsc-a.b--c__x-949fab3229c75feb32847142776790f9c924a45501a657b0737ffb012f65722a",
            ),
            // `path.resolve` spellings of the first: trailing and doubled separators and a
            // `..` segment all hash as the plain path.
            (
                "/workspaces/MixedCase_WS/",
                "vsc-mixedcase_ws-d03b30257f9d3f41d22c695f28b50c8216edd40bce0244975e5276a1d69e72b2",
            ),
            (
                "/workspaces//MixedCase_WS",
                "vsc-mixedcase_ws-d03b30257f9d3f41d22c695f28b50c8216edd40bce0244975e5276a1d69e72b2",
            ),
            (
                "/workspaces/x/../MixedCase_WS",
                "vsc-mixedcase_ws-d03b30257f9d3f41d22c695f28b50c8216edd40bce0244975e5276a1d69e72b2",
            ),
            // No basename at all.
            (
                "/",
                "vsc--8a5edab282632443219e051e4ade2d1d5bbc671c781051bf1437897cbdfea0f1",
            ),
            // Case is folded in the visible half and hashed as given.
            (
                "/ws/Proj",
                "vsc-proj-9bff5dd89e41c70bbd5df14f07444023d5e1b7d0dbbb909553653606efb084bc",
            ),
            (
                "/ws/proj",
                "vsc-proj-9a15827fa2b2bc8f2324fd29529bcd2774a116114e435b5dcde3908fae04dc34",
            ),
        ] {
            assert_eq!(workspace_image_name(Path::new(path)), expected, "{path}");
        }
    }

    /// Windows: `path.win32.resolve` turns `/` into `\` and drops a trailing separator but
    /// KEEPS the drive letter's case, so the hash is NOT taken over the label spelling
    /// (`label_path` lowercases the drive). Expected hashes computed with node over
    /// `path.win32.resolve(<input>)`.
    #[cfg(windows)]
    #[test]
    fn workspace_image_name_matches_the_reference_on_windows() {
        for (path, expected) in [
            (
                "C:/Users/Me/WS",
                "vsc-ws-c78c5ad23cd76806bdac24e06b241068c6be0a69be016bef450741bdede24f15",
            ),
            (
                r"c:\Users\Me\WS\",
                "vsc-ws-0948383a43be3662bc05fc9c3275f6d2bb4711eccb54a7e88fd1855c06c6b573",
            ),
            (
                r"C:\a\..\WS",
                "vsc-ws-2f67f5bfdee985a07625bdc6617f4066a5d1b99bc085ee0a3c509b51e64c485d",
            ),
        ] {
            assert_eq!(workspace_image_name(Path::new(path)), expected, "{path}");
        }
    }

    /// A relative workspace is resolved against the current directory before hashing,
    /// as `path.resolve(process.cwd(), …)` does.
    #[test]
    fn workspace_image_name_absolutizes_a_relative_path() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            workspace_image_name(Path::new("some-ws")),
            workspace_image_name(&cwd.join("some-ws"))
        );
    }
}

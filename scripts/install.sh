#!/usr/bin/env bash
#
# Deacon installer script
#
# Usage:
#   curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash
#
#   # Install the latest pre-release (e.g. an -rc.N build):
#   curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash -s -- --prerelease
#
# Flags:
#   --prerelease        - Install the latest release including pre-releases
#                         (otherwise only stable releases are considered)
#
# Environment variables:
#   DEACON_VERSION      - Version to install (e.g., "0.1.4" or "v0.1.4"), defaults to latest
#   DEACON_PRERELEASE   - Set to "true" for the same effect as --prerelease
#   DEACON_INSTALL_DIR  - Installation directory, defaults to ~/.local/bin or /usr/local/bin
#   DEACON_FORCE        - Set to "true" to overwrite existing installation without prompt
#   DEACON_NO_MODIFY_PATH - Set to "true" to skip PATH modification suggestions
#   DEACON_REQUIRE_ATTESTATION - Attestations are REQUIRED by default:
#                         `gh attestation verify` must succeed for the archive
#                         against get2knowio/deacon/.github/workflows/release.yml
#                         (its SLSA build provenance and, for releases that
#                         carry one, i.e. those with SHA256SUMS.sigstore.json,
#                         its SPDX SBOM attestation), or nothing is installed.
#                         A missing gh stops the install too. Set to "false" to check only
#                         when gh is present and warn on failure. "true" wins
#                         over DEACON_SKIP_ATTESTATION.
#   DEACON_SKIP_ATTESTATION - Set to "true" to skip the attestation checks and
#                         install on the checksum alone, with a warning.
#                         Checksum verification still always runs.
#   DEACON_REQUIRE_SIGNATURE - Set to "true" to fail the install unless
#                         `cosign verify-blob` verifies SHA256SUMS against its
#                         Sigstore bundle (SHA256SUMS.sigstore.json), signed by
#                         get2knowio/deacon/.github/workflows/release.yml
#   DEACON_SKIP_SIGNATURE - Set to "true" to skip the optional signature check.
#                         Ignored when DEACON_REQUIRE_SIGNATURE=true.
#                         Checksum verification still always runs.
#
# Checksum verification is mandatory. If neither sha256sum nor shasum is
# available, the installer exits non-zero and does not install a binary.
#
# This installer does not remove the macOS quarantine attribute.
#
# Supported platforms:
#   - Linux (x86_64, aarch64) - glibc and musl
#   - macOS (x86_64, aarch64/Apple Silicon)
#   - Windows (x86_64, aarch64) via Git Bash/MSYS2/Cygwin
#
# DEACON_FIXTURE_ROOT and DEACON_TEST_FAILPOINT are reserved for hermetic
# tests. They are not a supported install mode.

set -euo pipefail

# Colors for output (disabled if not a terminal)
if [[ -t 1 ]]; then
    RED='\033[0;31m'
    GREEN='\033[0;32m'
    YELLOW='\033[0;33m'
    BLUE='\033[0;34m'
    BOLD='\033[1m'
    NC='\033[0m' # No Color
else
    RED=''
    GREEN=''
    YELLOW=''
    BLUE=''
    BOLD=''
    NC=''
fi

GITHUB_REPO="get2knowio/deacon"
# gh attestation verify --repo alone accepts any workflow in the repository.
# Pin the releasing workflow. Measured against the v0.5.0 linux-gnu archive:
# this value verifies, and .github/workflows/ci.yml does not.
SIGNER_WORKFLOW="${GITHUB_REPO}/.github/workflows/release.yml"
# Keyless Sigstore signature on SHA256SUMS: the certificate names the workflow
# run that signed it. A tag push signs at refs/tags/<version>; a
# workflow_dispatch rebuild runs the workflow from the default branch.
SIGSTORE_OIDC_ISSUER="https://token.actions.githubusercontent.com"
SIGNING_DEFAULT_BRANCH="main"
CHECKSUMS_BUNDLE="SHA256SUMS.sigstore.json"
# The predicate type of the per-archive SBOM attestation (actions/attest-sbom
# over the archive, with the published sbom-*.spdx.json as its predicate).
SBOM_PREDICATE_TYPE="https://spdx.dev/Document/v2.3"
BINARY_NAME="deacon"

info() {
    echo -e "${BLUE}info:${NC} $*"
}

warn() {
    echo -e "${YELLOW}warn:${NC} $*" >&2
}

error() {
    echo -e "${RED}error:${NC} $*" >&2
}

success() {
    echo -e "${GREEN}success:${NC} $*"
}

# Check if a command exists
has_cmd() {
    command -v "$1" >/dev/null 2>&1
}

# True only when a controlling terminal can actually be opened. `[[ -r /dev/tty ]]`
# is not that test: the device node exists and is readable on every Unix system,
# including a CI job or `docker run` with no controlling terminal, where opening it
# fails with ENXIO. Opening it in a subshell is the real check.
have_tty() {
    ( : </dev/tty ) 2>/dev/null
}

# Detect the operating system
detect_os() {
    local os
    os="$(uname -s)"
    case "$os" in
        Linux*)  echo "linux" ;;
        Darwin*) echo "macos" ;;
        MINGW*|MSYS*|CYGWIN*) echo "windows" ;;
        *)
            error "Unsupported operating system: $os"
            error "Supported targets: Linux (x86_64, aarch64), macOS (x86_64, aarch64), Windows (x86_64, aarch64)."
            exit 1
            ;;
    esac
}

# Detect the CPU architecture
detect_arch() {
    local arch
    arch="$(uname -m)"
    case "$arch" in
        x86_64|amd64)  echo "x86_64" ;;
        aarch64|arm64) echo "aarch64" ;;
        *)
            error "Unsupported architecture: $arch"
            error "Supported targets: Linux (x86_64, aarch64), macOS (x86_64, aarch64), Windows (x86_64, aarch64)."
            exit 1
            ;;
    esac
}

# Detect if running on musl libc (Linux only)
detect_libc() {
    if [[ "$(detect_os)" != "linux" ]]; then
        echo "gnu"
        return
    fi

    # Check if ldd exists and inspect its output
    if has_cmd ldd; then
        if ldd --version 2>&1 | grep -qi musl; then
            echo "musl"
            return
        fi
    fi

    # Check for musl-based systems via /lib
    if [[ -f /lib/ld-musl-x86_64.so.1 ]] || [[ -f /lib/ld-musl-aarch64.so.1 ]]; then
        echo "musl"
        return
    fi

    # Default to glibc
    echo "gnu"
}

# Map OS/arch/libc to release target triple
get_target() {
    local os="$1"
    local arch="$2"
    local libc="$3"

    case "$os" in
        linux)
            echo "${arch}-unknown-linux-${libc}"
            ;;
        macos)
            echo "${arch}-apple-darwin"
            ;;
        windows)
            echo "${arch}-pc-windows-msvc"
            ;;
    esac
}

# Get the archive extension for the platform
get_archive_ext() {
    local os="$1"
    case "$os" in
        windows) echo "zip" ;;
        *)       echo "tar.gz" ;;
    esac
}

# Get the latest release version from GitHub
get_latest_version() {
    local url="https://api.github.com/repos/${GITHUB_REPO}/releases/latest"
    local version

    if [[ -n "${DEACON_FIXTURE_ROOT:-}" ]]; then
        if [[ ! -s "${DEACON_FIXTURE_ROOT}/latest_tag" ]]; then
            error "Fixture latest_tag is missing under DEACON_FIXTURE_ROOT"
            exit 1
        fi
        tr -d '[:space:]' <"${DEACON_FIXTURE_ROOT}/latest_tag"
        return
    fi

    if has_cmd curl; then
        version=$(curl -fsSL "$url" | grep '"tag_name"' | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/')
    elif has_cmd wget; then
        version=$(wget -qO- "$url" | grep '"tag_name"' | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/')
    else
        error "Neither curl nor wget found. Please install one of them."
        exit 1
    fi

    if [[ -z "$version" ]]; then
        error "Failed to fetch latest version from GitHub"
        exit 1
    fi

    echo "$version"
}

# Get the newest release version from GitHub, including pre-releases.
# The /releases list is newest-first, so the first tag_name is the most
# recent release (stable or pre-release).
get_latest_prerelease() {
    local url="https://api.github.com/repos/${GITHUB_REPO}/releases?per_page=10"
    local version

    if [[ -n "${DEACON_FIXTURE_ROOT:-}" ]]; then
        if [[ ! -s "${DEACON_FIXTURE_ROOT}/prerelease_tag" ]]; then
            error "Fixture prerelease_tag is missing under DEACON_FIXTURE_ROOT"
            exit 1
        fi
        tr -d '[:space:]' <"${DEACON_FIXTURE_ROOT}/prerelease_tag"
        return
    fi

    if has_cmd curl; then
        version=$(curl -fsSL "$url" | grep '"tag_name"' | head -n1 | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/')
    elif has_cmd wget; then
        version=$(wget -qO- "$url" | grep '"tag_name"' | head -n1 | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/')
    else
        error "Neither curl nor wget found. Please install one of them."
        exit 1
    fi

    if [[ -z "$version" ]]; then
        error "Failed to fetch latest pre-release version from GitHub"
        exit 1
    fi

    echo "$version"
}

# Download a file
download() {
    local url="$1"
    local output="$2"

    if [[ -n "${DEACON_FIXTURE_ROOT:-}" ]]; then
        local base src
        base=$(basename "$url")
        src="${DEACON_FIXTURE_ROOT}/assets/${base}"
        if [[ ! -f "$src" ]]; then
            error "Fixture asset not found: $src"
            exit 1
        fi
        cp "$src" "$output"
        return
    fi

    info "Downloading: $url"

    if has_cmd curl; then
        curl -fsSL "$url" -o "$output"
    elif has_cmd wget; then
        wget -q "$url" -O "$output"
    else
        error "Neither curl nor wget found. Please install one of them."
        exit 1
    fi
}

# Select the checksum line whose filename is exactly archive_name.
# Prints the 64-hex digest. Rejects missing, ambiguous, and malformed lines.
# A longer name that merely contains archive_name is not a match.
lookup_expected_checksum() {
    local archive_name="$1"
    local sums_file="$2"
    local line hash name matches=0 found=""

    if [[ ! -f "$sums_file" ]]; then
        error "Checksum file not found: $sums_file"
        return 1
    fi

    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%$'\r'}"
        [[ -z "$line" || "${line:0:1}" == "#" ]] && continue
        hash=$(printf '%s\n' "$line" | awk '{ print $1 }')
        name=$(printf '%s\n' "$line" | awk '{ print $2 }')
        name="${name#\*}"
        name="${name%$'\r'}"
        if [[ "$name" == "$archive_name" ]]; then
            matches=$((matches + 1))
            found="$hash"
        fi
    done <"$sums_file"

    if [[ "$matches" -eq 0 ]]; then
        error "Could not find checksum for $archive_name in $(basename "$sums_file")"
        return 1
    fi
    if [[ "$matches" -ne 1 ]]; then
        error "Ambiguous checksum for $archive_name (${matches} matching lines)"
        return 1
    fi
    if [[ ! "$found" =~ ^[0-9a-fA-F]{64}$ ]]; then
        error "Malformed checksum for $archive_name"
        return 1
    fi
    printf '%s\n' "$found" | tr '[:upper:]' '[:lower:]'
}

# Verify SHA256 checksum. Missing tools are a hard error.
verify_checksum() {
    local file="$1"
    local expected="$2"
    local actual

    if has_cmd sha256sum; then
        actual=$(sha256sum "$file" | awk '{print $1}')
    elif has_cmd shasum; then
        actual=$(shasum -a 256 "$file" | awk '{print $1}')
    else
        error "Neither sha256sum nor shasum found. Refusing to install without checksum verification."
        error "Install coreutils (sha256sum) or shasum and re-run."
        return 1
    fi

    actual=$(printf '%s' "$actual" | tr '[:upper:]' '[:lower:]')
    expected=$(printf '%s' "$expected" | tr '[:upper:]' '[:lower:]')

    if [[ "$actual" != "$expected" ]]; then
        error "Checksum verification failed!"
        error "Expected: $expected"
        error "Actual:   $actual"
        return 1
    fi

    info "Checksum verified successfully"
    return 0
}

# GitHub Artifact Attestation checks. Checksums are never skipped.
#
# REQUIRED BY DEFAULT (#871): a checksum fetched from the same release as the
# archive proves the download is intact, not that the release workflow built
# it; the attestation proves that. So a missing gh, or a verify that fails,
# stops the install unless the user opted out EXPLICITLY:
#   DEACON_SKIP_ATTESTATION=true     skip the checks (checksum only), with a warning
#   DEACON_REQUIRE_ATTESTATION=false check when gh is present, warn on failure
#   DEACON_REQUIRE_ATTESTATION=true  required; wins over DEACON_SKIP_ATTESTATION
#
# Two attestations, both pinned to the release workflow: the SLSA build
# provenance (gh's default predicate type) and the SPDX SBOM attestation.
# The SBOM attestation shipped in the same release-pipeline change as the
# Sigstore-signed SHA256SUMS, so a release without SHA256SUMS.sigstore.json
# predates it and carries provenance only (every release through v0.6.0-rc.1);
# that is said out loud rather than treated as a failure, so requiring
# attestations still installs older versions.

# Prints require, skip or best-effort.
attestation_mode() {
    if [[ "${DEACON_REQUIRE_ATTESTATION:-}" == "true" ]]; then
        echo require
    elif [[ "${DEACON_SKIP_ATTESTATION:-false}" == "true" ]]; then
        echo skip
    elif [[ "${DEACON_REQUIRE_ATTESTATION:-}" == "false" ]]; then
        echo best-effort
    else
        echo require
    fi
}

# How to get past a failed or impossible check, said with every refusal.
attestation_opt_out_hint() {
    error "To install with the checksum check only, re-run with DEACON_SKIP_ATTESTATION=true, e.g.:"
    error "  curl -fsSL https://get2knowio.github.io/deacon/install.sh | DEACON_SKIP_ATTESTATION=true bash"
}

verify_attestation() {
    local archive="$1"
    local sbom_attested="$2"
    local mode
    mode=$(attestation_mode)

    if [[ "$mode" == "skip" ]]; then
        warn "Attestations NOT verified (DEACON_SKIP_ATTESTATION=true): only the checksum was checked."
        warn "That proves the download is intact, not that ${SIGNER_WORKFLOW} built it."
        return 0
    fi

    if ! has_cmd gh; then
        if [[ "$mode" == "require" ]]; then
            error "The GitHub CLI (gh) is needed to verify that ${SIGNER_WORKFLOW} built this archive,"
            error "and it is not installed. Install it (https://cli.github.com) and re-run."
            attestation_opt_out_hint
            return 1
        fi
        warn "Attestations NOT verified: the GitHub CLI (gh) is not installed. Only the checksum was checked."
        return 0
    fi

    if gh attestation verify "$archive" --repo "$GITHUB_REPO" --signer-workflow "$SIGNER_WORKFLOW"; then
        info "Attestation verified for $(basename "$archive")"
    elif [[ "$mode" == "require" ]]; then
        error "Build attestation verification failed for $(basename "$archive")."
        error "If gh reported an authentication error, run 'gh auth login' and re-run."
        attestation_opt_out_hint
        return 1
    else
        warn "Build attestation could not be verified. Continuing because the checksum matched"
        warn "and DEACON_REQUIRE_ATTESTATION=false."
    fi

    if [[ "$sbom_attested" != "true" ]]; then
        info "This release predates SBOM attestations (no ${CHECKSUMS_BUNDLE}), so none was checked."
        return 0
    fi

    if gh attestation verify "$archive" --repo "$GITHUB_REPO" --signer-workflow "$SIGNER_WORKFLOW" \
        --predicate-type "$SBOM_PREDICATE_TYPE"; then
        info "SBOM attestation verified for $(basename "$archive")"
        return 0
    fi

    if [[ "$mode" == "require" ]]; then
        error "SBOM attestation verification failed for $(basename "$archive")."
        attestation_opt_out_hint
        return 1
    fi

    warn "SBOM attestation could not be verified. Continuing because the checksum matched"
    warn "and DEACON_REQUIRE_ATTESTATION=false."
    return 0
}

# Escape a literal for use inside a cosign (RE2) regular expression.
# Pure bash: the installer does not depend on sed.
re_escape() {
    local s="$1" out="" c i
    for ((i = 0; i < ${#s}; i++)); do
        c="${s:i:1}"
        case "$c" in
            '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\')
                out+="\\${c}"
                ;;
            *)
                out+="$c"
                ;;
        esac
    done
    printf '%s' "$out"
}

# The only certificate identities allowed to sign SHA256SUMS for VERSION.
signature_identity_regexp() {
    local version="$1"
    printf '^https://github\\.com/%s/\\.github/workflows/release\\.yml@refs/(tags/%s|heads/%s)$' \
        "$(re_escape "$GITHUB_REPO")" "$(re_escape "$version")" "$(re_escape "$SIGNING_DEFAULT_BRANCH")"
}

# Optional Sigstore check of SHA256SUMS itself, when cosign is installed.
# Checksums are never skipped. DEACON_REQUIRE_SIGNATURE=true makes a missing
# cosign, a missing bundle, or a failed verify fatal. Releases published
# before SHA256SUMS was signed have no bundle.
verify_checksums_signature() {
    local sums="$1"
    local bundle="$2"
    local version="$3"
    local require="${DEACON_REQUIRE_SIGNATURE:-false}"
    local identity

    if [[ "$require" != "true" && "${DEACON_SKIP_SIGNATURE:-false}" == "true" ]]; then
        info "Skipping SHA256SUMS signature verification (DEACON_SKIP_SIGNATURE=true). Checksum was verified."
        return 0
    fi

    if ! has_cmd cosign; then
        if [[ "$require" == "true" ]]; then
            error "DEACON_REQUIRE_SIGNATURE=true but cosign is not installed."
            error "Install cosign (https://docs.sigstore.dev) and re-run, or unset DEACON_REQUIRE_SIGNATURE."
            return 1
        fi
        info "cosign is not installed, so the Sigstore signature on SHA256SUMS was not checked."
        return 0
    fi

    if [[ -z "$bundle" ]]; then
        if [[ "$require" == "true" ]]; then
            error "DEACON_REQUIRE_SIGNATURE=true but ${CHECKSUMS_BUNDLE} could not be downloaded for ${version}."
            return 1
        fi
        warn "${version} has no ${CHECKSUMS_BUNDLE} (releases before Sigstore signing have none). Continuing because the checksum matched."
        return 0
    fi

    identity=$(signature_identity_regexp "$version")
    if cosign verify-blob --bundle "$bundle" \
        --certificate-identity-regexp "$identity" \
        --certificate-oidc-issuer "$SIGSTORE_OIDC_ISSUER" \
        "$sums"; then
        info "SHA256SUMS signature verified (signed by ${SIGNER_WORKFLOW})"
        return 0
    fi

    if [[ "$require" == "true" ]]; then
        error "Sigstore signature verification failed for SHA256SUMS"
        return 1
    fi

    warn "SHA256SUMS signature could not be verified. Continuing because the checksum matched."
    warn "Set DEACON_REQUIRE_SIGNATURE=true to make signature failure fatal."
    return 0
}

# Reject absolute paths and any '..' path component.
assert_safe_member() {
    local name="$1"
    local n part rest

    n="${name//\\//}"
    n="${n#./}"
    if [[ -z "$n" ]]; then
        error "Archive member has an empty name"
        return 1
    fi
    case "$n" in
        /* | [A-Za-z]:*)
            error "Archive member is absolute: $name"
            return 1
            ;;
    esac
    rest="$n"
    while [[ -n "$rest" ]]; do
        part="${rest%%/*}"
        if [[ "$part" == ".." ]]; then
            error "Archive member escapes the extract directory: $name"
            return 1
        fi
        if [[ "$rest" == */* ]]; then
            rest="${rest#*/}"
        else
            rest=""
        fi
    done
    return 0
}

# Symlink and hardlink listings are not a safe allowlist. GNU tar prints
# "deacon link to etc/hostname" after stripping the leading slash, and
# "${line##* -> }" keeps only the text after the last arrow, so a target of
# "/etc/hostname -> safe" used to look like the relative path "safe".
# Official archives are regular files. Reject every other member type.
reject_special_tar_line() {
    local line="$1"
    case "$line" in
        l*|h*|b*|c*|p*|s*)
            error "Archive member is not a regular file: $line"
            return 1
            ;;
    esac
    return 0
}

reject_unsafe_tar() {
    local archive="$1"
    local member line names types rc=0
    names=$(mktemp)
    types=$(mktemp)
    if ! tar -tzf "$archive" >"$names" || ! tar -tvzf "$archive" >"$types"; then
        rm -f "$names" "$types"
        error "Failed to list archive members"
        return 1
    fi
    while IFS= read -r member || [[ -n "$member" ]]; do
        member="${member%$'\r'}"
        [[ -z "$member" ]] && continue
        if ! assert_safe_member "$member"; then
            rc=1
            break
        fi
    done <"$names"
    if [[ "$rc" -eq 0 ]]; then
        while IFS= read -r line || [[ -n "$line" ]]; do
            [[ -z "$line" ]] && continue
            if ! reject_special_tar_line "$line"; then
                rc=1
                break
            fi
        done <"$types"
    fi
    rm -f "$names" "$types"
    return "$rc"
}

reject_unsafe_zip_listing() {
    local line perm
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" ]] && continue
        perm="${line%% *}"
        # `?rw-------` is a regular member with no Unix mode (common for
        # archives that are not Info-ZIP). `l*` is a symlink. unzip creates
        # that symlink, and a later copy follows it out of the temp directory.
        case "$perm" in
            l*|h*|b*|c*|p*|s*)
                error "Archive member is not a regular file: $line"
                return 1
                ;;
        esac
    done
}

reject_unsafe_zip() {
    local archive="$1"
    local member first=1 slt rc=0

    if has_cmd unzip; then
        local names listing
        names=$(mktemp)
        listing=$(mktemp)
        if ! unzip -Z1 "$archive" >"$names" || ! unzip -Z "$archive" >"$listing"; then
            rm -f "$names" "$listing"
            error "Failed to list archive members"
            return 1
        fi
        while IFS= read -r member || [[ -n "$member" ]]; do
            member="${member%$'\r'}"
            member="${member%/}"
            [[ -z "$member" ]] && continue
            if ! assert_safe_member "$member"; then
                rc=1
                break
            fi
        done <"$names"
        if [[ "$rc" -eq 0 ]] && ! reject_unsafe_zip_listing <"$listing"; then
            rc=1
        fi
        rm -f "$names" "$listing"
        return "$rc"
    fi

    if has_cmd 7z; then
        slt=$(mktemp)
        if ! 7z l -slt "$archive" >"$slt"; then
            rm -f "$slt"
            error "Failed to list archive members"
            return 1
        fi
        if grep -E -q '^(Symbolic Link|Hard Link|Junction) = \+' "$slt"; then
            rm -f "$slt"
            error "Archive member is not a regular file"
            return 1
        fi
        # The first Path line is the archive itself; members follow.
        while IFS= read -r member || [[ -n "$member" ]]; do
            member="${member#Path = }"
            member="${member%$'\r'}"
            member="${member%/}"
            if [[ "$first" -eq 1 ]]; then
                first=0
                continue
            fi
            [[ -z "$member" ]] && continue
            if ! assert_safe_member "$member"; then
                rc=1
                break
            fi
        done < <(grep '^Path = ' "$slt")
        rm -f "$slt"
        return "$rc"
    fi

    error "Neither unzip nor 7z found. Cannot inspect the archive safely."
    return 1
}

# Extract the archive only after every member path is checked.
extract_archive() {
    local archive="$1"
    local dest="$2"
    local os="$3"

    case "$os" in
        windows)
            reject_unsafe_zip "$archive" || return 1
            if has_cmd unzip; then
                unzip -q "$archive" -d "$dest"
            elif has_cmd 7z; then
                7z x -o"$dest" "$archive" >/dev/null
            else
                error "Neither unzip nor 7z found. Please install one of them."
                return 1
            fi
            ;;
        *)
            reject_unsafe_tar "$archive" || return 1
            tar -xzf "$archive" -C "$dest"
            ;;
    esac
}

# Replace dest with src via a temp file in the same directory, then rename.
# If dest already exists, a backup is restored when a later step fails.
install_binary_atomic() {
    local src="$1"
    local dest="$2"
    local backup="" tmp="" links=""

    # -f follows symlinks, so a member named deacon that points at
    # /etc/hostname looks like a regular file. Copying it would install
    # the target's bytes. Hard links share the target inode (nlink > 1).
    if [[ -L "$src" ]]; then
        error "Refusing to install a symlink: $src"
        return 1
    fi
    if [[ ! -f "$src" ]]; then
        error "Refusing to install a non-regular file: $src"
        return 1
    fi
    if links=$(stat -c %h "$src" 2>/dev/null) || links=$(stat -f %l "$src" 2>/dev/null); then
        if [[ "${links}" -gt 1 ]]; then
            error "Refusing to install a hard link: $src"
            return 1
        fi
    else
        error "Refusing to install without a link count for: $src"
        return 1
    fi

    if [[ -f "$dest" ]]; then
        backup="${dest}.bak.$$"
        cp -p "$dest" "$backup" || return 1
    fi

    tmp="${dest}.new.$$"
    if ! cp "$src" "$tmp"; then
        [[ -n "$backup" ]] && mv -f "$backup" "$dest"
        return 1
    fi
    if ! chmod +x "$tmp"; then
        rm -f "$tmp"
        [[ -n "$backup" ]] && mv -f "$backup" "$dest"
        return 1
    fi

    if [[ "${DEACON_TEST_FAILPOINT:-}" == "after-backup" ]]; then
        rm -f "$tmp"
        if [[ -n "$backup" ]]; then
            mv -f "$backup" "$dest"
        fi
        error "Install aborted at test failpoint; previous binary preserved"
        return 1
    fi

    if ! mv -f "$tmp" "$dest"; then
        rm -f "$tmp"
        if [[ -n "$backup" ]]; then
            mv -f "$backup" "$dest"
        fi
        error "Failed to replace ${dest}; previous binary preserved"
        return 1
    fi

    if [[ -n "$backup" ]]; then
        rm -f "$backup"
    fi
    return 0
}

# Get default installation directory
get_default_install_dir() {
    # Prefer ~/.local/bin if it exists or can be created
    local local_bin="$HOME/.local/bin"

    if [[ -d "$local_bin" ]] || [[ -w "$(dirname "$local_bin")" ]]; then
        echo "$local_bin"
    elif [[ -w "/usr/local/bin" ]]; then
        echo "/usr/local/bin"
    else
        echo "$local_bin"
    fi
}

# Check if directory is in PATH
is_in_path() {
    local dir="$1"
    [[ ":$PATH:" == *":$dir:"* ]]
}

# Prompt before overwrite. No TTY and no DEACON_FORCE is a hard error (no hang).
confirm_overwrite() {
    local existing_version="$1"
    local response=""

    if [[ "${DEACON_FORCE:-false}" == "true" ]]; then
        info "Overwriting existing installation (DEACON_FORCE=true)"
        return 0
    fi

    warn "Deacon is already installed: $existing_version"
    if have_tty; then
        # When invoked via `curl ... | bash`, stdin is the pipe, not the
        # keyboard. Read from the controlling terminal instead.
        # A prompt that cannot be shown, or a read that ends without an answer
        # (EOF, the terminal went away), is not the user saying "no": refuse
        # with a non-zero exit so an unattended upgrade never reports success
        # while the previous version stays installed.
        if ! { printf 'Do you want to overwrite? [y/N] ' >/dev/tty; } 2>/dev/null; then
            error "Deacon is already installed ($existing_version) and the terminal could not be written to confirm overwrite."
            error "Re-run with DEACON_FORCE=true to overwrite non-interactively."
            return 1
        fi
        if ! { read -r response </dev/tty; } 2>/dev/null && [[ -z "$response" ]]; then
            error "No answer was read from the terminal; not overwriting $existing_version."
            error "Re-run with DEACON_FORCE=true to overwrite non-interactively."
            return 1
        fi
        if [[ ! "$response" =~ ^[Yy]$ ]]; then
            info "Installation cancelled"
            exit 0
        fi
        return 0
    fi

    error "Deacon is already installed ($existing_version) and no terminal is available to confirm overwrite."
    error "Re-run with DEACON_FORCE=true to overwrite non-interactively."
    return 1
}

# Main installation logic
main() {
    echo -e "${BOLD}Deacon Installer${NC}"
    echo ""

    # Parse arguments. Pre-release can also be requested via DEACON_PRERELEASE=true
    # (handy when piping `curl ... | bash` without `-s --`).
    local prerelease="${DEACON_PRERELEASE:-false}"
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --prerelease)
                prerelease="true"
                shift
                ;;
            -h|--help)
                echo "Usage: install.sh [--prerelease]"
                echo "  --prerelease   Install the latest release including pre-releases"
                echo "Checksum verification is mandatory (sha256sum or shasum)."
                echo "Attestations are verified with gh and required by default; DEACON_SKIP_ATTESTATION=true installs on the checksum alone."
                echo "DEACON_REQUIRE_SIGNATURE=true fails closed if cosign cannot verify SHA256SUMS."
                echo "See the header of this script for supported environment variables."
                exit 0
                ;;
            *)
                error "Unknown argument: $1"
                echo "Run with --help for usage." >&2
                exit 1
                ;;
        esac
    done

    # Detect platform
    local os arch libc target ext
    os=$(detect_os)
    arch=$(detect_arch)
    libc=$(detect_libc)
    target=$(get_target "$os" "$arch" "$libc")
    ext=$(get_archive_ext "$os")

    info "Detected platform: $os ($arch, $libc)"
    info "Release target: $target"

    # Determine version to install
    local version="${DEACON_VERSION:-}"
    if [[ -z "$version" ]]; then
        if [[ "$prerelease" == "true" ]]; then
            info "Fetching latest version (including pre-releases)..."
            version=$(get_latest_prerelease)
        else
            info "Fetching latest version..."
            version=$(get_latest_version)
        fi
    fi

    # Normalize version (ensure it starts with 'v')
    if [[ ! "$version" =~ ^v ]]; then
        version="v$version"
    fi

    info "Installing version: $version"

    # Determine installation directory
    local install_dir="${DEACON_INSTALL_DIR:-$(get_default_install_dir)}"
    local binary_path="$install_dir/$BINARY_NAME"

    # Add .exe extension on Windows
    if [[ "$os" == "windows" ]]; then
        binary_path="${binary_path}.exe"
    fi

    info "Installation directory: $install_dir"

    # Check for existing installation
    if [[ -f "$binary_path" ]]; then
        local existing_version
        existing_version=$("$binary_path" --version 2>/dev/null | head -n1 || echo "unknown")
        confirm_overwrite "$existing_version" || exit 1
    fi

    # Create temporary directory
    #
    # The trap body is double-quoted so `$tmp_dir` is expanded NOW, not when
    # the trap fires. `main` is the script's last statement, so the EXIT trap
    # actually runs after `main` has already returned — at which point the
    # `local tmp_dir` is out of scope. A single-quoted trap defers `$tmp_dir`
    # lookup to that later, out-of-scope point, and `set -u` turns the
    # now-unset reference into a spurious "tmp_dir: unbound variable" error
    # right as the script exits (even though installation already succeeded).
    local tmp_dir
    tmp_dir=$(mktemp -d)
    # Expanded now on purpose: see the comment above.
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp_dir'" EXIT

    # Construct download URLs
    local archive_name="deacon-${version}-${target}.${ext}"
    local base_url="https://github.com/${GITHUB_REPO}/releases/download/${version}"
    local archive_url="${base_url}/${archive_name}"
    local checksum_url="${base_url}/SHA256SUMS"
    local bundle_url="${base_url}/${CHECKSUMS_BUNDLE}"

    # Download archive
    local archive_path="$tmp_dir/$archive_name"
    download "$archive_url" "$archive_path"

    # Download and verify checksum
    local checksum_path="$tmp_dir/SHA256SUMS"
    download "$checksum_url" "$checksum_path"

    local expected_checksum
    expected_checksum=$(lookup_expected_checksum "$archive_name" "$checksum_path") || exit 1
    verify_checksum "$archive_path" "$expected_checksum" || exit 1

    # The Sigstore bundle is fetched once and serves two checks: cosign verifies
    # SHA256SUMS with it, and its presence marks a release that also carries
    # SBOM attestations. A release without one predates both.
    local bundle_path="$tmp_dir/${CHECKSUMS_BUNDLE}"
    local sbom_attested="true"
    if ! (download "$bundle_url" "$bundle_path") 2>/dev/null; then
        bundle_path=""
        sbom_attested="false"
    fi
    verify_checksums_signature "$checksum_path" "$bundle_path" "$version" || exit 1
    verify_attestation "$archive_path" "$sbom_attested" || exit 1

    # Extract archive
    info "Extracting archive..."
    local extract_dir="$tmp_dir/extract"
    mkdir -p "$extract_dir"
    extract_archive "$archive_path" "$extract_dir" "$os" || exit 1

    # Create installation directory if it doesn't exist
    if [[ ! -d "$install_dir" ]]; then
        info "Creating directory: $install_dir"
        mkdir -p "$install_dir"
    fi

    # Install binary
    local src_binary="$extract_dir/$BINARY_NAME"
    if [[ "$os" == "windows" ]]; then
        src_binary="${src_binary}.exe"
    fi

    if [[ ! -f "$src_binary" ]]; then
        error "Binary not found in archive: $src_binary"
        exit 1
    fi

    info "Installing binary to: $binary_path"
    install_binary_atomic "$src_binary" "$binary_path" || exit 1

    echo ""
    success "Deacon $version has been installed successfully!"
    echo ""

    # Verify installation.
    #
    # On macOS a freshly-written binary can occasionally be killed (SIGKILL)
    # on its very first execution — Gatekeeper's on-demand scan racing the
    # exec — even though every later invocation succeeds once the scan
    # completes. Retry once after a brief pause so a one-shot hiccup here
    # doesn't just silently skip the version report.
    #
    # The check itself runs inside a nested `bash -c` that captures the exit
    # code and exits explicitly (`exit "$ec"`) rather than letting the killed
    # command sit in tail position: bash re-raises a signal that kills the
    # last command in a script's own tail position, which would otherwise
    # propagate the raw SIGKILL up to this script and print an alarming,
    # unsuppressable "Killed: 9" line to the terminal — confusing given the
    # install itself already succeeded and this check is non-fatal.
    check_version() {
        bash -c '"$1" --version >/dev/null 2>&1; ec=$?; exit "$ec"' _ "$binary_path" \
            >/dev/null 2>&1
    }
    if check_version || { sleep 1; check_version; }; then
        info "Installed version: $("$binary_path" --version)"
    fi

    # PATH guidance
    if [[ "${DEACON_NO_MODIFY_PATH:-false}" != "true" ]] && ! is_in_path "$install_dir"; then
        echo ""
        warn "$install_dir is not in your PATH"
        echo ""
        echo "Add it to your PATH by adding one of the following to your shell config:"
        echo ""
        echo "  # For bash (~/.bashrc or ~/.bash_profile):"
        echo "  export PATH=\"$install_dir:\$PATH\""
        echo ""
        echo "  # For zsh (~/.zshrc):"
        echo "  export PATH=\"$install_dir:\$PATH\""
        echo ""
        echo "  # For fish (~/.config/fish/config.fish):"
        echo "  set -gx PATH $install_dir \$PATH"
        echo ""
        echo "Then restart your shell or run: source ~/.bashrc (or equivalent)"
    fi

    echo ""
    info "Get started with: deacon --help"
}

if [[ "${DEACON_INSTALL_LIB:-}" == "1" ]]; then
    return 0 2>/dev/null || true
else
    main "$@"
fi

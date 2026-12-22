#Requires -Version 5.1
<#
.SYNOPSIS
    Native PowerShell installer for Deacon.

.DESCRIPTION
    Same verification contract as scripts/install.sh: mandatory SHA256,
    exact archive basename, safe extract, atomic replace, and required
    GitHub Artifact Attestation verification (build provenance and, for
    releases that carry one, the SBOM attestation). Does not clear Mark-of-the-Web
    or any quarantine attribute.

.NOTES
    DEACON_VERSION, DEACON_PRERELEASE, DEACON_INSTALL_DIR, DEACON_FORCE,
    DEACON_NO_MODIFY_PATH, DEACON_REQUIRE_ATTESTATION, DEACON_SKIP_ATTESTATION.
    Attestations are required by default: without gh, or when a verify fails,
    nothing is installed unless DEACON_SKIP_ATTESTATION=true (checksum only)
    or DEACON_REQUIRE_ATTESTATION=false (check when gh is present).
    DEACON_FIXTURE_ROOT and DEACON_TEST_FAILPOINT are reserved for hermetic tests.
#>

$ErrorActionPreference = 'Stop'

$Script:GitHubRepo = 'get2knowio/deacon'
$Script:BinaryName = 'deacon'
$Script:ChecksumsBundle = 'SHA256SUMS.sigstore.json'
$Script:SbomPredicateType = 'https://spdx.dev/Document/v2.3'

function Write-DeaconInfo([string]$Message) { Write-Host "info: $Message" }
function Write-DeaconWarn([string]$Message) { Write-Warning $Message }
function Write-DeaconErr([string]$Message) { Write-Host "error: $Message" -ForegroundColor Red }

function Get-DeaconOS {
    if ($env:OS -eq 'Windows_NT') { return 'windows' }
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        if ($IsMacOS) { return 'macos' }
        if ($IsLinux) { return 'linux' }
        if ($IsWindows) { return 'windows' }
    }
    Write-DeaconErr "Unsupported operating system."
    Write-DeaconErr "Supported targets: Linux (x86_64, aarch64), macOS (x86_64, aarch64), Windows (x86_64, aarch64)."
    throw "unsupported os"
}

function Get-DeaconArch {
    $raw = $env:PROCESSOR_ARCHITECTURE
    if ($PSVersionTable.PSVersion.Major -ge 6) {
        try { $raw = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() } catch { }
    }
    switch -Regex ($raw) {
        '^(X64|AMD64|X86_64|x64)$' { return 'x86_64' }
        '^(ARM64|AARCH64|Arm64)$' { return 'aarch64' }
        default {
            Write-DeaconErr "Unsupported architecture: $raw"
            Write-DeaconErr "Supported targets: Linux (x86_64, aarch64), macOS (x86_64, aarch64), Windows (x86_64, aarch64)."
            throw "unsupported arch"
        }
    }
}

function Get-DeaconLibc([string]$OS) {
    if ($OS -ne 'linux') { return 'gnu' }
    $ldd = Get-Command ldd -ErrorAction SilentlyContinue
    if ($ldd) {
        $ver = & ldd --version 2>&1 | Out-String
        if ($ver -match 'musl') { return 'musl' }
    }
    if ((Test-Path '/lib/ld-musl-x86_64.so.1') -or (Test-Path '/lib/ld-musl-aarch64.so.1')) {
        return 'musl'
    }
    return 'gnu'
}

function Get-DeaconTarget([string]$OS, [string]$Arch, [string]$Libc) {
    switch ($OS) {
        'linux' { return "$Arch-unknown-linux-$Libc" }
        'macos' { return "$Arch-apple-darwin" }
        'windows' { return "$Arch-pc-windows-msvc" }
        default { throw "unsupported os $OS" }
    }
}

function Get-DeaconArchiveExt([string]$OS) {
    if ($OS -eq 'windows') { return 'zip' } else { return 'tar.gz' }
}

function Get-DeaconText([string]$Url) {
    # Windows PowerShell 5.1 aliases `curl` to Invoke-WebRequest. Calling
    # `curl -fsSL` therefore passes unsupported parameters to the cmdlet and
    # breaks latest-version discovery. Always use IWR with -UseBasicParsing.
    return (Invoke-WebRequest -UseBasicParsing -Uri $Url).Content
}

function Get-DeaconLatestVersion([bool]$Prerelease) {
    if ($env:DEACON_FIXTURE_ROOT) {
        $name = if ($Prerelease) { 'prerelease_tag' } else { 'latest_tag' }
        $path = Join-Path $env:DEACON_FIXTURE_ROOT $name
        if (-not (Test-Path -LiteralPath $path)) {
            throw "Fixture $name is missing under DEACON_FIXTURE_ROOT"
        }
        return ((Get-Content -LiteralPath $path -Raw).Trim())
    }
    if ($Prerelease) {
        $url = "https://api.github.com/repos/$Script:GitHubRepo/releases?per_page=10"
        $body = Get-DeaconText $url
        $m = [regex]::Match($body, '"tag_name"\s*:\s*"([^"]+)"')
        if (-not $m.Success) { throw 'Failed to fetch latest pre-release version from GitHub' }
        return $m.Groups[1].Value
    }
    $url = "https://api.github.com/repos/$Script:GitHubRepo/releases/latest"
    $body = Get-DeaconText $url
    $m = [regex]::Match($body, '"tag_name"\s*:\s*"([^"]+)"')
    if (-not $m.Success) { throw 'Failed to fetch latest version from GitHub' }
    return $m.Groups[1].Value
}

function Save-DeaconFile([string]$Url, [string]$Output) {
    if ($env:DEACON_FIXTURE_ROOT) {
        $base = Split-Path -Leaf $Url
        $src = Join-Path (Join-Path $env:DEACON_FIXTURE_ROOT 'assets') $base
        if (-not (Test-Path -LiteralPath $src)) { throw "Fixture asset not found: $src" }
        Copy-Item -LiteralPath $src -Destination $Output -Force
        return
    }
    Write-DeaconInfo "Downloading: $Url"
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Output
}

function Test-UnsafeMember([string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Name)) { return $true }
    $n = $Name.Replace('\', '/').TrimEnd('/')
    if ($n.StartsWith('./')) { $n = $n.Substring(2) }
    if ($n.StartsWith('/') -or $n -match '^[A-Za-z]:') { return $true }
    foreach ($part in $n.Split('/')) {
        if ($part -eq '..') { return $true }
    }
    return $false
}

function Get-ExpectedChecksum([string]$SumsPath, [string]$ArchiveName) {
    $found = @()
    foreach ($raw in Get-Content -LiteralPath $SumsPath) {
        $line = $raw.TrimEnd("`r").Trim()
        if ($line.Length -eq 0 -or $line.StartsWith('#')) { continue }
        $parts = $line -split '\s+', 2
        if ($parts.Count -lt 2) { continue }
        $hash = $parts[0]
        $name = $parts[1].Trim()
        if ($name.StartsWith('*')) { $name = $name.Substring(1) }
        if ($name -ne $ArchiveName) { continue }
        if ($hash -notmatch '^[0-9a-fA-F]{64}$') {
            throw "Malformed checksum for $ArchiveName"
        }
        $found += $hash.ToLowerInvariant()
    }
    if ($found.Count -eq 0) { throw "Could not find checksum for $ArchiveName in SHA256SUMS" }
    if ($found.Count -ne 1) { throw "Ambiguous checksum for $ArchiveName ($($found.Count) matching lines)" }
    return $found[0]
}

function Get-DeaconFileHash([string]$Path) {
    if ($env:DEACON_TEST_NO_HASH -eq '1') {
        throw 'Checksum tool unavailable (DEACON_TEST_NO_HASH=1). Refusing to install without checksum verification.'
    }
    if (-not (Get-Command Get-FileHash -ErrorAction SilentlyContinue)) {
        throw 'Get-FileHash is not available. Refusing to install without checksum verification.'
    }
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
}

# Attestations are REQUIRED by default (#871): a checksum from the same release
# proves the download is intact, not that the release workflow built it. A
# missing gh or a failed verify stops the install unless the user opted out
# explicitly: DEACON_SKIP_ATTESTATION=true (checksum only, with a warning) or
# DEACON_REQUIRE_ATTESTATION=false (check when gh is present, warn on failure).
# DEACON_REQUIRE_ATTESTATION=true wins over skip.
#
# Two attestations, both pinned to the release workflow: the SLSA build
# provenance (gh's default predicate type) and the SPDX SBOM attestation. The
# SBOM attestation shipped with the Sigstore-signed SHA256SUMS, so a release
# without SHA256SUMS.sigstore.json predates it (every release through
# v0.6.0-rc.1) and only provenance is checked; that is not a failure.
function Get-DeaconAttestationMode {
    if ($env:DEACON_REQUIRE_ATTESTATION -eq 'true') { return 'require' }
    if ($env:DEACON_SKIP_ATTESTATION -eq 'true') { return 'skip' }
    if ($env:DEACON_REQUIRE_ATTESTATION -eq 'false') { return 'best-effort' }
    return 'require'
}

$Script:AttestationOptOutHint = 'To install with the checksum check only, set $env:DEACON_SKIP_ATTESTATION = ''true'' and re-run.'

function Invoke-DeaconAttestation([string]$Archive, [bool]$SbomAttested) {
    $mode = Get-DeaconAttestationMode
    $signer = "$Script:GitHubRepo/.github/workflows/release.yml"
    if ($mode -eq 'skip') {
        Write-DeaconWarn 'Attestations NOT verified (DEACON_SKIP_ATTESTATION=true): only the checksum was checked.'
        Write-DeaconWarn "That proves the download is intact, not that $signer built it."
        return
    }
    $gh = Get-Command gh -ErrorAction SilentlyContinue
    if (-not $gh) {
        if ($mode -eq 'require') {
            throw "The GitHub CLI (gh) is needed to verify that $signer built this archive, and it is not installed. Install it (https://cli.github.com) and re-run. $Script:AttestationOptOutHint"
        }
        Write-DeaconWarn 'Attestations NOT verified: the GitHub CLI (gh) is not installed. Only the checksum was checked.'
        return
    }
    & gh attestation verify $Archive --repo $Script:GitHubRepo --signer-workflow $signer
    if ($LASTEXITCODE -ne 0) {
        if ($mode -eq 'require') {
            throw "Build attestation verification failed for $(Split-Path -Leaf $Archive). If gh reported an authentication error, run 'gh auth login' and re-run. $Script:AttestationOptOutHint"
        }
        Write-DeaconWarn 'Build attestation could not be verified. Continuing because the checksum matched and DEACON_REQUIRE_ATTESTATION=false.'
    } else {
        Write-DeaconInfo "Attestation verified for $(Split-Path -Leaf $Archive)"
    }

    if (-not $SbomAttested) {
        Write-DeaconInfo "This release predates SBOM attestations (no $Script:ChecksumsBundle), so none was checked."
        return
    }
    & gh attestation verify $Archive --repo $Script:GitHubRepo --signer-workflow $signer --predicate-type $Script:SbomPredicateType
    if ($LASTEXITCODE -ne 0) {
        if ($mode -eq 'require') {
            throw "SBOM attestation verification failed for $(Split-Path -Leaf $Archive). $Script:AttestationOptOutHint"
        }
        Write-DeaconWarn 'SBOM attestation could not be verified. Continuing because the checksum matched and DEACON_REQUIRE_ATTESTATION=false.'
    } else {
        Write-DeaconInfo "SBOM attestation verified for $(Split-Path -Leaf $Archive)"
    }
}

function Expand-DeaconArchive([string]$Archive, [string]$Dest, [string]$OS) {
    if ($OS -eq 'windows' -or $Archive.EndsWith('.zip')) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
        try {
            foreach ($entry in $zip.Entries) {
                if (Test-UnsafeMember $entry.FullName) {
                    throw "Archive member escapes the extract directory: $($entry.FullName)"
                }
            }
        } finally {
            $zip.Dispose()
        }
        [System.IO.Compression.ZipFile]::ExtractToDirectory($Archive, $Dest)
        return
    }
    $tar = Get-Command tar -ErrorAction SilentlyContinue
    if (-not $tar) { throw 'tar is required to inspect and extract the archive' }
    # A single-line native command is a string. foreach would then walk
    # characters and treat an "l" in the listing as a symlink.
    $names = @(& tar -tzf $Archive)
    if ($LASTEXITCODE -ne 0) { throw 'Failed to list archive members' }
    foreach ($member in $names) {
        if (Test-UnsafeMember ([string]$member)) {
            throw "Archive member escapes the extract directory: $member"
        }
    }
    $listing = @(& tar -tvzf $Archive)
    if ($LASTEXITCODE -ne 0) { throw 'Failed to list archive member types' }
    foreach ($line in $listing) {
        $text = [string]$line
        if ($text.Length -eq 0) { continue }
        $kind = $text.Substring(0, 1)
        if ($kind -eq 'l' -or $kind -eq 'h' -or $kind -eq 'b' -or $kind -eq 'c' -or $kind -eq 'p' -or $kind -eq 's') {
            throw "Archive member is not a regular file: $text"
        }
    }
    & tar -xzf $Archive -C $Dest
    if ($LASTEXITCODE -ne 0) { throw 'Failed to extract archive' }
}

function Install-DeaconBinaryAtomic([string]$Src, [string]$Dest) {
    $srcItem = Get-Item -LiteralPath $Src -Force
    if (($srcItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing to install a reparse point: $Src"
    }
    $tmp = "$Dest.new.$PID"
    $backup = "$Dest.bak.$PID"
    Copy-Item -LiteralPath $Src -Destination $tmp -Force
    try {
        if ($env:DEACON_TEST_FAILPOINT -eq 'after-backup') {
            throw 'Install aborted at test failpoint; previous binary preserved'
        }
        if (Test-Path -LiteralPath $Dest) {
            # Move-Item -Force does not replace an existing file on Windows
            # PowerShell 5.1. File.Replace is an atomic rename on the same volume.
            if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Force }
            [System.IO.File]::Replace($tmp, $Dest, $backup, $true)
            if (Test-Path -LiteralPath $backup) { Remove-Item -LiteralPath $backup -Force }
        } else {
            [System.IO.File]::Move($tmp, $Dest)
        }
    } catch {
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
        if ((Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $Dest)) {
            [System.IO.File]::Move($backup, $Dest)
        }
        throw
    }
}

function Confirm-DeaconOverwrite([string]$ExistingVersion) {
    if ($env:DEACON_FORCE -eq 'true') {
        Write-DeaconInfo 'Overwriting existing installation (DEACON_FORCE=true)'
        return
    }
    $interactive = $false
    if ($env:DEACON_TEST_NO_TTY -ne '1') {
        try { $interactive = -not [Console]::IsInputRedirected } catch { $interactive = $false }
    }
    if (-not $interactive) {
        throw "Deacon is already installed ($ExistingVersion) and no terminal is available to confirm overwrite. Re-run with DEACON_FORCE=true to overwrite non-interactively."
    }
    $answer = Read-Host "Deacon is already installed ($ExistingVersion). Overwrite? [y/N]"
    if ($answer -notmatch '^[Yy]$') {
        Write-DeaconInfo 'Installation cancelled'
        exit 0
    }
}

function Install-Deacon {
    param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Arguments)

    $prerelease = $env:DEACON_PRERELEASE -eq 'true'
    foreach ($arg in $Arguments) {
        switch ($arg) {
            '--prerelease' { $prerelease = $true }
            '--help' {
                Write-Host 'Usage: install.ps1 [--prerelease]'
                Write-Host 'Checksum verification is mandatory (Get-FileHash).'
                Write-Host 'Attestations are verified with gh and required by default; DEACON_SKIP_ATTESTATION=true installs on the checksum alone.'
                return
            }
            '-h' {
                Write-Host 'Usage: install.ps1 [--prerelease]'
                return
            }
            default { throw "Unknown argument: $arg" }
        }
    }

    $os = Get-DeaconOS
    $arch = Get-DeaconArch
    $libc = Get-DeaconLibc $os
    $target = Get-DeaconTarget $os $arch $libc
    $ext = Get-DeaconArchiveExt $os
    Write-DeaconInfo "Detected platform: $os ($arch, $libc)"
    Write-DeaconInfo "Release target: $target"

    $version = $env:DEACON_VERSION
    if ([string]::IsNullOrWhiteSpace($version)) {
        $version = Get-DeaconLatestVersion $prerelease
    }
    if (-not $version.StartsWith('v')) { $version = "v$version" }
    Write-DeaconInfo "Installing version: $version"

    $installDir = $env:DEACON_INSTALL_DIR
    if ([string]::IsNullOrWhiteSpace($installDir)) {
        $installDir = Join-Path $HOME '.local/bin'
    }
    $binaryPath = Join-Path $installDir $Script:BinaryName
    if ($os -eq 'windows') { $binaryPath = "$binaryPath.exe" }
    Write-DeaconInfo "Installation directory: $installDir"

    if (Test-Path -LiteralPath $binaryPath) {
        $existing = 'unknown'
        try { $existing = (& $binaryPath --version | Select-Object -First 1) } catch { }
        Confirm-DeaconOverwrite "$existing"
    }

    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-install-" + [guid]::NewGuid().ToString('n'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $archiveName = "deacon-$version-$target.$ext"
        $base = "https://github.com/$Script:GitHubRepo/releases/download/$version"
        $archivePath = Join-Path $tmp $archiveName
        $sumsPath = Join-Path $tmp 'SHA256SUMS'
        Save-DeaconFile "$base/$archiveName" $archivePath
        Save-DeaconFile "$base/SHA256SUMS" $sumsPath

        $expected = Get-ExpectedChecksum $sumsPath $archiveName
        $actual = Get-DeaconFileHash $archivePath
        if ($actual -ne $expected) {
            throw "Checksum verification failed! Expected: $expected Actual: $actual"
        }
        Write-DeaconInfo 'Checksum verified successfully'

        # A release with a Sigstore bundle also carries SBOM attestations.
        $sbomAttested = $true
        try {
            Save-DeaconFile "$base/$Script:ChecksumsBundle" (Join-Path $tmp $Script:ChecksumsBundle)
        } catch {
            $sbomAttested = $false
        }
        Invoke-DeaconAttestation $archivePath $sbomAttested

        $extractDir = Join-Path $tmp 'extract'
        New-Item -ItemType Directory -Path $extractDir | Out-Null
        Write-DeaconInfo 'Extracting archive...'
        Expand-DeaconArchive $archivePath $extractDir $os

        if (-not (Test-Path -LiteralPath $installDir)) {
            New-Item -ItemType Directory -Path $installDir -Force | Out-Null
        }
        $src = Join-Path $extractDir $Script:BinaryName
        if ($os -eq 'windows') { $src = "$src.exe" }
        if (-not (Test-Path -LiteralPath $src)) { throw "Binary not found in archive: $src" }
        Write-DeaconInfo "Installing binary to: $binaryPath"
        Install-DeaconBinaryAtomic $src $binaryPath
    } finally {
        if (Test-Path -LiteralPath $tmp) {
            Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    Write-Host "success: Deacon $version has been installed successfully!"
    try {
        $installed = & $binaryPath --version
        Write-DeaconInfo "Installed version: $installed"
    } catch {
        Write-DeaconWarn 'Installed binary did not respond to --version'
    }
}

if ($MyInvocation.InvocationName -ne '.' -and $env:DEACON_INSTALL_LIB -ne '1') {
    Install-Deacon @args
}

# Hermetic PowerShell installer checks. Invoked by run.sh when pwsh exists,
# and by the Windows MVP-fast CI leg. Requires a successful process exit and
# a nonempty exact version string after every install/upgrade.
$ErrorActionPreference = 'Stop'
$Root = Resolve-Path (Join-Path $PSScriptRoot '../../..')
$Install = Join-Path $Root 'scripts/install.ps1'

function Assert-Version([string]$Binary, [string]$Expected) {
    if (-not (Test-Path -LiteralPath $Binary)) {
        throw "installed binary missing: $Binary"
    }
    $out = & $Binary --version 2>&1
    $code = $LASTEXITCODE
    if ($null -eq $code) { $code = 0 }
    if ($code -ne 0) {
        throw "installed binary --version exited $code (output: $out)"
    }
    $text = ($out | Out-String).Trim()
    if ([string]::IsNullOrWhiteSpace($text)) {
        throw "installed binary --version produced empty output"
    }
    if ($text -ne $Expected) {
        throw "unexpected version: got '$text', want '$Expected'"
    }
}

function New-DeaconStub([string]$Path, [string]$Payload) {
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $onWindowsHost = ($env:OS -eq 'Windows_NT')
    if ($onWindowsHost -and $Path.EndsWith('.exe')) {
        # Compile a tiny console EXE so the Windows installer finds deacon.exe
        # and --version actually runs (a shell script named deacon is not enough).
        $src = Join-Path $dir 'stub.cs'
        $escaped = $Payload.Replace('\', '\\').Replace('"', '\"')
        Set-Content -LiteralPath $src -Value @"
using System;
public static class Program {
  public static void Main() {
    Console.WriteLine("$escaped");
  }
}
"@
        $csc = Get-Command csc -ErrorAction SilentlyContinue
        if (-not $csc) {
            $framework = Join-Path $env:WINDIR 'Microsoft.NET\Framework64'
            $cscPath = Get-ChildItem -Path $framework -Filter csc.exe -Recurse -ErrorAction SilentlyContinue |
                Sort-Object FullName -Descending |
                Select-Object -First 1 -ExpandProperty FullName
            if (-not $cscPath) { throw 'csc.exe not found; cannot build Windows fixture EXE' }
            & $cscPath /nologo /t:exe /out:$Path $src
        } else {
            & csc /nologo /t:exe /out:$Path $src
        }
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $Path)) {
            throw "failed to compile fixture EXE at $Path"
        }
        Remove-Item -LiteralPath $src -Force -ErrorAction SilentlyContinue
        return
    }
    Set-Content -LiteralPath $Path -Value "#!/bin/sh`nprintf '%s\n' '$Payload'`n" -NoNewline
    if (-not $onWindowsHost) {
        & chmod +x $Path
        if ($LASTEXITCODE -ne 0) { throw "chmod +x failed for $Path" }
    }
}

function New-Fixture([string]$Version, [string]$Payload) {
    $root = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-ps1-" + [guid]::NewGuid().ToString('n'))
    $assets = Join-Path $root 'assets'
    New-Item -ItemType Directory -Path $assets | Out-Null
    $work = Join-Path $root 'work'
    New-Item -ItemType Directory -Path $work | Out-Null

    $os = 'linux'
    if ($env:OS -eq 'Windows_NT') { $os = 'windows' }
    $arch = 'x86_64'
    $triple = if ($os -eq 'windows') { "$arch-pc-windows-msvc" } else { "$arch-unknown-linux-gnu" }
    $ext = if ($os -eq 'windows') { 'zip' } else { 'tar.gz' }
    $binName = if ($os -eq 'windows') { 'deacon.exe' } else { 'deacon' }

    New-DeaconStub (Join-Path $work $binName) $Payload
    Set-Content -LiteralPath (Join-Path $work 'README.md') -Value 'readme'
    Set-Content -LiteralPath (Join-Path $work 'LICENSE') -Value 'license'

    $name = "deacon-$Version-$triple.$ext"
    $archive = Join-Path $assets $name
    if ($ext -eq 'tar.gz') {
        & tar -czf $archive -C $work $binName README.md LICENSE
        if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
    } else {
        Compress-Archive -Path (Join-Path $work '*') -DestinationPath $archive -Force
    }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $assets 'SHA256SUMS') -Value "$hash  $name"
    Set-Content -LiteralPath (Join-Path $root 'latest_tag') -Value $Version
    Set-Content -LiteralPath (Join-Path $root 'archive_name') -Value $name
    return $root
}

# --- curl alias must not break HTTP text fetch (WinPS 5.1 default) ---
$installSrc = Get-Content -LiteralPath $Install -Raw
if ($installSrc -match 'Get-Command curl' -or $installSrc -match '& curl -fsSL') {
    throw 'install.ps1 still resolves or invokes curl (broken under WinPS 5.1 alias)'
}
if ($installSrc -notmatch 'Invoke-WebRequest -UseBasicParsing') {
    throw 'install.ps1 missing Invoke-WebRequest -UseBasicParsing'
}

$env:DEACON_INSTALL_LIB = '1'
. $Install
Remove-Item Env:DEACON_INSTALL_LIB -ErrorAction SilentlyContinue

# Force the WinPS 5.1-shaped alias even on pwsh / platforms without it.
Set-Alias -Name curl -Value Invoke-WebRequest -Scope Global -Force
$listener = [System.Net.HttpListener]::new()
$port = Get-Random -Minimum 18000 -Maximum 19000
$prefix = "http://127.0.0.1:$port/"
$listener.Prefixes.Add($prefix)
$listener.Start()
try {
    $rs = [runspacefactory]::CreateRunspace()
    $rs.Open()
    $ps = [powershell]::Create()
    $ps.Runspace = $rs
    [void]$ps.AddScript({
        param($Listener)
        $ctx = $Listener.GetContext()
        $bytes = [Text.Encoding]::UTF8.GetBytes('{"tag_name":"v9.9.9"}')
        $ctx.Response.StatusCode = 200
        $ctx.Response.ContentType = 'application/json'
        $ctx.Response.OutputStream.Write($bytes, 0, $bytes.Length)
        $ctx.Response.Close()
    }).AddArgument($listener)
    $handle = $ps.BeginInvoke()
    Start-Sleep -Milliseconds 150
    $text = Get-DeaconText "${prefix}releases/latest"
    $ps.EndInvoke($handle) | Out-Null
    $ps.Dispose()
    $rs.Close()
    if ($text -notmatch 'v9\.9\.9') { throw "Get-DeaconText failed under curl alias: $text" }
} finally {
    try { $listener.Stop() } catch { }
    try { $listener.Close() } catch { }
}
Write-Host 'ok: Get-DeaconText works with curl→IWR alias'

$fix = New-Fixture 'v0.0.1' 'deacon 0.0.1'
$dest = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-ps1-dest-" + [guid]::NewGuid().ToString('n'))
New-Item -ItemType Directory -Path $dest | Out-Null
$env:DEACON_FIXTURE_ROOT = $fix
$env:DEACON_INSTALL_DIR = $dest
Remove-Item Env:DEACON_VERSION -ErrorAction SilentlyContinue
$env:DEACON_FORCE = 'true'
$env:DEACON_SKIP_ATTESTATION = 'true'
Remove-Item Env:DEACON_REQUIRE_ATTESTATION -ErrorAction SilentlyContinue

# Latest-channel discovery (no DEACON_VERSION) with aliases intact.
& $Install
$bin = Join-Path $dest 'deacon'
if ($env:OS -eq 'Windows_NT') { $bin = "$bin.exe" }
Assert-Version $bin 'deacon 0.0.1'
Write-Host 'ok: pwsh latest-channel install'

# Checksum mismatch must keep the correct archive basename (wrong digest only).
$archiveName = (Get-Content -LiteralPath (Join-Path $fix 'archive_name') -Raw).Trim()
$sums = Join-Path (Join-Path $fix 'assets') 'SHA256SUMS'
Set-Content -LiteralPath $sums -Value ("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  $archiveName")
$failed = $false
try { & $Install } catch { $failed = $true }
if (-not $failed) { throw 'checksum mismatch should have failed' }
Assert-Version $bin 'deacon 0.0.1'
Write-Host 'ok: pwsh checksum mismatch preserves the binary'

$fix2 = New-Fixture 'v0.0.2' 'deacon 0.0.2'
$env:DEACON_FIXTURE_ROOT = $fix2
$env:DEACON_VERSION = 'v0.0.2'
$env:DEACON_FORCE = 'true'
& $Install
Assert-Version $bin 'deacon 0.0.2'
Write-Host 'ok: pwsh upgrade replaces the previous binary'

# --- Attestations: build provenance, then the SBOM attestation ---
# A fake gh on PATH logs its arguments and answers from GH_EXIT, or from
# GH_SBOM_EXIT for the call that names a predicate type (the SBOM check).
$ghDir = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-ps1-gh-" + [guid]::NewGuid().ToString('n'))
New-Item -ItemType Directory -Path $ghDir | Out-Null
if ($env:OS -eq 'Windows_NT') {
    Set-Content -LiteralPath (Join-Path $ghDir 'gh.cmd') -Value @(
        '@echo off',
        'echo %*>>"%GH_LOG%"',
        'echo %* | findstr /C:"--predicate-type" >nul && exit /b %GH_SBOM_EXIT%',
        'exit /b %GH_EXIT%'
    )
} else {
    $ghStub = Join-Path $ghDir 'gh'
    Set-Content -LiteralPath $ghStub -Value @(
        '#!/bin/sh',
        'printf ''%s\n'' "$*" >>"$GH_LOG"',
        'case " $* " in *" --predicate-type "*) exit "$GH_SBOM_EXIT" ;; esac',
        'exit "$GH_EXIT"'
    )
    & chmod +x $ghStub
    if ($LASTEXITCODE -ne 0) { throw "chmod +x failed for $ghStub" }
}
$savedPath = $env:PATH
$env:PATH = $ghDir + [System.IO.Path]::PathSeparator + $env:PATH
Remove-Item Env:DEACON_SKIP_ATTESTATION -ErrorAction SilentlyContinue
$env:DEACON_REQUIRE_ATTESTATION = 'true'
$env:DEACON_FORCE = 'true'

function Invoke-AttestedInstall([string]$Version, [bool]$WithBundle, [int]$GhExit, [int]$SbomExit) {
    $f = New-Fixture $Version "deacon $($Version.TrimStart('v'))"
    if ($WithBundle) {
        Set-Content -LiteralPath (Join-Path (Join-Path $f 'assets') 'SHA256SUMS.sigstore.json') -Value '{}'
    }
    $env:DEACON_FIXTURE_ROOT = $f
    $env:DEACON_VERSION = $Version
    $env:GH_EXIT = "$GhExit"
    $env:GH_SBOM_EXIT = "$SbomExit"
    $env:GH_LOG = Join-Path $f 'gh.log'
    $failed = $false
    try { & $Install } catch { $failed = $true }
    $log = @()
    if (Test-Path -LiteralPath $env:GH_LOG) { $log = @(Get-Content -LiteralPath $env:GH_LOG) }
    return [pscustomobject]@{ Failed = $failed; Log = $log }
}

try {
    $r = Invoke-AttestedInstall 'v0.0.3' $true 0 0
    if ($r.Failed) { throw 'required attestations that verify should install' }
    if ($r.Log.Count -ne 2) { throw "expected two gh attestation calls, got: $($r.Log -join ' | ')" }
    $sbomCall = @($r.Log | Where-Object { $_ -match '--predicate-type https://spdx\.dev/Document/v2\.3' })
    if ($sbomCall.Count -ne 1 -or $sbomCall[0] -notmatch '--signer-workflow get2knowio/deacon/\.github/workflows/release\.yml') {
        throw "SBOM attestation call missing or not pinned to the release workflow: $($r.Log -join ' | ')"
    }
    Assert-Version $bin 'deacon 0.0.3'
    Write-Host 'ok: pwsh verifies provenance and the SBOM attestation'

    $r = Invoke-AttestedInstall 'v0.0.4' $true 0 1
    if (-not $r.Failed) { throw 'a failed SBOM attestation should refuse the install when required' }
    Assert-Version $bin 'deacon 0.0.3'
    Write-Host 'ok: pwsh required SBOM attestation failure does not install'

    $r = Invoke-AttestedInstall 'v0.0.5' $false 0 1
    if ($r.Failed) { throw 'a release without a Sigstore bundle should install on provenance alone' }
    if ($r.Log.Count -ne 1 -or $r.Log[0] -match '--predicate-type') {
        throw "a pre-SBOM release should get the provenance check only: $($r.Log -join ' | ')"
    }
    Assert-Version $bin 'deacon 0.0.5'
    Write-Host 'ok: pwsh release without a bundle predates SBOM attestations'
} finally {
    $env:PATH = $savedPath
    Remove-Item Env:DEACON_REQUIRE_ATTESTATION, Env:GH_EXIT, Env:GH_SBOM_EXIT, Env:GH_LOG -ErrorAction SilentlyContinue
}

Write-Host 'pwsh installer tests passed'

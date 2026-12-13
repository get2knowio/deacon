# Hermetic PowerShell installer checks. Invoked by run.sh when pwsh exists.
$ErrorActionPreference = 'Stop'
$Root = Resolve-Path (Join-Path $PSScriptRoot '../../..')
$Install = Join-Path $Root 'scripts/install.ps1'

function New-Fixture([string]$Version, [string]$Payload) {
    $root = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-ps1-" + [guid]::NewGuid().ToString('n'))
    $assets = Join-Path $root 'assets'
    New-Item -ItemType Directory -Path $assets | Out-Null
    $work = Join-Path $root 'work'
    New-Item -ItemType Directory -Path $work | Out-Null
    Set-Content -LiteralPath (Join-Path $work 'deacon') -Value "#!/bin/sh`nprintf '%s\n' '$Payload'`n" -NoNewline
    Set-Content -LiteralPath (Join-Path $work 'README.md') -Value 'readme'
    Set-Content -LiteralPath (Join-Path $work 'LICENSE') -Value 'license'
    $os = 'linux'
    if ($env:OS -eq 'Windows_NT') { $os = 'windows' }
    $arch = 'x86_64'
    $triple = if ($os -eq 'windows') { "$arch-pc-windows-msvc" } else { "$arch-unknown-linux-gnu" }
    $ext = if ($os -eq 'windows') { 'zip' } else { 'tar.gz' }
    $name = "deacon-$Version-$triple.$ext"
    $archive = Join-Path $assets $name
    if ($ext -eq 'tar.gz') {
        & tar -czf $archive -C $work deacon README.md LICENSE
        if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
    } else {
        Compress-Archive -Path (Join-Path $work '*') -DestinationPath $archive
    }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $assets 'SHA256SUMS') -Value "$hash  $name"
    Set-Content -LiteralPath (Join-Path $root 'latest_tag') -Value $Version
    return $root
}

$fix = New-Fixture 'v0.0.1' 'deacon 0.0.1'
$dest = Join-Path ([System.IO.Path]::GetTempPath()) ("deacon-ps1-dest-" + [guid]::NewGuid().ToString('n'))
New-Item -ItemType Directory -Path $dest | Out-Null
$env:DEACON_FIXTURE_ROOT = $fix
$env:DEACON_INSTALL_DIR = $dest
$env:DEACON_VERSION = 'v0.0.1'
$env:DEACON_FORCE = 'true'
$env:DEACON_SKIP_ATTESTATION = 'true'
$env:DEACON_REQUIRE_ATTESTATION = $null
& $Install
$bin = Join-Path $dest 'deacon'
if ($env:OS -eq 'Windows_NT') { $bin = "$bin.exe" }
$ver = & $bin --version
if ($ver -notmatch 'deacon 0.0.1') { throw "unexpected version: $ver" }
Write-Host 'ok: pwsh install'

$sums = Join-Path (Join-Path $fix 'assets') 'SHA256SUMS'
Set-Content -LiteralPath $sums -Value ('bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  deacon-v0.0.1-placeholder')
$failed = $false
try { & $Install } catch { $failed = $true }
if (-not $failed) { throw 'checksum mismatch should have failed' }
$ver2 = & $bin --version
if ($ver2 -notmatch 'deacon 0.0.1') { throw "mismatch replaced the binary: $ver2" }
Write-Host 'ok: pwsh checksum mismatch preserves the binary'

$fix2 = New-Fixture 'v0.0.2' 'deacon 0.0.2'
$env:DEACON_FIXTURE_ROOT = $fix2
$env:DEACON_VERSION = 'v0.0.2'
$env:DEACON_FORCE = 'true'
& $Install
$ver3 = & $bin --version
if ($ver3 -notmatch 'deacon 0.0.2') { throw "upgrade did not replace the binary: $ver3" }
Write-Host 'ok: pwsh upgrade replaces the previous binary'
Write-Host 'pwsh installer tests passed'

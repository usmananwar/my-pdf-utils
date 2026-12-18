# Build the Windows installer and portable ZIP.
#
#   powershell -ExecutionPolicy Bypass -File packaging\windows\build-windows.ps1
#
# Requires: Rust 1.88, Python 3.11+, 7-Zip, and Inno Setup 6 (ISCC.exe).
# Release builds set RUSTFLAGS="-C target-feature=+crt-static" so the
# executables carry the C runtime statically (no VC++ redistributable needed;
# the UCRT ships with Windows 10+). Set the same flag for local packaging.
# Environment: MPDFU_VERSION, MPDFU_TAG, MPDFU_COMMIT, BUILD_DIR,
# CARGO_TARGET_DIR. Everything is staged under BUILD_DIR (default
# build/release-windows); nothing is written into the source tree.
#
# The installer bundles the OCR helper and English data, printer scripts,
# offline docs, licenses, notices and SBOM. No step downloads anything at
# install time and the product has no auto-updater.

[CmdletBinding()]
param(
    [string]$BuildDir = $(if ($env:BUILD_DIR) { $env:BUILD_DIR } else { 'build/release-windows' })
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $repoRoot

$version = if ($env:MPDFU_VERSION) { $env:MPDFU_VERSION } else { '0.1.0' }
$tag = if ($env:MPDFU_TAG) { $env:MPDFU_TAG } else { "v$version" }
$commit = if ($env:MPDFU_COMMIT) { $env:MPDFU_COMMIT } else {
    try { (& git rev-parse HEAD 2>$null).Trim() } catch { 'unknown' }
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$releaseDir = Join-Path $targetDir 'release'
$stage = Join-Path $BuildDir 'stage'
$app = Join-Path $stage 'app'
$dist = Join-Path $BuildDir 'dist'

if (Test-Path $BuildDir) { Remove-Item -Recurse -Force $BuildDir }
New-Item -ItemType Directory -Force -Path $app, $dist | Out-Null

function Invoke-Native {
    param([string]$Exe, [string[]]$Arguments)
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe exited with $LASTEXITCODE" }
}

$python = (Get-Command python).Source

Write-Host '== binaries =='
New-Item -ItemType Directory -Force -Path (Join-Path $app 'bin') | Out-Null
foreach ($name in 'mpdfu', 'my-pdf-utils', 'mpdfu-printer') {
    Copy-Item (Join-Path $releaseDir "$name.exe") (Join-Path $app "bin\$name.exe")
}

Write-Host '== OCR helper and pinned language data =='
Invoke-Native $python @('tools/release/fetch_ocr_assets.py', '--platform', 'windows',
    '--dest', (Join-Path $stage 'ocr'))
Copy-Item -Recurse (Join-Path $stage 'ocr') (Join-Path $app 'ocr')

Write-Host '== printer assets =='
New-Item -ItemType Directory -Force -Path (Join-Path $app 'print') | Out-Null
Copy-Item -Recurse (Join-Path $repoRoot 'tools\print\windows') (Join-Path $app 'print\windows')

Write-Host '== SBOM and notices =='
Invoke-Native $python @('tools/verify/sbom_audit.py', '--out', (Join-Path $stage 'sbom'),
    '--self-test', '--report-json', (Join-Path $stage 'sbom\report.json'))
Invoke-Native $python @('tools/release/make_notices.py',
    '--out', (Join-Path $stage 'licenses\THIRD-PARTY-NOTICES.md'),
    '--version', $version, '--commit', $commit,
    '--ocr-notice', 'packaging/notices/OCR-NOTICE.md')

Write-Host '== offline docs, licenses and build info =='
$helperVersion = (& (Join-Path $app 'ocr\tesseract.exe') --version 2>&1 | Select-Object -First 1)
$helperHash = (Get-FileHash (Join-Path $app 'ocr\tesseract.exe') -Algorithm SHA256).Hash.ToLower()
$stageCommon = @('tools/release/stage_common.py',
    '--root', $app,
    '--platform', 'windows-x64', '--version', $version, '--tag', $tag, '--commit', $commit,
    '--notices', (Join-Path $stage 'licenses\THIRD-PARTY-NOTICES.md'),
    '--sbom', (Join-Path $stage 'sbom'),
    '--helper-version', $helperVersion, '--helper-sha256', $helperHash,
    '--reproducible-notes', 'MSVC toolchain pinned by rust-toolchain.toml; Cargo.lock locked; static CRT (+crt-static); Windows Tesseract installer pinned by SHA-256.')
Invoke-Native $python $stageCommon

Write-Host '== content audit =='
Invoke-Native $python @('tools/release/audit_package.py', '--layout', 'windows',
    '--root', $app, '--version', $version,
    '--report-json', (Join-Path $stage 'audit-windows.json'))

Write-Host '== portable ZIP =='
$zip = Join-Path $dist "my-pdf-utils-$version-windows-x64-portable.zip"
Compress-Archive -Path (Join-Path $app '*') -DestinationPath $zip -CompressionLevel Optimal

Write-Host '== Inno Setup installer =='
$isccCandidates = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
) | Where-Object { $_ -and (Test-Path $_) }
if (-not $isccCandidates) { throw 'ISCC.exe not found; install Inno Setup 6 (choco install innosetup)' }
$iscc = @($isccCandidates)[0]
$env:MPDFU_VERSION = $version
$env:MPDFU_STAGE = (Resolve-Path $app).Path
$env:MPDFU_DIST = (Resolve-Path $dist).Path
Invoke-Native $iscc @('packaging\windows\mpdfu.iss')

Write-Host '== checksums =='
Copy-Item (Join-Path $stage 'sbom\spdx-inventory.json') (Join-Path $dist 'spdx-inventory.json')
Copy-Item (Join-Path $stage 'licenses\THIRD-PARTY-NOTICES.md') (Join-Path $dist 'THIRD-PARTY-NOTICES.md')
Get-ChildItem (Join-Path $stage 'audit-*.json') -ErrorAction SilentlyContinue |
    Copy-Item -Destination $dist
Invoke-Native $python @('tools/release/generate_checksums.py', '--dir', $dist)
Get-ChildItem $dist | Format-Table Name, Length

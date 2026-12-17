<#
.SYNOPSIS
    Offline smoke test for the Windows virtual-printer scripts.

.DESCRIPTION
    Usage:
        powershell -ExecutionPolicy Bypass -File tools\print\windows\smoke.ps1 [-HelperPath <path>]

    Parses install.ps1, uninstall.ps1, and verify.ps1, then exercises
    their no-change entry points in throwaway folders:
    install.ps1 -DryRun and uninstall.ps1 -DryRun must exit 0, and
    verify.ps1 must exit 1 with FAIL lines when nothing is installed.
    Needs no administrator rights and changes nothing on the system.

    The helper must be built first:
        cargo build -p mpdfu-conversion

.PARAMETER HelperPath
    Built mpdfu-printer.exe. Defaults to the release build under
    target\, then the debug build.

.NOTES
    Offline only. See tools/print/README.md.
#>
[CmdletBinding()]
param(
    [string]$HelperPath
)

$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$failures = 0

function Step([string]$Label, [bool]$Ok, [string]$Detail) {
    if ($Ok) {
        Write-Host "PASS: $Label"
    }
    else {
        $script:failures += 1
        Write-Host "FAIL: $Label ($Detail)" -ForegroundColor Red
    }
}

# The scripts call exit, so run each one in a child shell.
$shellExe = (Get-Process -Id $PID).Path
if (-not $shellExe) {
    Write-Host 'smoke: cannot locate the PowerShell executable.' -ForegroundColor Red
    exit 2
}

foreach ($script in @('install.ps1', 'uninstall.ps1', 'verify.ps1')) {
    $path = Join-Path $here $script
    $tokens = $null
    $errors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors) | Out-Null
    $message = ($errors | ForEach-Object { $_.Message }) -join '; '
    Step "parse $script" ($errors.Count -eq 0) $message
}

if (-not $HelperPath) {
    $repoRoot = (Resolve-Path (Join-Path $here '..\..\..')).Path
    foreach ($candidate in @(
        (Join-Path $repoRoot 'target\release\mpdfu-printer.exe'),
        (Join-Path $repoRoot 'target\debug\mpdfu-printer.exe')
    )) {
        if (Test-Path -LiteralPath $candidate) {
            $HelperPath = $candidate
            break
        }
    }
}
if (-not $HelperPath -or -not (Test-Path -LiteralPath $HelperPath -PathType Leaf)) {
    Step 'helper binary present' $false 'build it first: cargo build -p mpdfu-conversion (or pass -HelperPath)'
    exit 1
}
$HelperPath = (Resolve-Path -LiteralPath $HelperPath).Path

$sandbox = Join-Path ([System.IO.Path]::GetTempPath()) ('mpdfu-print-smoke-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $sandbox | Out-Null
try {
    $installDir = Join-Path $sandbox 'printer'
    $spoolDir = Join-Path $sandbox 'spool'
    $outDir = Join-Path $sandbox 'out'
    $printerName = 'My PDF Utils Printer Smoke'

    $installOutput = & $shellExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $here 'install.ps1') `
        -DryRun -HelperPath $HelperPath -InstallDir $installDir -SpoolDir $spoolDir `
        -OutputDir $outDir -PrinterName $printerName 2>&1
    $installCode = $LASTEXITCODE
    $installText = ($installOutput | ForEach-Object { "$_" }) -join "`n"
    Step 'install.ps1 -DryRun exits 0' ($installCode -eq 0) "exit $installCode`n$installText"
    Step 'install.ps1 -DryRun validates prerequisites' ($installText -match 'Dry run: prerequisites validated') $installText

    $missingOutput = & $shellExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $here 'install.ps1') `
        -DryRun -HelperPath (Join-Path $sandbox 'missing.exe') -InstallDir $installDir `
        -SpoolDir $spoolDir -OutputDir $outDir -PrinterName $printerName 2>&1
    $missingCode = $LASTEXITCODE
    $missingText = ($missingOutput | ForEach-Object { "$_" }) -join "`n"
    Step 'install.ps1 rejects a missing helper' (($missingCode -eq 2) -and ($missingText -match 'helper not found')) "exit $missingCode`n$missingText"

    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $isAdmin) {
        $elevationOutput = & $shellExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $here 'install.ps1') `
            -HelperPath $HelperPath -InstallDir $installDir -SpoolDir $spoolDir `
            -OutputDir $outDir -PrinterName $printerName 2>&1
        $elevationCode = $LASTEXITCODE
        $elevationText = ($elevationOutput | ForEach-Object { "$_" }) -join "`n"
        Step 'install.ps1 explains the required elevation' (($elevationCode -eq 2) -and ($elevationText -match 'Administrator privileges are required')) "exit $elevationCode`n$elevationText"
    }
    else {
        Write-Host 'PASS: elevation check skipped (the smoke shell is already elevated)'
    }

    $uninstallOutput = & $shellExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $here 'uninstall.ps1') `
        -DryRun -InstallDir $installDir -SpoolDir $spoolDir -OutputDir $outDir -PrinterName $printerName 2>&1
    $uninstallCode = $LASTEXITCODE
    $uninstallText = ($uninstallOutput | ForEach-Object { "$_" }) -join "`n"
    Step 'uninstall.ps1 -DryRun exits 0' ($uninstallCode -eq 0) "exit $uninstallCode`n$uninstallText"
    Step 'uninstall.ps1 -DryRun makes no changes' ($uninstallText -match 'Dry run: no changes made') $uninstallText

    $verifyOutput = & $shellExe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $here 'verify.ps1') `
        -InstallDir $installDir -SpoolDir $spoolDir -OutputDir $outDir -PrinterName $printerName 2>&1
    $verifyCode = $LASTEXITCODE
    $verifyText = ($verifyOutput | ForEach-Object { "$_" }) -join "`n"
    Step 'verify.ps1 reports FAIL for a missing install' (($verifyCode -eq 1) -and ($verifyText -match 'FAIL: printer queue exists')) "exit $verifyCode`n$verifyText"
}
finally {
    Remove-Item -LiteralPath $sandbox -Recurse -Force -ErrorAction SilentlyContinue
}

if ($failures -gt 0) {
    Write-Host "smoke: $failures check(s) failed." -ForegroundColor Red
    exit 1
}
Write-Host 'smoke: all Windows script checks passed.'
exit 0

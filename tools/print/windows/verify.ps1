<#
.SYNOPSIS
    Verifies the My PDF Utils virtual printer installation on Windows.

.DESCRIPTION
    Usage:
        powershell -ExecutionPolicy Bypass -File tools\print\windows\verify.ps1 [-PrinterName <name>] [-InstallDir <dir>] [-SpoolDir <dir>] [-OutputDir <dir>]

    Read-only checks (no administrator rights needed): the printer
    queue and its driver/port, the installed helper executable, the
    watcher scheduled task, and the spool and output folders
    (including a write probe in the output folder, removed
    immediately). Prints PASS/FAIL per check and exits 1 if any
    required check fails, 0 otherwise.

.PARAMETER PrinterName
    Name of the virtual printer queue. Default: My PDF Utils Printer.

.PARAMETER InstallDir
    Folder the helper was copied to. Default:
    %LOCALAPPDATA%\my-pdf-utils\printer.

.PARAMETER SpoolDir
    Folder the queue's local file port writes to. Default:
    %LOCALAPPDATA%\my-pdf-utils\print-spool.

.PARAMETER OutputDir
    Folder finished PDFs are written to.
    Default: Documents\my-pdf-utils\printed.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\print\windows\verify.ps1

.NOTES
    Offline only. See tools/print/README.md.
#>
[CmdletBinding()]
param(
    [string]$PrinterName = 'My PDF Utils Printer',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\printer'),
    [string]$SpoolDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\print-spool'),
    [string]$OutputDir = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'my-pdf-utils\printed')
)

$failures = 0
function Check([string]$Label, [bool]$Ok, [string]$Detail) {
    if ($Ok) {
        Write-Host "PASS: $Label ($Detail)"
    }
    else {
        $script:failures += 1
        Write-Host "FAIL: $Label ($Detail)" -ForegroundColor Red
    }
}

$SpoolFile = Join-Path $SpoolDir 'current.pdf'
$HelperFile = Join-Path $InstallDir 'mpdfu-printer.exe'

$printer = Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue
if ($printer) {
    Check 'printer queue exists' $true "$($printer.Name), driver $($printer.DriverName), port $($printer.PortName)"
    Check 'printer port is the spool file' ($printer.PortName -eq $SpoolFile) $printer.PortName
}
else {
    Check 'printer queue exists' $false "no printer named '$PrinterName'"
}
Check 'printer port registered' ([bool](Get-PrinterPort -Name $SpoolFile -ErrorAction SilentlyContinue)) $SpoolFile

if (Test-Path -LiteralPath $HelperFile -PathType Leaf) {
    $versionOutput = & $HelperFile --version 2>&1
    Check 'helper executable runs' ($LASTEXITCODE -eq 0) "$HelperFile -> $versionOutput"
}
else {
    Check 'helper executable runs' $false "missing $HelperFile"
}

$task = Get-ScheduledTask -TaskName 'My PDF Utils Printer Watcher' -ErrorAction SilentlyContinue
if ($task) {
    Check 'watcher scheduled task exists' $true "state $($task.State)"
}
else {
    Check 'watcher scheduled task exists' $false 'task not registered'
}

Check 'spool folder exists' (Test-Path -LiteralPath $SpoolDir -PathType Container) $SpoolDir

if (Test-Path -LiteralPath $OutputDir -PathType Container) {
    $probe = Join-Path $OutputDir ('.mpdfu-printer-verify-' + [guid]::NewGuid().ToString('N') + '.tmp')
    try {
        [System.IO.File]::WriteAllText($probe, 'probe')
        Check 'output folder writable' $true $OutputDir
    }
    catch {
        Check 'output folder writable' $false "$OutputDir - $($_.Exception.Message)"
    }
    finally {
        if (Test-Path -LiteralPath $probe) { Remove-Item -LiteralPath $probe -Force }
    }
}
else {
    Check 'output folder writable' $false "missing $OutputDir"
}

if ($failures -gt 0) {
    Write-Host "verify: $failures check(s) failed." -ForegroundColor Red
    exit 1
}
Write-Host 'verify: all checks passed.'
exit 0

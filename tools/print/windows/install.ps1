<#
.SYNOPSIS
    Installs the My PDF Utils virtual printer queue on Windows.

.DESCRIPTION
    Usage:
        powershell -ExecutionPolicy Bypass -File tools\print\windows\install.ps1 [-DryRun] [-HelperPath <path>] [-PrinterName <name>] [-OutputDir <dir>] [-SpoolDir <dir>] [-InstallDir <dir>]

    The script registers a print queue that uses an inbox Windows
    driver (no custom or vendor driver is installed) writing to a
    local file port in the spool folder. A per-user scheduled task
    then runs the installed mpdfu-printer helper in --watch-dir mode;
    each finished spool file is rendered through the shared engine,
    written atomically to the output folder with collision-safe
    naming, and the spool file is removed.

    Changing the print queue requires an elevated (Administrator)
    PowerShell session. Without elevation the script explains this
    and exits 2 without making changes. Normal printing never needs
    administrator rights. Use -DryRun to validate the helper, driver,
    and plan without changing anything.

    No network access is used at any point, and no shell command is
    built from job data: the scheduled task action passes the spool
    and output paths as quoted arguments to the helper.

.PARAMETER PrinterName
    Name of the virtual printer queue. Default: My PDF Utils Printer.

.PARAMETER HelperPath
    Path to a built mpdfu-printer.exe. Defaults to the release build
    under target\ (then the debug build) relative to this repo.

.PARAMETER InstallDir
    Folder the helper is copied to. Default is per-user under
    %LOCALAPPDATA%\my-pdf-utils\printer.

.PARAMETER OutputDir
    Folder finished PDFs are written to.
    Default: Documents\my-pdf-utils\printed.

.PARAMETER SpoolDir
    Folder the queue's local file port writes the current job to.
    Default: %LOCALAPPDATA%\my-pdf-utils\print-spool.

.PARAMETER DriverCandidates
    Inbox driver names tried, in order, when no candidate is already
    installed. Only inbox drivers are used; nothing is downloaded.

.PARAMETER DryRun
    Print the plan and validate prerequisites; change nothing.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\print\windows\install.ps1 -DryRun

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\print\windows\install.ps1
    (run from an elevated PowerShell session)

.NOTES
    Offline only. Depends on Windows inbox print components only.
    See tools/print/README.md for mechanics and limitations.
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$PrinterName = 'My PDF Utils Printer',
    [string]$HelperPath,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\printer'),
    [string]$OutputDir = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'my-pdf-utils\printed'),
    [string]$SpoolDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\print-spool'),
    [string[]]$DriverCandidates = @('Microsoft Print to PDF', 'Generic / Text Only', 'Microsoft XPS Document Writer'),
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$TaskName = 'My PDF Utils Printer Watcher'
$SpoolFile = Join-Path $SpoolDir 'current.pdf'
$HelperDest = Join-Path $InstallDir 'mpdfu-printer.exe'

function Fail([string]$Message, [int]$Code = 2) {
    Write-Host "mpdfu-printer install: ERROR: $Message" -ForegroundColor Red
    exit $Code
}

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]$identity
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Quote-Arg([string]$Value) {
    if ($Value -match '[\s"]') {
        return '"' + ($Value -replace '"', '\"') + '"'
    }
    return $Value
}

try {
    if ([string]::IsNullOrWhiteSpace($PrinterName) -or $PrinterName -match '["\r\n]') {
        Fail "PrinterName '$PrinterName' is not usable: use a non-empty name without quotes or line breaks."
    }
    foreach ($pathValue in @($InstallDir, $OutputDir, $SpoolDir)) {
        if ($pathValue -match '["\r\n]') {
            Fail "Path '$pathValue' contains a quote or line break and cannot be passed safely to the helper."
        }
    }

    if (-not $HelperPath) {
        $repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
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
        Fail "mpdfu-printer helper not found. Build it first with: cargo build --release -p mpdfu-conversion  (or pass -HelperPath <path>)."
    }
    $HelperPath = (Resolve-Path -LiteralPath $HelperPath).Path

    # Pick an already-installed inbox driver, if any.
    $installedDrivers = @()
    try { $installedDrivers = @(Get-PrinterDriver -ErrorAction Stop | ForEach-Object { $_.Name }) } catch { $installedDrivers = @() }
    $ChosenDriver = $null
    foreach ($candidate in $DriverCandidates) {
        foreach ($installed in $installedDrivers) {
            if ($installed -ieq $candidate) {
                $ChosenDriver = $installed
                break
            }
        }
        if ($ChosenDriver) { break }
    }

    Write-Host 'My PDF Utils virtual printer - install plan'
    Write-Host "  Printer:   $PrinterName"
    Write-Host "  Driver:    $(if ($ChosenDriver) { $ChosenDriver } else { '(none of the inbox candidates is installed yet; will try to add one)' })"
    Write-Host "  Port:      $SpoolFile (local file port)"
    Write-Host "  Helper:    $HelperPath"
    Write-Host "  Installs to: $HelperDest"
    Write-Host "  Output:    $OutputDir"
    Write-Host "  Spool:     $SpoolDir"
    Write-Host "  Watcher:   scheduled task '$TaskName' (mpdfu-printer --watch-dir)"

    $effectiveDryRun = $DryRun -or $WhatIfPreference
    if ($effectiveDryRun) {
        if (-not $ChosenDriver) {
            Write-Warning "Dry run: no candidate inbox driver is installed ($($DriverCandidates -join ', ')). A real install will try Add-PrinterDriver for each candidate and fail with instructions if the OS refuses."
        }
        Write-Host 'Dry run: prerequisites validated; no changes made.'
        exit 0
    }

    if (-not (Test-IsAdmin)) {
        Fail "Administrator privileges are required to add a Windows printer queue and port. Re-run this script from an elevated PowerShell session (right-click PowerShell -> Run as administrator). To preview the plan without changes, re-run with -DryRun."
    }

    if (-not $ChosenDriver) {
        foreach ($candidate in $DriverCandidates) {
            try {
                Add-PrinterDriver -Name $candidate -ErrorAction Stop
                $ChosenDriver = $candidate
                break
            }
            catch {
                Write-Host "  Driver '$candidate' could not be added: $($_.Exception.Message)"
            }
        }
        if (-not $ChosenDriver) {
            Fail "No usable inbox printer driver could be added. Installed drivers are: $($installedDrivers -join ', '). See tools/print/README.md (Windows driver notes) for manual steps."
        }
    }

    if ($PSCmdlet.ShouldProcess($PrinterName, 'create directories and copy helper')) {
        New-Item -ItemType Directory -Force -Path $InstallDir, $OutputDir, $SpoolDir | Out-Null
        Copy-Item -LiteralPath $HelperPath -Destination $HelperDest -Force
    }

    if ($PSCmdlet.ShouldProcess($SpoolFile, 'register local file port')) {
        if (-not (Get-PrinterPort -Name $SpoolFile -ErrorAction SilentlyContinue)) {
            try {
                Add-PrinterPort -Name $SpoolFile -ErrorAction Stop
            }
            catch {
                Write-Warning "Add-PrinterPort failed for the spool file port: $($_.Exception.Message). Continuing: the queue creation below uses the same port name."
            }
        }
    }

    $existing = Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue
    if ($existing -and ($existing.PortName -ne $SpoolFile -or $existing.DriverName -ne $ChosenDriver)) {
        if ($PSCmdlet.ShouldProcess($PrinterName, 'remove mismatched existing queue')) {
            Remove-Printer -Name $PrinterName
            $existing = $null
        }
    }
    if (-not $existing -and $PSCmdlet.ShouldProcess($PrinterName, 'add printer queue')) {
        Add-Printer -Name $PrinterName -DriverName $ChosenDriver -PortName $SpoolFile
    }

    if ($PSCmdlet.ShouldProcess($TaskName, 'register watcher scheduled task')) {
        $arguments = '--watch-dir ' + (Quote-Arg $SpoolDir) + ' --out-dir ' + (Quote-Arg $OutputDir)
        $action = New-ScheduledTaskAction -Execute $HelperDest -Argument $arguments
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
        $settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
        Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
        Start-ScheduledTask -TaskName $TaskName
    }

    $printer = Get-Printer -Name $PrinterName -ErrorAction Stop
    Write-Host "Installed printer '$($printer.Name)' (driver $($printer.DriverName), port $($printer.PortName))."
    & $HelperDest --version
    if ($LASTEXITCODE -ne 0) { Fail "Installed helper failed its --version check (exit $LASTEXITCODE)." 1 }
    Write-Host 'Install complete. Print from any application to the new queue; PDFs appear in the output folder.'
}
catch {
    Fail $_.Exception.Message 1
}

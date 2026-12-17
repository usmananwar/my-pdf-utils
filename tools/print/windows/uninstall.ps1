<#
.SYNOPSIS
    Uninstalls the My PDF Utils virtual printer queue on Windows.

.DESCRIPTION
    Usage:
        powershell -ExecutionPolicy Bypass -File tools\print\windows\uninstall.ps1 [-DryRun] [-PrinterName <name>] [-InstallDir <dir>] [-SpoolDir <dir>] [-OutputDir <dir>]

    Removes the print queue, unregisters the watcher scheduled task,
    removes the spool file port registration, and deletes the
    product-owned helper copy and any leftover spool file. The
    output folder and every PDF in it are user documents and are
    never touched. The inbox Windows driver the queue reused is a
    shared system component (not product-owned) and is intentionally
    left installed.

    Removing the queue requires an elevated PowerShell session;
    without it the script explains this and exits 2. Use -DryRun to
    preview the plan without changing anything.

.PARAMETER PrinterName
    Name of the virtual printer queue. Default: My PDF Utils Printer.

.PARAMETER InstallDir
    Folder the helper was copied to. Default:
    %LOCALAPPDATA%\my-pdf-utils\printer. Only the helper executable
    inside it is removed, and the folder itself only if left empty.

.PARAMETER SpoolDir
    Folder the queue's local file port writes to. Default:
    %LOCALAPPDATA%\my-pdf-utils\print-spool. Only the leftover spool
    file (current.pdf) is removed, and the folder only if empty.

.PARAMETER OutputDir
    Folder finished PDFs are written to. Informational only: this
    folder and its contents are always left untouched.

.PARAMETER DryRun
    Print the plan and validate; change nothing.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\print\windows\uninstall.ps1 -DryRun

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\print\windows\uninstall.ps1
    (run from an elevated PowerShell session)

.NOTES
    Offline only. See tools/print/README.md.
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$PrinterName = 'My PDF Utils Printer',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\printer'),
    [string]$SpoolDir = (Join-Path $env:LOCALAPPDATA 'my-pdf-utils\print-spool'),
    [string]$OutputDir = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'my-pdf-utils\printed'),
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$TaskName = 'My PDF Utils Printer Watcher'
$SpoolFile = Join-Path $SpoolDir 'current.pdf'
$HelperFile = Join-Path $InstallDir 'mpdfu-printer.exe'

function Fail([string]$Message, [int]$Code = 2) {
    Write-Host "mpdfu-printer uninstall: ERROR: $Message" -ForegroundColor Red
    exit $Code
}

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]$identity
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

try {
    Write-Host 'My PDF Utils virtual printer - uninstall plan'
    Write-Host "  Printer:  $PrinterName"
    Write-Host "  Task:     $TaskName"
    Write-Host "  Port:     $SpoolFile"
    Write-Host "  Helper:   $HelperFile (removed; folder only if empty)"
    Write-Host "  Spool:    $SpoolFile (removed if present; folder only if empty)"
    Write-Host "  Output:   $OutputDir (kept - user documents are never removed)"
    Write-Host '  Driver:   inbox Windows driver is shared system software and is left installed'

    $effectiveDryRun = $DryRun -or $WhatIfPreference
    if ($effectiveDryRun) {
        Write-Host 'Dry run: no changes made.'
        exit 0
    }
    if (-not (Test-IsAdmin)) {
        Fail "Administrator privileges are required to remove a Windows printer queue. Re-run this script from an elevated PowerShell session. To preview the plan without changes, re-run with -DryRun."
    }

    $task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    if ($task -and $PSCmdlet.ShouldProcess($TaskName, 'stop and unregister watcher task')) {
        Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "Removed scheduled task '$TaskName'."
    }

    $printer = Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue
    if ($printer -and $PSCmdlet.ShouldProcess($PrinterName, 'remove printer queue')) {
        Remove-Printer -Name $PrinterName -Confirm:$false
        Write-Host "Removed printer '$PrinterName'."
    }

    if ((Get-PrinterPort -Name $SpoolFile -ErrorAction SilentlyContinue) -and $PSCmdlet.ShouldProcess($SpoolFile, 'remove spool file port')) {
        try {
            Remove-PrinterPort -Name $SpoolFile -ErrorAction Stop
            Write-Host "Removed port '$SpoolFile'."
        }
        catch {
            Write-Warning "Port '$SpoolFile' could not be removed: $($_.Exception.Message). The final scan below will report it; remove it manually with: Remove-PrinterPort -Name '$SpoolFile'"
        }
    }

    if ((Test-Path -LiteralPath $HelperFile) -and $PSCmdlet.ShouldProcess($HelperFile, 'remove installed helper')) {
        Remove-Item -LiteralPath $HelperFile -Force
        Write-Host "Removed helper '$HelperFile'."
    }
    if ((Test-Path -LiteralPath $InstallDir) -and -not (Get-ChildItem -LiteralPath $InstallDir -Force)) {
        Remove-Item -LiteralPath $InstallDir -Force
    }

    if ((Test-Path -LiteralPath $SpoolFile) -and $PSCmdlet.ShouldProcess($SpoolFile, 'remove leftover spool file')) {
        Remove-Item -LiteralPath $SpoolFile -Force
        Write-Host "Removed leftover spool file '$SpoolFile'."
    }
    if ((Test-Path -LiteralPath $SpoolDir) -and -not (Get-ChildItem -LiteralPath $SpoolDir -Force)) {
        Remove-Item -LiteralPath $SpoolDir -Force
    }

    # Post-uninstall scan: no queue, task, port, helper, or spool file may remain.
    $leftovers = @()
    if (Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue) { $leftovers += "printer queue '$PrinterName'" }
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) { $leftovers += "scheduled task '$TaskName'" }
    if (Get-PrinterPort -Name $SpoolFile -ErrorAction SilentlyContinue) { $leftovers += "printer port '$SpoolFile'" }
    if (Test-Path -LiteralPath $HelperFile) { $leftovers += "helper '$HelperFile'" }
    if (Test-Path -LiteralPath $SpoolFile) { $leftovers += "spool file '$SpoolFile'" }
    if ($leftovers.Count -gt 0) {
        Fail ("Uninstall incomplete; still present: " + ($leftovers -join ', ')) 1
    }
    Write-Host 'Uninstall complete. No printer queue, watcher task, or product files remain (output PDFs were kept).'
}
catch {
    Fail $_.Exception.Message 1
}

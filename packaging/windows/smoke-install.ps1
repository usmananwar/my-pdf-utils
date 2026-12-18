# Install/uninstall/upgrade/offline smoke test for the Windows installer.
#
#   powershell -ExecutionPolicy Bypass -File packaging\windows\smoke-install.ps1 `
#       -Dist build\release-windows\dist
#
# Installs silently, checks the GUI/CLI version and headless smoke paths,
# performs a real OCR round trip through the bundled helper and English data,
# dry-runs the virtual-printer install, reinstalls (upgrade path), then
# uninstalls and asserts the install directory, Start Menu folder and PATH
# entry are gone. The portable ZIP is extracted and exercised the same way
# (CLI/GUI launch and bundled-helper OCR). When run elevated, Windows Firewall
# rules block outbound traffic for the product executables during the OCR run
# (removed afterwards); otherwise that hard isolation check is skipped and
# reported.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Dist,
    [string]$Version = $(if ($env:MPDFU_VERSION) { $env:MPDFU_VERSION } else { '0.1.0' }),
    [switch]$SkipFirewall
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
Set-Location $repoRoot

function Fail([string]$Message) {
    Write-Host "FAIL: $Message" -ForegroundColor Red
    exit 1
}
function Pass([string]$Message) {
    Write-Host "PASS: $Message" -ForegroundColor Green
}

$setup = Get-ChildItem (Join-Path $Dist '*windows-x64-setup.exe') -ErrorAction SilentlyContinue |
    Select-Object -First 1
if (-not $setup) { Fail "installer not found in $Dist" }
$installDir = Join-Path $env:ProgramFiles 'my-pdf-utils'
$work = Join-Path $env:RUNNER_TEMP ("mpdfu-smoke-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path $work | Out-Null
$python = (Get-Command python).Source

function Install-Product {
    $proc = Start-Process -FilePath $setup.FullName -Wait -PassThru -ArgumentList @(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/DIR=`"$installDir`""
    )
    if ($proc.ExitCode -ne 0) { Fail "installer exited $($proc.ExitCode)" }
}

try {
    Write-Host '== install =='
    Install-Product
    foreach ($file in 'bin\mpdfu.exe', 'bin\my-pdf-utils.exe', 'bin\mpdfu-printer.exe',
        'ocr\tesseract.exe', 'ocr\tessdata\eng.traineddata', 'docs\index.md',
        'licenses\THIRD-PARTY-NOTICES.md', 'sbom\spdx-inventory.json') {
        if (-not (Test-Path (Join-Path $installDir $file))) { Fail "missing installed file: $file" }
    }
    Pass 'installer placed binaries, OCR assets, docs, notices and SBOM'

    $cli = Join-Path $installDir 'bin\mpdfu.exe'
    $gui = Join-Path $installDir 'bin\my-pdf-utils.exe'
    & $cli --version
    if ($LASTEXITCODE -ne 0) { Fail 'mpdfu --version' }
    $help = & $cli --help
    if ($LASTEXITCODE -ne 0 -or ($help -join "`n") -notmatch 'ocr') { Fail 'mpdfu --help' }
    & $gui --version
    if ($LASTEXITCODE -ne 0) { Fail 'GUI --version' }
    & $gui --smoke-exit
    if ($LASTEXITCODE -ne 0) { Fail 'GUI --smoke-exit' }
    Pass 'CLI and GUI launch and report version/help'

    Write-Host '== OCR through the bundled helper =='
    & $python tools/verify/fixtures.py build --out "$work\fixtures" --categories ocr | Out-Null
    $sample = Join-Path $work 'fixtures\ocr-01.png'
    $env:MPDFU_TESSERACT = Join-Path $installDir 'ocr\tesseract.exe'
    $env:TESSDATA_PREFIX = Join-Path $installDir 'ocr\tessdata'

    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    $rules = @()
    try {
        if (-not $SkipFirewall -and $isAdmin) {
            foreach ($exe in @($cli, $gui, (Join-Path $installDir 'bin\mpdfu-printer.exe'),
                (Join-Path $installDir 'ocr\tesseract.exe'))) {
                $rules += New-NetFirewallRule -DisplayName "mpdfu-smoke-block-$PID" `
                    -Direction Outbound -Program $exe -Action Block -Profile Any
            }
            Pass 'Windows Firewall outbound block active for product executables'
        } else {
            Write-Host "NOTE: firewall egress block skipped (admin=$isAdmin, skip=$($SkipFirewall.IsPresent))"
        }
        & $cli ocr $sample --orientation off --out "$work\ocr.pdf" --json > "$work\ocr.json"
        if ($LASTEXITCODE -ne 0) { Fail "OCR exited $LASTEXITCODE" }
    } finally {
        foreach ($rule in $rules) {
            Remove-NetFirewallRule -Name $rule.Name -ErrorAction SilentlyContinue
        }
    }
    $ocr = Get-Content "$work\ocr.json" -Raw | ConvertFrom-Json
    if (-not $ocr.ok -or $ocr.result.words -le 0) { Fail "OCR result: $($ocr | ConvertTo-Json -Depth 5)" }
    Pass "OCR recognized $($ocr.result.words) words offline"

    Write-Host '== virtual-printer dry run =='
    & powershell -ExecutionPolicy Bypass -File (Join-Path $installDir 'print\windows\install.ps1') `
        -DryRun -HelperPath (Join-Path $installDir 'bin\mpdfu-printer.exe')
    if ($LASTEXITCODE -ne 0) { Fail 'printer install dry-run' }
    Pass 'printer install dry-run validates'

    Write-Host '== reinstall (upgrade path) =='
    Install-Product
    & $cli --version
    if ($LASTEXITCODE -ne 0) { Fail 'reinstall left a broken install' }
    Pass 'reinstall over an existing install works'

    Write-Host '== uninstall =='
    $uninstaller = Get-ChildItem (Join-Path $installDir 'unins*.exe') | Select-Object -First 1
    $proc = Start-Process -FilePath $uninstaller.FullName -Wait -PassThru -ArgumentList @(
        '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
    )
    if ($proc.ExitCode -ne 0) { Fail "uninstaller exited $($proc.ExitCode)" }
    for ($i = 0; $i -lt 30 -and (Test-Path (Join-Path $installDir 'bin\mpdfu.exe')); $i++) {
        Start-Sleep -Seconds 1
    }
    if (Test-Path (Join-Path $installDir 'bin\mpdfu.exe')) { Fail 'uninstall left binaries' }
    $machinePath = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment' -Name Path).Path
    if ($machinePath -like "*$installDir\ocr*") { Fail 'uninstall left the OCR PATH entry' }
    if (Test-Path (Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\my-pdf-utils')) {
        Fail 'uninstall left the Start Menu folder'
    }
    Pass 'uninstall removed files, shortcuts and the PATH entry'

    Write-Host '== portable ZIP =='
    $zip = Get-ChildItem (Join-Path $Dist '*windows-x64-portable.zip') -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $zip) { Fail "portable ZIP not found in $Dist" }
    $portable = Join-Path $work 'portable'
    Expand-Archive -Path $zip.FullName -DestinationPath $portable
    $pcli = Join-Path $portable 'bin\mpdfu.exe'
    $pgui = Join-Path $portable 'bin\my-pdf-utils.exe'
    foreach ($file in @($pcli, $pgui, (Join-Path $portable 'ocr\tesseract.exe'),
        (Join-Path $portable 'ocr\tessdata\eng.traineddata'), (Join-Path $portable 'docs\index.md'))) {
        if (-not (Test-Path $file)) { Fail "portable ZIP is missing $file" }
    }
    & $pcli --version
    if ($LASTEXITCODE -ne 0) { Fail 'portable mpdfu --version' }
    $help = & $pcli --help
    if ($LASTEXITCODE -ne 0 -or ($help -join "`n") -notmatch 'ocr') { Fail 'portable mpdfu --help' }
    & $pgui --smoke-exit
    if ($LASTEXITCODE -ne 0) { Fail 'portable GUI --smoke-exit' }
    $env:MPDFU_TESSERACT = Join-Path $portable 'ocr\tesseract.exe'
    $env:TESSDATA_PREFIX = Join-Path $portable 'ocr\tessdata'
    & $pcli ocr $sample --orientation off --out "$work\portable-ocr.pdf" --json > "$work\portable-ocr.json"
    if ($LASTEXITCODE -ne 0) { Fail "portable OCR exited $LASTEXITCODE" }
    $pocr = Get-Content "$work\portable-ocr.json" -Raw | ConvertFrom-Json
    if (-not $pocr.ok -or $pocr.result.words -le 0) { Fail "portable OCR result: $($pocr | ConvertTo-Json -Depth 5)" }
    Pass "portable ZIP runs and OCR recognized $($pocr.result.words) words"
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

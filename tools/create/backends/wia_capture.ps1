# Local Windows Image Acquisition (WIA 2.0) helper for the Create scan verb.
#
# Shipped unmodified, staged into a private temporary directory by the Rust
# adapter, and invoked with typed PowerShell parameters (never a shell string).
# Output line protocol: DEVICE|id|name, CAP|..., SETTING|key=value, PAGE|path.
# Hardware validation is a manual release gate; CI only parses this script.

param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('list', 'capabilities', 'acquire')]
    [string]$Mode,
    [string]$DeviceId = '',
    [string]$OutputDir = '',
    [int]$Dpi = 300,
    [ValidateSet('color', 'grayscale', 'monochrome')]
    [string]$Color = 'color',
    [ValidateSet('single', 'long-edge', 'short-edge')]
    [string]$Duplex = 'single',
    [string]$PageSize = 'a4',
    [bool]$MultiPage = $true,
    [int]$MaxPages = 20
)

$ErrorActionPreference = 'Stop'
$formatPng = '{B96B3CAF-0728-11D3-9D7B-0000F81EF32E}'

# WIA 2.0 automation property ids (from wiadef.h).
$WIA_IPS_DOCUMENT_HANDLING_SELECT = 3088
$WIA_IPS_PAGES = 3096
$WIA_IPS_PAGE_SIZE = 3097
$WIA_IPS_DUPLEX = 4
$WIA_IPS_FRONT_ONLY = 32
$WIA_IPS_BACK_ONLY = 64
$WIA_IPA_DATATYPE = 4103
$WIA_IPA_ITEM_CATEGORY = 4125
$WIA_IPS_CUR_INTENT = 6146
$WIA_IPS_XRES = 6147
$WIA_IPS_YRES = 6148
# WIA 2.0 item categories (wiadef.h): select the feeder child item by category.
$WIA_CATEGORY_FEEDER = '{FE131934-F84C-42AD-8DA4-6129CDDD7288}'
$WIA_CATEGORY_FLATBED = '{FB607B1F-43F3-488B-85B5-70E3C34242A6}'
# WIA 2.0 selects source by the child item category. Configure page count
# and duplex on that item; the obsolete WIA_DPS feeder-selection flags are
# intentionally not used.

function Set-WiaProperty {
    param($Properties, [int]$Id, $Value, [string]$Name)
    try {
        $Properties.Item([string]$Id).Value = $Value
    } catch {
        Write-Output ('SETTING|' + $Name + '=unsupported')
    }
}

function Get-WiaDevices {
    $manager = New-Object -ComObject WIA.DeviceManager
    $found = @()
    foreach ($info in $manager.DeviceInfos) {
        $id = [string]$info.DeviceID
        $name = $id
        try { $name = [string]$info.Properties.Item('Name').Value } catch { }
        $found += [pscustomobject]@{ Id = $id; Name = $name; Info = $info }
    }
    return $found
}

function Get-WiaItemByCategory($wiaDevice, [string]$category) {
    foreach ($candidate in $wiaDevice.Items) {
        try {
            $value = [string]$candidate.Properties.Item([string]$WIA_IPA_ITEM_CATEGORY).Value
            if ($value -ieq $category) { return $candidate }
        } catch { }
    }
    return $null
}

function Find-WiaDevice([string]$wanted) {
    $devices = Get-WiaDevices
    if ([string]::IsNullOrWhiteSpace($wanted)) {
        if ($devices.Count -eq 0) { throw 'no local WIA scanner was found' }
        return $devices[0]
    }
    foreach ($device in $devices) {
        if ($device.Id -eq $wanted) { return $device }
    }
    throw ('unknown WIA scanner: ' + $wanted)
}

try {
    switch ($Mode) {
        'list' {
            foreach ($device in Get-WiaDevices) {
                Write-Output ('DEVICE|' + $device.Id + '|' + $device.Name)
            }
        }
        'capabilities' {
            $device = Find-WiaDevice $DeviceId
            $wiaDevice = $device.Info.Connect()
            $supportsDuplex = 'false'
            $item = Get-WiaItemByCategory $wiaDevice $WIA_CATEGORY_FEEDER
            if ($null -ne $item) {
                try {
                    $null = $item.Properties.Item([string]$WIA_IPS_DOCUMENT_HANDLING_SELECT)
                    $supportsDuplex = 'true'
                } catch { }
            }
            Write-Output ('CAP|duplex=' + $supportsDuplex + '|maxdpi=1200')
        }
        'acquire' {
            if ([string]::IsNullOrWhiteSpace($OutputDir)) { throw 'acquire requires -OutputDir' }
            New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
            $device = Find-WiaDevice $DeviceId
            $wiaDevice = $device.Info.Connect()

            # WIA 2.0 exposes the ADF as a child item of category FEEDER.
            # Select it by category rather than assuming Items.Item(1).
            $wantFeeder = $MultiPage -or ($Duplex -ne 'single')
            $feederSelected = $false
            if ($wantFeeder) {
                $item = Get-WiaItemByCategory $wiaDevice $WIA_CATEGORY_FEEDER
                if ($null -eq $item) {
                    Write-Output 'SETTING|feeder=unavailable;using=flatbed'
                    if ($MultiPage) {
                        Write-Output 'SETTING|multipage=unsupported_on_flatbed;captured=1'
                    }
                    if ($Duplex -ne 'single') {
                        Write-Output 'SETTING|duplex=unsupported_on_flatbed;using=single'
                    }
                    $item = Get-WiaItemByCategory $wiaDevice $WIA_CATEGORY_FLATBED
                } else {
                    $feederSelected = $true
                }
            } else {
                $item = Get-WiaItemByCategory $wiaDevice $WIA_CATEGORY_FLATBED
            }
            if ($null -eq $item) { throw 'the WIA device exposes no feeder or flatbed item category' }

            if ($feederSelected) {
                $pageLimit = if ($MultiPage) { $MaxPages } else { 1 }
                Set-WiaProperty $item.Properties $WIA_IPS_PAGES $pageLimit 'pages'
            }
            Set-WiaProperty $item.Properties $WIA_IPS_XRES $Dpi 'xres'
            Set-WiaProperty $item.Properties $WIA_IPS_YRES $Dpi 'yres'
            $intent = 1; $dataType = 3  # color
            if ($Color -eq 'grayscale') { $intent = 2; $dataType = 2 }
            if ($Color -eq 'monochrome') { $intent = 4; $dataType = 0 }
            Set-WiaProperty $item.Properties $WIA_IPS_CUR_INTENT $intent 'intent'
            Set-WiaProperty $item.Properties $WIA_IPA_DATATYPE $dataType 'datatype'

            $pageCode = 0  # A4
            if ($PageSize -match 'letter') { $pageCode = 1 }
            if ($PageSize -eq 'custom') { $pageCode = 2 }
            Set-WiaProperty $item.Properties $WIA_IPS_PAGE_SIZE $pageCode 'page_size'
            if ($Duplex -ne 'single' -and $feederSelected) {
                try {
                    $property = $item.Properties.Item([string]$WIA_IPS_DOCUMENT_HANDLING_SELECT)
                    $current = [int]$property.Value
                    $singleSideFlags = $WIA_IPS_FRONT_ONLY -bor $WIA_IPS_BACK_ONLY
                    $property.Value = (($current -band (-bnot $singleSideFlags)) -bor $WIA_IPS_DUPLEX)
                } catch {
                    Write-Output 'SETTING|duplex=unsupported;using=single'
                }
            }
            if ($Duplex -ne 'single' -and $Duplex -eq 'short-edge') {
                Write-Output 'SETTING|duplex_edge=unsupported_by_WIA_item;using=driver_default'
            }

            $count = if ($MultiPage -and $feederSelected) { $MaxPages } else { 1 }
            for ($page = 1; $page -le $count; $page++) {
                $path = Join-Path $OutputDir ('page-{0:D3}.png' -f $page)
                try {
                    $transferred = $item.Transfer($formatPng)
                    $transferred.SaveFile($path)
                } catch {
                    # WIA_ERROR_PAPER_EMPTY means a feeder collection ended;
                    # other failures must not be hidden as an early stop.
                    $hresult = [uint32]($_.Exception.HResult -band 0xffffffffL)
                    if ($page -gt 1 -and $hresult.ToString('X8') -eq '80210003') { break }
                    throw
                }
                Write-Output ('PAGE|' + $path)
            }
        }
    }
}
catch {
    [Console]::Error.WriteLine('WIA helper error: ' + $_.Exception.Message)
    exit 1
}
exit 0

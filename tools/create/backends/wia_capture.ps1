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
$WIA_DPS_DOCUMENT_HANDLING_SELECT = 3088
$WIA_DPS_PAGES = 3096
$WIA_DPS_PAGE_SIZE = 3097
$WIA_DPS_PAGE_WIDTH = 3098
$WIA_DPS_PAGE_HEIGHT = 3099
$WIA_IPA_DATATYPE = 4103
$WIA_IPS_CUR_INTENT = 6146
$WIA_IPS_XRES = 6147
$WIA_IPS_YRES = 6148
# Document handling flags: FEEDER | DUPLEX | AUTO_ADVANCE (advance between transfers).
$WIA_FEEDER = 1
$WIA_DUPLEX = 4
$WIA_AUTO_ADVANCE = 512

if (-not ('MpdfuWiaBridge' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
public static class MpdfuWiaBridge
{
    public static void Save(object transferred, string path)
    {
        var stream = (System.Runtime.InteropServices.ComTypes.IStream)transferred;
        var sizePtr = Marshal.AllocHGlobal(4);
        try
        {
            stream.Seek(0, 0, sizePtr);
            using (var file = new FileStream(path, FileMode.Create, FileAccess.Write))
            {
                var buffer = new byte[16384];
                int read;
                do
                {
                    stream.Read(buffer, buffer.Length, sizePtr);
                    read = Marshal.ReadInt32(sizePtr);
                    if (read > 0) file.Write(buffer, 0, read);
                } while (read > 0);
            }
        }
        finally
        {
            Marshal.FreeHGlobal(sizePtr);
        }
    }
}
'@
}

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
            $item = $wiaDevice.Items.Item(1)
            $supportsDuplex = 'false'
            foreach ($property in $wiaDevice.Properties) {
                if ($property.Name -match 'duplex') { $supportsDuplex = 'true' }
            }
            foreach ($property in $item.Properties) {
                if ($property.Name -match 'duplex') { $supportsDuplex = 'true' }
            }
            Write-Output ('CAP|duplex=' + $supportsDuplex + '|maxdpi=1200')
        }
        'acquire' {
            if ([string]::IsNullOrWhiteSpace($OutputDir)) { throw 'acquire requires -OutputDir' }
            New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
            $device = Find-WiaDevice $DeviceId
            $wiaDevice = $device.Info.Connect()
            $item = $wiaDevice.Items.Item(1)

            # Source selection and feeder control live on the device; image
            # properties live on the item.
            $handling = $WIA_FEEDER
            if ($Duplex -ne 'single') { $handling = $handling -bor $WIA_DUPLEX }
            if ($MultiPage) { $handling = $handling -bor $WIA_AUTO_ADVANCE }
            Set-WiaProperty $wiaDevice.Properties $WIA_DPS_DOCUMENT_HANDLING_SELECT $handling 'handling'
            Set-WiaProperty $wiaDevice.Properties $WIA_DPS_PAGES $MaxPages 'pages'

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
            Set-WiaProperty $item.Properties $WIA_DPS_PAGE_SIZE $pageCode 'page_size'
            Write-Output ('SETTING|page_size=' + $PageSize + '|color=' + $Color + '|dpi=' + $Dpi + '|duplex=' + $Duplex)

            $count = if ($MultiPage) { $MaxPages } else { 1 }
            for ($page = 1; $page -le $count; $page++) {
                $path = Join-Path $OutputDir ('page-{0:D3}.png' -f $page)
                try {
                    $transferred = $item.Transfer($formatPng)
                    [MpdfuWiaBridge]::Save($transferred, $path)
                } catch {
                    # A feeder that runs out of sheets ends the collection.
                    if ($page -eq 1) { throw }
                    break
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

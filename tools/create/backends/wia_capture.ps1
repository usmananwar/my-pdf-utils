# Local Windows Image Acquisition (WIA) helper for the scan verb.
#
# This script is shipped unmodified, staged into a private temporary directory
# by the Rust backend, and invoked with an explicit argv. It is never sourced
# from a shell string: every value arrives as a typed PowerShell parameter.
# Output uses a simple line protocol:
#   DEVICE|<id>|<name>
#   CAP|duplex=true|maxdpi=1200
#   PAGE|<path>
# No network access and no downloads are performed.

param(
    [Parameter(Mandatory = $true)][ValidateSet('list', 'capabilities', 'acquire')][string]$Mode,
    [string]$DeviceId = '',
    [string]$OutputDir = '',
    [int]$Dpi = 300,
    [ValidateSet('color', 'grayscale', 'monochrome')][string]$Color = 'color',
    [ValidateSet('single', 'long-edge', 'short-edge')][string]$Duplex = 'single',
    [bool]$MultiPage = $true,
    [int]$MaxPages = 20
)

$ErrorActionPreference = 'Stop'
$formatPng = '{B96B3CAF-0728-11D3-9D7B-0000F81EF32E}'

# Minimal C# bridge: copy an IStream returned by WIA Transfer to a file.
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

try {
    $manager = New-Object -ComObject WIA.DeviceManager

    function Get-Devices {
        $found = @()
        foreach ($info in $manager.DeviceInfos) {
            $id = [string]$info.DeviceID
            $name = ''
            try { $name = [string]$info.Properties.Item('Name').Value } catch { $name = $id }
            $found += [pscustomobject]@{ Id = $id; Name = $name; Info = $info }
        }
        return $found
    }

    function Find-Device([string]$wanted) {
        $devices = Get-Devices
        if ([string]::IsNullOrWhiteSpace($wanted)) {
            if ($devices.Count -eq 0) { throw 'no local WIA scanner was found' }
            return $devices[0]
        }
        foreach ($device in $devices) {
            if ($device.Id -eq $wanted) { return $device }
        }
        throw "unknown WIA scanner '$wanted'"
    }

    switch ($Mode) {
        'list' {
            foreach ($device in Get-Devices) {
                Write-Output ('DEVICE|' + $device.Id + '|' + $device.Name)
            }
        }
        'capabilities' {
            $device = Find-Device $DeviceId
            $wiaDevice = $device.Info.Connect()
            $duplex = 'false'
            try {
                $item = $wiaDevice.Items.Item(1)
                foreach ($property in $item.Properties) {
                    if ($property.Name -match 'duplex') { $duplex = 'true' }
                }
            } catch { }
            Write-Output ('CAP|duplex=' + $duplex + '|maxdpi=1200')
        }
        'acquire' {
            if ([string]::IsNullOrWhiteSpace($OutputDir)) { throw 'acquire requires -OutputDir' }
            New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
            $device = Find-Device $DeviceId
            $wiaDevice = $device.Info.Connect()
            $item = $wiaDevice.Items.Item(1)

            # WIA automation property ids: 6146 resolution, 6147 width,
            # 6148 height, 6151 colour intent; best-effort on each device.
            try { $item.Properties.Item('6146').Value = $Dpi } catch { }
            $intent = 1 # colour
            if ($Color -eq 'grayscale') { $intent = 2 }
            if ($Color -eq 'monochrome') { $intent = 3 }
            try { $item.Properties.Item('6151').Value = $intent } catch { }
            if ($Duplex -ne 'single') {
                try { $item.Properties.Item('6149').Value = 1 } catch { }
            }

            $count = if ($MultiPage) { $MaxPages } else { 1 }
            for ($page = 1; $page -le $count; $page++) {
                $path = Join-Path $OutputDir ('page-{0:D3}.png' -f $page)
                $transferred = $item.Transfer($formatPng)
                [MpdfuWiaBridge]::Save($transferred, $path)
                Write-Output ('PAGE|' + $path)
                if ($item.Properties.Item('6149').Value -ne 1) { break }
            }
        }
    }
}
catch {
    [Console]::Error.WriteLine('WIA helper error: ' + $_.Exception.Message)
    exit 1
}
exit 0

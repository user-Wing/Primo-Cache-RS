# Lab VM only. The target must be a VHD/VHDX attached inside the guest.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[A-Za-z]:$')][string]$Volume,
    [string]$CacheDirectory,
    [Alias('L2MiB')][ValidateRange(0, 8796093022207)][long]$MiB = 64,
    [ValidateRange(0, 8796093022207)][long]$L1MiB = 0
)
$ErrorActionPreference = 'Stop'
$machine = Get-CimInstance -ClassName Win32_ComputerSystem
if ($machine.Model -notmatch '^(Virtual Machine|VMware Virtual Platform|VirtualBox|Standard PC \()' -and
    $machine.Manufacturer -notmatch '^(QEMU|VMware|innotek GmbH)$') {
    throw 'Run only in an isolated test VM.'
}
$partition = Get-Partition -DriveLetter $Volume[0]
$disk = Get-Disk -Number $partition.DiskNumber
if ($Volume -eq $env:SystemDrive -or $disk.IsBoot -or $disk.IsSystem -or
    $disk.BusType -ne 'File Backed Virtual') {
    throw 'The target must be a non-system, file-backed virtual disk.'
}
if (!$CacheDirectory -and !$PSBoundParameters.ContainsKey('MiB')) { $MiB = 0 }
if ($MiB -and !$CacheDirectory) { throw 'L2 requires -CacheDirectory.' }
if ($CacheDirectory) {
    $dir = Get-Item -LiteralPath $CacheDirectory
    if ($dir -isnot [IO.DirectoryInfo] -or $dir.FullName -notmatch '^[A-Za-z]:\\') {
        throw 'Specify an existing local cache directory.'
    }
    for ($p = $dir; $p; $p = $p.Parent) {
        if ($p.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Cache directory must not use junctions, mount points or symlinks.'
        }
    }
    $cachePartition = Get-Partition -DriveLetter $dir.FullName[0]
    if ($cachePartition.DiskNumber -eq $disk.Number) {
        throw 'Place the cache on a different disk from the test volume.'
    }
}

if (!('PrimoLabV3' -as [type])) {
    Add-Type -Path "$PSScriptRoot\PrimoLab.cs"
}

$device = [PrimoLabV3]::Open("\\.\$Volume", $false)
$file = $stream = $null
$active = $false
try {
    $stats = [PrimoLabV3]::Status($device)
    if ($stats[0] -or $stats[4]) { throw 'Target cache already active.' }
    $command = "$L1MiB $MiB"
    while ($null -ne $command -and $command -ne 'quit') {
        if ($command -match '^(?:(\d{1,13})\s+)?(\d{1,13})$') {
            $l2 = [long]$Matches[2]
            $l1 = if ($Matches[1]) { [long]$Matches[1] } elseif ($l2) { $L1MiB } else { 0 }
            if ($l2 -and !$CacheDirectory) { throw 'L2 requires -CacheDirectory.' }
            # Match the x64 slot sizes and kernel budget before extending a file.
            if (4MB + 256 * (4112 * [decimal]$l1 + 24 * [decimal]$l2) -gt $machine.TotalPhysicalMemory / 16) {
                throw 'Cache data and indexes exceed the kernel memory budget.'
            }
            $bytes = $l2 * 1MB
            if ($bytes -and !$file) {
                $path = Join-Path $dir.FullName ("primocche-{0}.tmp" -f [Guid]::NewGuid())
                $file = [PrimoLabV3]::Open($path, $true)
                $stream = [IO.FileStream]::new($file, [IO.FileAccess]::ReadWrite)
                Write-Host "Cache file: $path"
            }
            if ($bytes -and $bytes - $stream.Length -gt [IO.DriveInfo]::new($dir.Root.FullName).AvailableFreeSpace) {
                throw 'Insufficient free space for L2.'
            }
            if ($active) {
                [PrimoLabV3]::Configure($device, $file, 0, 0)
                $active = $false
            }
            if ($stream) { $stream.SetLength($bytes) }
            $L1MiB = $l1
            if ($bytes -or $l1) {
                [PrimoLabV3]::Configure($device, $file, $bytes, ($l1 * 1MB))
                $active = $true
            }
        } elseif ($command -ne 'status') {
            Write-Warning 'Expected L1MiB L2MiB, L2MiB, 0, status or quit.'
        }
        $stats = [PrimoLabV3]::Status($device)
        Write-Host ('l1Bytes={4} l2Bytes={0} l1Hits={5} l2Hits={1} misses={2} bypasses={3} l2Faulted={6}' -f [object[]]$stats)
        [Console]::Write('L1MiB L2MiB, L2MiB, 0=off, status or quit> ')
        $command = [Console]::ReadLine()
    }
} finally {
    try {
        if ($active) { [PrimoLabV3]::Configure($device, $file, 0, 0) }
    } finally {
        if ($stream) { $stream.Dispose() }
        if ($file) { $file.Dispose() }
        $device.Dispose()
    }
}

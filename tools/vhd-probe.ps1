# Test disk only. No initialization or formatting of the host volume.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Directory)
$ErrorActionPreference = 'Stop'
$root = (Get-Item -LiteralPath "$PSScriptRoot\..").FullName
$probe = Join-Path $root 'target\probe.exe'
if (!(Test-Path -LiteralPath $probe)) { throw 'Build tools/probe.rs first.' }
$dir = Get-Item -LiteralPath $Directory
if (!$dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Use a local directory.' }
$path = Join-Path $dir.FullName ("primocche-test-{0}.vhdx" -f [guid]::NewGuid())
Add-Type -Path "$PSScriptRoot\RemountProbe.cs"
$vhd = New-VHD -Dynamic -Path $path -SizeBytes 256MB
$mounted = $false
$result = [ordered]@{ drive=$dir.Root.Name; before=$null; detached=$false; remounted=$false; samePartition=$false; after=$null; success=$false }
try {
    $handle = Mount-VHD -Path $path -Passthru -NoDriveLetter
    $mounted = $true
    $disk = Get-Disk -Number $handle.DiskNumber
    $backing = Get-VHD -DiskNumber $disk.Number
    if (!$backing -or $backing.Path -ne $path -or $vhd.DiskIdentifier -ne $backing.DiskIdentifier -or
        $disk.BusType -ne 'File Backed Virtual' -or $disk.IsBoot -or $disk.IsSystem -or
        $disk.PartitionStyle -ne 'RAW' -or $disk.Size -ne 256MB) { throw 'Unexpected test disk.' }
    $disk | Initialize-Disk -PartitionStyle GPT
    $partition = New-Partition -DiskNumber $disk.Number -UseMaximumSize -AssignDriveLetter
    if ((Get-VHD -DiskNumber $partition.DiskNumber).Path -ne $path) { throw 'Disk binding changed.' }
    $null = $partition | Format-Volume -FileSystem NTFS -NewFileSystemLabel 'CacheLab' -Confirm:$false
    $name = "$($partition.DriveLetter):\source.bin"
    & $probe before $name
    if ($LASTEXITCODE) { throw 'Seed failed.' }
    $result.before = (Get-FileHash -LiteralPath $name).Hash
    $lab = Get-Volume -DriveLetter $partition.DriveLetter
    $current = Get-Partition -DriveLetter $partition.DriveLetter
    if ($lab.FileSystemLabel -ne 'CacheLab' -or $lab.Size -gt 256MB -or $current.Guid -ne $partition.Guid -or
        (Get-VHD -DiskNumber $current.DiskNumber).Path -ne $path) { throw 'Unexpected lab volume.' }
    Start-Sleep -Milliseconds 1500
    $vh = [RemountProbe]::Open($lab.Path.TrimEnd('\'),$true,$false)
    try {
        [RemountProbe]::Flush($vh)
        [RemountProbe]::Control($vh,0x90018)
        $result.locked=$true
        try {
            [RemountProbe]::Flush($vh)
            [RemountProbe]::Control($vh,0x90020)
            $result.fsDismounted=$true
        } finally { [RemountProbe]::Control($vh,0x9001c) }
    } finally { $vh.Dispose() }
    if ((Get-FileHash -LiteralPath $name).Hash -ne $result.before){throw 'File system readback mismatch'}
    $result.fsRemounted=$true
    Dismount-VHD -Path $path
    $mounted = $false
    $result.detached = !(Get-VHD -Path $path).Attached
    $handle = Mount-VHD -Path $path -Passthru
    $mounted = $true
    $part = Get-Partition -DiskNumber $handle.DiskNumber | Where-Object Guid -EQ $partition.Guid
    if (!$part -or !$part.DriveLetter -or (Get-VHD -DiskNumber $part.DiskNumber).Path -ne $path) { throw 'Test partition not restored.' }
    $result.remounted = $true
    $result.samePartition = $true
    $name = "$($part.DriveLetter):\source.bin"
    $result.after = (Get-FileHash -LiteralPath $name).Hash
    & $probe after $name
    if ($LASTEXITCODE -or $result.before -ne $result.after -or !$result.detached) { throw 'Readback failed.' }
    $result.success = $true
} finally {
    if ($mounted) { Dismount-VHD -Path $path }
    $final = Get-VHD -Path $path
    if ($final.Path -eq $path -and $final.DiskIdentifier -eq $vhd.DiskIdentifier -and !$final.Attached) {
        Remove-Item -LiteralPath $path
    }
    $result | ConvertTo-Json
}

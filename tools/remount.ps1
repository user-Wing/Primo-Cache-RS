# Single-volume test. Run from the project on a separate disk.
param(
    [Parameter(Mandatory)][string]$OutputPath,
    [Parameter(Mandatory)][Guid]$ExpectedVolumeGuid,
    [Parameter(Mandatory)][uint32]$ExpectedSerial
)
$ErrorActionPreference = 'Stop'
$target = (Get-Item -LiteralPath "$PSScriptRoot\..\target").FullName
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
if ([IO.Path]::GetDirectoryName($output) -ne $target -or $target -like 'F:*' -or
    [IO.Path]::GetFileName($output) -notmatch '^[a-zA-Z0-9_-]+\.json$') {
    throw 'Specify a new JSON file directly under the project target directory.'
}
$report = [IO.File]::Open($output, 'CreateNew', 'Write', 'None')
$guidPath = "\\?\Volume{$ExpectedVolumeGuid}\"
$probe = $guidPath + "primocche-remount-$([Guid]::NewGuid()).tmp"
$state = [ordered]@{
    success = $false; stage = 'preflight'; error = $null; win32Error = $null
    volumeGuid = $null; serial = $null; afterGuid = $null; afterSerial = $null
    probePath = $probe; probeSha256 = $null; readSha256 = $null; writeSha256 = $null
    locked = $false; flushed = $false; dismounted = $false; unlocked = $false
    remounted = $false; identityVerified = $false; dataVerified = $false
    writeVerified = $false; cleanup = $false; cleanupError = $null
}
$id = $null
try {
    $vol = Get-CimInstance Win32_Volume -Filter "DriveLetter='F:'"
    $state.volumeGuid = $vol.DeviceID
    $state.serial = $vol.SerialNumber
    $part = Get-Partition -DriveLetter F
    $disk = Get-Disk -Number $part.DiskNumber
    $fs = Get-Volume -DriveLetter F
    if ($vol.DeviceID -ne $guidPath -or $vol.SerialNumber -ne $ExpectedSerial -or
        $fs.Path -ne $guidPath -or $fs.FileSystem -ne 'NTFS' -or $fs.HealthStatus -ne 'Healthy' -or
        $vol.PageFilePresent -ne $false -or $vol.SystemVolume -ne $false -or $vol.BootVolume -ne $false -or
        $part.IsSystem -or $part.IsBoot -or $part.IsOffline -or $part.IsReadOnly -or
        $disk.BusType -ne 'USB' -or $disk.HealthStatus -ne 'Healthy' -or
        $disk.IsBoot -or $disk.IsSystem -or $disk.IsReadOnly -or $disk.IsOffline) {
        throw 'F: must be the expected healthy USB NTFS data volume without a page file.'
    }
    Add-Type -Path "$PSScriptRoot\RemountProbe.cs"
    $state.stage = 'create'
    $data = [byte[]]::new(65536)
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    $rng.GetBytes($data)
    $rng.Dispose()
    $sha = [Security.Cryptography.SHA256]::Create()
    $state.probeSha256 = [BitConverter]::ToString($sha.ComputeHash($data)).Replace('-', '')
    $h = [RemountProbe]::Open($probe, $false, $true)
    try {
        $id = [RemountProbe]::FileId($h, $ExpectedSerial)
        $file = [IO.FileStream]::new($h, [IO.FileAccess]::ReadWrite)
        try {
            $file.Write($data, 0, $data.Length)
            $file.Flush($true)
        } finally { $file.Dispose() }
    } finally { $h.Dispose() }

    # The filesystem refuses the lock if another file is open. Never force it.
    # Give the filesystem and observers time to release handles after probe creation.
    Start-Sleep -Milliseconds 1500
    $state.stage = 'open-volume'
    $h = [RemountProbe]::Open($guidPath.TrimEnd('\'), $true, $false)
    try {
        $state.stage = 'preflush'
        [RemountProbe]::Flush($h)
        $state.stage = 'lock'
        [RemountProbe]::Control($h, 0x90018)
        $state.locked = $true
        try {
            $state.stage = 'flush'
            [RemountProbe]::Flush($h)
            $state.flushed = $true
            $state.stage = 'dismount'
            [RemountProbe]::Control($h, 0x90020)
            $state.dismounted = $true
            $state.stage = 'unlock'
        } finally {
            [RemountProbe]::Control($h, 0x9001c)
            $state.unlocked = $true
        }
    } finally { $h.Dispose() }

    $state.stage = 'remount'
    $h = [RemountProbe]::Open($probe, $false, $false)
    try {
        $state.remounted = $true
        $after = Get-CimInstance Win32_Volume -Filter "DriveLetter='F:'"
        $state.afterGuid = $after.DeviceID
        $state.afterSerial = $after.SerialNumber
        if ($after.DeviceID -ne $guidPath -or $after.SerialNumber -ne $ExpectedSerial -or
            [RemountProbe]::FileId($h, $ExpectedSerial) -ne $id) {
            throw 'Volume or probe identity changed.'
        }
        $state.identityVerified = $true
        $state.stage = 'verify'
        $file = [IO.FileStream]::new($h, [IO.FileAccess]::ReadWrite)
        try {
            $state.readSha256 = [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '')
            if ($state.readSha256 -ne $state.probeSha256) { throw 'Probe hash changed.' }
            $state.dataVerified = $true
            $state.stage = 'write'
            $data[0] = $data[0] -bxor 255
            $file.Position = 0
            $file.Write($data, 0, $data.Length)
            $file.Flush($true)
            $file.Position = 0
            $state.writeSha256 = [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '')
            if ($state.writeSha256 -ne [BitConverter]::ToString($sha.ComputeHash($data)).Replace('-', '')) {
                throw 'Probe readback failed.'
            }
            $state.writeVerified = $true
        } finally { $file.Dispose() }
    } finally { $h.Dispose() }
    $state.stage = 'cleanup'
} catch {
    $cause = $_.Exception.GetBaseException()
    $state.error = $cause.Message
    if ($cause -is [ComponentModel.Win32Exception]) { $state.win32Error = $cause.NativeErrorCode }
} finally {
    if ($null -ne $id) {
        try {
            $h = [RemountProbe]::Open($probe, $false, $false)
            try {
                if ([RemountProbe]::FileId($h, $ExpectedSerial) -ne $id) { throw 'Probe was replaced.' }
                [RemountProbe]::Delete($h)
            } finally { $h.Dispose() }
            $state.cleanup = $true
        } catch { $state.cleanupError = $_.Exception.GetBaseException().Message }
    }
    if ($state.writeVerified -and $state.cleanup) {
        $state.success = $true
        $state.stage = 'done'
    }
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(($state | ConvertTo-Json))
        $report.Write($bytes, 0, $bytes.Length)
    } finally { $report.Dispose() }
}
if (!$state.success) { exit 1 }

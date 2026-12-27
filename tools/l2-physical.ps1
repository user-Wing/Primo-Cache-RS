# Local file-only comparison. No device handles, driver installation or configuration changes.
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run from an unelevated PowerShell session.'
}

function Get-BenchmarkDisk([string]$letter, [string]$bus) {
    $volume = Get-Volume -DriveLetter $letter
    $part = Get-Partition -DriveLetter $letter
    $disk = Get-Disk -Number $part.DiskNumber
    if ($volume.FileSystem -ne 'NTFS' -or $volume.HealthStatus -ne 'Healthy' -or
        $volume.SizeRemaining -lt 1GB -or $disk.BusType -ne $bus -or
        $disk.HealthStatus -ne 'Healthy' -or $disk.IsBoot -or $disk.IsSystem -or
        $disk.IsReadOnly -or $disk.IsOffline -or (4096 % $disk.LogicalSectorSize) -ne 0) {
        throw "Unexpected disk type, status, space or sector size on $letter"
    }
    return [int]$disk.Number
}

function Get-BenchmarkCounters {
    $values = @{}
    foreach ($record in Get-CimInstance Win32_PerfRawData_PerfDisk_PhysicalDisk) {
        if ($record.Name -match '^(\d+) ') {
            $values[[int]$Matches[1]] = $record
        }
    }
    return $values
}

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vcvars = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -find 'VC\Auxiliary\Build\vcvars64.bat' | Select-Object -First 1
if (!$vcvars) { throw 'MSVC environment missing.' }
$out = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\l2-offline'
$null = New-Item -ItemType Directory -Force -Path $out
Push-Location $out
try {
    & $env:ComSpec /d /c "call ""$vcvars"" >nul && cl.exe /nologo /W4 /WX /O2 /MT /TC ""$PSScriptRoot\l2-physical.c"" /Fe:l2-physical.exe" | Out-Host
    if ($LASTEXITCODE) { throw 'Benchmark compilation failed.' }
    $ssd = Get-BenchmarkDisk D NVMe
    $usb = Get-BenchmarkDisk F USB
    if ($ssd -eq $usb) { throw 'Expected two separate disks.' }
    $before = Get-BenchmarkCounters
    if (!$before.ContainsKey($ssd) -or !$before.ContainsKey($usb)) { throw 'Disk counters missing.' }
    $rows = & .\l2-physical.exe --scratch-D-F
    if ($LASTEXITCODE -or $rows.Count -ne 109) { throw 'Benchmark or cleanup failed.' }
    Start-Sleep -Milliseconds 1500
    $after = Get-BenchmarkCounters
    foreach ($id in $ssd, $usb) {
        if (!$after.ContainsKey($id)) { throw 'Disk counters missing after the run.' }
        $read = ($after[$id].DiskReadBytesPersec - $before[$id].DiskReadBytesPersec) / 1MB
        $write = ($after[$id].DiskWriteBytesPersec - $before[$id].DiskWriteBytesPersec) / 1MB
        Write-Host ("disk {0} read {1:F2} MiB, wrote {2:F2} MiB" -f $id,$read,$write)
    }
    $rows
} finally {
    Pop-Location
}

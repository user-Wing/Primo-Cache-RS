#Requires -Version 7.2
#Requires -RunAsAdministrator
# This test creates both disks itself. No existing disk or drive letter is accepted.
[CmdletBinding()]
param([ValidateRange(1,5)][int]$Rounds=1,[switch]$DuringDrain)
$ErrorActionPreference='Stop'
. "$PSScriptRoot\LabDisk.ps1"
$target=(Get-Item -LiteralPath "$PSScriptRoot\..\target").FullName
$probe=Join-Path $target 'release\examples\split.exe'
if (!(Test-Path -LiteralPath $probe)) {throw 'Build cargo build --release --example split first'}
if ($target -notlike 'C:\*' -or (Get-Disk -Number (Get-Partition -DriveLetter D).DiskNumber).BusType -ne 'NVMe') {
    throw 'This lab uses C: and NVMe D: for the two disposable images'
}
function Test-Disconnect($Side) {
    $key=[guid]::NewGuid()
    $src=$ssd=$proc=$null
    try {
        $src=New-VHD -Dynamic -Path "$target\split-$key.vhdx" -SizeBytes 256MB
        $ssd=New-VHD -Dynamic -Path "D:\primocche-cache-$key.vhdx" -SizeBytes 256MB
        $null=Mount-VHD -Path $src.Path -NoDriveLetter -Passthru
        $null=Mount-VHD -Path $ssd.Path -NoDriveLetter -Passthru
        $part=New-LabVolume $src
        $cp=New-LabVolume $ssd
        $source=Join-Path (Get-LabRoot $src $part) 'data.bin'
        $cache=Join-Path (Get-LabRoot $ssd $cp) 'cache.ssd'
        $disk=if ($Side -eq 'source') {$src} else {$ssd}
        $null=Get-LabDisk $disk
        $info=[Diagnostics.ProcessStartInfo]::new($probe)
        $info.UseShellExecute=$false
        $info.CreateNoWindow=$true
        $info.WindowStyle='Hidden'
        $info.RedirectStandardOutput=$true
        $mode=if ($DuringDrain) {'draining'} else {'disconnect'}
        foreach ($arg in $mode,$source,$cache) {$info.ArgumentList.Add($arg)}
        $proc=[Diagnostics.Process]::Start($info)
        $acks=0
        $interrupted=$false
        while ($null -ne ($line=$proc.StandardOutput.ReadLine())) {
            if ($line -match '^ACK (\d+)$') {
                if ([int]$Matches[1] -ne ++$acks) {throw 'Non-contiguous acknowledgement'}
                if (!$DuringDrain -and $acks -eq 8) {
                    # The writer continues submitting requests while the host detaches its VHDX.
                    Dismount-VHD -Path $disk.Path
                }
            } elseif ($DuringDrain -and $line -eq 'DRAINING') {
                Dismount-VHD -Path $disk.Path
            } elseif ($line -match '^INTERRUPTED (\d+) ') {
                if ([int]$Matches[1] -ne $acks) {throw 'Unexpected failed batch'}
                $interrupted=$true
                "$mode $Side $line"
            } else {throw "Unexpected output: $line"}
        }
        $proc.WaitForExit()
        if ($proc.ExitCode -or !$interrupted -or (Get-VHD -Path $disk.Path).Attached) {
            throw "No confirmed interruption ($Side, acknowledgements $acks)"
        }
        $null=Mount-VHD -Path $disk.Path -Passthru
        $source=Join-Path (Get-LabRoot $src $part) 'data.bin'
        $cache=Join-Path (Get-LabRoot $ssd $cp) 'cache.ssd'
        & $probe recover $source $cache $acks
        if ($LASTEXITCODE) {throw "Recovery failed $Side"}
    } finally {
        if ($proc) {
            if (!$proc.HasExited) {$proc.Kill();$proc.WaitForExit()}
            $proc.Dispose()
        }
        try {Remove-LabDisk $src} finally {Remove-LabDisk $ssd}
    }
}
for ($i=0; $i -lt $Rounds; ++$i) {
    Test-Disconnect 'source'
    Test-Disconnect 'cache'
}

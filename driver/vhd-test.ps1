#Requires -Version 7.2
#Requires -RunAsAdministrator
# One new file-backed disk instance only. Never use a class filter or sc start.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^\d{8}-\d{6}-\d{3}$')][string]$Package,
    [Parameter(Mandatory)][ValidatePattern('^[A-Fa-f0-9]{64}$')][string]$Sha,
    [ValidateRange(1,5)][int]$Rounds=1,
    [ValidateRange(0,3600)][int]$LiveSeconds=0,
    [switch]$OnF,
    [switch]$Quick
)
$ErrorActionPreference='Stop'
$target=(Get-Item -LiteralPath "$PSScriptRoot\..\target").FullName
$sys=Join-Path $target "driver-test\$Package\package\primocche.sys"
$probe=Join-Path $target 'ntfs.exe'
if (!(Test-Path -LiteralPath $probe -PathType Leaf)) { throw 'Build tools/ntfs.rs first' }
Add-Type -Path "$PSScriptRoot\PrimoLab.cs","$PSScriptRoot\VhdLab.cs"

. "$PSScriptRoot\LabDisk.ps1"

function Invoke-FileProbe {
    & $probe @args
    if ($LASTEXITCODE) {throw "File probe failed $LASTEXITCODE"}
}


function Test-ControllerExit {
    # Terminate only the child we started, after both tiers are active.
    $tmpCache="D:\primocche-owner-$([guid]::NewGuid()).tmp"
    $info=[Diagnostics.ProcessStartInfo]::new((Get-Process -Id $PID).Path)
    $info.UseShellExecute=$false
    $info.CreateNoWindow=$true
    $info.WindowStyle='Hidden'
    $info.Environment['PRIMO_DEVICE']=$current.Path
    $info.Environment['PRIMO_FILE']=$tmpCache
    $info.Environment['PRIMO_API']="$PSScriptRoot\PrimoLab.cs"
    $info.ArgumentList.Add('-NoProfile')
    $info.ArgumentList.Add('-Command')
    $info.ArgumentList.Add({
        $ErrorActionPreference='Stop'
        Add-Type -Path $env:PRIMO_API
        $handle=[PrimoLabV3]::Open($env:PRIMO_DEVICE,$false)
        $file=[PrimoLabV3]::Open($env:PRIMO_FILE,$true)
        [IO.RandomAccess]::SetLength($file,8MB)
        [PrimoLabV3]::Configure($handle,$file,8MB,4MB)
        Start-Sleep -Seconds 30
    }.ToString())
    $child=[Diagnostics.Process]::Start($info)
    try {
        $timer=[Diagnostics.Stopwatch]::StartNew()
        do {
            Start-Sleep -Milliseconds 100
            if ($child.HasExited -or $timer.Elapsed.TotalSeconds -gt 15) {throw 'Owner did not become ready'}
            $ready=[PrimoLabV3]::Status($h)
        } until ($ready[4] -eq 4MB -and $ready[0] -eq 8MB)
    } finally {
        if (!$child.HasExited) { $child.Kill() }
        $child.WaitForExit()
        $child.Dispose()
    }
    $after=[PrimoLabV3]::Status($h)
    if ($after[4] -or $after[0] -or (Test-Path -LiteralPath $tmpCache)) {throw 'Owner state not released'}
    Invoke-FileProbe verify $file
    'Owner killed: L1/L2 released on next query, cache file gone, source verified'
}

function Test-L2Removal {
    # Create a second, disposable cache disk. Never detach the host SSD.
    $cacheImage=New-VHD -Dynamic -Path "D:\primocche-cache-$name.vhdx" -SizeBytes 256MB
    try {
        $null=Mount-VHD -Path $cacheImage.Path -Passthru -NoDriveLetter
        $cachePart=New-LabVolume $cacheImage
        $cacheRoot=Get-LabRoot $cacheImage $cachePart
        if ($cacheRoot -eq $root) {throw 'Cache and source overlap'}
        $cache=[PrimoLabV3]::Open((Join-Path $cacheRoot 'cache.tmp'),$true)
        try {
            [IO.RandomAccess]::SetLength($cache,32MB)
            [PrimoLabV3]::Configure($h,$cache,32MB,0)
            try {
                $before=[PrimoLabV3]::Status($h)
                $null=Invoke-FileProbe bench $file 64 1 sequential 32
                $warm=[PrimoLabV3]::Status($h)
                if ($warm[1] -le $before[1] -or $warm[6]) {throw 'No healthy L2 hits'}
                $null=Get-LabRoot $cacheImage $cachePart
                Dismount-VHD -Path $cacheImage.Path
                if ((Get-VHD -Path $cacheImage.Path).Attached) {throw 'L2 still attached'}
                $null=Invoke-FileProbe bench $file 64 1 sequential 32
                $after=[PrimoLabV3]::Status($h)
                if (!$after[6] -or $after[1] -ne $warm[1] -or $after[2] -le $warm[2]) {
                    throw "Unexpected L2 failure state: $warm / $after"
                }
                Invoke-FileProbe verify $file
                "L2 detach: $($warm[1]-$before[1]) hits before, $($after[2]-$warm[2]) misses after, fault latched, file verified"
            } finally { [PrimoLabV3]::Configure($h,$null,0,0) }
        } finally { $cache.Dispose() }
    } finally { Remove-LabDisk $cacheImage }
}


# Publish only counters and the session id. Never accept paths or shell commands from the UI.
function Publish-State($Phase) {
    $s=[PrimoLabV3]::Status($h)
    $snapshot=[ordered]@{
        id=$name; volume=$root; phase=$Phase; time=[DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        stats=$s[0..6]
        bytes=if ($s.Length -ge 14) { ,$s[7..13] } else { $null }
    }
    $next=Join-Path $target "$name-$([guid]::NewGuid()).json"
    $data=[Text.Encoding]::UTF8.GetBytes(($snapshot | ConvertTo-Json -Compress))
    $writer=[IO.File]::Open($next,'CreateNew','Write','None')
    try { $writer.Write($data,0,$data.Length) } finally { $writer.Dispose() }
    [IO.File]::Move($next,(Join-Path $target 'kernel-lab.json'),$true)
}

function Start-LiveSession {
    $request=Join-Path $target "$name.request"
    $watch=[Diagnostics.Stopwatch]::StartNew()
    $mode='l1'
    while ($watch.Elapsed.TotalSeconds -lt $LiveSeconds -and $mode -ne 'stop') {
        $ram=if ($mode -in 'l1','both') {32MB} else {0}
        $bytes=if ($mode -in 'l2','both') {32MB} else {0}
        $cache=$null
        try {
            if ($bytes) {
                $cache=[PrimoLabV3]::Open("D:\primocche-live-$([guid]::NewGuid()).tmp",$true)
                [IO.RandomAccess]::SetLength($cache,$bytes)
            }
            [PrimoLabV3]::Configure($h,$cache,$bytes,$ram)
            "GPUI session $name -> $mode"
            while ($watch.Elapsed.TotalSeconds -lt $LiveSeconds) {
                Publish-State 'live'
                if (Test-Path -LiteralPath $request -PathType Leaf) {
                    $command=[IO.File]::ReadAllText($request)
                    Remove-Item -LiteralPath $request
                    if ($command -cin 'pass','l1','l2','both','stop') {
                        $mode=$command
                        break
                    }
                }
                Start-Sleep -Milliseconds 350
            }
        } finally {
            try { [PrimoLabV3]::Configure($h,$null,0,0) } finally { if ($cache) {$cache.Dispose()} }
        }
    }
    if (Test-Path -LiteralPath $request -PathType Leaf) { Remove-Item -LiteralPath $request }
}

function Test-FileCache {
    $cache=[PrimoLabV3]::Open("D:\primocche-lab-$([guid]::NewGuid()).tmp",$true)
    try {
        [IO.RandomAccess]::SetLength($cache,32MB)
        foreach ($mode in 'L2','both') {
            $ram=if ($mode -eq 'both') {32MB} else {0}
            [PrimoLabV3]::Configure($h,$cache,32MB,$ram)
            try {
                $start=[PrimoLabV3]::Status($h)
                Measure-Reads $mode (64,1024) 1 $orders
                $end=[PrimoLabV3]::Status($h)
                if ($end[6] -or ($mode -eq 'L2' -and $end[1] -le $start[1]) -or
                    ($mode -eq 'both' -and $end[5] -le $start[5])) {throw "Missing $mode hits"}
                Invoke-FileProbe verify $file
            } finally { [PrimoLabV3]::Configure($h,$null,0,0) }
        }
    } finally { $cache.Dispose() }
}

function Test-UsbBacking {
    # Compare the same NTFS file on the same virtual disk. No L1 allocation.
    foreach ($mode in 'pass','L2') {
        $cache=$null
        try {
            if ($mode -eq 'L2') {
                $cache=[PrimoLabV3]::Open("D:\primocche-lab-$([guid]::NewGuid()).tmp",$true)
                [IO.RandomAccess]::SetLength($cache,32MB)
                [PrimoLabV3]::Configure($h,$cache,32MB,0)
            }
            $base=[PrimoLabV3]::Status($h)
            for ($i=0; $i -lt $Rounds; ++$i) {
                Measure-Reads $mode (64,1024) 1 'sequential'
                Measure-Reads $mode 1024 1 'random'
            }
            $last=[PrimoLabV3]::Status($h)
            if ($last[6] -or $last[4] -or ($mode -eq 'L2' -and $last[1] -le $base[1])) {
                throw "Bad L2 state: $last"
            }
            Invoke-FileProbe verify $file
        } finally {
            if ($cache) {
                try { [PrimoLabV3]::Configure($h,$null,0,0) } finally {$cache.Dispose()}
            }
        }
    }
}

function Measure-Reads($Mode,$Sizes,$Threads,$Orders) {
    foreach ($kib in $Sizes) {
        foreach ($jobs in $Threads) {
            foreach ($order in $Orders) {
                if ($Mode -ne 'pass') { $null=Invoke-FileProbe bench $file $kib 1 $order 32 }
                Publish-State 'bench'
                $a=[PrimoLabV3]::Status($h)
                $mib=if ($OnF -or $Quick -or $kib -eq 4 -or $Mode -in 'L2','both') {128} else {1024}
                $speed=Invoke-FileProbe bench $file $kib $jobs $order $mib
                $b=[PrimoLabV3]::Status($h)
                $delta=5,1,2,3 | ForEach-Object {$b[$_]-$a[$_]}
                "$Mode,read,$kib,$jobs,$order,$mib,$speed,$($delta -join ',')"
                if (!$OnF -and !$Quick -and $jobs -eq 1 -and $Mode -in 'pass','L1') {
                    $pathOut=Join-Path $root "write-$([guid]::NewGuid()).tmp"
                    $write=Invoke-FileProbe writes $pathOut $kib $order
                    "$Mode,write,$kib,1,$order,16,$write,,,,"
                }
            }
        }
    }
}


$name='PrimoccheVhd_'+[guid]::NewGuid().ToString('N').Substring(0,12)
$dest=Join-Path ([Environment]::SystemDirectory) "drivers\$name.sys"
$created=$false
$registered=$false
$vhd=$guard=$null
if ((Get-Disk -Number (Get-Partition -DriveLetter D).DiskNumber).BusType -ne 'NVMe' -or $target -notlike 'C:\*') {
    throw 'This lab requires the project on C: and a local NVMe D: for the disposable cache'
}
if(Get-CimInstance Win32_SystemDriver -Filter "Name LIKE 'PrimoccheVhd%'") { throw 'Earlier PnP lab service remains' }
$backingDir=$target
if ($OnF) {
    $usb=Get-Disk -Number (Get-Partition -DriveLetter F).DiskNumber
    if ($usb.BusType -ne 'USB' -or $usb.Size -ne 12000138625024 -or $usb.IsSystem -or $usb.IsBoot -or
        (Get-Volume -DriveLetter F).FileSystem -ne 'NTFS') {throw 'Expected the lab USB volume'}
    $backingDir='F:\'
}
if((Get-FileHash -LiteralPath $sys).Hash -ne $sha) {throw 'Unexpected SYS'}
[IO.File]::Copy($sys,$dest,$false)
try {
    $guard=[IO.File]::Open($dest,'Open','Read','Read')
    if((Get-FileHash -LiteralPath $dest).Hash -ne $sha) {throw 'Wrong SYS'}
    "Temporary driver $name"
    sc.exe create $name type= kernel start= demand error= normal binPath= $dest
    if ($LASTEXITCODE) {throw 'Cannot create service'}
    $created=$true

    $path=Join-Path $backingDir "primocche-test-$name.vhdx"
    $vhd=New-VHD -Dynamic -Path $path -SizeBytes 256MB
    $null=Mount-VHD -Path $path -Passthru -NoDriveLetter
    $disk=Get-LabDisk $vhd
    $pnp=(Get-CimInstance Win32_DiskDrive -Filter "Index=$($disk.Number)").PNPDeviceID
    if ($disk.PartitionStyle -ne 'RAW' -or !$pnp -or
        !$pnp.StartsWith('SCSI\DISK&VEN_MSFT&PROD_VIRTUAL_DISK\',[StringComparison]::OrdinalIgnoreCase)) {
        throw 'Wrong PnP instance'
    }
    function Read-Filters { Get-PnpDeviceProperty -InstanceId $pnp -KeyName DEVPKEY_Device_UpperFilters }

    "$pnp $path"
    if ((Read-Filters).Type -ne 'Empty') {throw 'Conflict'}
    $null=Get-LabDisk $vhd
    [VhdLab]::SetFilter($pnp,$name)
    $registered=$true
    try {
        if (((Read-Filters).Data -join ',') -ne $name) {throw 'Filter not installed'}
        pnputil.exe /restart-device "$pnp"
        if($LASTEXITCODE){throw "Instance restart failed: $LASTEXITCODE"}
    } finally {
        if (((Read-Filters).Data -join ',') -eq $name) { [VhdLab]::SetFilter($pnp,'') }
        if ((Read-Filters).Type -ne 'Empty') {throw 'Check device filter state'}
        $registered=$false
        'Instance property cleared'
    }
    $stack=pnputil.exe /enum-devices /instanceid "$pnp" /stack
    $stack
    sc.exe query $name
    if (!(($stack -join ' ').Contains($name,[StringComparison]::OrdinalIgnoreCase))) { throw 'Filter not in stack' }

    $part=New-LabVolume $vhd
    $root=Get-LabRoot $vhd $part
    $file=Join-Path $root 'source.bin'
    $mixed=Join-Path $root 'concurrent.bin'
    Invoke-FileProbe seed $file
    $digest=(Get-FileHash -LiteralPath $file).Hash
    $current=Get-LabDisk $vhd
    if ($current.Path -ne $disk.Path -or $current.UniqueId -ne $disk.UniqueId) {throw 'Disk mismatch'}
    $h=[PrimoLabV3]::Open($current.Path,$false)
    try {
        $status=[PrimoLabV3]::Status($h)
        if ($status[0] -or $status[4]) {throw 'Cache already active'}
        'mode,operation,KiB,workers,order,MiB,MiB_s,L1,L2,miss,bypass'
        if ($OnF) {
            Test-UsbBacking
        } else {
            $sizes=4,64,1024
            $jobs=1,4
            $orders='sequential','random'
            if ($Quick) { $sizes=64,1024; $orders='sequential' }
            for ($round=0; $round -lt $Rounds; ++$round) { Measure-Reads 'pass' $sizes $jobs $orders }
            [PrimoLabV3]::Configure($h,$null,0,32MB)
            try {
                Invoke-FileProbe verify $file
                for ($round=0; $round -lt $Rounds; ++$round) { Measure-Reads 'L1' $sizes $jobs $orders }
                $null=Invoke-FileProbe bench $file 64 1 sequential 32
                $a=[PrimoLabV3]::Status($h)
                if ((Get-FileHash -LiteralPath $file).Hash -ne $digest) {throw 'Buffered read mismatch'}
                $b=[PrimoLabV3]::Status($h)
                "Buffered SHA256 OK: L1=$($b[5]-$a[5]) misses=$($b[2]-$a[2]) bypass=$($b[3]-$a[3])"
                Invoke-FileProbe stress $mixed
                Invoke-FileProbe overlap (Join-Path $root 'race.tmp')
                Invoke-FileProbe verify $file
                if (!([PrimoLabV3]::Status($h))[5]) {throw 'No NTFS L1 hits'}
            } finally { [PrimoLabV3]::Configure($h,$null,0,0) }
            Test-FileCache
            Publish-State 'check'
            Test-ControllerExit
            Test-L2Removal
        }
        if ($LiveSeconds) { Start-LiveSession }
        Publish-State 'closed'
    } finally { $h.Dispose() }
    $null=Get-LabRoot $vhd $part
    Dismount-VHD -Path $path
    if ((Get-VHD -Path $path).Attached) {throw 'Not detached'}
    $null=Mount-VHD -Path $path -Passthru
    $root=Get-LabRoot $vhd $part
    $reconnected=Get-LabDisk $vhd
    $newId=(Get-CimInstance Win32_DiskDrive -Filter "Index=$($reconnected.Number)").PNPDeviceID
    $stack=pnputil.exe /enum-devices /instanceid "$newId" /stack
    if ($LASTEXITCODE -or ($stack -join ' ').Contains($name,[StringComparison]::OrdinalIgnoreCase)) {
        throw 'Filter still attached'
    }
    Invoke-FileProbe verify (Join-Path $root 'source.bin')
    if ((Get-FileHash -LiteralPath (Join-Path $root 'source.bin')).Hash -ne $digest) {throw 'Remount SHA256 mismatch'}
    if (!$OnF) { Invoke-FileProbe recheck (Join-Path $root 'concurrent.bin') }
    'Remounted without filter, test data verified'

} finally {
    try {
        Remove-LabDisk $vhd
    } finally {
        if ($guard) {$guard.Dispose()}
        if ($created -and !$registered) {
            Start-Sleep -Milliseconds 750
            sc.exe query $name
            sc.exe delete $name
            if ($LASTEXITCODE) {throw "Cannot remove $name"}
            sc.exe query $name
            if ($LASTEXITCODE -ne 1060) {throw "Service still registered: $name"}
        }
        if (!$registered -and !(Test-Path -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Services\$name") -and
            (Get-FileHash -LiteralPath $dest).Hash -eq $sha) {
            Remove-Item -LiteralPath $dest
            'Temporary SYS removed'
        }
    }
}

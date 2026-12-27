# Run with PowerShell Direct in a checkpointed, disposable Hyper-V guest.
param(
    [Parameter(Mandatory)][ValidatePattern('^C:\\Program Files\\PrimoccheLab-[a-z0-9]{8,16}$')][string]$Root,
    [Parameter(Mandatory)][ValidateSet('probe','mount','baseline','bind','pnptest','verify','svc',
        'run','stress','writeback','provision','reopen','fault','drop','io','detach','powercheck','cycle',
        'overlap','arm','recover','bench','stale','replug','report','cleanup','wal','random','replay')][string]$Action,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha,
    [ValidateRange(0,99999999)][int]$Seed = 0
)
$ErrorActionPreference = 'Stop'
$machine = Get-CimInstance Win32_ComputerSystem
if ($machine.Model -ne 'Virtual Machine' -or $machine.Manufacturer -ne 'Microsoft Corporation' -or
    (Get-Item -LiteralPath $Root).Attributes -band 1024) {throw 'Expected an isolated Hyper-V guest lab'}
$sys = "$Root\primocche.sys"
if ((Get-FileHash -LiteralPath $sys).Hash -ne $Sha) {throw 'Unexpected driver image'}
$driver = 'PrimoccheVhd_' + $Root.Split('-')[-1]
$dest = "$env:SystemRoot\System32\drivers\$driver.sys"
$service = 'PrimoccheReadCache'
$exe = "$Root\$service.exe"

Add-Type -Namespace Lab -Name Policy -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("ntdll.dll")]
public static extern int NtQuerySystemInformation(int kind, [System.Runtime.InteropServices.In, System.Runtime.InteropServices.Out] uint[] info, int size, out int used);
[System.Runtime.InteropServices.DllImport("kernel32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode)]
public static extern uint QueryDosDevice(string name, System.Text.StringBuilder buffer, int capacity);
'@
$ci = [uint32[]]@(8,0)
$len = 0
if ([Lab.Policy]::NtQuerySystemInformation(103,$ci,8,[ref]$len) -or $len -ne 8) {throw 'Unknown signing policy'}
if ($Action -eq 'probe') {
    "CodeIntegrity=0x{0:X} TestSigning={1}" -f $ci[1],[bool]($ci[1] -band 2)
    "SecureBoot=$(Confirm-SecureBootUEFI)"
    bcdedit.exe /enum all | Where-Object {$_ -match 'testsigning|flightsigning'}
    (Get-AuthenticodeSignature -LiteralPath $sys).SignerCertificate.Subject
    "AdminEnabled=$((Get-LocalUser -Name $env:USERNAME).Enabled)"
    return
}

$names = 'one','two','tier'
function Get-TestDisk($name) {
    $path = "$Root\$name.vhdx"
    $image = Get-DiskImage -ImagePath $path
    $disk = $image | Get-Disk
    if (!$image.Attached -or $image.ImagePath -ne $path -or $disk.Location -ne $path -or
        $disk.BusType -ne 'File Backed Virtual' -or $disk.Size -ne 256MB -or
        $disk.IsSystem -or $disk.IsBoot -or $disk.IsReadOnly -or $disk.IsOffline) {
        throw "Unexpected test disk $name $($disk.Location) $($disk.BusType)"
    }
    return $disk
}

function Get-TestVolume($name) {
    $disk = Get-TestDisk $name
    $guid = Get-Content -LiteralPath "$Root\$name.id"
    $part = @(Get-Partition -DiskNumber $disk.Number | Where-Object Guid -EQ $guid)
    if ($part.Count -ne 1) {throw "Wrong partition for $name"}
    if ($part[0].DriveLetter -notmatch '^[A-Z]$') {
        $part[0] | Add-PartitionAccessPath -AssignDriveLetter
        $part = @(Get-Partition -DiskNumber $disk.Number | Where-Object Guid -EQ $guid)
    }
    $vol = Get-Volume -DriveLetter $part[0].DriveLetter
    if ($vol.FileSystem -ne 'NTFS' -or $vol.FileSystemLabel -ne "Primo-$name" -or
        $vol.Path -notmatch '^\\\\\?\\Volume\{([0-9a-f-]{36})\}\\$' -or
        (Get-Partition -DriveLetter $vol.DriveLetter).Guid -ne $part[0].Guid) {throw 'Volume mismatch'}
    [pscustomobject]@{Id=([guid]$Matches[1]).ToString(); Path="$($vol.DriveLetter):\"; Disk=$disk}
}

function Invoke-Probe {
    & "$Root\ntfs.exe" @args
    if ($LASTEXITCODE) {throw "ntfs failed ($LASTEXITCODE) $args"}
}

if ($Action -eq 'mount') {
    $setup = foreach ($name in $names) {
        $path = "$Root\$name.vhdx"
        if (Test-Path -LiteralPath $path) {throw 'Only new disks allowed'}
        "create vdisk file=""$path"" maximum=256 type=expandable"
    }
    $setup | Set-Content -LiteralPath "$Root\create.txt" -Encoding ascii
    diskpart.exe /s "$Root\create.txt"
    if ($LASTEXITCODE) {throw 'VHDX creation failed'}
    foreach ($name in $names) {
        $null = Mount-DiskImage -ImagePath "$Root\$name.vhdx" -NoDriveLetter
        $disk = Get-TestDisk $name
        if ($disk.PartitionStyle -ne 'RAW') {throw 'Refusing non-empty disk'}
        $disk | Initialize-Disk -PartitionStyle GPT
        $disk = Get-TestDisk $name
        if ($disk.PartitionStyle -ne 'GPT') {throw 'Expected GPT'}
        $part = $disk | New-Partition -UseMaximumSize -AssignDriveLetter
        if (!$part.Guid -or $part.DiskNumber -ne (Get-TestDisk $name).Number -or
            (Get-Partition -DriveLetter $part.DriveLetter).Guid -ne $part.Guid) {throw 'Partition moved'}
        $null = $part | Format-Volume -FileSystem NTFS -NewFileSystemLabel "Primo-$name" -Confirm:$false
        $part.Guid | Set-Content -LiteralPath "$Root\$name.id" -Encoding ascii
        $v = Get-TestVolume $name
        "Created $name $($v.Path) $($v.Id)"
    }
    return
}

if ($Action -eq 'replug') {
    $attach = foreach ($name in $names) {
        $path = "$Root\$name.vhdx"
        if ((Get-Item -LiteralPath $path).Attributes -band 1024) {throw 'Unexpected image link'}
        if (!(Get-Disk | Where-Object Location -EQ $path)) {
            "select vdisk file=""$path"""
            'attach vdisk'
        }
    }
    if ($attach) {
        $attach | Set-Content -LiteralPath "$Root\attach.txt" -Encoding ascii
        diskpart.exe /s "$Root\attach.txt"
        if ($LASTEXITCODE) {throw 'VHDX reattachment failed'}
    }
    foreach ($name in $names) {
        $v = Get-TestVolume $name
        "Restored $name $($v.Path) $($v.Id)"
        if ($name -ne 'tier') {
            Invoke-Probe verify ($v.Path + 'source.bin')
            "Remounted before binding: $((Get-FileHash -LiteralPath ($v.Path + 'source.bin')).Hash)"
            foreach ($file in Get-ChildItem -LiteralPath $v.Path -Filter 'concurrent*.bin' -File) {
                Invoke-Probe recheck $file.FullName
                "$($file.Name) verified after detach"
            }
        }
    }
    return
}
$one = Get-TestVolume one
$two = Get-TestVolume two
$tier = Get-TestVolume tier
$a = $one.Path + 'source.bin'
$b = $two.Path + 'source.bin'
if ($Action -eq 'baseline') {
    foreach ($file in $a,$b) {
        if (!(Test-Path -LiteralPath $file)) {Invoke-Probe seed $file}
        Invoke-Probe verify $file
        "Baseline $file SHA256=$((Get-FileHash -LiteralPath $file).Hash)"
        Invoke-Probe bench $file 64 1 sequential 128
    }
    return
}

Add-Type -Path "$Root\PrimoLab.cs","$Root\VhdLab.cs"
function Get-VolumeInstance($name) {
    $v = Get-TestVolume $name
    $buf = [Text.StringBuilder]::new(256)
    if (![Lab.Policy]::QueryDosDevice($v.Path.Substring(0,2),$buf,256) -or
        $buf.ToString() -notmatch '^\\Device\\HarddiskVolume\d+$') {throw 'Unknown volume PDO'}
    $device = @(Get-PnpDevice -Class Volume -PresentOnly | Where-Object {
        (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_PDOName).Data -eq $buf.ToString()
    })
    $p = Get-Partition -DriveLetter $v.Path[0]
    if ($device.Count -ne 1 -or !$device[0].InstanceId.StartsWith('STORAGE\VOLUME\') -or
        $p.DiskNumber -ne $v.Disk.Number -or $p.Guid -ne (Get-Content -LiteralPath "$Root\$name.id") -or
        $p.IsSystem -or $p.IsBoot -or $p.Type -ne 'Basic') {throw 'Wrong volume PDO'}
    return $device[0].InstanceId
}
function Connect-Filter($name) {
    $disk = Get-TestDisk $name
    $id = (Get-CimInstance Win32_DiskDrive -Filter "Index=$($disk.Number)").PNPDeviceID
    if (!$id -or !$id.StartsWith('SCSI\DISK&VEN_MSFT&PROD_VIRTUAL_DISK\',[StringComparison]::OrdinalIgnoreCase)) {throw "Unexpected PnP device: $id"}
    if ($Action -eq 'pnptest') {$id = Get-VolumeInstance $name}
    function Read-Filters {Get-PnpDeviceProperty -InstanceId $id -KeyName DEVPKEY_Device_UpperFilters}
    if ((Read-Filters).Type -ne 'Empty') {throw 'Existing instance filter'}
    if ($disk.UniqueId -ne (Get-TestDisk $name).UniqueId) {throw 'Disk moved'}
    [VhdLab]::SetFilter($id,$driver)
    try {
        if (((Read-Filters).Data -join ',') -ne $driver) {throw 'Failed to set instance filter'}
        pnputil.exe /restart-device "$id"
        if ($LASTEXITCODE) {throw "Restart failed: $LASTEXITCODE"}
    } finally {
        if (((Read-Filters).Data -join ',') -eq $driver) {[VhdLab]::SetFilter($id,'')}
        if ((Read-Filters).Type -ne 'Empty') {throw 'Check instance filter property'}
    }
    $stack = pnputil.exe /enum-devices /instanceid "$id" /stack
    $stack
    if ($LASTEXITCODE -or ($stack -join ' ') -notmatch [regex]::Escape($driver)) {throw 'Driver not in stack'}
}

function Read-Stats($volume) {
    $h = [PrimoLabV3]::Open(('\\?\Volume{' + $volume.Id + '}'),$false)
    try {
        $stats = [PrimoLabV3]::Status($h)
        if ($stats.Length -ne 16) {throw 'Expected 16 counters'}
        return ,$stats
    } finally {$h.Dispose()}
}

if ($Action -in 'bind','pnptest') {
    if (!($ci[1] -band 2)) {throw 'Test signing required'}
    if (!(Test-Path -LiteralPath $dest)) {
        [IO.File]::Copy($sys,$dest,$false)
        sc.exe create $driver type= kernel start= demand error= normal binPath= $dest
        if ($LASTEXITCODE) {throw 'Driver registration failed'}
    }
    if ((Get-FileHash -LiteralPath $dest).Hash -ne $Sha -or
        (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\$driver").ImagePath -notin $dest,"\??\$dest") {throw 'Wrong installed driver'}
    if ((Get-CimInstance Win32_SystemDriver -Filter "Name='$driver'").State -ne 'Stopped') {throw 'Detach existing filters first'}
    Connect-Filter one
    Connect-Filter two
    return
}
if ($Action -eq 'verify') {
    foreach ($v in $one,$two) {
        $file = $v.Path + 'source.bin'
        Invoke-Probe verify $file
        Invoke-Probe bench $file 64 1 sequential 128
        "Volume $($v.Id) $(Read-Stats $v)"
    }
    return
}

function Send-Request($text,[switch]$RawResponse) {
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', $service, 'InOut','Asynchronous')
    try {
        $pipe.Connect(5000)
        $buf = [Text.Encoding]::ASCII.GetBytes($text)
        $pipe.Write($buf,0,$buf.Length)
        $reader = [IO.StreamReader]::new($pipe)
        $read = $reader.ReadLineAsync()
        if (!$read.Wait(10000) -or !$read.Result) {throw 'No response from service'}
        $data = ConvertFrom-Json -InputObject $read.Result
        if ($RawResponse) {return $data}
        if ($data.error) {throw "$text -> $($data.error)"}
        return $data.rows
    } finally {$pipe.Dispose()}
}

if ($Action -eq 'writeback') {
    # Only use an already approved, running local group on these two lab VHDXs.
    $r = Send-Request status -RawResponse
    if (!$r.local -or $r.error -or $r.rows.Count -ne 2 -or
        $r.rows[0].id -ne $r.rows[1].id -or $r.rows.volume -notcontains $one.Id -or
        $r.rows.volume -notcontains $two.Id) {throw 'Expected a local two-volume lab task'}
    foreach ($row in $r.rows) {
        if ($row.write.Count -ne 10 -or !$row.write[7] -or $row.write[5]) {throw 'Expected healthy deferred writes'}
    }
    $id = $r.rows[0].id
    $tag = [guid]::NewGuid()
    Invoke-Probe stress ($one.Path + "concurrent-$tag.bin")
    Invoke-Probe overlap ($two.Path + "race-$tag.tmp")
    Invoke-Probe partial ($one.Path + "partial-$tag.bin")
    $after = @(Send-Request "flush $id")
    foreach ($v in $one,$two) {
        $prior = ($r.rows | Where-Object volume -EQ $v.Id).write
        $w = ($after | Where-Object volume -EQ $v.Id).write
        if ($w.Count -ne 10 -or $w[2] -or $w[3] -le $prior[3] -or $w[3] -ne $w[4] -or $w[5] -or $w[6]) {
            throw "Check deferred counters $w"
        }
        "Verified $($v.Path) accepted=$($w[3]) drained=$($w[4]) L2=$($w[9])"
    }
    return
}

$command = '"{0}" {1} {2} {3} {4}' -f $exe,([Security.Principal.WindowsIdentity]::GetCurrent().User.Value),$tier.Id,$one.Id,$two.Id
$serviceKey = "HKLM:\SYSTEM\CurrentControlSet\Services\$service"
if ((Test-Path -LiteralPath $serviceKey) -and (Get-ItemProperty -LiteralPath $serviceKey).ImagePath -ne $command) {
    throw 'Service conflict'
}
if ($Action -eq 'svc') {
    if (!(Get-Service -Name $service -ErrorAction SilentlyContinue)) {
        $null = New-Service -Name $service -BinaryPathName $command -StartupType Manual
    }
    Start-Service -Name $service
    if (Send-Request status) {throw 'Unexpected tasks'}
    'Service online'
    return
}

function Get-Counters($v) {
    $rows = @(Send-Request status | Where-Object volume -EQ $v.Id)
    if ($rows.Count -ne 1 -or $rows[0].counters.Length -ne 16) {throw 'Missing counters'}
    return ,$rows[0].counters
}
if ($Action -eq 'run') {
    $null = Send-Request "start 1 $($tier.Id) $($one.Id),32,32 $($two.Id),0,32"
    try {
        foreach ($v in $one,$two) {
            $file = $v.Path + 'source.bin'
            $before = Get-Counters $v
            Invoke-Probe bench $file 64 1 sequential 32
            Invoke-Probe bench $file 64 1 sequential 128
            Invoke-Probe verify $file
            $after = Get-Counters $v
            "$file stats $after"
            $ram = if ($file -eq $a) {32MB} else {0}
            $hit = if ($ram) {5} else {1}
            if ($after[0] -ne 32MB -or $after[4] -ne $ram -or $after[6] -or
                $after[$hit] -le $before[$hit]) {throw 'Tier check failed'}
        }
    } finally {$null = Send-Request 'stop 1'}
    return
}

if ($Action -eq 'stress') {
    $null = Send-Request "start 2 - $($one.Id),32,0 $($two.Id),16,0"
    try {
        $s = Get-Counters $one
        $t = Get-Counters $two
        if ($s[4] -ne 32MB -or $t[4] -ne 16MB -or $s[0] -or $t[0]) {throw 'Per-volume capacity mismatch'}
        Invoke-Probe bench $a 64 1 sequential 32
        Invoke-Probe bench $a 64 1 sequential 128
        Invoke-Probe stress ($one.Path + "concurrent-$([guid]::NewGuid()).bin")
        Invoke-Probe overlap ($two.Path + 'race.tmp')
        Invoke-Probe verify $a
        Invoke-Probe verify $b
        $after = Get-Counters $one
        $other = Get-Counters $two
        "L1 A $after"
        "L1 B $other"
        if ($after[5] -le $s[5] -or $after[12] -le $s[12] -or $other[12] -le $t[12]) {throw 'No L1 hits or completed writes'}
    } finally {$null = Send-Request 'stop 2'}
    return
}

if ($Action -eq 'provision') {
    $log = "$Root\provision.log"
    $p = Start-Process -FilePath $exe -ArgumentList '--provision',$one.Id,$tier.Id,'32' -RedirectStandardError $log -RedirectStandardOutput "$Root\file.txt" -WindowStyle Hidden -PassThru -Wait
    Get-Content -LiteralPath $log,"$Root\file.txt"
    if ($p.ExitCode) {throw "Provision failed $($p.ExitCode)"}
    return
}
if ($Action -eq 'reopen') {
    for ($pass=1; $pass -le 2; ++$pass) {
        Restart-Service -Name $service
        $null = Send-Request "start 3 $($tier.Id) $($one.Id),0,32"
        try {
            $before = Get-Counters $one
            Invoke-Probe bench $a 64 1 sequential 32
            Invoke-Probe verify $a
            $after = Get-Counters $one
            "Open $pass stats $after"
            if ($after[14] -ne 1 -or $after[6] -or $after[1] -le $before[1] -or
                $after[2] -le $before[2] -or ($pass -eq 2 -and !$after[15])) {throw 'Reopen failed'}
        } finally {$null = Send-Request 'stop 3'}
    }
    return
}

if ($Action -eq 'fault') {
    $null = Send-Request "start 4 $($tier.Id) $($one.Id),0,32 $($two.Id),16,0"
    try {
        Invoke-Probe bench $a 64 1 sequential 32
        $before = Get-Counters $one
        if ($before[6]) {throw 'L2 already offline'}
        $null = Get-TestVolume tier
        $null = Dismount-DiskImage -ImagePath "$Root\tier.vhdx"
        if ((Get-DiskImage -ImagePath "$Root\tier.vhdx").Attached) {throw 'L2 not removed'}
        Invoke-Probe bench $a 64 1 sequential 32
        Invoke-Probe verify $a
        Invoke-Probe verify $b
        $after = Get-Counters $one
        "L2 disconnected: hits delta=$($after[1]-$before[1]), miss delta=$($after[2]-$before[2]), fault=$($after[6])"
        if (!$after[6] -or $after[1] -ne $before[1] -or $after[2] -le $before[2]) {throw 'Bad L2 failure handling'}
    } finally {
        try {$null = Send-Request 'stop 4'} finally {
            if (!(Get-DiskImage -ImagePath "$Root\tier.vhdx").Attached) {
                $null = Mount-DiskImage -ImagePath "$Root\tier.vhdx"
            }
        }
    }
    if ((Get-TestVolume tier).Id -ne $tier.Id) {throw 'L2 identity changed'}
    return
}

if ($Action -eq 'drop') {
    $s = Get-CimInstance Win32_Service -Filter "Name='$service'"
    if ($s.PathName -ne $command -or !$s.ProcessId -or (Get-Process -Id $s.ProcessId).Path -ne $exe) {throw 'Wrong process'}
    $null = Send-Request "start 5 $($tier.Id) $($one.Id),32,32 $($two.Id),16,0"
    Invoke-Probe bench $a 64 1 sequential 32
    $p = Get-Process -Id $s.ProcessId
    if ($p.Path -ne $exe) {throw 'Service moved'}
    $p.Kill()
    if (!$p.WaitForExit(5000)) {throw 'Process still alive'}
    foreach ($v in $one,$two) {
        Invoke-Probe verify ($v.Path + 'source.bin')
        $c = Read-Stats $v
        if ($c[0] -or $c[4]) {throw 'Orphaned tier'}
    }
    Start-Service -Name $service
    'Both owners released'
    return
}
if ($Action -eq 'io') {
    $size = [int]($machine.TotalPhysicalMemory / 1MB / 32)
    foreach ($v in $one,$two) {
        $null = Send-Request "start 6 - $($v.Id),$size,0"
        $null = Send-Request 'stop 6'
    }
    try {
        $null = Send-Request "start 6 - $($one.Id),$size,0 $($two.Id),$size,0"
    } catch {"Expected rejection for two $size MiB caches: $_"}
    if (Send-Request status) {$null = Send-Request 'stop 6'; throw 'Shared budget not enforced'}
    foreach ($v in $one,$two) {
        $c = Read-Stats $v
        if ($c[0] -or $c[4]) {throw 'Undo failed'}
    }
    'Both disks inactive after rollback'
    return
}

if ($Action -eq 'detach') {
    function Test-OfflineBinding {
        $reply = Send-Request status -RawResponse
        if ($reply.rows.Count -ne 1 -or $reply.rows[0].id -ne 7 -or $reply.rows[0].volume -ne $two.Id) {
            throw 'Unexpected task after source removal'
        }
        return ($reply.error -and $null -eq $reply.rows[0].counters)
    }
    $null = Send-Request "start 7 - $($two.Id),16,0"
    try {
        Invoke-Probe bench $b 64 1 sequential 32
        $null = Get-TestVolume two
        $null = Dismount-DiskImage -ImagePath "$Root\two.vhdx"
        if ((Get-DiskImage -ImagePath "$Root\two.vhdx").Attached) {throw 'Source still mounted'}
        # The disk can detach before the volume stack receives PnP removal.
        $wait = [Diagnostics.Stopwatch]::StartNew()
        $polls = 0
        while (!(Test-OfflineBinding)) {
            if ($wait.ElapsedMilliseconds -ge 2000) {throw 'Detached target still active'}
            ++$polls
            Start-Sleep -Milliseconds 25
        }
        "Source offline after $($wait.ElapsedMilliseconds) ms, $polls pending samples"
    } finally {
        if (!(Get-DiskImage -ImagePath "$Root\two.vhdx").Attached) {
            $null = Mount-DiskImage -ImagePath "$Root\two.vhdx"
        }
    }
    if ((Get-TestVolume two).Id -ne $two.Id -or !(Test-OfflineBinding)) {throw 'Stale binding after remount'}
    $null = Send-Request 'stop 7'
    if (Send-Request status) {throw 'Target still registered'}
    return
}
if ($Action -eq 'powercheck') {
    verifier.exe /querysettings | Where-Object { $_ -match '0x00000000|OneBoot|Primocche|Persistent|0x00020' }
    verifier.exe /query | Where-Object { $_ -match 'Primocche|verified|0x00020|0x00000000' }
    Get-CimInstance Win32_SystemDriver -Filter "Name='$driver'" | Format-List State,PathName | Out-String
    return
}
if ($Action -eq 'cycle') {
    if (Send-Request status) {throw 'Active tasks'}
    Stop-Service -Name $service
    foreach ($name in $names) {
        $null = Get-TestVolume $name
        $null = Dismount-DiskImage -ImagePath "$Root\$name.vhdx"
        if ((Get-DiskImage -ImagePath "$Root\$name.vhdx").Attached) {throw "Still mounted: $name"}
    }
    sc.exe query $driver
    return
}

if ($Action -eq 'overlap') {
    $null = Send-Request "start 8 $($tier.Id) $($one.Id),32,32 $($two.Id),0,32"
    try {
        if ($one.Disk.LogicalSectorSize -ne 512) {throw 'Requires 512-byte logical sectors'}
        Invoke-Probe partial ($one.Path + "partial-$([guid]::NewGuid()).bin")
        $count = [VhdLab]::CancelReads($b)
        "Cancelled $count of 256 reads"
        Invoke-Probe verify $b
        if (!$count) {throw 'No cancellations observed'}
        $v = Get-TestVolume two
        Optimize-Volume -DriveLetter $v.Path[0] -ReTrim -ErrorAction Stop
        Invoke-Probe verify $b
        'ReTrim completed, source verified'
    } finally {$null = Send-Request 'stop 8'}
    return
}

if ($Action -in 'wal','random','replay') {
    if ($Action -eq 'wal' -and !$Seed) {$Seed = Get-Random -Minimum 1 -Maximum 99999999}
    if ($Action -ne 'wal' -and !$Seed) {throw 'A unique test seed is required'}
    $dirs = foreach ($v in $one,$two,$tier) {
        $path = Join-Path $v.Path "power-$Seed"
        if ($Action -ne 'replay') {$null = New-Item -ItemType Directory -Path $path}
        if ((Get-Item -LiteralPath $path).Attributes -band 1024) {throw 'Unexpected test directory'}
        $path
    }
    function Start-Probe($binary,$arguments) {
        Start-Process -FilePath "$Root\$binary.exe" -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Root\$binary-$Seed.out" -RedirectStandardError "$Root\$binary-$Seed.err"
    }
    function Wait-Probe($p,$binary) {
        if (!$p.WaitForExit(30000)) {throw "Timeout: $binary"}
        $p.WaitForExit()
        Get-Content -LiteralPath "$Root\$binary-$Seed.out","$Root\$binary-$Seed.err"
        if ($p.ExitCode) {throw "Failed: $binary $($p.ExitCode)"}
    }
    $mode = if ($Action -eq 'random') {'arm'} elseif ($Action -eq 'replay') {'replay'} else {'test'}
    $wal = Start-Probe WalProbe @($mode,$one.Disk.Path,$dirs[0],$dirs[2],$Seed)
    if ($Action -ne 'random') {
        Wait-Probe $wal WalProbe
        if ($Action -eq 'replay') {Wait-Probe (Start-Probe power (@('recover') + $dirs)) power}
        return
    }
    $power = Start-Probe power (@('arm') + $dirs)
    for ($i=0; $i -lt 250; ++$i) {
        if ($wal.HasExited -or $power.HasExited) {break}
        $w = Get-Content -LiteralPath "$Root\WalProbe-$Seed.out" -First 1
        $p = Get-Content -LiteralPath "$Root\power-$Seed.out" -First 1
        if ($w -eq "ACK seed=$Seed pages=8 writes=9" -and $p -eq 'ACK journal=80 dirtyPages=64 split=32 dirtyBytes=1048576') {
            $w
            $p
            if ($wal.HasExited -or $power.HasExited) {throw 'Writer stopped before interrupt'}
            "$($Root.Split('-')[-1].ToUpperInvariant())-ARMED $Seed"
            return
        }
        Start-Sleep -Milliseconds 100
    }
    Get-Content -LiteralPath "$Root\WalProbe-$Seed.err","$Root\power-$Seed.err"
    throw 'Missing acknowledgement'
}
if ($Action -eq 'arm') {
    if (!(Test-Path -LiteralPath "$Root\power.exe") -or (Get-Process -Name power -ErrorAction SilentlyContinue)) {throw 'Check power probe'}
    $null = Send-Request "start 9 $($tier.Id) $($one.Id),32,32 $($two.Id),16,0"
    try {
        Invoke-Probe bench $a 64 1 sequential 32
        Invoke-Probe bench $b 64 1 sequential 32
        $p = Start-Process -FilePath "$Root\power.exe" -ArgumentList 'arm',$one.Path,$two.Path,$tier.Path -WindowStyle Hidden -PassThru -RedirectStandardOutput "$Root\ready.txt" -RedirectStandardError "$Root\error.txt"
        for ($i=0; $i -lt 150 -and !$p.HasExited; ++$i) {
            $msg = Get-Content -LiteralPath "$Root\ready.txt" -ErrorAction SilentlyContinue
            if ($msg -eq 'ACK journal=80 dirtyPages=64 split=32 dirtyBytes=1048576') {
                "Probe pid=$($p.Id) $msg"
                if ($p.HasExited -or $p.Path -ne "$Root\power.exe") {throw 'Writer lost'}
                "Active first $(Get-Counters $one)"
                "Active second $(Get-Counters $two)"
                if ($p.HasExited) {throw 'Writer already exited'}
                "$($Root.Split('-')[-1].ToUpperInvariant())-ARMED"
                return
            }
            Start-Sleep -Milliseconds 100
        }
        Get-Content -LiteralPath "$Root\error.txt"
        throw 'No acknowledgement'
    } catch {
        $null = Send-Request 'stop 9'
        throw
    }
}
if ($Action -eq 'recover') {
    "Boot $((Get-CimInstance Win32_OperatingSystem).LastBootUpTime)"
    Get-WinEvent -FilterHashtable @{LogName='System';Id=41,6008,1001} -MaxEvents 5 -ErrorAction SilentlyContinue |
        Format-Table TimeCreated,Id,ProviderName | Out-String
    & "$Root\power.exe" recover $one.Path $two.Path $tier.Path
    if ($LASTEXITCODE) {throw "Power recovery failed $LASTEXITCODE"}
    foreach ($v in $one,$two,$tier) {
        fsutil.exe dirty query $($v.Path.Substring(0,2))
        if ($LASTEXITCODE) {throw 'Volume check failed'}
    }
    return
}

if ($Action -eq 'bench') {
    foreach ($mode in 'pass','L1','L2','both') {
        if ($mode -ne 'pass') {
            $ram = if ($mode -eq 'L2') {0} else {32}
            $disk = if ($mode -eq 'L1') {0} else {32}
            $cache = if ($disk) {$tier.Id} else {'-'}
            $null = Send-Request "start 10 $cache $($one.Id),$ram,$disk"
        }
        try {
            $null = Invoke-Probe bench $a 64 1 sequential 32
            $before = if ($mode -eq 'pass') {Read-Stats $one} else {Get-Counters $one}
            $speeds = 1..3 | ForEach-Object { Invoke-Probe bench $a 64 1 sequential 128 }
            $after = if ($mode -eq 'pass') {Read-Stats $one} else {Get-Counters $one}
            "64KiB $mode MiB/s $speeds L1=$($after[5]-$before[5]) L2=$($after[1]-$before[1]) miss=$($after[2]-$before[2]) bypass=$($after[3]-$before[3])"
            Invoke-Probe verify $a
        } finally {if ($mode -ne 'pass') {$null = Send-Request 'stop 10'}}
    }
    return
}

if ($Action -eq 'stale') {
    if (Send-Request status) {throw 'Close active tasks first'}
    $name = Get-Content -LiteralPath "$Root\file.txt"
    if ($name -notmatch '^primocche-[0-9a-f]{32}\.l2$') {throw 'Unknown depot name'}
    $path = $tier.Path + $name
    $item = Get-Item -LiteralPath $path
    if ($item.Length -ne 32MB -or $item.Attributes -band 1024 -or
        (Get-ItemProperty "HKLM:\SOFTWARE\$service\Depot\$($one.Id)").File -notlike "*|$name|*") {throw 'Wrong depot'}
    $file = [IO.File]::Open($path,'Open','Write','None')
    try {
        $zeros = [byte[]]::new(1MB)
        for ($i=0; $i -lt 32; ++$i) {$file.Write($zeros,0,$zeros.Length)}
        $file.Flush($true)
    } finally {$file.Dispose()}
    $null = Send-Request "start 11 $($tier.Id) $($one.Id),0,32"
    try {
        $before = Get-Counters $one
        Invoke-Probe bench $a 64 1 sequential 32
        Invoke-Probe verify $a
        $after = Get-Counters $one
        "Stale L2 rewritten=$($after[13]-$before[13]) reused=$($after[15]) hits=$($after[1]-$before[1])"
        if ($after[15] -or $after[13]-$before[13] -lt 16MB -or !$after[14] -or $after[6]) {throw 'Stale L2 reuse'}
    } finally {$null = Send-Request 'stop 11'}
    return
}

if ($Action -eq 'report') {
    foreach ($v in $one,$two,$tier) {
        $output = chkdsk.exe $v.Path.Substring(0,2)
        "CHKDSK $($v.Path) exit=$LASTEXITCODE"
        if ($LASTEXITCODE) {$output; throw 'Read-only CHKDSK failed'}
    }
    Get-WinEvent -FilterHashtable @{LogName='System';Id=41,6008,1001} -MaxEvents 3 -ErrorAction SilentlyContinue |
        Format-Table TimeCreated,Id,ProviderName | Out-String
    return
}

if ($Action -eq 'cleanup') {
    $s = Get-CimInstance Win32_Service -Filter "Name='$service'"
    $d = Get-CimInstance Win32_SystemDriver -Filter "Name='$driver'"
    if ($s.State -ne 'Stopped' -or $s.PathName -ne $command -or $d.State -ne 'Stopped' -or
        $d.PathName -ne "\??\$dest" -or (Get-FileHash -LiteralPath $dest).Hash -ne $Sha) {throw 'Check service identities and detach filters first'}
    $depot = "HKLM:\SOFTWARE\$service\Depot"
    $registration = "$depot\$($one.Id)"
    if (Test-Path -LiteralPath $registration) {
        $name = Get-Content -LiteralPath "$Root\file.txt"
        if ($name -notmatch '^primocche-[0-9a-f]{32}\.l2$' -or
            (Get-ItemProperty -LiteralPath $registration).File -notlike "1|$($one.Id)|$($tier.Id)|*|$name|*") {throw 'Wrong registration'}
        Remove-Item -LiteralPath $registration
        foreach ($key in $depot,"HKLM:\SOFTWARE\$service") {
            $item = Get-Item -LiteralPath $key
            if (!$item.SubKeyCount -and !$item.ValueCount) {Remove-Item -LiteralPath $key}
        }
    }
    foreach ($name in $service,$driver) {
        sc.exe delete $name
        if ($LASTEXITCODE) {throw "Cannot delete $name"}
    }
    Remove-Item -LiteralPath $dest
    foreach ($name in $names) {
        $null = Get-TestVolume $name
        $path = "$Root\$name.vhdx"
        $null = Dismount-DiskImage -ImagePath $path
        $image = Get-DiskImage -ImagePath $path
        if ($image.Attached -or $image.ImagePath -ne $path -or $image.Size -ne 256MB) {throw 'Image changed'}
        Remove-Item -LiteralPath $path,"$Root\$name.id"
    }
    'Removed lab disks, driver and services'
    return
}
throw "Unknown action: $Action"

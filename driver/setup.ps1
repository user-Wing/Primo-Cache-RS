# Embedded by the manager. Input data is passed separately from the script.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$env:PSModulePath = "$PSHOME\Modules"
$system = [Environment]::SystemDirectory
$folder = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'PrimoCache-RS'
$service = 'PrimoccheReadCache'
$driver = 'PrimoccheReadFilter'
$bin = "$folder\$service.exe"
$sys = "$system\drivers\$driver.sys"
$command = '"{0}" --local' -f $bin
$services = 'HKLM:\SYSTEM\CurrentControlSet\Services'
$action = $env:PRIMO_ACTION

function Assert-File($path, $hash) {
    $item = Get-Item -LiteralPath $path
    if ($item.PSIsContainer -or $item.Attributes -band 1024 -or $hash -notmatch '^[a-f0-9]{64}$' -or
        (Get-FileHash -LiteralPath $path).Hash -ne $hash) {throw "文件与当前构建不匹配，请核对版本。更新时请先卸载旧服务再安装  $path"}
}

function Install-Local {
    $source = Join-Path $env:PRIMO_PACKAGE "$service.exe"
    $image = Join-Path $env:PRIMO_PACKAGE 'primocche-test.sys'
    Assert-File $source $env:PRIMO_SERVICE_HASH
    Assert-File $image $env:PRIMO_DRIVER_HASH
    if ((Test-Path -LiteralPath $folder) -or (Test-Path -LiteralPath $sys)) {
        throw '安装目录或驱动文件已存在，请先检查旧版本'
    }
    $null = New-Item -ItemType Directory -Path $folder
    try {
        [IO.File]::Copy($source,$bin,$false)
        $copied = $true
        [IO.File]::Copy($image,$sys,$false)
        $staged = $true
        Assert-File $bin $env:PRIMO_SERVICE_HASH
        Assert-File $sys $env:PRIMO_DRIVER_HASH
        $null = & "$system\sc.exe" create $driver type= kernel start= demand error= normal binPath= $sys
        if ($LASTEXITCODE) {throw "驱动登记失败  $LASTEXITCODE"}
        $registered = $true
        $null = New-Service -Name $service -DisplayName 'PrimoCache-RS Volume Cache' -BinaryPathName $command -StartupType Automatic
        $created = $true
        Start-Service -Name $service
    } catch {
        if ($created) {
            Stop-Service -Name $service -ErrorAction SilentlyContinue
            $null = & "$system\sc.exe" delete $service
        }
        if ($registered) {$null = & "$system\sc.exe" delete $driver}
        if ($staged) {Remove-Item -LiteralPath $sys}
        if ($copied) {Remove-Item -LiteralPath $bin}
        [IO.Directory]::Delete($folder,$false)
        throw
    }
}

function Assert-Local {
    if ((Get-Item -LiteralPath $folder).Attributes -band 1024 -or
        (Get-ItemProperty -LiteralPath "$services\$service").ImagePath -ne $command -or
        (Get-ItemProperty -LiteralPath "$services\$driver").ImagePath -notin $sys,"\??\$sys") {
        throw '发现其他安装或同名服务，已停止操作'
    }
}

function Remove-Local {
    Assert-Local
    if ((Get-CimInstance Win32_SystemDriver -Filter "Name='$driver'").State -ne 'Stopped') {
        throw '驱动仍绑定在设备上。请先重启 Windows，直接卸载服务，不要启动任务'
    }
    Stop-Service -Name $service
    foreach ($name in $service,$driver) {
        $null = & "$system\sc.exe" delete $name
        if ($LASTEXITCODE) {throw "无法删除服务  $name  $LASTEXITCODE"}
    }
    Remove-Item -LiteralPath $bin,$sys
    if (!(Get-ChildItem -LiteralPath $folder -Force)) {[IO.Directory]::Delete($folder,$false)}
}

function Find-Volume($guid) {
    $id = [guid]::ParseExact($guid,'D')
    $path = "\\?\Volume{$id}\"
    $v = @(Get-CimInstance Win32_Volume | Where-Object DeviceID -EQ $path)
    if ($v.Count -ne 1 -or $v[0].FileSystem -ne 'NTFS' -or $v[0].DriveLetter -notmatch '^[A-Z]:$') {
        throw "需要已挂载且有盘符的 NTFS 卷  $id"
    }
    $p = Get-Partition -DriveLetter $v[0].DriveLetter[0]
    if ($p.AccessPaths -notcontains $path) {throw '卷标识已改变，请刷新后重试'}
    $d = Get-Disk -Number $p.DiskNumber
    if ($d.IsOffline -or $d.IsReadOnly) {throw '卷已离线或只读'}
    [pscustomobject]@{Id=$id; Volume=$v[0]; Part=$p; Disk=$d}
}

function Get-Target($guid) {
    $target = Find-Volume $guid
    $v = $target.Volume
    $p = $target.Part
    $d = $target.Disk
    if ($v.SystemVolume -ne $false -or $v.BootVolume -ne $false -or $v.PageFilePresent -ne $false -or
        $p.IsSystem -or $p.IsBoot -or $p.IsHidden -or $p.IsReadOnly -or $p.Type -ne 'Basic' -or !$p.Guid -or
        $d.IsSystem -or $d.IsBoot -or $d.PartitionStyle -ne 'GPT') {
        throw "拒绝系统盘、启动盘、分页卷和非基本 GPT 分区  $($v.DriveLetter)"
    }
    $physical = $d.BusType -ne 'File Backed Virtual'
    if ($physical) {
        if ($d.BusType -notin 'NVMe','SATA','USB') {throw "不支持的总线  $($d.BusType)"}
        $encryption = @(Get-CimInstance -Namespace root\CIMV2\Security\MicrosoftVolumeEncryption -ClassName Win32_EncryptableVolume |
            Where-Object DeviceID -EQ $v.DeviceID)
        if ($encryption.Count -ne 1 -or $encryption[0].ConversionStatus -ne 0) {throw '目标卷已加密或无法确认加密状态'}
    }
    $buf = [Text.StringBuilder]::new(256)
    if (![PrimoSetup]::QueryDosDevice($v.DriveLetter,$buf,256) -or
        $buf.ToString() -notmatch '^\\Device\\HarddiskVolume\d+$') {throw '无法识别卷设备'}
    $devices = @(Get-PnpDevice -Class Volume -PresentOnly | Where-Object {
        (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_PDOName).Data -eq $buf.ToString()
    })
    if ($devices.Count -ne 1 -or !$devices[0].InstanceId.StartsWith('STORAGE\VOLUME\')) {throw '无法确定唯一卷实例'}
    $id = $devices[0].InstanceId
    $stack = & "$system\pnputil.exe" /enum-devices /instanceid $id /stack
    if ($LASTEXITCODE -or !$stack) {throw '无法检查设备栈'}
    if ($stack -match 'FancyCcV|rxfcv') {throw '目标卷存在原版 PrimoCache 过滤驱动，不能同时绑定'}
    [pscustomobject]@{Guid=$guid; Device=$id; Partition=$p.Guid; Disk=$d.Number; Letter=$v.DriveLetter; Physical=$physical; Loaded=[bool]($stack -match $driver)}
}

function Connect-Target($target) {
    if ($target.Loaded) {return}
    $id = $target.Device
    function Read-Filters {Get-PnpDeviceProperty -InstanceId $id -KeyName DEVPKEY_Device_UpperFilters}
    if ((Read-Filters).Type -ne 'Empty') {throw '卷实例已有过滤器，已停止绑定'}
    $current = Find-Volume $target.Guid
    if ($current.Part.Guid -ne $target.Partition -or $current.Disk.Number -ne $target.Disk) {throw '目标卷已改变'}
    [PrimoSetup]::SetFilter($id,$driver)
    try {
        if (((Read-Filters).Data -join ',') -ne $driver) {throw '未能设置实例过滤器'}
        $null = & "$system\pnputil.exe" /restart-device $id
        if ($LASTEXITCODE) {throw "卷设备无法重新启动，请关闭占用该卷的程序后重试  $LASTEXITCODE"}
    } finally {
        if (((Read-Filters).Data -join ',') -eq $driver) {[PrimoSetup]::SetFilter($id,'')}
        if ((Read-Filters).Type -ne 'Empty') {throw '请检查实例过滤器是否已移除'}
    }
    # PnP may discard a drive letter assigned to a newly attached data volume.
    # Add only the original mount point, never move or replace another one.
    $part = @(Get-Partition -DiskNumber $target.Disk | Where-Object Guid -EQ $target.Partition)
    if ($part.Count -ne 1 -or $part[0].AccessPaths -notcontains "\\?\Volume{$($target.Guid)}\") {
        throw '卷身份已变化，未恢复盘符'
    }
    if ($part[0].DriveLetter -notmatch '^[A-Z]$') {
        $part[0] | Add-PartitionAccessPath -AccessPath "$($target.Letter)\"
    }
    $after = Get-Target $target.Guid
    if (!$after.Loaded -or $after.Device -ne $id -or $after.Partition -ne $target.Partition -or
        $after.Letter -ne $target.Letter) {throw '请检查驱动绑定和原卷盘符'}
}

function Approve-Task {
    $request = $env:PRIMO_REQUEST
    if ($request.Length -gt 2048 -or $request -cnotmatch '^start [0-9]+ (-|[0-9a-f-]{36})( [0-9a-f-]{36},[0-9]+,[0-9]+(,[0-9]+,[0-9]+,[0-9]{1,5},[0-4],[0-3],(4|64|1024))?){1,16}$') {throw '任务格式无效'}
    $parts = $request.Split(' ')
    $cache = if ($parts[2] -ne '-') {(Find-Volume $parts[2]).Disk.Number} else {-1}
    $targets = foreach ($part in $parts[3..($parts.Length-1)]) {Get-Target $part.Split(',')[0]}
    $disks = @($targets.Disk | Select-Object -Unique)
    if ($disks.Count -ne @($targets).Count -or $disks -contains $cache) {throw '同一磁盘不能重复作为源盘或兼作二级缓存'}
    foreach ($target in $targets) {Connect-Target $target}
    $approved = @($request) + @($targets | Where-Object Physical | ForEach-Object Guid)
    $key = "$services\$service\Parameters"
    if (!(Test-Path -LiteralPath $key)) {$null = New-Item -Path $key}
    $null = New-ItemProperty -LiteralPath $key -Name $parts[1] -PropertyType MultiString -Value ([string[]]$approved) -Force
}

function Invoke-Setup {
    $user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (!$user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {throw '请以管理员身份运行'}
    if ($action -eq 'remove') {Remove-Local; return}
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PrimoSetup {
    [DllImport("ntdll.dll")]
    public static extern int NtQuerySystemInformation(int kind,[In,Out] uint[] info,int size,out int used);
    [DllImport("kernel32.dll",CharSet=CharSet.Unicode)]
    public static extern uint QueryDosDevice(string name,System.Text.StringBuilder buf,int size);
    [DllImport("cfgmgr32.dll",CharSet=CharSet.Unicode)]
    static extern uint CM_Locate_DevNodeW(out uint node,string id,uint flags);
    [DllImport("cfgmgr32.dll")]
    static extern uint CM_Set_DevNode_Registry_PropertyW(uint node,uint prop,byte[] data,uint len,uint flags);
    public static void SetFilter(string id,string service) {
        uint node;
        if(CM_Locate_DevNodeW(out node,id,0)!=0) throw new Exception("Cannot locate volume");
        byte[] bytes = service.Length==0 ? null : System.Text.Encoding.Unicode.GetBytes(service+"\0\0");
        uint rc=CM_Set_DevNode_Registry_PropertyW(node,0x12,bytes,bytes==null?0:(uint)bytes.Length,0);
        if(rc!=0) throw new Exception("CM_Set_DevNode_Registry_PropertyW: "+rc);
    }
}
'@
    $ci = [uint32[]]@(8,0)
    $length = 0
    if ([PrimoSetup]::NtQuerySystemInformation(103,$ci,8,[ref]$length) -or $length -ne 8 -or !($ci[1] -band 2)) {
        throw '当前 Windows 内核未开启测试签名。没有更改启动设置'
    }
    if ($action -eq 'install' -and !(Test-Path "$services\$service") -and !(Test-Path "$services\$driver")) {
        Install-Local
        return
    }
    Assert-Local
    Assert-File $bin $env:PRIMO_SERVICE_HASH
    Assert-File $sys $env:PRIMO_DRIVER_HASH
    if ($action -eq 'install') {Start-Service -Name $service; return}
    if ($action -ne 'prepare') {throw '未知的服务管理操作'}
    if ((Get-CimInstance Win32_SystemDriver -Filter "Name='FancyCcV'").State -eq 'Running') {
        throw '原版 PrimoCache 驱动 FancyCcV 正在运行。请在未加载该驱动的测试系统启动任务'
    }
    Approve-Task
}

try {
    Invoke-Setup
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}

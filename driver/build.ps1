# Build only. No installation, signing or driver loading.
param([switch]$DataVolume, [switch]$JournalLab)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ($DataVolume -and $JournalLab) { throw 'Journal lab is restricted to virtual disks' }
$out = Join-Path $root $(if ($JournalLab) { 'target\driver-journal' } elseif ($DataVolume) { 'target\driver-data' } else { 'target\driver' })
$defines = @()
if ($DataVolume) { $defines += '/DPRIMO_DATA_VOLUME' }
if ($JournalLab) { $defines += '/DPRIMO_JOURNAL_LAB' }
$null = New-Item -ItemType Directory -Force -Path $out

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'Visual Studio C++ x64 build tools are required.' }
$vcVersion = (Get-Content "$vs\VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt" -Raw).Trim()
$vc = "$vs\VC\Tools\MSVC\$vcVersion"
$bin = "$vc\bin\Hostx64\x64"
$sdk = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$version = '10.0.26100.0'
$shared = Join-Path $sdk "Include\$version\shared"
if (!(Test-Path "$shared\ntddstor.h")) { throw "Windows SDK $version is required." }

$wdk = $sdk
if (!(Test-Path "$wdk\Include\$version\km\ntddk.h") -or
    !(Test-Path "$wdk\Tools\$version\x64\infverif.exe") -or
    !(Test-Path "$wdk\bin\$version\x86\Inf2Cat.exe")) {
    # Restore kernel headers, import libraries, InfVerif and the catalog tools.
    $local = Join-Path $root 'target\wdk'
    $wdk = "$local\c"
    $package = "$local\package.nupkg"
    $nuget = '10.0.26100.6584'
    $sha512 = '8E175D6819E1303AADDC656BDF64554ED691D0A1E66438D8D09093327D74390A64E3E01285708AF50034F6F05ACE9F278B5323BBCE2A3394865DF21F9F2389FA'
    if (!(Test-Path $package)) {
        $null = New-Item -ItemType Directory -Force -Path $local
        $url = "https://api.nuget.org/v3-flatcontainer/microsoft.windows.wdk.x64/$nuget/microsoft.windows.wdk.x64.$nuget.nupkg"
        & curl.exe -fsSL --retry 2 -o "$package.part" $url
        if ($LASTEXITCODE) { throw 'WDK NuGet download failed.' }
        Move-Item -LiteralPath "$package.part" -Destination $package
    }
    if ((Get-FileHash -LiteralPath $package -Algorithm SHA512).Hash -ne $sha512) {
        throw "Unexpected WDK package digest: $package"
    }
    & tar.exe -xf $package -C $local "c/Include/$version/km/" "c/Lib/$version/km/x64/" `
        "c/tools//$version/x64/infverif.exe" "c/bin/$version/x86/" `
        "c/bin/$version/Microsoft.DriverKit.Telemetry.dll" "c/bin/$version/wdksqmapi.dll" 'LICENSE.txt'
    if ($LASTEXITCODE) { throw 'WDK extraction failed.' }
}

$km = "$wdk\Include\$version\km"
$libs = "$wdk\Lib\$version\km\x64"
& "$bin\cl.exe" /nologo /c /TC /kernel /W4 /WX /GS /guard:cf /O2 /Z7 /Zl /utf-8 /X `
    @defines /D_AMD64_ /D_WIN64 /D_WIN32_WINNT=0x0A00 /DNTDDI_VERSION=0x0A00000C `
    /I "$km" /I "$km\crt" /I "$shared" /I "$vc\include" `
    "/Fo$out\primocche.obj" "$PSScriptRoot\primocche.c"
if ($LASTEXITCODE) { throw 'Driver compilation failed.' }

& "$bin\link.exe" /nologo /wx /kernel /driver /subsystem:native,10.00 /machine:x64 `
    /entry:GsDriverEntry /nodefaultlib /incremental:no /release /dynamicbase /nxcompat `
    /align:4096 /guard:cf /integritycheck /debug:full /opt:ref /opt:icf `
    "/out:$out\primocche.sys" "/pdb:$out\primocche.pdb" "/libpath:$libs" `
    "$out\primocche.obj" ntoskrnl.lib hal.lib wmilib.lib wdmsec.lib bufferoverflowfastfailk.lib
if ($LASTEXITCODE) { throw 'Driver linking failed.' }

Copy-Item -LiteralPath "$PSScriptRoot\primocche.inf" -Destination "$out\primocche.inf"
& "$wdk\Tools\$version\x64\infverif.exe" /w /v "$out\primocche.inf"
if ($LASTEXITCODE) { throw 'Driver INF verification failed.' }
Write-Output "Built unsigned driver: $out\primocche.sys"

using namespace System.Management.Automation.Language

# Offline only. Inspect the existing build without running the controller.
$ErrorActionPreference = 'Stop'
$sys = Join-Path (Split-Path -Parent $PSScriptRoot) 'target\driver\primocche.sys'
if (!(Test-Path -LiteralPath $sys -PathType Leaf)) { throw 'Run driver/build.ps1 first.' }

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$dumpbin = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -find 'VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe' | Select-Object -First 1
if (!$dumpbin) { throw 'MSVC dumpbin.exe is required.' }
$image = & $dumpbin /nologo /headers /imports $sys
if ($LASTEXITCODE) { throw 'Cannot read driver image.' }
if (!($image -match '^\s*8664 machine \(x64\)') -or
    !($image -match '^\s*20B magic # \(PE32\+\)') -or
    !($image -match '^\s*1 subsystem \(Native\)') -or
    !($image -match '^\s*0*[1-9A-F][0-9A-F]* entry point\b') -or
    !($image -match '^\s*ntoskrnl\.exe\s*$')) {
    throw 'Expected AMD64 PE32+ native driver with an entry point and ntoskrnl.exe imports.'
}
Write-Output 'Driver headers and kernel imports verified.'

$tokens = $errors = $null
foreach ($script in 'control.ps1', 'vhd-test.ps1', 'LabDisk.ps1', 'replug.ps1', 'guest-test.ps1') {
    $null = [Parser]::ParseFile("$PSScriptRoot\$script", [ref]$tokens, [ref]$errors)
    if ($errors) { throw $errors[0].Message }
}
Add-Type -Path "$PSScriptRoot\PrimoLab.cs","$PSScriptRoot\VhdLab.cs","$PSScriptRoot\WalProbe.cs"
$null = [Parser]::ParseInput([IO.File]::ReadAllText("$PSScriptRoot\setup.ps1"), [ref]$tokens, [ref]$errors)
if ($errors) { throw $errors[0].Message }
Write-Output 'Controller and VHDX probe syntax and C# compilation verified. No driver loaded.'

$vcvars = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -find 'VC\Auxiliary\Build\vcvars64.bat' | Select-Object -First 1
if (!$vcvars) { throw 'MSVC environment not found.' }
Push-Location (Split-Path -Parent $sys)
try {
    & $env:ComSpec /d /c "call ""$vcvars"" >nul && cl.exe /nologo /W4 /WX /O2 /MT /TC ""$PSScriptRoot\coherence_test.c"" /Fe:coherence_test.exe"
    if ($LASTEXITCODE) { throw 'Coherence test compilation failed.' }
    & .\coherence_test.exe
    if ($LASTEXITCODE) { throw 'Coherence test failed.' }
    & $env:ComSpec /d /c "call ""$vcvars"" >nul && cl.exe /nologo /W4 /WX /O2 /MT /TC ""$PSScriptRoot\l2_test.c"" /Fe:l2_test.exe"
    if ($LASTEXITCODE) { throw 'L2 validation test compilation failed.' }
    & .\l2_test.exe
    if ($LASTEXITCODE) { throw 'L2 validation test failed.' }
    & $env:ComSpec /d /c "call ""$vcvars"" >nul && cl.exe /nologo /W4 /WX /O2 /MT /TC ""$PSScriptRoot\wal_test.c"" /Fe:wal_test.exe"
    if ($LASTEXITCODE) { throw 'WAL test compilation failed.' }
    & .\wal_test.exe
    if ($LASTEXITCODE) { throw 'WAL recovery test failed.' }
} finally {
    Pop-Location
}

# Offline build and named pipe tests only. Never registers or starts a service.
$ErrorActionPreference = 'Stop'
$out = Join-Path $PSScriptRoot '..\target\driver'
$null = New-Item -ItemType Directory -Force -Path $out
$compiler = "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$sources = @("$PSScriptRoot\Service.cs", "$PSScriptRoot\PrimoLab.cs", "$PSScriptRoot\Depot.cs")
$options = @('/nologo', '/warnaserror+', '/platform:x64', '/r:System.ServiceProcess.dll', '/r:System.Web.Extensions.dll', '/r:System.Management.dll')
& $compiler @options "/out:$out\PrimoccheReadCache.exe" @sources
if ($LASTEXITCODE) { throw 'Service build failed' }
& $compiler @options "/out:$out\ServiceTest.exe" /main:ServiceTest @sources "$PSScriptRoot\ServiceTest.cs" "$PSScriptRoot\DepotTest.cs"
if ($LASTEXITCODE) { throw 'Service tests did not compile' }
& "$out\ServiceTest.exe"
if ($LASTEXITCODE) { throw 'Service tests failed' }

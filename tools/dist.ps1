#Requires -Version 7.2
[CmdletBinding()]
param([switch]$Archive)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
$live = Join-Path $dist 'primocache-rs'
$version = [version]((Select-String -LiteralPath "$root\Cargo.toml" -Pattern '^version = "([^"]+)"$').Matches.Groups[1].Value)
if ($version.Build -ne 0 -or $version.Revision -ne -1) {throw 'Expected a major.minor.0 version for X.X.7z'}
if ((Get-Content -LiteralPath "$root\ui\Cargo.toml") -notcontains "version = `"$version`"") {
    throw 'UI and CLI versions must match'
}
$label = $version.ToString(2)
$files = [ordered]@{
    'primocache-rs.exe' = 'target\ui\release\primocche-ui.exe'
    'primocache-cli.exe' = 'target\release\primocche-rs.exe'
    'PrimoccheReadCache.exe' = 'target\driver\PrimoccheReadCache.exe'
    'LICENSE' = 'LICENSE'
    '使用说明.txt' = 'dist\使用说明.txt'
}
function Get-Manifest {
    "Version $label"
    foreach ($name in $files.Keys) {
        $item = Get-Item -LiteralPath (Join-Path $live $name)
        if ($item.PSIsContainer -or $item.LinkType) {throw "Unexpected output: $name"}
        "$((Get-FileHash -LiteralPath $item.FullName).Hash)  $name"
    }
}
$manifest = Join-Path $live 'SHA256SUMS.txt'
foreach ($path in $dist,$live,$manifest) {
    if ((Test-Path -LiteralPath $path) -and (Get-Item -LiteralPath $path).LinkType) {throw "Unexpected link: $path"}
}
if ($Archive) {
    # Archive just the files reviewed, without recompiling or including runtime data.
    $output = Join-Path $dist "$label.7z"
    if (Test-Path -LiteralPath $output) {throw "Already exists: $output"}
    if (Compare-Object (Get-Content -LiteralPath $manifest -Encoding utf8) (Get-Manifest)) {
        throw 'Build changed. Review the latest build first.'
    }
    $include = (@($files.Keys) + 'SHA256SUMS.txt') | ForEach-Object {"primocache-rs/$_"}
    & tar.exe --format 7zip -cf $output -C $dist @include
    if ($LASTEXITCODE) {throw '7z creation failed'}
    $list = & tar.exe -tf $output
    if ($LASTEXITCODE -or (Compare-Object $include $list)) {throw 'Check archive contents'}
    $output
    return
}

Push-Location $root
try {
    & cargo rustc --release --locked --target-dir target --bin primocche-rs -- -C target-feature=+crt-static
    if ($LASTEXITCODE) {throw 'CLI build failed'}
    & "$root\driver\service-build.ps1"
    & powershell.exe -NonInteractive -NoProfile -File "$root\driver\build.ps1" -DataVolume
    if ($LASTEXITCODE) {throw 'Driver build failed'}
    $sign = & powershell.exe -NonInteractive -NoProfile -File "$root\driver\sign-test.ps1" -DataVolume
    if ($LASTEXITCODE) {throw 'Driver signing failed'}
    $package = ($sign | Where-Object {$_ -like 'Test package: *'}) -replace '^Test package: '
    $sys = Join-Path $package 'primocche.sys'
    $env:PRIMO_TEST_SYS = (Get-FileHash -LiteralPath $sys).Hash
    $env:PRIMO_TEST_SERVICE = (Get-FileHash -LiteralPath $files['PrimoccheReadCache.exe']).Hash
    & cargo rustc --release --locked --manifest-path ui/Cargo.toml --target-dir target/ui --bin primocche-ui -- -C target-feature=+crt-static
    if ($LASTEXITCODE) {throw 'UI build failed'}
    # GPUI already embeds a manifest. Keep its DPI and compatibility settings.
    $kits = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
    $mt = Join-Path $kits 'bin\10.0.26100.0\x64\mt.exe'
    $app = 'target\ui\primocache-rs.exe'
    Copy-Item -LiteralPath $files['primocache-rs.exe'] -Destination $app -Force
    $files['primocache-rs.exe'] = $app
    $xml = 'target\ui\app.manifest'
    & $mt -nologo "-inputresource:$app;#1" "-out:$xml"
    if ($LASTEXITCODE) {throw 'Cannot read GPUI manifest'}
    $text = Get-Content -LiteralPath $xml -Raw
    if (!$text.Contains('level="asInvoker"')) {throw 'Unexpected GPUI manifest'}
    $text.Replace('level="asInvoker"','level="requireAdministrator"') | Set-Content -LiteralPath $xml -Encoding utf8NoBOM
    & $mt -nologo -manifest $xml "-outputresource:$app;#1"
    if ($LASTEXITCODE) {throw 'Cannot embed administrator manifest'}
    $null = New-Item -ItemType Directory -Path $live -Force
    foreach ($name in $files.Keys) {
        $path = Join-Path $live $name
        if ((Test-Path -LiteralPath $path) -and (Get-Item -LiteralPath $path).LinkType) {throw "Unexpected link: $path"}
        [IO.File]::Copy((Join-Path $root $files[$name]), $path, $true)
    }
    Get-Manifest | Set-Content -LiteralPath $manifest -Encoding utf8
    # The test driver is deliberately absent from the public archive list.
    $local = Join-Path $live 'primocche-test.sys'
    if ((Test-Path -LiteralPath $local) -and (Get-Item -LiteralPath $local).LinkType) {throw 'Unexpected driver link'}
    [IO.File]::Copy($sys, $local, $true)
    "Ready for review: $live ($label)"
} finally {
    Remove-Item Env:PRIMO_TEST_SYS,Env:PRIMO_TEST_SERVICE -ErrorAction SilentlyContinue
    Pop-Location
}

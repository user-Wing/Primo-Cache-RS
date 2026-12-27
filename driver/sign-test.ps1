# Offline lab signing only. Never import a trust anchor or install the driver.
[CmdletBinding()]
param([switch]$JournalLab, [switch]$DataVolume)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path $root 'target'
if ($DataVolume -and $JournalLab) {throw 'Journal lab is restricted to virtual disks'}
$inputDir = Join-Path $target $(if ($JournalLab) {'driver-journal'} elseif ($DataVolume) {'driver-data'} else {'driver'})
$version = '10.0.26100.0'
$sdk = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$sign = Join-Path $sdk "bin\$version\x64\signtool.exe"
$catTool = Join-Path $sdk "bin\$version\x86\Inf2Cat.exe"
if (!(Test-Path -LiteralPath $catTool)) {
    $catTool = "$target\wdk\c\bin\$version\x86\Inf2Cat.exe"
}
foreach ($item in $sign, $catTool, "$inputDir\primocche.sys", "$inputDir\primocche.inf") {
    if (!(Test-Path -LiteralPath $item -PathType Leaf)) {
        throw "Missing $item. Install the Windows SDK signing tools and run driver\build.ps1."
    }
}
if ((Get-AuthenticodeSignature -LiteralPath "$inputDir\primocche.sys").Status -ne 'NotSigned') {
    throw 'Expected the unsigned build output.'
}
$lab = Join-Path $target ("driver-test\" + (Get-Date -Format 'yyyyMMdd-HHmmss-fff'))
$package = Join-Path $lab 'package'
$null = New-Item -Path $package -ItemType Directory
$sys = Join-Path $package 'primocche.sys'
$cat = Join-Path $package 'primocche.cat'
Copy-Item -LiteralPath "$inputDir\primocche.sys","$inputDir\primocche.inf" -Destination $package

# The private key belongs to this run only. Keep the public certificate for lab verification.
$cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=Primocche Local Test Only' `
    -CertStoreLocation 'Cert:\CurrentUser\My' -KeyExportPolicy NonExportable `
    -Provider 'Microsoft Software Key Storage Provider' -KeyLength 3072 -HashAlgorithm SHA256 `
    -NotAfter (Get-Date).AddDays(30)
$thumb = $cert.Thumbprint
try {
    $null = Export-Certificate -Cert $cert -FilePath "$lab\primocche-test.cer" -Type CERT
    & $sign sign /s My /sha1 $thumb /fd SHA256 $sys
    if ($LASTEXITCODE) { throw 'Embedded test signing failed.' }
    & $catTool "/driver:$package" /os:10_NI_X64,10_GE_X64 /uselocaltime
    if ($LASTEXITCODE -or !(Test-Path -LiteralPath $cat)) { throw 'Catalog generation failed.' }
    & $sign sign /s My /sha1 $thumb /fd SHA256 $cat
    if ($LASTEXITCODE) { throw 'Catalog test signing failed.' }
} finally {
    Remove-Item -LiteralPath "Cert:\CurrentUser\My\$thumb" -DeleteKey -Force
}
foreach ($file in $sys, $cat) {
    $signature = Get-AuthenticodeSignature -LiteralPath $file
    if ($signature.SignerCertificate.Thumbprint -ne $thumb -or $signature.Status -eq 'HashMismatch') {
        throw "Unexpected signature: $file"
    }
    Write-Output "Windows trust status for $file = $($signature.Status)"
}
Write-Output "Lab signer: $thumb, expires $($cert.NotAfter.ToString('s'))"
Write-Output "Test package: $package"
Write-Output 'No trust settings or driver registrations changed.'

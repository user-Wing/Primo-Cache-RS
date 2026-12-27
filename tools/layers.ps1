$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\primocche-rs.exe'
$ini = Join-Path $root "target\layers-$PID.ini"
$dirs = @{ C = $env:TEMP; D = 'D:\' }
'round,source,cache,block_kib,ram_mib,ssd_mib,order,pass,ram_hits,ssd_hits,source_reads,total_ms,MB_s'
try {
    foreach ($round in 1..3) {
        foreach ($src in 'C','D') {
            $ssd = if ($src -eq 'D') { 'C' } else { 'D' }
            foreach ($block in 4,64,1024) {
                $cases = '0,0','0,256','512,0','32,256'
                if ($round % 2 -eq 0) { [array]::Reverse($cases) }
                foreach ($case in $cases) {
                    $l1,$l2 = $case.Split(',')
                    @("source=$($dirs[$src])","cache=$($dirs[$ssd])","ram_mib=$l1","ssd_mib=$l2","block_kib=$block") |
                        Set-Content -Encoding UTF8 -LiteralPath $ini
                    $rows = & $exe profile $ini
                    if ($LASTEXITCODE -or $rows.Count -ne 13) { throw "Failed $src $block $case" }
                    foreach ($line in $rows[1..12]) { "$round,$src,$ssd,$line" }
                }
            }
        }
    }
} finally {
    if (Test-Path -LiteralPath $ini) { Remove-Item -LiteralPath $ini }
}

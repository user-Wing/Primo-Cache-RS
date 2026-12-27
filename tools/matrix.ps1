$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot '..\target\release\primocche-rs.exe'
$dirs = @{ C = $env:TEMP; D = 'D:\'; F = 'F:\' }
'round,source,ssd,access,path,phase,requests,hits,total_ms,p95_us,mib_s,flush_ms'
foreach ($round in 1..4) {
    $mode = if ($round % 2) { 'matrix' } else { 'matrix-reverse' }
    foreach ($pair in 'FC','DC','FD','CD') {
        $src = $pair.Substring(0,1)
        $ssd = $pair.Substring(1,1)
        $rows = & $exe $mode $dirs[$src] $dirs[$ssd]
        if ($LASTEXITCODE -or $rows.Count -ne 13) { throw "Failed $pair round $round" }
        foreach ($line in $rows[1..12]) { "$round,$src,$ssd,$line" }
    }
}

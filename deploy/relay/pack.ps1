param([Parameter(Mandatory = $true)][string]$Binary)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$out = "$PSScriptRoot\out"
$head = New-Object byte[] 20
$file = [IO.File]::OpenRead((Resolve-Path $Binary).Path)
try { $read = $file.Read($head, 0, 20) } finally { $file.Dispose() }
$isElf64 = $read -eq 20 -and $head[0] -eq 0x7F -and $head[1] -eq 0x45 -and $head[2] -eq 0x4C -and $head[3] -eq 0x46 -and $head[4] -eq 2
if (-not $isElf64 -or [BitConverter]::ToUInt16($head, 18) -ne 0xB7) { throw "$Binary is not a 64-bit ARM Linux program" }
New-Item -ItemType Directory -Force "$out\web" | Out-Null
Copy-Item $Binary "$out\agent-relay" -Force
Copy-Item "$PSScriptRoot\relay.yml" $out -Force
Copy-Item "$repo\dg\web\index.html", "$repo\dg\web\jscrypto.js" "$out\web" -Force
foreach ($name in 'agent-relay', 'relay.yml', 'web\index.html', 'web\jscrypto.js') {
    if (-not (Test-Path "$out\$name") -or (Get-Item "$out\$name").Length -eq 0) { throw "missing in ${out}: $name" }
}
Write-Host "ready: $out (on the Pi: chmod +x agent-relay)"

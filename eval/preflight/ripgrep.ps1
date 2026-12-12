# ripgrep eval (10 tasks x2) run outside Claude, with a log Claude can read afterwards:
#   powershell -ExecutionPolicy Bypass -File eval\preflight\ripgrep.ps1 -Label "what changed"
# Starts `agent serve` if no llama-server is running, stops it again at the end.
# Log: eval\preflight\logs\rgx-<time>.log; rows also go to eval\results.jsonl.
param([Parameter(Mandatory = $true)][string]$Label, [int]$Repeat = 2, [string]$Only = 'rgx', [string]$Lessons = '')
$Repo = (Resolve-Path "$PSScriptRoot\..\..").Path
New-Item -ItemType Directory -Force "$PSScriptRoot\logs" | Out-Null
$Log = "$PSScriptRoot\logs\rgx-$(Get-Date -Format 'yyyyMMdd-HHmmss').log"
function Log([string]$m) { $l = "[$(Get-Date -Format HH:mm:ss)] $m"; Write-Host $l; Add-Content -Encoding utf8 $Log $l }

Log "label: $Label, repeat $Repeat, only $Only, lessons '$Lessons'"
$started = $null
if (-not (Get-Process llama-server -ErrorAction SilentlyContinue)) {
    $started = Start-Process agent -ArgumentList 'serve' -PassThru -WindowStyle Minimized
    Log "started agent serve (pid $($started.Id))"
}
$up = $false
for ($i = 0; $i -lt 90; $i++) {
    try { if ((Invoke-RestMethod 'http://127.0.0.1:8080/health' -TimeoutSec 2).status -eq 'ok') { $up = $true; break } } catch {}
    Start-Sleep 2
}
if (-not $up) { Log 'ABORT: server not healthy after 180 s'; if ($started) { Stop-Process $started.Id -Force }; exit 1 }
Log ("server up; free RAM {0} MB" -f [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB))

$env:CARGO_BUILD_JOBS = '4'
Push-Location $Repo
$extra = @(); if ($Lessons) { $extra = @('--lessons', (Resolve-Path $Lessons).Path) }
& "$Repo\target\release\agent-eval.exe" --only $Only --repeat $Repeat --label $Label @extra 2>&1 | ForEach-Object { $s = "$_"; Write-Host $s; Add-Content -Encoding utf8 $Log $s }
Log "eval exit $LASTEXITCODE"
Pop-Location

if ($started) { Stop-Process $started.Id -Force; Get-Process llama-server -ErrorAction SilentlyContinue | Stop-Process -Force; Log 'stopped server' }
Log "done. log: $Log"

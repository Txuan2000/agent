# Small dense models fully on the GPU vs the current Qwen3.5-4B: speed (llama-bench) and the rgx20 eval.
#   powershell -ExecutionPolicy Bypass -File eval\preflight\dense.ps1            # download, bench, eval
#   ... -SkipEval                                                                # bench only (~10 min)
# Run with `agent serve` stopped. Log: eval\preflight\logs\dense-<time>.log; eval rows go to eval\results.jsonl.
param([switch]$SkipEval, [string[]]$Only = @())
$ErrorActionPreference = 'Continue'
$Repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$ModelDir = 'D:\ws\ai_model'
$Bin = Split-Path (Get-Command llama-bench.exe).Source
New-Item -ItemType Directory -Force "$PSScriptRoot\logs" | Out-Null
$Stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$Log = "$PSScriptRoot\logs\dense-$Stamp.log"
function Log([string]$m) { $l = "[$(Get-Date -Format HH:mm:ss)] $m"; Write-Host $l; Add-Content -Encoding utf8 $Log $l }
function Exec([string]$exe, [string[]]$a) {
    Log "> $exe $($a -join ' ')"
    & $exe @a 2>&1 | ForEach-Object { $s = "$_"; Write-Host $s; Add-Content -Encoding utf8 $Log $s }
    Log "exit $LASTEXITCODE"
    return $LASTEXITCODE
}

$Models = @(
    @{ name = 'qwen35-4b';           file = 'Qwen3.5-4B-UD-Q4_K_XL.gguf';             eval = $false },
    @{ name = 'qwen25-coder-3b-q8';  file = 'Qwen2.5-Coder-3B-Instruct-Q8_0.gguf';    eval = $true; repo = 'bartowski/Qwen2.5-Coder-3B-Instruct-GGUF' },
    @{ name = 'qwen25-coder-3b-q6';  file = 'Qwen2.5-Coder-3B-Instruct-Q6_K.gguf';    eval = $true; repo = 'bartowski/Qwen2.5-Coder-3B-Instruct-GGUF' }
)
if ($Only.Count) { $Models = $Models | Where-Object { $Only -contains $_.name } }

Log "dense pre-flight, llama.cpp in $Bin"
Log ("free RAM {0} MB; D: free {1} GB" -f [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB), [int]((Get-PSDrive D).Free / 1GB))
if (Get-Process llama-server -ErrorAction SilentlyContinue) { Log 'ABORT: a llama-server is running; stop `agent serve` first'; exit 1 }

foreach ($m in $Models) {
    $path = "$ModelDir\$($m.file)"
    Log "===== $($m.name): $path"
    if (-not (Test-Path $path) -and $m.repo) { Exec 'hf' @('download', $m.repo, $m.file, '--local-dir', $ModelDir) | Out-Null }
    if (-not (Test-Path $path)) { Log 'SKIP: file missing'; continue }
    Log ("size {0:N2} GB" -f ((Get-Item $path).Length / 1GB))

    # same settings as `agent serve`: whole model on the RX 5500M, q8 KV, flash attention, no mmap
    $rc = Exec "$Bin\llama-bench.exe" @('-m', $path, '-dev', 'Vulkan1', '-ngl', '99', '-fa', '1', '-ctk', 'q8_0', '-ctv', 'q8_0',
        '-mmp', '0', '-p', '512', '-n', '64', '-d', '0,8192', '-r', '2', '-o', 'md')
    if ($rc -ne 0 -or -not $m.eval -or $SkipEval) { continue }

    # the real agent on rgx20 (20 tasks x1), server with the `agent serve` flags at 16K context
    $sargs = @('-m', $path, '--port', '8080', '-c', '16384', '-np', '1', '-ngl', '99', '--jinja', '--device', 'Vulkan1', '-fa', 'on',
        '-ctk', 'q8_0', '-ctv', 'q8_0', '--cache-ram', '512', '--no-mmap', '--ctx-checkpoints', '4')
    $slog = "$PSScriptRoot\logs\dense-$Stamp-$($m.name)-server.log"
    $p = Start-Process "$Bin\llama-server.exe" -ArgumentList $sargs -PassThru -WindowStyle Hidden -RedirectStandardError $slog -RedirectStandardOutput "$slog.out"
    $up = $false
    for ($i = 0; $i -lt 90 -and -not $p.HasExited; $i++) {
        try { if ((Invoke-RestMethod 'http://127.0.0.1:8080/health' -TimeoutSec 2).status -eq 'ok') { $up = $true; break } } catch {}
        Start-Sleep 2
    }
    Log "server up: $up after ~$($i * 2) s"
    if ($up) {
        $env:CARGO_BUILD_JOBS = '4'
        Push-Location $Repo
        Exec "$Repo\target\release\agent-eval.exe" @('--only', 'rgx', '--repeat', '1', '--label', "rgx20 model $($m.name)") | Out-Null
        Pop-Location
    } else {
        Get-Content $slog -Tail 25 | ForEach-Object { Log "  server| $_" }
    }
    if (-not $p.HasExited) { Stop-Process $p -Force }
}
Log "done. log: $Log"

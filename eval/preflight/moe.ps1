# MoE pre-flight on this laptop: llama-bench speed (with --n-cpu-moe sweep) + a short agent eval.
# Run in your own PowerShell, with `agent serve` stopped (only one llama-server may hold Vulkan1):
#   powershell -ExecutionPolicy Bypass -File eval\preflight\moe.ps1 -Download
# Log: eval\preflight\logs\moe-<time>.log (agent eval rows also go to eval\results.jsonl)
param(
    [switch]$Download,                 # fetch the two MoE GGUFs into $ModelDir first (~25 GB)
    [string[]]$Only = @(),             # e.g. -Only gpt-oss-20b
    [switch]$SkipEval                  # bench only
)
$ErrorActionPreference = 'Continue'
$Repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$ModelDir = 'D:\ws\ai_model'
$Bin = Split-Path (Get-Command llama-bench.exe).Source
$Port = 8081
New-Item -ItemType Directory -Force "$PSScriptRoot\logs" | Out-Null
$Stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$Log = "$PSScriptRoot\logs\moe-$Stamp.log"

function Log([string]$m) { $l = "[$(Get-Date -Format HH:mm:ss)] $m"; Write-Host $l; Add-Content -Encoding utf8 $Log $l }
function Exec([string]$exe, [string[]]$a) {
    Log "> $exe $($a -join ' ')"
    & $exe @a 2>&1 | ForEach-Object { $s = "$_"; Write-Host $s; Add-Content -Encoding utf8 $Log $s }
    Log "exit $LASTEXITCODE"
    return $LASTEXITCODE
}
function FreeMB { [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB) }
# lowest free RAM while a step runs (a job polls every second)
function StartRamWatch {
    $f = "$env:TEMP\moe-ram-$PID.txt"; Set-Content $f 999999
    $j = Start-Job -ArgumentList $f -ScriptBlock { param($f) $min = 999999
        while ($true) { $v = [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB)
            if ($v -lt $min) { $min = $v; Set-Content $f $min }; Start-Sleep 1 } }
    return @{ job = $j; file = $f }
}
function StopRamWatch($w) { Stop-Job $w.job; Remove-Job $w.job; $m = Get-Content $w.file; Log "min free RAM during step: $m MB"; Remove-Item $w.file }

# ---- models: baseline 4B (bench only) + the two MoE candidates ----
# ncmoe = how many layers keep their experts in CPU RAM; tried from safest (all) downwards
$Models = @(
    @{ name = 'qwen35-4b';       file = 'Qwen3.5-4B-UD-Q4_K_XL.gguf';                   ncmoe = @(0);              eval = $false },
    @{ name = 'gpt-oss-20b';     file = 'gpt-oss-20b-MXFP4.gguf';                       ncmoe = @(24, 22, 20, 18); eval = $true; repo = 'ggml-org/gpt-oss-20b-GGUF' },
    @{ name = 'qwen3-coder-30b'; file = 'Qwen3-Coder-30B-A3B-Instruct-UD-IQ3_XXS.gguf'; ncmoe = @(48, 44, 40, 36); eval = $true; repo = 'unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF' }
)
if ($Only.Count) { $Models = $Models | Where-Object { $Only -contains $_.name } }

# ---- environment ----
Log "MoE pre-flight, repo $Repo, llama.cpp in $Bin"
$os = Get-CimInstance Win32_OperatingSystem
Log ("RAM total {0} MB, free {1} MB; D: free {2} GB" -f [int]($os.TotalVisibleMemorySize / 1KB), (FreeMB), [int]((Get-PSDrive D).Free / 1GB))
Get-Process | Sort-Object WorkingSet64 -Descending | Select-Object -First 8 | ForEach-Object { Log ("  top RAM: {0} {1} MB" -f $_.ProcessName, [int]($_.WorkingSet64 / 1MB)) }
Exec "$Bin\llama-server.exe" @('--version') | Out-Null
Exec "$Bin\llama-server.exe" @('--list-devices') | Out-Null
if (Get-Process llama-server -ErrorAction SilentlyContinue) {
    Log 'ABORT: a llama-server is already running (stop `agent serve` first: two servers on Vulkan1 ruin the numbers)'
    exit 1
}

# ---- download ----
if ($Download) {
    foreach ($m in $Models | Where-Object { $_.repo }) {
        if (Test-Path "$ModelDir\$($m.file)") { Log "have $($m.file)"; continue }
        Exec 'hf' @('download', $m.repo, $m.file, '--local-dir', $ModelDir) | Out-Null
    }
}

# ---- per model ----
foreach ($m in $Models) {
    $path = "$ModelDir\$($m.file)"
    Log "===== $($m.name): $path"
    if (-not (Test-Path $path)) { Log "SKIP: file missing (run with -Download)"; continue }
    Log ("size {0:N1} GB" -f ((Get-Item $path).Length / 1GB))

    # speed: prompt 512 + generation 64, at empty context and at 8K depth (agent sessions sit there)
    $ok = @()
    foreach ($n in $m.ncmoe) {
        Log "--- bench $($m.name) ncmoe=$n, free RAM $(FreeMB) MB"
        $w = StartRamWatch
        $rc = Exec "$Bin\llama-bench.exe" @('-m', $path, '-dev', 'Vulkan1', '-ngl', '99', '-ncmoe', "$n",
            '-fa', '1', '-ctk', 'q8_0', '-ctv', 'q8_0', '-mmp', '0', '-p', '512', '-n', '64', '-d', '0,8192', '-r', '1', '-o', 'md')
        StopRamWatch $w
        if ($rc -eq 0) { $ok += $n }
    }
    if (-not $m.eval -or $SkipEval) { continue }
    if (-not $ok.Count) { Log "no ncmoe setting worked, skipping eval"; continue }
    $n = ($ok | Measure-Object -Minimum).Minimum   # most layers on GPU that still loaded

    # agent check: same flags as `agent serve`, on port $Port
    $sargs = @('-m', $path, '--port', "$Port", '-c', '16384', '-np', '1', '-ngl', '99', '--jinja', '--device', 'Vulkan1',
        '-fa', 'on', '-ctk', 'q8_0', '-ctv', 'q8_0', '--cache-ram', '512', '--no-mmap', '--ctx-checkpoints', '4', '--n-cpu-moe', "$n")
    $slog = "$PSScriptRoot\logs\moe-$Stamp-$($m.name)-server.log"
    Log "--- server $($m.name) ncmoe=$n (server log: $slog)"
    $w = StartRamWatch
    $p = Start-Process "$Bin\llama-server.exe" -ArgumentList $sargs -PassThru -WindowStyle Hidden -RedirectStandardError $slog -RedirectStandardOutput "$slog.out"
    $up = $false
    for ($i = 0; $i -lt 150 -and -not $p.HasExited; $i++) {
        try { if ((Invoke-RestMethod "http://127.0.0.1:$Port/health" -TimeoutSec 2).status -eq 'ok') { $up = $true; break } } catch {}
        Start-Sleep 2
    }
    Log "server up: $up after ~$($i * 2) s"
    if ($up) {
        # raw tool call with the agent's kind of constraint (json_schema -> grammar), thinking off
        $schema = @{ type = 'object'; required = @('tool', 'args'); properties = [ordered]@{
                tool = @{ type = 'string'; enum = @('search', 'read_file', 'edit', 'run', 'done') }
                args = @{ type = 'object' } } }
        $body = @{ messages = @(
                @{ role = 'system'; content = 'You are a coding agent. Answer with exactly one tool call as JSON: {"tool": ..., "args": {...}}.' },
                @{ role = 'user'; content = 'Find where the function slugify is defined in this Python repo.' })
            response_format = @{ type = 'json_schema'; json_schema = @{ name = 'tool_call'; schema = $schema } }
            chat_template_kwargs = @{ enable_thinking = $false }; max_tokens = 200; temperature = 0.2; stream = $false } | ConvertTo-Json -Depth 20
        try {
            $r = Invoke-RestMethod "http://127.0.0.1:$Port/v1/chat/completions" -Method Post -ContentType 'application/json' -Body $body -TimeoutSec 300
            Log "raw content: $($r.choices[0].message.content)"
            Log "raw reasoning: $($r.choices[0].message.reasoning_content)"
            Log "raw finish: $($r.choices[0].finish_reason); timings: $($r.timings | ConvertTo-Json -Compress)"
        } catch { Log "raw request FAILED: $_" }

        # real agent loop on the small Python tasks (no cargo build, light on RAM)
        Push-Location $Repo
        Exec "$Repo\target\release\agent-eval.exe" @('--server', "http://127.0.0.1:$Port", '--only', 'py', '--repeat', '1',
            '--label', "preflight $($m.name) ncmoe=$n") | Out-Null
        Pop-Location
    }
    if (-not $p.HasExited) { Stop-Process $p -Force }
    StopRamWatch $w
    Get-Content $slog -Tail 40 | ForEach-Object { Add-Content -Encoding utf8 $Log "  server| $_" }
}
Log "done. log: $Log"

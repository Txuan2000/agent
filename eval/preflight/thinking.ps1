# Selective thinking: (1) probe that thinking + the tool-call grammar work together on llama-server
# with --reasoning-budget, (2) if the probe passes, the ripgrep eval on that server.
#   powershell -ExecutionPolicy Bypass -File eval\preflight\thinking.ps1
# Run with `agent serve` stopped. Log: eval\preflight\logs\think-<time>.log
param([int]$Budget = 512, [switch]$ProbeOnly, [switch]$Force)
$Repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$Bin = Split-Path (Get-Command llama-server.exe).Source
$Model = 'D:\ws\ai_model\Qwen3.5-4B-UD-Q4_K_XL.gguf'
New-Item -ItemType Directory -Force "$PSScriptRoot\logs" | Out-Null
$Stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$Log = "$PSScriptRoot\logs\think-$Stamp.log"
function Log([string]$m) { $l = "[$(Get-Date -Format HH:mm:ss)] $m"; Write-Host $l; Add-Content -Encoding utf8 $Log $l }

if (Get-Process llama-server -ErrorAction SilentlyContinue) { Log 'ABORT: a llama-server is running; stop `agent serve` first'; exit 1 }
# same flags as `agent serve` with the user config, plus the thinking budget
$sargs = @('-m', $Model, '--port', '8080', '-c', '16384', '-np', '1', '-ngl', '99', '--jinja', '--device', 'Vulkan1', '-fa', 'on',
    '-ctk', 'q8_0', '-ctv', 'q8_0', '--cache-ram', '512', '--no-mmap', '--ctx-checkpoints', '4', '--reasoning-budget', "$Budget")
$slog = "$PSScriptRoot\logs\think-$Stamp-server.log"
Log "server: llama-server $($sargs -join ' ')"
$p = Start-Process "$Bin\llama-server.exe" -ArgumentList $sargs -PassThru -WindowStyle Hidden -RedirectStandardError $slog -RedirectStandardOutput "$slog.out"
$up = $false
for ($i = 0; $i -lt 90 -and -not $p.HasExited; $i++) {
    try { if ((Invoke-RestMethod 'http://127.0.0.1:8080/health' -TimeoutSec 2).status -eq 'ok') { $up = $true; break } } catch {}
    Start-Sleep 2
}
if (-not $up) { Log 'ABORT: server did not start'; Get-Content $slog -Tail 20 | ForEach-Object { Log "  server| $_" }; if (-not $p.HasExited) { Stop-Process $p -Force }; exit 1 }
Log "server up after ~$($i * 2) s"

# ---- probe: a setback turn (empty search), thinking off vs on, with the real tool schema ----
$schema = (Get-Content -Raw "$PSScriptRoot\tool-schema.json").Trim()
$rf = '{"type":"json_schema","json_schema":{"name":"tool_call","schema":' + $schema + '}}'
$msgs = @(
    @{ role = 'system'; content = 'You are a coding agent working in a Rust repository (ripgrep). Each reply is exactly one JSON tool call. Tools: search, read_file, edit, run, done.' },
    @{ role = 'user'; content = 'When a file contains binary data and the search stops early, ripgrep should print a warning that names the file. Find where that message is produced and make it include the file path.' },
    @{ role = 'assistant'; content = '{"tool":"search","args":{"pattern":"binary file matches","glob":"*.rs","files_only":false}}' },
    @{ role = 'user'; content = "Result of search:`nno matches for `"binary file matches`"" }
)
$fails = 0
foreach ($think in @($false, $true)) {
    for ($k = 1; $k -le 3; $k++) {
        $b = @{ messages = $msgs; stream = $false; max_tokens = 2048; response_format = '__RF__'
            chat_template_kwargs = @{ enable_thinking = $think } }
        if ($think) { $b.temperature = 0.6; $b.top_p = 0.95; $b.top_k = 20 } else { $b.temperature = 0.7; $b.top_p = 0.8; $b.top_k = 20 }
        $body = ($b | ConvertTo-Json -Depth 10).Replace('"__RF__"', $rf)
        try {
            $r = Invoke-RestMethod 'http://127.0.0.1:8080/v1/chat/completions' -Method Post -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body)) -TimeoutSec 600
            $m = $r.choices[0].message
            $ok = $true; $tool = ''
            try { $tool = ($m.content | ConvertFrom-Json).tool } catch { $ok = $false }
            if (-not $tool) { $ok = $false }
            $rlen = if ($m.reasoning_content) { $m.reasoning_content.Length } else { 0 }
            if ($think -and ($rlen -eq 0 -or $r.timings.predicted_n -gt $Budget + 400)) { $ok = $false }
            if (-not $ok) { $fails++ }
            Log ("probe think={0} #{1}: ok={2} tool={3} finish={4} gen_tokens={5} gen_s={6:N1} reasoning_chars={7}" -f $think, $k, $ok, $tool, $r.choices[0].finish_reason, $r.timings.predicted_n, ($r.timings.predicted_ms / 1000), $rlen)
            Log "  content: $($m.content)"
            if ($rlen) { Log "  reasoning tail: $($m.reasoning_content.Substring([Math]::Max(0, $rlen - 300)).Replace("`n", ' '))" }
        } catch { $fails++; Log "probe think=$think #$k FAILED: $_" }
    }
}
Log "PROBE $(if ($fails) { "FAIL ($fails of 6 bad)" } else { 'PASS' })"

# ---- eval ----
if (-not $ProbeOnly -and (-not $fails -or $Force)) {
    $env:CARGO_BUILD_JOBS = '4'
    Push-Location $Repo
    & "$Repo\target\release\agent-eval.exe" --only rgx --repeat 2 --label "ripgrep think after setback (budget $Budget)" 2>&1 | ForEach-Object { $s = "$_"; Write-Host $s; Add-Content -Encoding utf8 $Log $s }
    Log "eval exit $LASTEXITCODE"
    Pop-Location
} elseif ($fails) { Log 'eval skipped because the probe failed (use -Force to run it anyway)' }

if (-not $p.HasExited) { Stop-Process $p -Force }
Log "done. log: $Log"

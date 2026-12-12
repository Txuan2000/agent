# Manual trial of cloud advice on tasks the 4B model always fails (eval can't call the cloud).
#   powershell -ExecutionPolicy Bypass -File eval\preflight\cloud-trial.ps1
# Copies the pinned ripgrep checkout to %TEMP%\agent-cloud-trial, turns cloud advice on for that
# copy only, and prints the requests to paste into `agent`. You approve or refuse every Copilot request.
$Repo = (Resolve-Path "$PSScriptRoot\..\..").Path
$Src = "$Repo\eval\repos\ripgrep"
$Dst = "$env:TEMP\agent-cloud-trial\ripgrep"
if (-not (Test-Path $Src)) { Write-Host "missing $Src (clone ripgrep 14.1.1 there first)"; exit 1 }
if (Test-Path $Dst) { Remove-Item -Recurse -Force $Dst }
robocopy $Src $Dst /E /XD target /NFL /NDL /NJH /NJS /NP | Out-Null
New-Item -ItemType Directory -Force "$Dst\.agent" | Out-Null
Set-Content -Encoding utf8 "$Dst\.agent\config.toml" @"
# trial copy only: cloud advice on (every request still needs your y), checked with cargo
cloud = true
verify = "cargo check --quiet --workspace"
"@
Write-Host "Ready: $Dst (cloud advice on for this copy only)"
Write-Host ''
Write-Host "1. Start the model server if needed:  agent serve   (in another window)"
Write-Host "2. cd `"$Dst`"; agent"
Write-Host '3. Paste one request per session (/clear between them). When the agent asks to send to Copilot, read the text and answer y or n:'
Write-Host ''
Write-Host '  Khi không có file nào được tìm kiếm, ripgrep in ra một cảnh báo bằng tiếng Anh. Hãy dịch câu mở đầu của cảnh báo đó thành: Không có file nào được tìm kiếm'
Write-Host '  Khi chỉ tìm trong một số ít file, ripgrep tự dùng memory map vì nhanh hơn. Hãy nâng số file tối đa cho trường hợp này từ 10 lên 32.'
Write-Host '  OpenTofu dùng file *.tofu với cùng cú pháp như Terraform. Thêm *.tofu vào loại file tf mặc định của ripgrep.'
Write-Host ''
Write-Host 'Then tell Claude "check trial": the sessions (with every Copilot question and answer) are in the agent store.'

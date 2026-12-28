param([Parameter(Mandatory = $true)][string]$Source, [Parameter(Mandatory = $true)][string]$Folder)
$ErrorActionPreference = 'Stop'
$Folder = $Folder.TrimEnd('\', '/')
$target = Join-Path $Folder 'agent.exe'
$fresh = Join-Path $Folder 'agent.new.exe'
$old = Join-Path $Folder "agent.old-$([DateTime]::UtcNow.Ticks).exe"

New-Item -ItemType Directory -Force $Folder | Out-Null
try {
    Copy-Item $Source $fresh -Force
    & $fresh --help | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "exit code $LASTEXITCODE" }
} catch {
    Remove-Item $fresh -Force -ErrorAction SilentlyContinue
    throw "not installed, $target is unchanged: $_"
}

try {
    if (Test-Path $target) { Move-Item $target $old }
    Move-Item $fresh $target
} catch {
    if (-not (Test-Path $target) -and (Test-Path $old)) { Move-Item $old $target }
    Remove-Item $fresh -Force -ErrorAction SilentlyContinue
    throw "not installed, $target is unchanged: $_"
}
Get-ChildItem $Folder -Filter 'agent.old-*.exe' | Remove-Item -Force -ErrorAction SilentlyContinue
if (Get-ChildItem $Folder -Filter 'agent.old-*.exe') { Write-Host 'an agent is still running; it keeps the old version until you restart it' }
if (($env:PATH -split ';' | ForEach-Object { $_.TrimEnd('\') }) -notcontains $Folder) { Write-Host "note: $Folder is not on PATH" }
Write-Host "installed $target"

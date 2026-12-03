# Builds Project Hangar on Windows and puts project-hangar.exe in
# "..\Project Hangar" (set HANGAR_APP_DIR to put it elsewhere).
#   .\build-windows.ps1          build
#   .\build-windows.ps1 -Open    ... and run it
param([switch]$Open)
$ErrorActionPreference = "Stop"

cargo build --release --manifest-path "$PSScriptRoot\Cargo.toml"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$base = if ($env:HANGAR_APP_DIR) { $env:HANGAR_APP_DIR } else { Split-Path $PSScriptRoot -Parent }
$dir = Join-Path $base "Project Hangar"
New-Item -ItemType Directory -Force $dir | Out-Null
$exe = Join-Path $dir "project-hangar.exe"
# A running copy keeps its file locked.
Copy-Item "$PSScriptRoot\target\release\devpanel.exe" $exe -Force
Write-Host "Built $exe"
if ($Open) { Start-Process $exe }

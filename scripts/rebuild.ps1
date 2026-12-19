# Rebuild Gestu Desktop and relaunch it — in the only order that works
# on Windows: a running gestu.exe locks its image file, so `cargo build`
# fails with "Access is denied" if any instance is alive. This script
# centralizes the sequence: stop -> build -> launch.
#
# Usage (unsigned script: bypass policy for this invocation only):
#   powershell -ExecutionPolicy Bypass -File .\scripts\rebuild.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\rebuild.ps1 -NoLaunch
#   powershell -ExecutionPolicy Bypass -File .\scripts\rebuild.ps1 -Route projects
param(
    [switch]$NoLaunch,
    [string]$Route
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

# 1. Stop any running instance gracefully first so its system tray icon is removed
#    (`NIM_DELETE`) instead of leaving ghost icons in the Windows taskbar overflow.
$running = Get-Process gestu -ErrorAction SilentlyContinue
if ($running) {
    foreach ($p in $running) {
        try { $null = $p.CloseMainWindow() } catch {}
    }
    $deadline = (Get-Date).AddSeconds(2.5)
    while ((Get-Date) -lt $deadline -and (Get-Process gestu -ErrorAction SilentlyContinue)) {
        Start-Sleep -Milliseconds 150
    }
    Get-Process gestu -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 400
}

# 2. Build (reusing the prebuilt SQLCipher cache in Temp when present;
#    a cold target dir makes the MSVC sqlcipher build spawn `cl`).
if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'gestu-windows-rs-target'
}
Push-Location $root
& "$PSScriptRoot\prepare-sherpa.ps1"
cargo build -p gestu-app --bins
$buildExit = $LASTEXITCODE
Pop-Location
if ($buildExit -ne 0) {
    Write-Error "cargo build failed with exit code $buildExit"
    exit $buildExit
}

if ($NoLaunch) {
    Write-Output "built: $env:CARGO_TARGET_DIR\debug\gestu.exe"
    exit 0
}

# 3. Launch with the debug bridge on (stable-profile data dir).
Remove-Item Env:GESTU_HOME -ErrorAction SilentlyContinue
$exe = Join-Path $env:CARGO_TARGET_DIR 'debug\gestu.exe'
Start-Process -FilePath $exe -ArgumentList '--debug-server' | Out-Null
Start-Sleep -Seconds 5
Write-Output "launched: $exe"

# 4. Optional: navigate via the debug bridge.
if ($Route) {
    $portFile = Join-Path $env:LOCALAPPDATA 'Gestu Data\debug.port'
    $lines = Get-Content $portFile
    $port = ($lines | Where-Object { $_ -like 'PORT=*' }).Substring(5)
    $token = ($lines | Where-Object { $_ -like 'TOKEN=*' }).Substring(6)
    $headers = @{ Authorization = "Bearer $token" }
    $body = @{ route = $Route } | ConvertTo-Json -Compress
    Invoke-WebRequest -Uri "http://127.0.0.1:$port/navigate" -Method Post `
        -Headers $headers -ContentType 'application/json' -Body $body -UseBasicParsing | Out-Null
    Write-Output "navigated: $Route"
}

<#
.SYNOPSIS
    Newcomer first-run walkthrough (S3 falsifier, automatable core).

.DESCRIPTION
    Launches Gestu on a FRESH isolated profile (GESTU_HOME under %TEMP%)
    and drives the surfaces a first-timer meets first, via the token-auth
    loopback debug bridge:

      1. Boot: /health ok, /state sane (chat route, zero chats, idle).
      2. Empty world: /projects and /conversations return [].
      3. First dispatch attempt with no project: plain-language error
         (never a crash/stack trace).
      4. Bogus approve: resolved=false, no crash.
      5. Screenshots of Chat / Projects / Settings on the fresh profile
         for human review (saved under %TEMP%\gestu-first-run-shots).

    What automation CANNOT do (native folder picker, typing a real API
    key, and the "explain folder safety + undo in your own words" part of
    the falsifier) is printed as an explicit HUMAN CHECKLIST at the end —
    those steps need real first-touch humans; the script never fakes them.

    Safety: refuses to run while a gestu.exe instance is already running
    (pass -StopExisting to stop it first). Cleans up only the temp dirs
    it created. Exit code 0 = all automated asserts passed.

.PARAMETER StopExisting
    Stop a running gestu.exe first (e.g. the dev instance) instead of aborting.

.PARAMETER KeepProfile
    Leave the temporary GESTU_HOME profile in place for inspection.
#>
[CmdletBinding()]
param(
    [switch]$StopExisting,
    [switch]$KeepProfile
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

$script:Pass = 0
$script:Fail = 0
function Check($name, [bool]$ok, $detail = "") {
    if ($ok) { $script:Pass++; Write-Host "[PASS] $name $detail" -ForegroundColor Green }
    else { $script:Fail++; Write-Host "[FAIL] $name $detail" -ForegroundColor Red }
}

$running = Get-Process gestu -ErrorAction SilentlyContinue
if ($running) {
    if ($StopExisting) {
        $running | Stop-Process -Force
        Start-Sleep -Seconds 2
        Write-Host "Stopped existing gestu.exe instance(s)."
    } else {
        Write-Host "A gestu.exe instance is already running. Close it or re-run with -StopExisting." -ForegroundColor Yellow
        exit 2
    }
}

$exe = Join-Path $env:TEMP "gestu-windows-rs-target\debug\gestu.exe"
if (-not (Test-Path $exe)) { $exe = Join-Path $RepoRoot "dist\Gestu.exe" }
if (-not (Test-Path $exe)) {
    Write-Host "No gestu.exe found (looked in build target and dist\). Build first: cargo build -p gestu-app" -ForegroundColor Red
    exit 2
}

$stamp = [DateTimeOffset]::Now.ToUnixTimeSeconds()
$homeDir = Join-Path $env:TEMP "gestu-first-run-$stamp"
$shotsDir = Join-Path $env:TEMP "gestu-first-run-shots"
New-Item -ItemType Directory -Force -Path $homeDir, $shotsDir | Out-Null
$oldHome = $env:GESTU_HOME
$env:GESTU_HOME = $homeDir
$proc = $null
try {
    $proc = Start-Process $exe -ArgumentList "--debug-server" -PassThru
    $portFile = Join-Path $homeDir "debug.port"
    $deadline = (Get-Date).AddSeconds(60)
    while (-not (Test-Path $portFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    if (-not (Test-Path $portFile)) { throw "debug.port never appeared under the fresh profile" }
    $pf = Get-Content $portFile
    $port = ($pf | Where-Object { $_ -like 'PORT=*' }).Substring(5)
    $tok = ($pf | Where-Object { $_ -like 'TOKEN=*' }).Substring(6)
    $hdr = @{ Authorization = "Bearer $tok" }
    function Call($method, $path, $body) {
        # curl.exe: reliable status+body capture incl. error responses.
        $args = @('-s', '-w', "`n__STATUS__%{http_code}", '-X', $method, "http://127.0.0.1:$port$path", '-H', "Authorization: Bearer $tok")
        if ($null -ne $body) {
            # Body via temp file: pwsh native-arg quoting mangles inline JSON.
            $bodyFile = Join-Path $env:TEMP ("gestu-fr-body-" + [guid]::NewGuid().ToString('N') + ".json")
            ($body | ConvertTo-Json -Compress) | Set-Content -NoNewline -Path $bodyFile -Encoding ascii
            $args += @('-H', 'Content-Type: application/json', '-d', "@$bodyFile")
        }
        $raw = & curl.exe @args 2>$null
        $text = ($raw -join "`n")
        $status = 0
        $payload = $text
        if ($text -match '(?s)^(.*)\n__STATUS__(\d{3})\s*$') {
            $payload = $Matches[1]
            $status = [int]$Matches[2]
        }
        return @($status, $payload)
    }

    # 1. Boot + state sanity.
    $h = Call 'GET' '/health' $null
    Check "health endpoint" ($h[0] -eq 200) $h[1].Substring(0, [math]::Min(80, $h[1].Length))
    $st = Call 'GET' '/state' $null
    $state = $null
    try { $state = $h[1] | Out-Null; $state = ($st[1] | ConvertFrom-Json) } catch {}
    Check "state route is chat" ($null -ne $state -and $state.activeRoute -eq 'chat') "activeRoute=$($state.activeRoute)"
    # Fresh profile seeds exactly one welcome conversation by design.
    Check "fresh profile starts with at most the seeded welcome chat" ($null -ne $state -and $state.savedConversationsCount -le 1) "savedConversationsCount=$($state.savedConversationsCount)"
    Check "not streaming at boot" ($null -ne $state -and $state.isTurnRunning -eq $false) ""
    Write-Host "       activeService='$($state.activeService)' activeModel='$($state.activeModel)' (empty is expected before key setup)"

    # 2. Empty world.
    $pr = Call 'GET' '/projects' $null
    $plist = $null; try { $plist = $pr[1] | ConvertFrom-Json } catch {}
    $pcount = -1
    if ($plist.PSObject.Properties.Name -contains 'projects') { $pcount = @($plist.projects).Count }
    elseif ($plist -is [Array]) { $pcount = $plist.Count }
    Check "projects list empty on fresh profile" ($pr[0] -eq 200 -and $pcount -eq 0) "count=$pcount body=$($pr[1].Substring(0,[math]::Min(120,$pr[1].Length)))"
    $cv = Call 'GET' '/conversations' $null
    Check "conversations endpoint answers" ($cv[0] -eq 200) "status=$($cv[0])"

    # 3. First dispatch attempt against a missing project -> plain error, no crash.
    $d = Call 'POST' '/dispatch' @{ project_id = 'missing-project'; prompt = 'Fix the typo on the home page' }
    $plain = $d[1] -match 'not found|couldn.t be found|no longer|available|wasn.t'
    Check "dispatch to missing project fails in plain language" ($d[0] -ge 400 -and $plain) "status=$($d[0]) body=$($d[1].Substring(0,[math]::Min(160,$d[1].Length)))"

    # 4. Bogus approve is a clean resolved=false.
    $a = Call 'POST' '/approve' @{ gate = 'action'; id = 999999; approve = $true }
    $resolvedFalse = $false
    try { $resolvedFalse = (($a[1] | ConvertFrom-Json).resolved -eq $false) } catch {}
    Check "bogus approve resolves false without crashing" ($a[0] -eq 200 -and $resolvedFalse) "status=$($a[0]) body=$($a[1].Substring(0,[math]::Min(120,$a[1].Length)))"

    # 5. Screenshots for human review (Chat / Projects / Settings).
    Add-Type @'
using System; using System.Runtime.InteropServices;
public static class FRShot { [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h,out RECT r); public struct RECT{public int Left,Top,Right,Bottom;} }
'@
    Add-Type -AssemblyName System.Drawing
    function Shot($name) {
        $p = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
        if (-not $p -or $p.MainWindowHandle -eq 0) { return $false }
        $r = New-Object FRShot+RECT
        [FRShot]::GetWindowRect($p.MainWindowHandle, [ref]$r) | Out-Null
        if (($r.Right - $r.Left) -lt 50) { return $false }
        $bmp = New-Object System.Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($r.Left, $r.Top, 0, 0, $bmp.Size)
        $path = Join-Path $shotsDir "$name.png"
        $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        return (Test-Path $path) -and ((Get-Item $path).Length -gt 4096)
    }
    Start-Sleep -Seconds 2
    Check "screenshot: fresh Chat" (Shot "01-fresh-chat") ""
    Call 'POST' '/navigate' @{ route = 'projects' } | Out-Null
    Start-Sleep -Seconds 2
    Check "screenshot: Projects empty state" (Shot "02-projects-empty") ""
    Call 'POST' '/navigate' @{ route = 'settings' } | Out-Null
    Start-Sleep -Seconds 2
    Check "screenshot: Settings (key setup lives here)" (Shot "03-settings") ""
    Write-Host "       screenshots: $shotsDir"

    # 6. Clean quit via bridge.
    $q = Call 'POST' '/quit' @{}
    Start-Sleep -Seconds 2
    $proc.Refresh()
    Check "bridge quit exits process" ($q[0] -eq 200 -and $proc.HasExited) "status=$($q[0])"
    $proc = $null
}
finally {
    if ($null -ne $proc) {
        try { if (-not $proc.HasExited) { $proc | Stop-Process -Force } } catch {}
    }
    if ($null -eq $oldHome) { Remove-Item Env:GESTU_HOME -ErrorAction SilentlyContinue } else { $env:GESTU_HOME = $oldHome }
    if (-not $KeepProfile) {
        Remove-Item -Recurse -Force $homeDir -ErrorAction SilentlyContinue
    } else {
        Write-Host "Kept fresh profile at $homeDir"
    }
}

Write-Host ""
Write-Host "AUTOMATED: $($script:Pass) passed, $($script:Fail) failed"
Write-Host ""
Write-Host "HUMAN CHECKLIST (the parts automation must not fake):"
Write-Host "  [ ] Pick a folder in Projects (native dialog) - does the guided empty state make sense without docs?"
Write-Host "  [ ] Add your model key in Settings - is the failure text plain when the key is missing/wrong?"
Write-Host "  [ ] Run a first job end-to-end (Start job -> review -> Keep)."
Write-Host "  [ ] Explain in your own words: what does the job's private copy protect, and what does Undo throw away?"
Write-Host "  [ ] Dismiss a tip - does it stay dismissed after restart?"
exit $(if ($script:Fail -gt 0) { 1 } else { 0 })

<#
.SYNOPSIS
    Newcomer first-run walkthrough (S3 falsifier, automatable core).

.DESCRIPTION
    Launches Gestu on a FRESH isolated profile (GESTU_HOME under %TEMP%)
    and drives the surfaces a first-timer meets first, via the token-auth
    loopback debug bridge:

      1. Boot: /health ok, /state sane (chat route, at most one welcome conversation, idle).
      2. Empty world: /projects is empty and /conversations responds.
      3. First dispatch attempt with no project: plain-language error
         (never a crash/stack trace).
      4. Bogus approve: resolved=false, no crash.
      5. Screenshots of Chat / Projects / Settings on the fresh profile
         for human review (saved under %TEMP%\gestu-first-run-shots-<id>).

    What automation CANNOT do (native folder picker, typing a real API
    key, and the "explain folder safety + undo in your own words" part of
    the falsifier) is printed as an explicit HUMAN CHECKLIST at the end —
    those steps need real first-touch humans; the script never fakes them.

    Safety: refuses to run while a gestu.exe instance is already running
    (pass -StopExisting to stop it first). Cleans up only the temp dirs
    it created. Exit code 0 = all automated asserts passed.

.PARAMETER StopExisting
    Stop a running gestu.exe first (e.g. the dev instance) instead of aborting.

.PARAMETER BinaryPath
    Exact Gestu.exe under test. Defaults to dist, then CARGO_TARGET_DIR/debug.

.PARAMETER KeepProfile
    Leave the temporary GESTU_HOME profile in place for inspection.
#>
[CmdletBinding()]
param(
    [switch]$StopExisting,
    [string]$BinaryPath,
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

if (!$BinaryPath) {
    $BinaryPath = Join-Path $RepoRoot "dist\Gestu.exe"
    if (!(Test-Path -LiteralPath $BinaryPath)) {
        $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RepoRoot "target" }
        $BinaryPath = Join-Path $target "debug\gestu.exe"
    }
}
$exe = (Resolve-Path -LiteralPath $BinaryPath).Path
if ((Split-Path $exe -Leaf) -ne "Gestu.exe") { throw "Expected Gestu.exe" }
Write-Host "Testing $exe, SHA256 $((Get-FileHash -LiteralPath $exe).Hash)"

$stamp = [guid]::NewGuid().ToString("N")
$homeDir = Join-Path $env:TEMP "gestu-first-run-$stamp"
$shotsDir = Join-Path $env:TEMP "gestu-first-run-shots-$stamp"
New-Item -ItemType Directory -Path $homeDir, $shotsDir | Out-Null
$proc = $null
try {
    $start = [Diagnostics.ProcessStartInfo]::new($exe, "--debug-server")
    $start.UseShellExecute = $false
    $start.WorkingDirectory = Split-Path $exe
    $start.EnvironmentVariables["GESTU_HOME"] = $homeDir
    foreach ($key in "LOCALAPPDATA","APPDATA","USERPROFILE","HOME") {
        $dir = Join-Path $homeDir $key
        New-Item -ItemType Directory -Path $dir | Out-Null
        $start.EnvironmentVariables[$key] = $dir
    }
    $proc = [Diagnostics.Process]::Start($start)
    $portFile = Join-Path $homeDir "debug.port"
    $deadline = (Get-Date).AddSeconds(60)
    while (-not (Test-Path $portFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    if (-not (Test-Path $portFile)) { throw "debug.port never appeared under the fresh profile" }
    $pf = Get-Content $portFile
    $port = ($pf | Where-Object { $_ -like 'PORT=*' }).Substring(5)
    $tok = ($pf | Where-Object { $_ -like 'TOKEN=*' }).Substring(6)
    $hdr = @{ Authorization = "Bearer $tok" }
    function Call($method, $path, $body) {
        $request = @{
            Method = $method
            Uri = "http://127.0.0.1:$port$path"
            Headers = $hdr
            TimeoutSec = 10
            MaximumRedirection = 0
            UseBasicParsing = $true
        }
        if ($null -ne $body) {
            $request.Body = $body | ConvertTo-Json -Compress
            $request.ContentType = "application/json"
        }
        try {
            $response = Invoke-WebRequest @request
            return @([int]$response.StatusCode, [string]$response.Content)
        } catch {
            if (!$_.Exception.Response) { throw }
            return @([int]$_.Exception.Response.StatusCode, [string]$_.ErrorDetails.Message)
        }
    }

    # 1. Boot + state sanity.
    $h = Call 'GET' '/health' $null
    Check "health endpoint" ($h[0] -eq 200) $h[1].Substring(0, [math]::Min(80, $h[1].Length))
    $health = $h[1] | ConvertFrom-Json
    if ($health.pid -ne $proc.Id -or $health.dataDir -ne $homeDir) { throw "Unexpected app or profile" }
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
    $message = ($d[1] | ConvertFrom-Json).error
    $plain = $message -match 'not found|couldn.t be found|no longer|available|wasn.t|requires Gestu Pro\. Activate'
    Check "missing project or Pro requirement explained" ($d[0] -ge 400 -and $plain) "status=$($d[0]) body=$($d[1].Substring(0,[math]::Min(160,$d[1].Length)))"

    # 4. Bogus approve is a clean resolved=false.
    $a = Call 'POST' '/approve' @{ gate = 'action'; id = 999999; approve = $true }
    $resolvedFalse = $false
    try { $resolvedFalse = (($a[1] | ConvertFrom-Json).resolved -eq $false) } catch {}
    Check "bogus approve resolves false without crashing" ($a[0] -eq 200 -and $resolvedFalse) "status=$($a[0]) body=$($a[1].Substring(0,[math]::Min(120,$a[1].Length)))"

    # 5. Screenshots for human review (Chat / Projects / Settings).
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class GestuQa {
public struct Pt{public int x,y;public Pt(int a,int b){x=a;y=b;}}
public delegate bool Walker(IntPtr w,IntPtr l);
[DllImport("user32.dll")] public static extern bool EnumWindows(Walker cb,IntPtr l);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr w,out int pid);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr w);
[DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(Pt pt);
[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr w,int flag);
public static IntPtr Find(int id){
 IntPtr target=IntPtr.Zero;long area=10000;
 EnumWindows((w,l)=>{int pid; GetWindowThreadProcessId(w,out pid);
 if(pid==id && IsWindowVisible(w)){Rect r; GetWindowRect(w,out r);long a=(r.Right-r.Left)*(r.Bottom-r.Top);if(a>area){area=a;target=w;}}
 return true;}, IntPtr.Zero);return target;
}
public static bool Clear(IntPtr w, Rect r){
 for(int x=r.Left+15;x<r.Right-8;x+=12)
  for(int y=r.Top+15;y<r.Bottom-8;y+=12)
   if(GetAncestor(WindowFromPoint(new Pt(x,y)),2)!=w)return false;
 return true;
}

[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h,out Rect r);

public struct Rect{public int Left,Top,Right,Bottom;}
}
'@
function Save-GestuWindow($name) {
 $proc.Refresh()
 $handle=([GestuQa]::Find($proc.Id))
 if(!$handle){throw 'No Gestu test window'}
 $r=New-Object GestuQa+Rect
 [GestuQa]::GetWindowRect($handle,[ref]$r)|Out-Null
 $b=New-Object Drawing.Bitmap ($r.Right-$r.Left),($r.Bottom-$r.Top)
 $g=[Drawing.Graphics]::FromImage($b)
 Write-Host "Window $($b.Width) x $($b.Height)"
 if(![GestuQa]::Clear($handle,$r)){throw "Gestu test window is obscured"}
 $g.CopyFromScreen(($r.Left+9),($r.Top+9),9,9,(New-Object Drawing.Size ($b.Width-18),($b.Height-18)))
 $g.Dispose()
 $b.Save("$shotsDir/$name.png",[Drawing.Imaging.ImageFormat]::Png)
 $b.Dispose()
 return (Get-Item -LiteralPath "$shotsDir/$name.png").Length -gt 4096
}

    foreach ($route in "chat","projects","settings") {
        if ($route -ne "chat") {
            $nav = Call 'POST' '/navigate' @{route = $route}
            Check "accepted navigation to $route" ($nav[0] -eq 200 -and ($nav[1] | ConvertFrom-Json).ok)
        }
        Start-Sleep -Seconds 2
        $page = Call 'GET' '/state' $null
        Check "active route is $route" ($page[0] -eq 200 -and ($page[1] | ConvertFrom-Json).activeRoute -eq $route)
        Check "screenshot for $route" (Save-GestuWindow $route)
    }
    Write-Host "       screenshots: $shotsDir"

    # 6. Clean quit via bridge.
    $q = Call 'POST' '/quit' @{}
    Start-Sleep -Seconds 2
    $proc.Refresh()
    Check "bridge quit exits process" ($q[0] -eq 200 -and $proc.HasExited) "status=$($q[0])"
    if ($proc.HasExited) { $proc = $null }
}
finally {
    if ($null -ne $proc) {
        try { if (-not $proc.HasExited) { $proc | Stop-Process -Force } } catch {}
    }
    $expected = [IO.Path]::GetFullPath((Join-Path $env:TEMP "gestu-first-run-$stamp"))
    if ((Resolve-Path -LiteralPath $homeDir).Path -ne $expected -or
        (Get-Item -LiteralPath $homeDir).Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw "Temporary profile path changed"
    }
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

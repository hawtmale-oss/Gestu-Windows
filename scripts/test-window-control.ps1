# Opt-in regression. Runs one real click on a temporary test window after moving it.
# Pass the gestu_tools test executable produced by cargo test --release -p gestu-tools --lib --no-run.
[CmdletBinding()]
param([string]$DesktopTests,[switch]$Fixture)
$ErrorActionPreference = 'Stop'
if (!$Fixture) {
    if (!$DesktopTests) { throw 'Supply -DesktopTests with the compiled gestu_tools test executable.' }
    $binary = (Resolve-Path -LiteralPath $DesktopTests).Path
    $previousName = $env:GESTU_WINDOW_FIXTURE
    $previousPid = $env:GESTU_WINDOW_FIXTURE_PID
    $env:GESTU_WINDOW_FIXTURE = 'GestuFixture-' + [guid]::NewGuid().ToString('N')
    $ready = Join-Path $env:TEMP "ready-$env:GESTU_WINDOW_FIXTURE"
    $close = Join-Path $env:TEMP "close-$env:GESTU_WINDOW_FIXTURE"
    $child = $null
    try {
        $child = Start-Process -FilePath (Get-Command pwsh).Source -WindowStyle Hidden -PassThru -ArgumentList @(
            '-NoProfile','-STA','-File', ('"{0}"' -f $PSCommandPath), '-Fixture'
        )
        $env:GESTU_WINDOW_FIXTURE_PID = [string]$child.Id
        for ($i=0; $i -lt 100 -and !(Test-Path -LiteralPath $ready); $i++) {
            if ($child.HasExited) { throw 'Fixture exited before showing both windows.' }
            Start-Sleep -Milliseconds 80
        }
        if (!(Test-Path -LiteralPath $ready)) { throw 'Timed out waiting for fixture.' }
        Start-Sleep -Milliseconds 500
        $result = & $binary window_fixture --ignored --nocapture
        $result | Write-Output
        if ($LASTEXITCODE -ne 0 -or !($result -match '1 passed')) { throw 'Window fixture failed or missing.' }
    } finally {
        if ($child) {
            [IO.File]::WriteAllText($close,'ok')
            if (!$child.WaitForExit(2500)) { $child.Kill() }
        }
        foreach ($file in $ready,$close) {
            if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
        }
        $env:GESTU_WINDOW_FIXTURE=$previousName
        $env:GESTU_WINDOW_FIXTURE_PID=$previousPid
    }
    return
}

if ($env:GESTU_WINDOW_FIXTURE -notmatch '^GestuFixture-[a-f0-9]{32}$') { throw 'Invalid fixture name.' }
Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition 'using System;using System.Runtime.InteropServices;public class DisplayWindow { [DllImport("user32.dll")]public static extern bool ShowWindow(IntPtr h,int n); }'
$f=[Windows.Forms.Form]::new()
$f.Text=$env:GESTU_WINDOW_FIXTURE
$f.StartPosition='Manual'
$f.Location=[Drawing.Point]::new(65,120)
$f.ClientSize=[Drawing.Size]::new(320,185)
$b=[Windows.Forms.Button]::new()
$b.Location=[Drawing.Point]::new(35,12)
$b.Size=[Drawing.Size]::new(235,68)
$b.Text="Send"
$b.FlatStyle="Flat"
$b.BackColor=[Drawing.Color]::Lime
$l=[Windows.Forms.Label]::new()
$l.Location=[Drawing.Point]::new(30,95)
$l.Size=[Drawing.Size]::new(145,38)
$l.Text='Count 0'
$script:count=0
$b.Add_Click({$script:count+=1;$l.Text="Count $script:count"})
$f.Controls.Add($b)
$f.Controls.Add($l)
$c=[Windows.Forms.Form]::new()
$c.Text='Cover'
$c.BackColor=[Drawing.Color]::Red
$c.TopMost=$true
$c.Location=$f.Location
$c.StartPosition='Manual'
$c.ClientSize=$f.ClientSize
$f.Add_Shown({[void][DisplayWindow]::ShowWindow($f.Handle,4);$c.Show();[void][DisplayWindow]::ShowWindow($c.Handle,5);$c.Activate();[IO.File]::WriteAllText("$env:TEMP/ready-$($env:GESTU_WINDOW_FIXTURE)",'ok')})
$timer=[Windows.Forms.Timer]::new()
$timer.Interval=150
$timer.Add_Tick({if(Test-Path -LiteralPath "$env:TEMP/close-$($env:GESTU_WINDOW_FIXTURE)"){$c.Close();$f.Close()}})
$timer.Start()
[Windows.Forms.Application]::Run($f)
# Run only the opt-in test binaries. The desktop test captures the primary monitor
# and removes each temporary JPEG. No physical keyboard or mouse input is sent.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$DesktopTests,
    [Parameter(Mandatory=$true)][string]$BrowserTests,
    [Parameter(Mandatory=$true)][string]$OutputDirectory,
    [ValidateSet('desktop','chrome','edge','webview2')][string[]]$Engines=@('desktop','chrome','edge','webview2'),
    [switch]$Headless,
    [switch]$RequireCorrect
)
$ErrorActionPreference='Stop'
$oldEngine=$env:GESTU_BENCH_ENGINE
$oldVisible=$env:GESTU_BENCH_VISIBLE
$oldAssert=$env:GESTU_REQUIRE_CORRECT
$dest=[System.IO.Directory]::CreateDirectory($OutputDirectory).FullName
try {
    $env:GESTU_BENCH_VISIBLE=if($Headless){$null}else{'1'}
    $env:GESTU_REQUIRE_CORRECT=if($RequireCorrect){'1'}else{$null}
    $rows=foreach($engine in $Engines) {
        $env:GESTU_BENCH_ENGINE=$engine
        $binary=if($engine -eq 'desktop'){$DesktopTests}else{$BrowserTests}
        $stdout=Join-Path $dest "$engine.log"
        $stderr=Join-Path $dest "$engine.err"
        Write-Host "Running $engine"
        $p=Start-Process -FilePath $binary -ArgumentList 'control_benchmark','--ignored','--nocapture','--test-threads=1' -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $p.WaitForExit()
        if ($p.ExitCode -ne 0) {throw "$engine exited with $($p.ExitCode). Check $stderr"}
        $lines=Get-Content -LiteralPath $stdout
        $samples=@($lines | Where-Object {$_ -match '\bBENCH '} | ForEach-Object {$_ -replace '^.*?\bBENCH ', 'BENCH '})
        if ($samples.Count -ne 40) {throw "Expected 40 samples from $engine. Check $stdout"}
        if ($engine -eq 'desktop') {
            $metrics=@($lines | Where-Object {$_ -match '\b(MAP|PARSE) '}) -replace '^.*?(\bMAP )','$1'
            $metrics | Set-Content -LiteralPath (Join-Path $dest 'mapping.txt')
            if ($RequireCorrect -and (@($metrics -match '^MAP \w+ 25 ').Count -ne 4 -or $metrics -notcontains 'PARSE 5')) {
                throw 'Desktop mapping or keyboard parsing regression'
            }
        }
        foreach($line in $samples) {
            $fields=$line.Split(' ')
            [pscustomobject]@{
                engine=$engine
                kind=$fields[2]
                iteration=[int]$fields[3]
                capture_us=[long]$fields[4]
                action_us=if($engine -ne 'desktop'){[long]$fields[5]}
                target_visible=if($engine -ne 'desktop'){[int]$fields[6]}
                exactly_one_correct_click=if($engine -ne 'desktop'){[int]$fields[7]}
                width=[int]$fields[8]
                height=[int]$fields[9]
            }
        }
    }
    $rows | Export-Csv -LiteralPath (Join-Path $dest 'samples.csv') -NoTypeInformation -Encoding UTF8
} finally {
    $env:GESTU_BENCH_ENGINE=$oldEngine
    $env:GESTU_BENCH_VISIBLE=$oldVisible
    $env:GESTU_REQUIRE_CORRECT=$oldAssert
}

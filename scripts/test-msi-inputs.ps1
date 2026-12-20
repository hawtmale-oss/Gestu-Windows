# Exercise preflight failures without installing, downloading or invoking WiX.
$ErrorActionPreference = "Stop"
$build = Join-Path $PSScriptRoot "build-msi.ps1"
$missing = Join-Path $PSScriptRoot "not-a-binary"
function Assert-Rejected($script, $arguments, $expected) {
    try { & $script @arguments }
    catch {
        if ($_.Exception.Message -match $expected) { return }
        throw "Expected '$expected', got '$($_.Exception.Message)'"
    }
    throw "Unexpectedly accepted $expected"
}
Assert-Rejected $build @{Version="999.999.999"; BinaryPath=$missing} "does not match Cargo"
Assert-Rejected $build @{BinaryPath=$build; CliPath=$build} "Expected Gestu.exe"

# Exercise the packager against isolated copies of the project manifests.
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString("N"))
$repo = Join-Path $PSScriptRoot ".."
try {
    New-Item -ItemType Directory -Path "$root\scripts", "$root\wix", "$root\crates\gestu-app" | Out-Null
    Copy-Item "$PSScriptRoot\*.ps1" "$root\scripts"
    Copy-Item "$repo\Cargo.toml" $root
    Copy-Item "$repo\wix\Product.wxs" "$root\wix"
    $app = Get-Content "$repo\crates\gestu-app\Cargo.toml" -Raw
    foreach ($change in @(
        @('"gestu-app"', '"another-app"'),
        @('version.workspace = true', 'version = "1.0.0"'),
        @('"gestu-cli"', '"another-cli"'),
        @('"src/main.rs"', '"src/bin/gestu-cli.rs"')
    )) {
        $app.Replace($change[0], $change[1]) | Set-Content "$root\crates\gestu-app\Cargo.toml" -Encoding ascii
        Assert-Rejected "$root\scripts\build-msi.ps1" @{BinaryPath=$missing} "gestu-app"
    }

    Copy-Item "$repo\crates\gestu-app\Cargo.toml" "$root\crates\gestu-app"
    $check = "$root\scripts\assert-release.ps1"
    $release = @{Tag="v1.2.3"; RunnerOS="Windows"; RunnerArch="X64"; Target="x86_64-pc-windows-msvc"}
    (Get-Content "$root\Cargo.toml" -Raw) -replace 'version = "\d+\.\d+\.\d+"', 'version = "1.2.3"' |
        Set-Content "$root\Cargo.toml" -Encoding ascii
    foreach ($bad in @(
        @{RunnerOS="Linux"}, @{RunnerArch="ARM64"}, @{Target="i686-pc-windows-msvc"},
        @{Tag="v1.2.4"}, @{Tag="1.2.3"}, @{Tag=""}
    )) {
        $argsCopy = $release.Clone()
        foreach ($key in $bad.Keys) { $argsCopy[$key] = $bad[$key] }
        Assert-Rejected $check $argsCopy 'Windows x64|Tag'
    }
    if ((& $check @release) -ne "1.2.3") { throw "Wrong release version" }

    $product = Get-Content "$root\wix\Product.wxs" -Raw
    $product.Replace('Manufacturer="Gestu"', 'Manufacturer="Other"') | Set-Content "$root\wix\Product.wxs" -Encoding ascii
    Assert-Rejected "$root\scripts\build-msi.ps1" @{BinaryPath=$missing} "installer identity"
} finally {
    if ((Resolve-Path -LiteralPath $root).Path -eq $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
Write-Output "Rejected mismatched version, project, installer and binary inputs"

# Shared by the hosted preflight and local packager. Return the workspace version.
[CmdletBinding(DefaultParameterSetName="Local")]
param(
    [Parameter(ParameterSetName="Local")][string]$Version,
    [Parameter(ParameterSetName="Hosted", Mandatory)][AllowEmptyString()][string]$Tag,
    [Parameter(ParameterSetName="Hosted", Mandatory)][AllowEmptyString()][string]$RunnerOS,
    [Parameter(ParameterSetName="Hosted", Mandatory)][AllowEmptyString()][string]$RunnerArch,
    [Parameter(ParameterSetName="Hosted", Mandatory)][AllowEmptyString()][string]$Target
)
$ErrorActionPreference = "Stop"
$root = Join-Path $PSScriptRoot ".."
$cargo = Get-Content -LiteralPath "$root\Cargo.toml" -Raw
if ($cargo -cnotmatch '(?ms)^\[workspace\.package\]\s*(?:(?!^\[).)*?^\s*version\s*=\s*"(\d+\.\d+\.\d+)"\s*(?:#.*)?$') {
    throw "Could not parse [workspace.package] version from Cargo.toml"
}
$cargoVersion = $Matches[1]
if ($Version -and $Version -cne $cargoVersion) {
    throw "Requested version $Version does not match Cargo $cargoVersion"
}
if ($PSCmdlet.ParameterSetName -eq "Hosted") {
    if ($RunnerOS -ne "Windows" -or $RunnerArch -ne "X64" -or $Target -cne "x86_64-pc-windows-msvc") {
        throw "Expected Windows x64 runner and x86_64-pc-windows-msvc target"
    }
    if ($Tag -cne "v$cargoVersion") { throw "Tag '$Tag' does not match Cargo v$cargoVersion" }
}

# Check the expected workspace, crate and binary declarations before compiling.
$app = Get-Content -LiteralPath "$root\crates\gestu-app\Cargo.toml" -Raw
$package = [regex]::Match($app, '(?ms)^\[package\].*?(?=^\[|\z)').Value
if ($cargo -cnotmatch '(?ms)^\[workspace\]\s*(?:(?!^\[).)*?^members\s*=\s*\[[^\]]*?^\s*"crates/gestu-app"' -or
    $package -cnotmatch '(?m)^name\s*=\s*"gestu-app"\s*$' -or
    $package -cnotmatch '(?m)^version\.workspace\s*=\s*true\s*$') {
    throw "Expected the Gestu Rust workspace and gestu-app with inherited version"
}
$bins = [regex]::Matches($app, '(?ms)^\[\[bin\]\].*?(?=^\[|\z)')
foreach ($entry in @{gestu="src/main.rs"; "gestu-cli"="src/bin/gestu-cli.rs"}.GetEnumerator()) {
    $name = [regex]::Escape($entry.Key)
    $path = [regex]::Escape($entry.Value)
    $bin = $bins | Where-Object { $_.Value -cmatch ('(?m)^name\s*=\s*"' + $name + '"\s*$') }
    if (@($bin).Count -ne 1 -or $bin.Value -cnotmatch ('(?m)^path\s*=\s*"' + $path + '"\s*$')) {
        throw "Expected gestu-app binary $($entry.Key) at $($entry.Value)"
    }
}

[xml]$wix = Get-Content -LiteralPath "$root\wix\Product.wxs" -Raw
$product = $wix.Wix.Product
if ($product.Name -cne "Gestu" -or $product.Manufacturer -cne "Gestu" -or
    $product.UpgradeCode -ne "A9E3C6B4-52F1-4D87-9C3E-71B8A2D4F605" -or
    $product.Version -cne '$(var.ProductVersion)' -or $product.Package.InstallScope -ne "perUser") {
    throw "Expected the Gestu Windows installer identity"
}
return $cargoVersion

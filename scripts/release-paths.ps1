# Apply to dependencies as well as the app. Rust panic locations and
# source paths otherwise expose the build account in the distributed PE.
# Native C libraries also embed __FILE__, beyond rustc's remapping.
# Use an isolated dependency cache off the profile for release builds.
if (-not $env:CARGO_HOME -or $env:CARGO_HOME.StartsWith($env:USERPROFILE,[StringComparison]::OrdinalIgnoreCase)) {
    $drive = [IO.Path]::GetPathRoot((Resolve-Path "$PSScriptRoot\..").Path)
    $env:CARGO_HOME = Join-Path $drive 'RustBuild\cargo'
}
$prefixes = @($env:USERPROFILE, $env:CARGO_HOME, $env:RUSTUP_HOME,
    $env:CARGO_TARGET_DIR, $env:TEMP, (Resolve-Path "$PSScriptRoot\..").Path)
$flags = @()
if ($env:CARGO_ENCODED_RUSTFLAGS) {
    $flags += $env:CARGO_ENCODED_RUSTFLAGS.Split([char]31)
} elseif ($env:RUSTFLAGS) {
    $flags += $env:RUSTFLAGS -split '\s+'
}
foreach ($prefix in ($prefixes | Where-Object { $_ -and [IO.Path]::IsPathRooted($_) } | Select-Object -Unique)) {
    $flags += "--remap-path-prefix=$prefix=/gestu"
    $flags += "--remap-path-prefix=$($prefix.Replace('\','/'))=/gestu"
}
$flags += '-Clink-arg=/PDBALTPATH:%_PDB%'
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31

# Exercise failure paths without installing, downloading, or invoking WiX.
$ErrorActionPreference = "Stop"
$build = Join-Path $PSScriptRoot "build-msi.ps1"
$missing = Join-Path $PSScriptRoot "not-a-binary"
function Assert-RejectedBuild($arguments, $expected) {
    try { & $build @arguments }
    catch {
        if ($_.Exception.Message -match $expected) { return }
        throw "Expected '$expected', got '$($_.Exception.Message)'"
    }
    throw "Unexpectedly accepted $expected"
}
Assert-RejectedBuild @{Version="999.999.999"; BinaryPath=$missing} "does not match Cargo"
Assert-RejectedBuild @{BinaryPath=$build; CliPath=$build} "Expected Gestu.exe"
Write-Output "Rejected mismatched version and wrong binary inputs"


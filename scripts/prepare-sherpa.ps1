# Use the upstream static ONNX binaries built against the same dynamic CRT as Rust.
# Run in the shell that will invoke cargo. Custom library paths take precedence.
if ($env:SHERPA_ONNX_LIB_DIR -or $env:OS -ne 'Windows_NT' -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { return }
$ErrorActionPreference = "Stop"
$name = "sherpa-onnx-v1.13.3-win-x64-static-MD-Release-lib"
$base = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot "..\target" }
$cache = Join-Path $base "sherpa-onnx-prebuilt"
$archive = Join-Path $cache "$name.tar.bz2"
$expected = "99be8347b96dd3024847b2a70be9ec4ccf3e49d49a9a42a813d9e817b3969c1e"
New-Item -ItemType Directory -Force -Path $cache | Out-Null
if (!(Test-Path -LiteralPath $archive) -or (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) {
    $ProgressPreference = "SilentlyContinue"
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/k2-fsa/sherpa-onnx/releases/download/v1.13.3/$name.tar.bz2" -OutFile $archive
}
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) { throw "Sherpa-ONNX archive failed SHA-256 verification." }
$lib = Join-Path $cache "$name\lib"
if (!(Test-Path -LiteralPath (Join-Path $lib "sherpa-onnx-c-api.lib"))) {
    tar.exe -xjf $archive -C $cache
    if ($LASTEXITCODE -ne 0) { throw "Sherpa-ONNX extraction failed." }
}
$env:SHERPA_ONNX_LIB_DIR = (Resolve-Path -LiteralPath $lib).Path

# Prepare the small x64 CPU runner used by the Windows installer. This does
# not install or start anything. Pass the returned directory to -LlamaDir.
[CmdletBinding()]
param([string]$CacheDir)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (-not $CacheDir) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot '..\target' }
    $CacheDir = Join-Path $target 'llama-b11556'
}
New-Item -ItemType Directory -Path $CacheDir -Force | Out-Null
$CacheDir = (Resolve-Path -LiteralPath $CacheDir).Path
function Get-GestuRunnerFile([string]$Name, [string]$Uri, [string]$Sha256) {
    $path = Join-Path $CacheDir $Name
    if (!(Test-Path -LiteralPath $path)) {
        Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $path
    }
    if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $Sha256) {
        throw "Unexpected checksum for $Name"
    }
    return $path
}
$zip = Get-GestuRunnerFile 'llama-b11556-bin-win-cpu-x64.zip' 'https://github.com/ggml-org/llama.cpp/releases/download/b11556/llama-b11556-bin-win-cpu-x64.zip' '04403613721ca3472bcb00f54b4c6b70205c6adaa8654132f9de32229d177227'
$license = Get-GestuRunnerFile 'LICENSE-llama.cpp' 'https://raw.githubusercontent.com/ggml-org/llama.cpp/b11556/LICENSE' '94f29bbed6a22c35b992c5c6ebf0e7c92f13b836b90f36f461c9cf2f0f1d010d'
$work = Join-Path $CacheDir ([guid]::NewGuid().ToString('N'))
$unpack = Join-Path $work 'upstream'
$runner = Join-Path $work 'llama'
New-Item -ItemType Directory -Path $runner -Force | Out-Null
Expand-Archive -LiteralPath $zip -DestinationPath $unpack
foreach ($name in @('llama-server.exe', 'llama-server-impl.dll', 'llama-common.dll', 'llama.dll',
                     'ggml.dll', 'ggml-base.dll', 'mtmd.dll', 'libomp.dll', 'LICENSE-LLVM-OpenMP')) {
    Copy-Item -LiteralPath (Join-Path $unpack $name) -Destination $runner
}
Get-ChildItem -LiteralPath $unpack -Filter 'ggml-cpu-*.dll' -File | Copy-Item -Destination $runner
if (!(Test-Path -LiteralPath (Join-Path $runner 'ggml-cpu-x64.dll'))) { throw 'Missing CPU backend' }
Copy-Item -LiteralPath $license -Destination $runner
# The fit check and the launch planner both use this marker.
Set-Content -LiteralPath (Join-Path $runner 'gestu-cpu-only.txt') -Encoding ASCII -Value 'llama.cpp b11556 Windows x64 CPU'
return $runner

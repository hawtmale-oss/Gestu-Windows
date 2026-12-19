# Prepare the small x64 CPU runner used by the Windows installer. This does
# not install or start anything. Pass the returned directory to -LlamaDir.
[CmdletBinding()]
param([string]$CacheDir)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (-not $CacheDir) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $PSScriptRoot '..\target' }
    $CacheDir = Join-Path $target 'llama-b13334'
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
$zip = Get-GestuRunnerFile 'llama-b13334-bin-win-cpu-x64.zip' 'https://github.com/ggml-org/llama.cpp/releases/download/b13334/llama-b13334-bin-win-cpu-x64.zip' 'b8374f3c80ebb27cd42f5c7e6c1b3a85036be6f1083f6d18bcaff9e8011f446b'
$license = Get-GestuRunnerFile 'LICENSE-llama.cpp' 'https://raw.githubusercontent.com/ggml-org/llama.cpp/b13334/LICENSE' '94f29bbed6a22c35b992c5c6ebf0e7c92f13b836b90f36f461c9cf2f0f1d010d'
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
Set-Content -LiteralPath (Join-Path $runner 'gestu-cpu-only.txt') -Encoding ASCII -Value 'llama.cpp b13334 Windows x64 CPU'
return $runner

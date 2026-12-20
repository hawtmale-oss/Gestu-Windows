<#
.SYNOPSIS
    Builds a standalone Windows MSI installer for Gestu (Gestu-Windows-Rs) using WiX Toolset v3.

.DESCRIPTION
    Packages dist\Gestu.exe, dist\gestu-cli.exe, assets\icons\gestu.ico, Start Menu & Desktop shortcuts,
    Add/Remove Programs metadata, and (by default when present) the local llama.cpp
    runtime (llama\llama-server.exe + CUDA/CPU DLLs + app-local MSVC runtime DLLs)
    into dist\Gestu-<version>.msi.

.PARAMETER Version
    Assert the MSI version (MAJOR.MINOR.PATCH). Defaults to workspace.package.version in Cargo.toml.

.PARAMETER BinaryPath
    Path to the compiled Gestu.exe binary. Defaults to dist\Gestu.exe.

.PARAMETER CliPath
    Path to the compiled gestu-cli.exe binary. Defaults to dist\gestu-cli.exe.

.PARAMETER VerifyMsi
    Only verify this existing MSI against the workspace and staged binaries.
    Use after signing, before hashing or uploading.

.PARAMETER LlamaDir
    Path to a directory containing llama-server.exe and its DLLs.
    Defaults to $env:GESTU_LLAMA_RUNTIME_DIR. Use stage-llama-cpu.ps1 for the Windows release.

.PARAMETER IncludeLlama
    Bundle the llama.cpp runtime under <INSTALLFOLDER>\llama when available (default: $true).
    Pass -IncludeLlama:$false to build a lightweight app-only MSI without llama.cpp.

.PARAMETER OutputDir
    Directory where Gestu-<version>.msi will be written. Defaults to dist\.

.PARAMETER CompressionLevel
    WiX MediaTemplate compression level: none, low, medium, high, or mszip (default: mszip).
#>
[CmdletBinding()]
param(
    [string]$Version,
    [string]$BinaryPath,
    [string]$CliPath,
    [string]$LlamaDir,
    [switch]$IncludeLlama = $true,
    [string]$OutputDir,
    [ValidateSet("none", "low", "medium", "high", "mszip")]
    [string]$CompressionLevel = "mszip",
    [string]$VerifyMsi
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$WixSourceDir = Join-Path $RepoRoot "wix"
$IconPath = Join-Path $RepoRoot "assets\icons\gestu.ico"
$LicenseRtfPath = Join-Path $WixSourceDir "License.rtf"
$ProductWxsPath = Join-Path $WixSourceDir "Product.wxs"
$LlamaXsltPath = Join-Path $WixSourceDir "peruser-registry-keypath.xslt"

if (-not $BinaryPath) {
    $BinaryPath = Join-Path $RepoRoot "dist\Gestu.exe"
}
if (-not $CliPath) {
    $CliPath = Join-Path $RepoRoot "dist\gestu-cli.exe"
}
if (-not $OutputDir) {
    $OutputDir = Join-Path $RepoRoot "dist"
}

$Version = & "$PSScriptRoot\assert-release.ps1" -Version $Version

if (-not (Test-Path $BinaryPath)) {
    throw "Release binary not found at '$BinaryPath'. Build Gestu.exe first."
}
if (-not (Test-Path $CliPath)) {
    throw "gestu-cli binary not found at '$CliPath'. Build it first (cargo build --release -p gestu-app --bins)."
}
if (-not (Test-Path $IconPath)) {
    throw "Icon file not found at '$IconPath'."
}

function Assert-GestuBinary([string]$ImagePath, [string]$ExpectedName, [string]$Role) {
    $imageFile = Get-Item -LiteralPath $ImagePath
    if ($imageFile.Name -ne $ExpectedName -or
        $imageFile.VersionInfo.ProductName -ne "gestu-app" -or
        $imageFile.VersionInfo.ProductVersion -ne $Version) {
        throw "Expected $ExpectedName from gestu-app $Version. Rebuild and stage both release binaries."
    }

    # Both bins inherit the same resource metadata. Check the COFF machine
    # and PE32+ subsystem to distinguish the GUI from a renamed console app.
    $reader = [IO.BinaryReader]::new($imageFile.OpenRead())
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw "Invalid DOS header in $ExpectedName" }
        $reader.BaseStream.Position = 0x3c
        $pe = $reader.ReadUInt32()
        $reader.BaseStream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected an x64 PE for $ExpectedName"
        }
        $optionalHeader = $pe + 24
        $reader.BaseStream.Position = $optionalHeader
        if ($reader.ReadUInt16() -ne 0x20b) { throw "Expected PE32+ for $ExpectedName" }
        $reader.BaseStream.Position = $optionalHeader + 68
        $subsystem = if ($Role -eq "GUI") { 2 } else { 3 }
        if ($reader.ReadUInt16() -ne $subsystem) {
            throw "Expected Windows $Role subsystem for $ExpectedName"
        }
    } finally { $reader.Dispose() }
}
Assert-GestuBinary $BinaryPath "Gestu.exe" "GUI"
Assert-GestuBinary $CliPath "gestu-cli.exe" "console"

# Fail before packaging if source locations expose the Windows build account.
# Check both native Rust strings and UTF-16 Windows resources.
foreach ($image in @($BinaryPath, $CliPath)) {
    $raw = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $image).Path)
    $ascii = [Text.Encoding]::ASCII.GetString($raw)
    foreach ($root in @($env:USERPROFILE, $RepoRoot, $env:CARGO_TARGET_DIR)) {
        if (-not $root -or -not [IO.Path]::IsPathRooted($root)) { continue }
        foreach ($literal in @($root, $root.Replace('\','/'))) {
            $wide = [Text.Encoding]::ASCII.GetString([Text.Encoding]::Unicode.GetBytes($literal))
            if ($ascii.IndexOf($literal, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or
                $ascii.IndexOf($wide, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw "Private build path found in $([IO.Path]::GetFileName($image)). Run . .\scripts\release-paths.ps1 before cargo build."
            }
        }
    }
    $raw = $null
    $ascii = $null
}

# Locate WiX Toolset v3 binaries
function Resolve-WixBinDir {
    $candidates = @()
    if ($env:WIX) {
        $candidates += (Join-Path $env:WIX "bin")
    }
    $candidates += "C:\Program Files (x86)\WiX Toolset v3.14\bin"
    $candidates += "C:\Program Files (x86)\WiX Toolset v3.11\bin"
    $candidates += "C:\Program Files\WiX Toolset v3.14\bin"

    foreach ($dir in $candidates) {
        if ($dir -and (Test-Path (Join-Path $dir "candle.exe")) -and (Test-Path (Join-Path $dir "light.exe"))) {
            return $dir
        }
    }

    $candleCmd = Get-Command candle.exe -ErrorAction SilentlyContinue
    if ($candleCmd) {
        return (Split-Path $candleCmd.Source -Parent)
    }

    throw "WiX Toolset v3 (candle.exe / light.exe) not found. Install WiX Toolset v3.14 or set `$env:WIX."
}

$WixBinDir = Resolve-WixBinDir
$CandleExe = Join-Path $WixBinDir "candle.exe"
$LightExe = Join-Path $WixBinDir "light.exe"
$HeatExe = Join-Path $WixBinDir "heat.exe"

Write-Host "Using WiX Toolset: $WixBinDir"
Write-Host "Product Version:   $Version"
Write-Host "Gestu Binary:      $BinaryPath"

# Read the linked sequence. Removing the old app before InstallInitialize
# leaves it outside the new transaction if an upgrade fails.
function Assert-UpgradeSequence([string]$path) {
    $db = $view = $null
    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $db = $installer.OpenDatabase($path, 0)
        $view = $db.OpenView('SELECT `Action`, `Sequence` FROM `InstallExecuteSequence`')
        $view.Execute()
        $sequence = @{}
        while ($row = $view.Fetch()) {
            $sequence[$row.StringData(1)] = $row.IntegerData(2)
        }
        $view.Close()
    } finally {
        foreach ($object in @($view, $db, $installer)) {
            if ($object) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($object) }
        }
    }
    $start = $sequence.InstallInitialize
    $remove = $sequence.RemoveExistingProducts
    $process = $sequence.ProcessComponents
    if (!($start -gt 0 -and $start -lt $remove -and $remove -lt $process)) {
        throw "Unexpected MSI upgrade schedule. Expected InstallInitialize ($start) < RemoveExistingProducts ($remove) < ProcessComponents ($process)"
    }
    Write-Host "Verified upgrade removal inside transaction ($start < $remove < $process)"
}

function Assert-GestuMsi([string]$MsiPath) {
    $msi = Get-Item -LiteralPath $MsiPath
    if ($msi.Name -cne "Gestu-$Version.msi") { throw "Expected Gestu-$Version.msi" }

    # Read the MSI database and embedded cabinets without installing anything.
    $extract = Join-Path $WorkDir "verify"
    $manifest = Join-Path $extract "package.wxs"
    New-Item -ItemType Directory -Path $extract | Out-Null
    try {
        & "$WixBinDir\dark.exe" -nologo -sui -x $extract $msi.FullName -out $manifest
        if ($LASTEXITCODE -ne 0) { throw "dark.exe failed with exit code $LASTEXITCODE" }
        [xml]$xml = Get-Content -LiteralPath $manifest -Raw
        $product = $xml.Wix.Product
        if ($product.Name -cne "Gestu" -or $product.Manufacturer -cne "Gestu" -or
            $product.UpgradeCode -ne "{A9E3C6B4-52F1-4D87-9C3E-71B8A2D4F605}" -or
            $product.Version -cne $Version -or $product.Package.Platform -ne "x64" -or
            $product.Package.InstallPrivileges -ne "limited") {
            throw "Unexpected MSI metadata. Expected Gestu $Version for Windows x64, per user."
        }
        $ns = [Xml.XmlNamespaceManager]::new($xml.NameTable)
        $ns.AddNamespace("w", "http://schemas.microsoft.com/wix/2006/wi")
        Assert-UpgradeSequence $msi.FullName
        $component = "//w:Directory[@Id='INSTALLFOLDER']/w:Component[@Id='MainExecutableComponent'][@Win64='yes']"
        foreach ($item in @{GestuExe=$BinaryPath; GestuCliExe=$CliPath}.GetEnumerator()) {
            $name = [IO.Path]::GetFileName($item.Value)
            $node = $xml.SelectSingleNode("$component/w:File[@Id='$($item.Key)']", $ns)
            $file = Join-Path $extract "File\$($item.Key)"
            if (!$node -or $node.Name -ne $name -or !(Test-Path -LiteralPath $file -PathType Leaf) -or
                (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne
                (Get-FileHash -LiteralPath $item.Value -Algorithm SHA256).Hash) {
                throw "MSI payload does not match staged $name"
            }
        }
        Write-Host "Verified MSI identity and both staged executables for Gestu $Version."
    } finally {
        if ((Resolve-Path -LiteralPath $extract).Path -eq [IO.Path]::GetFullPath($extract)) {
            Remove-Item -LiteralPath $extract -Recurse -Force
        }
    }
}

# Isolate WiX intermediates for each build, including parallel builds.
$BuildRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RepoRoot "target" }
$WorkDir = Join-Path (Join-Path $BuildRoot "wix") ([guid]::NewGuid().ToString("N"))
if ($PSBoundParameters.ContainsKey("VerifyMsi")) {
    Assert-GestuMsi $VerifyMsi
    return
}

# Resolve optional llama.cpp runtime directory
if (-not $LlamaDir) {
    if ($env:GESTU_LLAMA_RUNTIME_DIR -and (Test-Path $env:GESTU_LLAMA_RUNTIME_DIR)) {
        $LlamaDir = $env:GESTU_LLAMA_RUNTIME_DIR
    }
}

$BundleLlama = $false
if ($IncludeLlama) {
    if ($LlamaDir -and (Test-Path (Join-Path $LlamaDir "llama-server.exe"))) {
        $BundleLlama = $true
    } elseif ($LlamaDir) {
        throw "The specified runtime is missing llama-server.exe in '$LlamaDir'."
    } else {
        Write-Warning "No runtime specified. Building without llama.cpp."
    }
}

$ObjDir = Join-Path $WorkDir "obj"
$LlamaStageDir = Join-Path $WorkDir "llama-stage"

New-Item -ItemType Directory -Path $ObjDir -Force | Out-Null
New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null

$WxsFiles = @($ProductWxsPath)
$CandleArgs = @(
    "-nologo",
    "-arch", "x64",
    "-ext", "WixUIExtension",
    "-dProductVersion=$Version",
    "-dGestuExePath=$BinaryPath",
    "-dGestuCliPath=$CliPath",
    "-dIconPath=$IconPath",
    "-dLicenseRtfPath=$LicenseRtfPath",
    "-dCompressionLevel=$CompressionLevel"
)

if ($BundleLlama) {
    if (!(Test-Path -LiteralPath $HeatExe)) { throw "WiX heat.exe is required to include the local runner." }
    Write-Host "Staging llama.cpp runtime from: $LlamaDir"
    New-Item -ItemType Directory -Path $LlamaStageDir -Force | Out-Null

    $excludedExts = @(".pdb", ".lib", ".exp", ".ilk")
    $llamaFiles = Get-ChildItem -Path $LlamaDir -File | Where-Object {
        $excludedExts -notcontains $_.Extension.ToLowerInvariant()
    }
    foreach ($file in $llamaFiles) {
        Copy-Item -Path $file.FullName -Destination (Join-Path $LlamaStageDir $file.Name) -Force
    }

    # Include app-local MSVC runtime DLLs so llama-server.exe works on machines without VC++ redistributable
    foreach ($dllName in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")) {
        $targetDll = Join-Path $LlamaStageDir $dllName
        $systemDll = Join-Path "C:\Windows\System32" $dllName
        if (-not (Test-Path $targetDll) -and (Test-Path $systemDll)) {
            Copy-Item -Path $systemDll -Destination $targetDll -Force
        }
    }

    $stagedCount = (Get-ChildItem -Path $LlamaStageDir -File).Count
    $stagedBytes = (Get-ChildItem -Path $LlamaStageDir -File | Measure-Object -Property Length -Sum).Sum
    Write-Host ("Staged {0} llama runtime files ({1:N2} MB uncompressed)" -f $stagedCount, ($stagedBytes / 1MB))

    $LlamaWxsPath = Join-Path $WorkDir "LlamaRuntime.wxs"
    $heatArgs = @(
        "dir", $LlamaStageDir,
        "-nologo",
        "-cg", "LlamaRuntimeComponents",
        "-dr", "LlamaFolder",
        "-srd",
        "-sreg",
        "-sfrag",
        "-gg",
        "-var", "var.LlamaStageDir",
        "-t", $LlamaXsltPath,
        "-out", $LlamaWxsPath
    )
    Write-Host "Running heat.exe..."
    & $HeatExe @heatArgs
    if ($LASTEXITCODE -ne 0) {
        throw "heat.exe failed with exit code $LASTEXITCODE"
    }

    $WxsFiles += $LlamaWxsPath
    $CandleArgs += "-dIncludeLlama=1"
    $CandleArgs += "-dLlamaStageDir=$LlamaStageDir"
} else {
    Write-Host "Building lightweight MSI (without llama.cpp runtime)."
}

# Compile .wxs -> .wixobj
$CandleArgs += @("-out", "$ObjDir\")
$CandleArgs += $WxsFiles

Write-Host "Running candle.exe..."
& $CandleExe @CandleArgs
if ($LASTEXITCODE -ne 0) {
    throw "candle.exe failed with exit code $LASTEXITCODE"
}

$WixObjFiles = @(Get-ChildItem -Path $ObjDir -Filter "*.wixobj" | ForEach-Object { $_.FullName })
$OutputMsiPath = Join-Path $OutputDir "Gestu-$Version.msi"
$linkedMsi = Join-Path $WorkDir "Gestu-$Version.msi"

# Link .wixobj -> .msi
# Suppress ICE91 (informational warning for per-user installs targeting LocalAppDataFolder)
$LightArgs = @(
    "-nologo",
    "-ext", "WixUIExtension",
    "-cultures:en-US",
    "-sice:ICE91",
    "-out", $linkedMsi
) + $WixObjFiles

Write-Host "Running light.exe (packaging MSI)..."
& $LightExe @LightArgs
if ($LASTEXITCODE -ne 0) {
    throw "light.exe failed with exit code $LASTEXITCODE"
}

# Keep unverified files out of dist, even when WiX linked successfully.
Assert-GestuMsi $linkedMsi
Move-Item -LiteralPath "$WorkDir\Gestu-$Version.wixpdb" -Destination $OutputDir -Force
Move-Item -LiteralPath $linkedMsi -Destination $OutputMsiPath -Force
$msiInfo = Get-Item -LiteralPath $OutputMsiPath
Write-Host ""
Write-Host "MSI build succeeded!"
Write-Host "  Path:   $($msiInfo.FullName)"
Write-Host ("  Size:   {0:N0} bytes ({1:N2} MB)" -f $msiInfo.Length, ($msiInfo.Length / 1MB))
Write-Host "  Llama:  $BundleLlama"

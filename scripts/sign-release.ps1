<#
.SYNOPSIS
    Signs or verifies Gestu Windows release binaries and MSI installers using Microsoft Artifact Signing.

.DESCRIPTION
    Authenticates via DefaultAzureCredential (for example `az login`) and invokes Windows SDK
    `signtool.exe` with Microsoft's `Microsoft.ArtifactSigning.Client` (`Azure.CodeSigning.Dlib.dll`).
    If `-DlibPath` is not provided, the pinned NuGet package is automatically downloaded and cached
    under `$env:LOCALAPPDATA\Gestu\artifact-signing-client\<version>`.

    Always sign `dist\Gestu.exe` and `dist\gestu-cli.exe` BEFORE running `scripts\build-msi.ps1`,
    then sign `dist\Gestu-<version>.msi` AFTER packaging, and compute the MSI SHA-256 last.

.EXAMPLE
    .\scripts\sign-release.ps1 -Files dist\Gestu.exe, dist\gestu-cli.exe
    .\scripts\sign-release.ps1 -Files dist\Gestu-3.2.10.msi
    .\scripts\sign-release.ps1 -VerifyOnly -Files dist\Gestu-3.2.10.msi
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string[]]$Files,

    [string]$Endpoint = $env:AZURE_SIGNING_ENDPOINT,

    [string]$AccountName = $env:AZURE_SIGNING_ACCOUNT,

    [string]$CertificateProfileName = $env:AZURE_SIGNING_CERT_PROFILE,

    [string]$TimestampUrl = "http://timestamp.acs.microsoft.com",

    [string]$ClientVersion = "1.0.151",

    [string]$DlibPath,

    [switch]$VerifyOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Resolve-SignToolPath {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }

    $kitRoot = "C:\Program Files (x86)\Windows Kits\10\bin"
    if (Test-Path -LiteralPath $kitRoot) {
        $candidate = Get-ChildItem -Path $kitRoot -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName "x64\signtool.exe" } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if ($candidate) {
            return $candidate
        }
    }

    throw "signtool.exe (x64) not found. Install the Windows 10/11 SDK or add signtool.exe to PATH."
}

function Resolve-ArtifactSigningDlib {
    param(
        [string]$ExplicitPath,
        [string]$Version
    )

    if ($ExplicitPath) {
        if (-not (Test-Path -LiteralPath $ExplicitPath)) {
            throw "Specified DlibPath not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $cacheBase = if ($env:LOCALAPPDATA) {
        Join-Path $env:LOCALAPPDATA "Gestu\artifact-signing-client"
    } else {
        Join-Path ([IO.Path]::GetTempPath()) "gestu-artifact-signing-client"
    }
    $pkgDir = Join-Path $cacheBase $Version
    $dlib = Join-Path $pkgDir "bin\x64\Azure.CodeSigning.Dlib.dll"

    if (Test-Path -LiteralPath $dlib) {
        return $dlib
    }

    New-Item -ItemType Directory -Path $pkgDir -Force | Out-Null
    $lowerVersion = $Version.ToLowerInvariant()
    $pkgUrl = "https://api.nuget.org/v3-flatcontainer/microsoft.artifactsigning.client/$lowerVersion/microsoft.artifactsigning.client.$lowerVersion.nupkg"
    $tmpZip = Join-Path ([IO.Path]::GetTempPath()) ("microsoft.artifactsigning.client.{0}.{1}.zip" -f $lowerVersion, [guid]::NewGuid().ToString("N"))

    try {
        Write-Host "Downloading Microsoft.ArtifactSigning.Client $Version from NuGet..."
        Invoke-WebRequest -Uri $pkgUrl -OutFile $tmpZip -UseBasicParsing
        Expand-Archive -Path $tmpZip -DestinationPath $pkgDir -Force
    } finally {
        Remove-Item -LiteralPath $tmpZip -Force -ErrorAction SilentlyContinue
    }

    if (-not (Test-Path -LiteralPath $dlib)) {
        throw "Downloaded Microsoft.ArtifactSigning.Client $Version, but expected '$dlib' was not found."
    }

    return $dlib
}

$resolvedFiles = @()
foreach ($file in $Files) {
    if (-not (Test-Path -LiteralPath $file)) {
        throw "Target file not found: $file"
    }
    $resolvedFiles += (Resolve-Path -LiteralPath $file).Path
}

$signTool = Resolve-SignToolPath
Write-Host "Using signtool: $signTool"

if ($VerifyOnly) {
    foreach ($file in $resolvedFiles) {
        Write-Host "Verifying Authenticode signature: $file"
        & $signTool verify /pa /v $file
        if ($LASTEXITCODE -ne 0) {
            throw "Signature verification failed for '$file' (exit code $LASTEXITCODE)."
        }
    }
    Write-Host "Verified $($resolvedFiles.Count) file(s) successfully."
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Endpoint)) {
    throw "Missing -Endpoint (or `$env:AZURE_SIGNING_ENDPOINT), e.g. 'https://eus.codesigning.azure.net/'."
}
if ([string]::IsNullOrWhiteSpace($AccountName)) {
    throw "Missing -AccountName (or `$env:AZURE_SIGNING_ACCOUNT)."
}
if ([string]::IsNullOrWhiteSpace($CertificateProfileName)) {
    throw "Missing -CertificateProfileName (or `$env:AZURE_SIGNING_CERT_PROFILE)."
}

if (-not $Endpoint.EndsWith("/")) {
    $Endpoint = "$Endpoint/"
}

$resolvedDlib = Resolve-ArtifactSigningDlib -ExplicitPath $DlibPath -Version $ClientVersion
Write-Host "Using Artifact Signing dlib: $resolvedDlib"

# Verify that the .NET runtime required by Azure.CodeSigning.Dlib.runtimeconfig.json is installed.
$runtimeConfigPath = Join-Path (Split-Path $resolvedDlib -Parent) "Azure.CodeSigning.Dlib.runtimeconfig.json"
if (Test-Path -LiteralPath $runtimeConfigPath) {
    $rtConfig = Get-Content -LiteralPath $runtimeConfigPath -Raw | ConvertFrom-Json
    $reqVersion = [version]$rtConfig.runtimeOptions.framework.version
    $dotnetCmd = Get-Command dotnet.exe -ErrorAction SilentlyContinue
    $hasRuntime = $false
    if ($dotnetCmd) {
        $runtimes = & $dotnetCmd.Source --list-runtimes 2>$null
        foreach ($line in $runtimes) {
            if ($line -match '^Microsoft\.NETCore\.App\s+(\d+\.\d+\.\d+)') {
                if ([version]$Matches[1] -ge $reqVersion) {
                    $hasRuntime = $true
                    break
                }
            }
        }
    }
    if (-not $hasRuntime) {
        throw "Microsoft.ArtifactSigning.Client $ClientVersion requires .NET $($reqVersion.Major).0 Runtime (x64). Install it with: winget install Microsoft.DotNet.Runtime.$($reqVersion.Major)"
    }
}

$metadataPath = Join-Path ([IO.Path]::GetTempPath()) ("gestu-artifact-signing-{0}.json" -f [guid]::NewGuid().ToString("N"))
$metadata = [ordered]@{
    Endpoint               = $Endpoint
    CodeSigningAccountName = $AccountName
    CertificateProfileName = $CertificateProfileName
} | ConvertTo-Json -Depth 2

try {
    [IO.File]::WriteAllText($metadataPath, $metadata, [Text.UTF8Encoding]::new($false))

    foreach ($file in $resolvedFiles) {
        Write-Host "Signing: $file"
        & $signTool sign /v /fd SHA256 /tr $TimestampUrl /td SHA256 /dlib $resolvedDlib /dmdf $metadataPath $file
        if ($LASTEXITCODE -ne 0) {
            throw "signtool sign failed for '$file' (exit code $LASTEXITCODE)."
        }

        Write-Host "Verifying: $file"
        & $signTool verify /pa /v $file
        if ($LASTEXITCODE -ne 0) {
            throw "signtool verify failed for '$file' (exit code $LASTEXITCODE)."
        }
    }
} finally {
    Remove-Item -LiteralPath $metadataPath -Force -ErrorAction SilentlyContinue
}

Write-Host ""
Write-Host "Signed and verified $($resolvedFiles.Count) file(s) with Microsoft Artifact Signing."

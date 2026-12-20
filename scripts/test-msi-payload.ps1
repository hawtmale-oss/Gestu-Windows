# Requires a staged release and its MSI. Does not run or install any payload.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Dist)

$ErrorActionPreference = "Stop"
$build = Join-Path $PSScriptRoot "build-msi.ps1"
$root = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString("N"))
$Dist = (Resolve-Path -LiteralPath $Dist).Path
$gui = Join-Path $Dist "Gestu.exe"
$cli = Join-Path $Dist "gestu-cli.exe"
$version = (Get-Item -LiteralPath $gui).VersionInfo.ProductVersion
$msi = Join-Path $Dist "Gestu-$version.msi"

function Assert-Rejected($arguments, $expected) {
    try { & $build @arguments }
    catch {
        if ($_.Exception.Message -match $expected) { return }
        throw "Expected '$expected', got '$($_.Exception.Message)'"
    }
    throw "Unexpectedly accepted $expected"
}

function Assert-MsiChangeRejected($sql, $expected) {
    # Modify only a disposable copy, keeping the filename and cabinet intact.
    $copy = Join-Path $root "Gestu-$version.msi"
    Copy-Item -LiteralPath $msi -Destination $copy -Force
    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $db = $installer.OpenDatabase($copy, 1)
        $view = $db.OpenView($sql)
        $view.Execute()
        $view.Close()
        $db.Commit()
    } finally {
        foreach ($object in @($view, $db, $installer)) {
            if ($object) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($object) }
        }
    }
    Assert-Rejected @{BinaryPath=$gui; CliPath=$cli; VerifyMsi=$copy} $expected
}

try {
    New-Item -ItemType Directory -Path $root | Out-Null
    # A bad runtime directory prevents linking even if PE validation regresses.
    Copy-Item -LiteralPath $cli -Destination "$root\Gestu.exe"
    Assert-Rejected @{BinaryPath="$root\Gestu.exe"; CliPath=$cli; LlamaDir=$root} "GUI"
    Copy-Item -LiteralPath $gui -Destination "$root\gestu-cli.exe"
    Assert-Rejected @{BinaryPath=$gui; CliPath="$root\gestu-cli.exe"; LlamaDir=$root} "console"

    Copy-Item -LiteralPath $cli -Destination $root -Force
    $file = [IO.File]::OpenWrite("$root\gestu-cli.exe")
    try {
        $pe = [BitConverter]::ToInt32([IO.File]::ReadAllBytes($cli), 0x3c)
        $file.Position = $pe + 4
        $file.Write([byte[]](0x64, 0xaa), 0, 2) # ARM64
    } finally { $file.Dispose() }
    Assert-Rejected @{BinaryPath=$gui; CliPath="$root\gestu-cli.exe"; LlamaDir=$root} "x64"

    & $build -BinaryPath $gui -CliPath $cli -VerifyMsi $msi

    Assert-MsiChangeRejected "UPDATE Property SET Value = '0.0.0' WHERE Property = 'ProductVersion'" "MSI metadata"
    # Reproduce the old order, then try removing the old product after finalization.
    foreach ($position in 1401, 6601) {
        Assert-MsiChangeRejected "UPDATE InstallExecuteSequence SET Sequence = $position WHERE Action = 'RemoveExistingProducts'" "upgrade schedule"
    }

    foreach ($name in @("Gestu.exe", "gestu-cli.exe")) {
        Copy-Item -LiteralPath $gui, $cli -Destination $root -Force
        # Change exactly one byte, retaining the filename, PE identity and length.
        $file = [IO.File]::Open("$root\$name", "Open", "ReadWrite")
        try {
            $file.Position = $file.Length - 1
            $value = $file.ReadByte()
            $file.Position--
            $file.WriteByte($value -bxor 1)
        } finally { $file.Dispose() }
        Assert-Rejected @{BinaryPath="$root\Gestu.exe"; CliPath="$root\gestu-cli.exe"; VerifyMsi=$msi} "payload.*$name"
    }
} finally {
    if ((Resolve-Path -LiteralPath $root).Path -eq $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
Write-Output "Rejected renamed, non-x64 and byte-mismatched executables, incorrect MSI metadata and unsafe upgrade schedules"

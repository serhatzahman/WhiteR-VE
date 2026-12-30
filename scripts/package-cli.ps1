# WhiteR VE - Builds whiterctl for Windows, as an archive that needs no installation.
#
# usage: powershell -ExecutionPolicy Bypass -File scripts\package-cli.ps1 [output directory]
#
# People need it on their own computer to control a cluster and to back up their files to a host.
# The program is not signed; use `signtool` with your own certificate before you hand it out.

param([string]$Out = "target\packages")

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$triple = "x86_64-pc-windows-msvc"

function Assert-Success([string]$What) {
    if ($LASTEXITCODE -ne 0) { throw "$What failed with code $LASTEXITCODE" }
}

Set-Location (Join-Path $PSScriptRoot "..")
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

# The program must not need the Visual C++ runtime, which not every computer has, and must not
# contain the directories of whoever builds it. Paths can have spaces, so the parts are separated
# by the character that Cargo expects.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$sysroot = rustc --print sysroot
Assert-Success "rustc"
$env:CARGO_ENCODED_RUSTFLAGS = @(
    "-Ctarget-feature=+crt-static",
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$sysroot=rust",
    "--remap-path-prefix=$PWD=whiter"
) -join [char]0x1f
cargo build --release --locked -p whiter-cli --target $triple
Assert-Success "cargo build"
$version = ((cargo pkgid -p whiter-cli) -split "[#@]")[-1]
Assert-Success "cargo pkgid"

$name = "whiterctl-$version-windows-x64"
$work = Join-Path ([IO.Path]::GetTempPath()) ("whiter-cli-" + [Guid]::NewGuid())
New-Item -ItemType Directory "$work\$name" | Out-Null
try {
    $cargoTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
    Copy-Item "$cargoTarget\$triple\release\whiterctl.exe" "$work\$name\whiterctl.exe"
    Copy-Item "LICENSE" "$work\$name\LICENSE.txt"
    $libraries = cargo tree --locked -p whiter-cli -e normal --target $triple --prefix none -f "{p}: {l}"
    Assert-Success "cargo tree"
    $libraries = $libraries -replace " \([A-Z]:[^)]*\)", "" -replace " \(\*\)$", ""
    $notices = @("WhiteR VE is licensed under the Apache License 2.0.", "", "---- Libraries ----", "")
    $notices += $libraries | Where-Object { $_ } | Sort-Object -Unique
    [IO.File]::WriteAllLines("$work\$name\NOTICES.txt", $notices)

    # Compress-Archive of Windows PowerShell writes paths that only Windows can unpack.
    $archive = "$Out\$name.zip"
    if (Test-Path $archive) { Remove-Item $archive }
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::Open($archive, "Create")
    try {
        foreach ($file in "whiterctl.exe", "LICENSE.txt", "NOTICES.txt") {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, "$work\$name\$file", "$name/$file", "Optimal") | Out-Null
        }
    } finally {
        $zip.Dispose()
    }
    Write-Output $archive
} finally {
    Remove-Item -Recurse -Force $work
}

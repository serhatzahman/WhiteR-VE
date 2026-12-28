# WhiteR VE - Builds the installer (.msi) of the desktop client.
#
# usage: powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1 [output directory]
#
# WiX 3.14 is downloaded once into target\wix. Nothing is installed. The installer is not signed;
# use `signtool` with your own certificate before you hand it out.

param([string]$Out = "target\packages")

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$wixUrl = "https://github.com/wixtoolset/wix3/releases/download/wix3141rtm/wix314-binaries.zip"
$wixSha256 = "6AC824E1642D6F7277D0ED7EA09411A508F6116BA6FAE0AA5F2C7DAA2FF43D31"
$triple = "x86_64-pc-windows-msvc"

function Assert-Success([string]$What) {
    if ($LASTEXITCODE -ne 0) { throw "$What failed with code $LASTEXITCODE" }
}

Set-Location (Join-Path $PSScriptRoot "..")
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

$wix = "target\wix"
if (-not (Test-Path "$wix\candle.exe")) {
    $archive = Join-Path ([IO.Path]::GetTempPath()) "whiter-wix314.zip"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri $wixUrl -OutFile $archive
    if ((Get-FileHash -Algorithm SHA256 $archive).Hash -ne $wixSha256) {
        throw "the download of WiX does not have the expected checksum"
    }
    Expand-Archive -Force $archive $wix
    Remove-Item $archive
}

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
cargo build --release --locked -p whiter-desktop --target $triple
Assert-Success "cargo build"
$version = ((cargo pkgid -p whiter-desktop) -split "[#@]")[-1]
Assert-Success "cargo pkgid"

$work = Join-Path ([IO.Path]::GetTempPath()) ("whiter-msi-" + [Guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
    $assets = "apps\desktop\assets"
    $notices = @("WhiteR VE is licensed under the Apache License 2.0.")
    foreach ($file in "fonts\PublicSans-OFL.txt", "fonts\JetBrainsMono-OFL.txt", "icons\LICENSE") {
        $notices += "", "---- $file ----", "", [IO.File]::ReadAllText("$PWD\$assets\$file")
    }
    $libraries = cargo tree --locked -p whiter-desktop -e normal --target $triple --prefix none -f "{p}: {l}"
    Assert-Success "cargo tree"
    $libraries = $libraries -replace " \([A-Z]:[^)]*\)", "" -replace " \(\*\)$", ""
    $notices += "", "---- Libraries ----", ""
    $notices += $libraries | Sort-Object -Unique
    [IO.File]::WriteAllLines("$work\notices.txt", $notices)

    $cargoTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
    & "$wix\candle.exe" -nologo -arch x64 -out "$work\" "-dVersion=$version" "-dAssets=$assets" `
        "-dNotices=$work\notices.txt" "-dProgram=$cargoTarget\$triple\release\whiter-desktop.exe" `
        "apps\desktop\packaging\whiter-desktop.wxs"
    Assert-Success "candle"
    $msi = "$Out\WhiteR-VE-$version-x64.msi"
    & "$wix\light.exe" -nologo -spdb -out $msi "$work\whiter-desktop.wixobj"
    Assert-Success "light"
    Write-Output $msi
} finally {
    Remove-Item -Recurse -Force $work
}

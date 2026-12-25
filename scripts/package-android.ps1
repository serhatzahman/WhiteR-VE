# WhiteR VE - Builds the Android client as an .apk and as an .aab.
#
# usage: powershell -ExecutionPolicy Bypass -File scripts\package-android.ps1 [output directory]
#
# Needs: a JDK (17 or newer), cargo with the targets aarch64-linux-android and
# x86_64-linux-android, and the Android SDK with its NDK (ANDROID_HOME).
#
# Android only installs what is signed. Create a key once and keep it safe, because updates have to
# be signed with the same one:
#   keytool -genkeypair -keystore whiter.jks -alias whiter -keyalg RSA -keysize 4096 -validity 10000
# Then set WHITER_ANDROID_KEYSTORE to the whole path of the file and WHITER_ANDROID_KEYSTORE_PASSWORD.
# WHITER_ANDROID_KEY (default: whiter) and WHITER_ANDROID_KEY_PASSWORD are for other keys in it.

param([string]$Out = "target\packages")

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$version = [regex]::Match([IO.File]::ReadAllText("$PWD\Cargo.toml"), '(?m)^version = "(.*?)"').Groups[1].Value
if ($env:WHITER_ANDROID_KEYSTORE) {
    $apk = "app-release.apk"
    $suffix = ""
} else {
    Write-Warning "WHITER_ANDROID_KEYSTORE is not set, so the packages are not signed."
    $apk = "app-release-unsigned.apk"
    $suffix = "-unsigned"
}

Push-Location apps\android
try {
    .\gradlew.bat testDebugUnitTest lintRelease assembleRelease bundleRelease
    if ($LASTEXITCODE -ne 0) { throw "gradle failed with code $LASTEXITCODE" }
} finally {
    Pop-Location
}

$built = "apps\android\app\build\outputs"
Copy-Item "$built\apk\release\$apk" "$Out\WhiteR-VE-$version$suffix.apk"
Copy-Item "$built\bundle\release\app-release.aab" "$Out\WhiteR-VE-$version$suffix.aab"
Get-Item "$Out\WhiteR-VE-$version$suffix.a??" | Select-Object Name, Length

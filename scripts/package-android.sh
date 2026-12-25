#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Builds the Android client as an .apk and as an .aab.
#
# usage: scripts/package-android.sh [output directory]
#
# Needs: a JDK (17 or newer), cargo with the targets aarch64-linux-android and
# x86_64-linux-android, and the Android SDK with its NDK (ANDROID_HOME).
#
# Android only installs what is signed. Create a key once and keep it safe, because updates have to
# be signed with the same one:
#   keytool -genkeypair -keystore whiter.jks -alias whiter -keyalg RSA -keysize 4096 -validity 10000
# Then set WHITER_ANDROID_KEYSTORE to the whole path of the file and WHITER_ANDROID_KEYSTORE_PASSWORD.
# WHITER_ANDROID_KEY (default: whiter) and WHITER_ANDROID_KEY_PASSWORD are for other keys in it.

cd "$(dirname "$0")/.."
out="$(realpath -m "${1:-target/packages}")"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
if [ -n "${WHITER_ANDROID_KEYSTORE:-}" ]; then
    apk=app-release.apk
    suffix=
else
    echo "WHITER_ANDROID_KEYSTORE is not set, so the packages are not signed." >&2
    apk=app-release-unsigned.apk
    suffix=-unsigned
fi

(cd apps/android && sh ./gradlew testDebugUnitTest lintRelease assembleRelease bundleRelease)

mkdir -p "${out}"
built=apps/android/app/build/outputs
install -m644 "${built}/apk/release/${apk}" "${out}/WhiteR-VE-${version}${suffix}.apk"
install -m644 "${built}/bundle/release/app-release.aab" "${out}/WhiteR-VE-${version}${suffix}.aab"
ls -l "${out}/WhiteR-VE-${version}${suffix}".a??

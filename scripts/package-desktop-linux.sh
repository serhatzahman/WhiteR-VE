#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Builds the desktop client as a .deb and as an .AppImage.
#
# usage: scripts/package-desktop-linux.sh [output directory]
#
# Both run on systems that are at least as new as the one where they are built, so releases should
# be built on the oldest one that is supported. Needs: dpkg-dev squashfs-tools curl

runtime_version=20251108
runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

cd "$(dirname "$0")/.."
out="$(realpath -m "${1:-target/packages}")"
target="${CARGO_TARGET_DIR:-target}"
packaging=apps/desktop/packaging
if [ "$(uname -m)" != x86_64 ]; then
    echo "Only x86_64 is supported." >&2
    exit 1
fi
for tool in dpkg-deb dpkg-shlibdeps mksquashfs curl; do
    command -v "${tool}" > /dev/null || { echo "${tool} is missing." >&2; exit 1; }
done

# Leaves the directories of whoever builds it out of the program.
separator=$'\x1f'
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-${HOME}/.cargo}=cargo"
CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=$(rustc --print sysroot)=rust"
CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=${PWD}=whiter"
export CARGO_ENCODED_RUSTFLAGS
cargo build --release --locked -p whiter-desktop
version="$(cargo pkgid -p whiter-desktop | sed 's/.*[#@]//')"
work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT
mkdir -p "${out}"

# What both have in common.
tree="${work}/deb"
install -Dm755 "${target}/release/whiter-desktop" "${tree}/usr/bin/whiter-desktop"
install -Dm644 "${packaging}/whiter-desktop.desktop" \
    "${tree}/usr/share/applications/whiter-desktop.desktop"
install -Dm644 apps/desktop/assets/brand/whiter.png \
    "${tree}/usr/share/icons/hicolor/256x256/apps/whiter-desktop.png"
notices="${tree}/usr/share/doc/whiter-desktop/copyright"
mkdir -p "$(dirname "${notices}")"
{
    echo "WhiteR VE is licensed under the Apache License 2.0."
    for file in fonts/PublicSans-OFL.txt fonts/JetBrainsMono-OFL.txt icons/LICENSE; do
        printf '\n---- %s ----\n\n' "${file}"
        cat "apps/desktop/assets/${file}"
    done
    printf '\n---- Libraries ----\n\n'
    cargo tree --locked -p whiter-desktop -e normal --prefix none -f '{p}: {l}' \
        | sed 's/ (\/[^)]*)//; s/ (\*)$//' | sort -u
} > "${notices}"
chmod 644 "${notices}"

# The libraries for windows and graphics are opened while the program runs, so that no tool can
# find them.
mkdir -p "${work}/debian" "${tree}/DEBIAN"
touch "${work}/debian/control"
linked="$(cd "${work}" && dpkg-shlibdeps -O "${tree}/usr/bin/whiter-desktop" 2> /dev/null \
    | sed -n 's/^shlibs:Depends=//p')"
cat > "${tree}/DEBIAN/control" <<EOF
Package: whiter-desktop
Version: ${version}
Architecture: amd64
Maintainer: WhiteR VE Team <packages@whiter.invalid>
Section: admin
Priority: optional
Installed-Size: $(du -sk "${tree}/usr" | cut -f1)
Depends: ${linked}, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libwayland-client0, libvulkan1 | libegl1
Recommends: mesa-vulkan-drivers, xdg-desktop-portal, gnome-keyring | org.freedesktop.secrets
Description: Desktop client of WhiteR VE
 Manages virtual machines, containers, networks, backups, and the hosts of a
 WhiteR VE cluster. A native program without a web view.
EOF
deb="${out}/whiter-desktop_${version}_amd64.deb"
dpkg-deb --root-owner-group --build -Zxz "${tree}" "${deb}" > /dev/null

# An AppImage is a program that mounts the file system behind it, and then starts AppRun.
app="${work}/app"
mkdir -p "${app}"
cp -r "${tree}/usr" "${app}/usr"
ln -s usr/bin/whiter-desktop "${app}/AppRun"
ln -s usr/share/applications/whiter-desktop.desktop "${app}/whiter-desktop.desktop"
ln -s usr/share/icons/hicolor/256x256/apps/whiter-desktop.png "${app}/whiter-desktop.png"
ln -s whiter-desktop.png "${app}/.DirIcon"
releases=https://github.com/AppImage/type2-runtime/releases/download
curl -fsSL --proto '=https' -o "${work}/runtime" "${releases}/${runtime_version}/runtime-x86_64"
echo "${runtime_sha256}  ${work}/runtime" | sha256sum --check --quiet
mksquashfs "${app}" "${work}/content" -root-owned -noappend -no-progress -quiet -comp zstd
image="${out}/WhiteR-VE-${version}-x86_64.AppImage"
cat "${work}/runtime" "${work}/content" > "${image}"
chmod 755 "${image}"

echo "${deb}"
echo "${image}"

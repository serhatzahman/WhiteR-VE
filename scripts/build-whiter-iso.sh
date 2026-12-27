#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Builds the ISO that installs WhiteR VE on Debian 13 (Trixie).
#
# usage: sudo scripts/build-whiter-iso.sh [output directory]
#
# The package for hosts and the installer have to be built before with scripts/package-server.sh, as
# an ordinary user and on a system whose glibc is not newer than that of Debian 13 (2.41), such as
# Ubuntu 24.04.
#
# Runs on Debian and Ubuntu and needs root, the internet, about 12 GB of space, and: debootstrap
# curl binutils. Debian's live-build runs in a Debian 13 of its own, so that the result does not
# depend on this system.
#
# Environment:
#   WHITER_DEB        the package (default: the one in the output directory)
#   WHITER_BIN_DIR    where whiter-installer is (default: target/release)
#   WHITER_APT_DIR    directory with whiter-ve.gpg and whiter-ve.sources from
#                     scripts/package-repository.sh, if new hosts shall update WhiteR VE from there
#   WHITER_WORK_DIR   where to work (default: a temporary directory). Kept if given, which makes
#                     the next build faster.
#   DEBIAN_MIRROR     (default: http://deb.debian.org/debian, whose packages are signed)

suite=trixie
newest_glibc=2.41
tailscale_key_url=https://pkgs.tailscale.com/stable/debian/trixie.noarmor.gpg
tailscale_key_sha256=3e03dacf222698c60b8e2f990b809ca1b3e104de127767864284e6c228f1fb39

cd "$(dirname "$0")/.."
source_dir="${PWD}"
out="$(realpath -m "${1:-target/packages}")"
bin_dir="$(realpath -m "${WHITER_BIN_DIR:-target/release}")"
mirror="${DEBIAN_MIRROR:-http://deb.debian.org/debian}"
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
iso="${out}/whiter-ve-${version}-amd64.iso"
deb="$(realpath -m "${WHITER_DEB:-${out}/whiter-ve_${version}_amd64.deb}")"
installer="${bin_dir}/whiter-installer"

fail() {
    echo "$*" >&2
    exit 1
}
[ "$(id -u)" = 0 ] || fail "This has to run as root."
[ "$(uname -m)" = x86_64 ] || fail "Only x86_64 is supported."
for tool in debootstrap curl dpkg-deb objdump; do
    command -v "${tool}" > /dev/null || fail "${tool} is missing."
done
for file in "${deb}" "${installer}"; do
    [ -f "${file}" ] || fail "${file} is missing. Run scripts/package-server.sh before."
done
[ "$(dpkg-deb --field "${deb}" Version)" = "${version}" ] || fail "${deb} is not version ${version}."
for needed in \
    "$(objdump -T "${installer}" | grep -oE 'GLIBC_[0-9.]+' | sed 's/GLIBC_//' | sort -Vu | tail -1)" \
    "$(dpkg-deb --field "${deb}" Depends | sed -n 's/.*libc6 (>= \([0-9.]*\)).*/\1/p')"; do
    if [ "$(printf '%s\n' "${needed}" "${newest_glibc}" | sort -V | tail -1)" != "${newest_glibc}" ]; then
        fail "This needs glibc ${needed}, but Debian 13 has ${newest_glibc}. Build it on an older system."
    fi
done
if [ -n "${WHITER_APT_DIR:-}" ]; then
    apt_dir="$(realpath "${WHITER_APT_DIR}")"
    for file in whiter-ve.gpg whiter-ve.sources; do
        [ -f "${apt_dir}/${file}" ] || fail "${apt_dir}/${file} is missing."
    done
fi

if [ -n "${WHITER_WORK_DIR:-}" ]; then
    work="$(realpath -m "${WHITER_WORK_DIR}")"
    mkdir -p "${work}"
else
    work="$(mktemp -d)"
    trap 'rm -rf -- "${work:?}"' EXIT
fi
builder="${work}/builder"
image="${builder}/image"

if [ ! -e "${builder}/.complete" ]; then
    echo "== Preparing a Debian for the build"
    rm -rf -- "${builder:?}"
    keyring=/usr/share/keyrings/debian-archive-keyring.gpg
    [ -e "${keyring}" ] || fail "The package debian-archive-keyring is missing."
    debootstrap --variant=minbase --keyring="${keyring}" \
        --include=ca-certificates,live-build "${suite}" "${builder}" "${mirror}"
    touch "${builder}/.complete"
fi

echo "== Collecting the parts"
# What was built is made again, and only downloads are kept.
rm -rf -- "${image:?}/config" "${image:?}/auto"
mkdir -p "${image}/config"/{package-lists,hooks/normal,bootloaders/grub-pc} \
    "${image}/config/includes.chroot_after_packages"
cat > "${image}/configure" << END
#!/bin/sh
set -e
cd /image
lb clean
lb config noauto \\
    --distribution ${suite} --architecture amd64 \\
    --archive-areas "main contrib non-free-firmware" \\
    --mirror-bootstrap "${mirror}" --mirror-chroot "${mirror}" \\
    --mirror-binary http://deb.debian.org/debian \\
    --security true --updates true \\
    --apt-recommends false --debian-installer none \\
    --firmware-chroot false --firmware-binary false \\
    --linux-packages "linux-image linux-headers" \\
    --initramfs live-boot --initsystem systemd \\
    --bootloaders "grub-pc grub-efi" --uefi-secure-boot disable \\
    --binary-images iso-hybrid --memtest none --checksums sha256 \\
    --chroot-squashfs-compression-type zstd \\
    --iso-application "WhiteR VE" --iso-publisher "WhiteR VE" --iso-volume WHITER_VE \\
    --image-name whiter-ve --source false --zsync false
cp /image/live.list config/package-lists/live.list.chroot
lb build
END
chmod +x "${image}/configure"
cp scripts/iso/packages.list "${image}/config/package-lists/whiter.list.chroot"
cp scripts/iso/live.list "${image}/live.list"
cp scripts/iso/hooks/*.hook.chroot "${image}/config/hooks/normal/"
cp scripts/iso/grub.cfg "${image}/config/bootloaders/grub-pc/grub.cfg"

root="${image}/config/includes.chroot_after_packages"
units="${root}/etc/systemd/system"
# The hook installs it, and it does not stay.
install -Dm644 "${deb}" "${root}/var/tmp/whiter-ve.deb"
if [ -n "${apt_dir:-}" ]; then
    install -Dm644 "${apt_dir}/whiter-ve.gpg" "${root}/usr/share/keyrings/whiter-ve.gpg"
    install -Dm644 "${apt_dir}/whiter-ve.sources" "${root}/etc/apt/sources.list.d/whiter-ve.sources"
fi
install -Dm755 "${installer}" "${root}/usr/local/sbin/whiter-installer"
for unit in scripts/iso/system/*.service scripts/iso/live/*.service; do
    install -Dm644 "${unit}" "${units}/$(basename "${unit}")"
done
install -Dm644 scripts/iso/live/getty.conf "${units}/getty@.service.d/whiter-live.conf"
install -Dm644 scripts/iso/live/getty.conf "${units}/serial-getty@.service.d/whiter-live.conf"
# A file with the name of one above would replace it.
for unit in getty@tty1 serial-getty@ttyS0; do
    install -Dm644 scripts/iso/live/first-getty.conf "${units}/${unit}.service.d/whiter-first.conf"
done
install -Dm644 scripts/iso/system/networkd.conf "${root}/etc/systemd/networkd.conf.d/whiter.conf"
install -Dm644 scripts/iso/system/resolved.conf "${root}/etc/systemd/resolved.conf.d/whiter.conf"
install -Dm644 scripts/iso/system/wait-online.conf \
    "${units}/systemd-networkd-wait-online.service.d/whiter.conf"
key="${root}/usr/share/keyrings/tailscale-archive-keyring.gpg"
mkdir -p "$(dirname "${key}")"
curl -fsSL "${tailscale_key_url}" -o "${key}"
echo "${tailscale_key_sha256}  ${key}" | sha256sum --check --quiet

echo "== Building the image"
# The mounts exist only in here and disappear with it, even after an error.
unshare --mount --propagation private bash -euo pipefail -c '
    builder="$1"
    cp --dereference /etc/resolv.conf "${builder}/etc/resolv.conf"
    mount --bind /dev "${builder}/dev"
    mount --bind /dev/pts "${builder}/dev/pts"
    mount -t proc proc "${builder}/proc"
    mount -t sysfs sysfs "${builder}/sys"
    exec chroot "${builder}" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root \
        LC_ALL=C.UTF-8 /image/configure
' build "${builder}"

mkdir -p "${out}"
mv "${image}"/whiter-ve-amd64.hybrid.iso "${iso}"
(cd "${out}" && sha256sum "$(basename "${iso}")" > "$(basename "${iso}").sha256")
if [ -n "${SUDO_UID:-}" ]; then
    chown "${SUDO_UID}:${SUDO_GID:-${SUDO_UID}}" "${out}" "${iso}" "${iso}.sha256"
fi
cd "${source_dir}"
ls -lh "${iso}"

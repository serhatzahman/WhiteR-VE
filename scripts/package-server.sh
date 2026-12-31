#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Builds the package for hosts: whiterd, whiterctl, whiter-mcp, and their services.
#
# usage: scripts/package-server.sh [output directory]
#
# Also builds the installer, which `scripts/build-whiter-iso.sh` needs together with the package.
# The programs run on systems that are at least as new as the one where they are built. Ubuntu 24.04
# is old enough for Debian 13. Needs: dpkg-dev
#
# Environment:
#   WHITER_BIN_DIR   where the programs are, if they have been built already

cd "$(dirname "$0")/.."
out="$(realpath -m "${1:-target/packages}")"
programs=(whiterd whiterctl whiter-mcp)
if [ "$(uname -m)" != x86_64 ]; then
    echo "Only x86_64 is supported." >&2
    exit 1
fi
for tool in dpkg-deb dpkg-shlibdeps; do
    command -v "${tool}" > /dev/null || { echo "${tool} is missing." >&2; exit 1; }
done

if [ -n "${WHITER_BIN_DIR:-}" ]; then
    bin_dir="$(realpath "${WHITER_BIN_DIR}")"
else
    # Leaves the directories of whoever builds it out of the programs.
    separator=$'\x1f'
    CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-${HOME}/.cargo}=cargo"
    CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=$(rustc --print sysroot)=rust"
    CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=${PWD}=whiter"
    export CARGO_ENCODED_RUSTFLAGS
    cargo build --release --locked -p whiter-daemon -p whiter-cli -p whiter-mcp -p whiter-installer
    bin_dir="$(realpath "${CARGO_TARGET_DIR:-target}/release")"
fi
version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
work="$(mktemp -d)"
trap 'rm -rf -- "${work:?}"' EXIT
mkdir -p "${out}"

tree="${work}/deb"
for program in "${programs[@]}"; do
    install -Dm755 "${bin_dir}/${program}" "${tree}/usr/bin/${program}"
done
for unit in scripts/systemd/*; do
    install -Dm644 "${unit}" "${tree}/usr/lib/systemd/system/$(basename "${unit}")"
done
install -Dm755 scripts/server/zz-whiter "${tree}/etc/initramfs/post-update.d/zz-whiter"
notices="${tree}/usr/share/doc/whiter-ve/copyright"
mkdir -p "$(dirname "${notices}")"
{
    cat LICENSE
    printf '\n---- Libraries ----\n\n'
    cargo tree --locked -p whiter-daemon -p whiter-cli -p whiter-mcp -e normal --prefix none \
        -f '{p}: {l}' | sed 's/ (\/[^)]*)//; s/ (\*)$//' | sed '/^$/d' | sort -u
    printf '\n---- Parts of the web interface ----\n'
    find crates/whiter-web/assets \( -iname '*license*' -o -name 'OFL.txt' -o -name AUTHORS \) -type f \
        | LC_ALL=C sort | while read -r file; do
        printf '\n-- %s\n\n' "${file#crates/whiter-web/assets/}"
        cat "${file}"
    done
} > "${notices}"
chmod 644 "${notices}"

mkdir -p "${work}/debian" "${tree}/DEBIAN"
touch "${work}/debian/control"
linked="$(cd "${work}" && dpkg-shlibdeps -O "${programs[@]/#/${tree}/usr/bin/}" 2> /dev/null \
    | sed -n 's/^shlibs:Depends=//p')"
cat > "${tree}/DEBIAN/control" << END
Package: whiter-ve
Version: ${version}
Architecture: amd64
Maintainer: WhiteR VE Team <packages@whiter.invalid>
Section: admin
Priority: optional
Installed-Size: $(du -sk "${tree}/usr" | cut -f1)
Depends: ${linked}, ca-certificates, iproute2, kmod, nftables, qemu-utils, systemd
Recommends: qemu-system-x86, ovmf, swtpm, lxc, lxcfs, uidmap, podman, crun, zfsutils-linux, lvm2, thin-provisioning-tools, wireguard-tools, smartmontools, nvme-cli, nfs-common, cifs-utils, open-iscsi, virtiofsd
Suggests: samba, nut-server, ceph-common, fio, iperf3, ipmitool
Description: Host of WhiteR VE
 Runs virtual machines, containers, and stacks on this computer, alone or in a
 cluster with others. Contains the daemon whiterd, the command line program
 whiterctl, and whiter-mcp for language models. An update restarts the daemon,
 while all workloads keep running.
END
echo /etc/initramfs/post-update.d/zz-whiter > "${tree}/DEBIAN/conffiles"
for script in preinst postinst prerm postrm; do
    install -m755 "scripts/server/${script}" "${tree}/DEBIAN/${script}"
done
deb="${out}/whiter-ve_${version}_amd64.deb"
dpkg-deb --root-owner-group --build -Zxz "${tree}" "${deb}" > /dev/null
echo "${deb}"

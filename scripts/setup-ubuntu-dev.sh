#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE — Ubuntu 24.04 LTS Development & Hypervisor Test Environment Setup
# Can be run again at any time.

packages=(
    build-essential pkg-config libssl-dev
    qemu-system-x86 qemu-utils ovmf swtpm
    zfsutils-linux nftables iproute2 wireguard-tools fio iperf3
    # Containers and stacks
    lxc lxcfs apparmor uidmap podman crun conmon netavark aardvark-dns zstd xz-utils
    # Hardware sensors, power control, and updates of boot environments
    smartmontools ipmitool systemd-container
)
sudo apt-get update
sudo apt-get install -y "${packages[@]}"

if [ -e /dev/kvm ]; then
    sudo usermod -aG kvm "${USER}"
    echo "KVM device detected; added ${USER} to kvm group."
else
    echo "Warning: /dev/kvm not found. Enable nested virtualization or BIOS VT-x/AMD-V."
fi

# User ids that whiterd (running as root) gives to containers: 4096 ranges of 65536.
ids="root:1000000000:268435456"
for file in /etc/subuid /etc/subgid; do
    grep -qxF "${ids}" "${file}" || echo "${ids}" | sudo tee -a "${file}" > /dev/null
done

# Every running container and stack occupies one network block device.
echo "options nbd nbds_max=256" | sudo tee /etc/modprobe.d/whiter-nbd.conf > /dev/null
echo "nbd" | sudo tee /etc/modules-load.d/whiter-nbd.conf > /dev/null
if [ ! -e /sys/block/nbd0 ]; then
    sudo modprobe nbd
elif [ ! -e /sys/block/nbd255 ]; then
    echo "Note: restart to get more than $(ls -d /sys/block/nbd* | wc -l) running containers."
fi

command -v tailscale > /dev/null || echo "Note: to join tailnets, install Tailscale: https://tailscale.com/download/linux"
echo "Ubuntu dev environment ready. Run: cargo test --workspace"

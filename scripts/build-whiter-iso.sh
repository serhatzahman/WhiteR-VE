#!/usr/bin/env bash
set -euo pipefail

# WhiteR OS Bare-Metal Installer ISO Builder — Debian 13 (Trixie)
# Uses debootstrap + live-build to produce a minimal Debian 13 ISO with ZFS root,
# KVM/QEMU, LXC, nftables, whiterd, whiterctl, and optional Tailscale pre-wired.

DEBIAN_SUITE="trixie"
DEBIAN_MIRROR="${DEBIAN_MIRROR:-https://deb.debian.org/debian}"
OUT_ISO="${1:-whiter-os-debian13-trixie-amd64.iso}"

echo "Building WhiteR OS Bare-Metal ISO (Debian 13 / ${DEBIAN_SUITE}) -> ${OUT_ISO}"
echo "Mirror: ${DEBIAN_MIRROR}"
echo "Included stack: Debian 13 kernel, zfsutils-linux, qemu-system-x86, lxc, nftables, whiterd, whiterctl, tailscaled"

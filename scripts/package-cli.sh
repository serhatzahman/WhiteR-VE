#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Builds whiterctl for the computers of people, as an archive that needs no installation.
#
# usage: scripts/package-cli.sh [output directory]
#
# People need it on their own computer to control a cluster and to back up their files to a host.
# The program is linked against musl and carries everything it needs, so that it runs on every
# Linux, old or new. Needs: musl-tools and `rustup target add x86_64-unknown-linux-musl`

triple=x86_64-unknown-linux-musl
cd "$(dirname "$0")/.."
out="$(realpath -m "${1:-target/packages}")"
target="${CARGO_TARGET_DIR:-target}"
if [ "$(uname -m)" != x86_64 ]; then
    echo "Only x86_64 is supported." >&2
    exit 1
fi
command -v musl-gcc > /dev/null || { echo "musl-gcc is missing." >&2; exit 1; }

# Leaves the directories of whoever builds it out of the program.
separator=$'\x1f'
CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-${HOME}/.cargo}=cargo"
CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=$(rustc --print sysroot)=rust"
CARGO_ENCODED_RUSTFLAGS+="${separator}--remap-path-prefix=${PWD}=whiter"
export CARGO_ENCODED_RUSTFLAGS
cargo build --release --locked -p whiter-cli --target "${triple}"
version="$(cargo pkgid -p whiter-cli | sed 's/.*[#@]//')"
work="$(mktemp -d)"
trap 'rm -rf -- "${work:?}"' EXIT
mkdir -p "${out}"

name="whiterctl-${version}-linux-x86_64"
tree="${work}/${name}"
install -Dm755 "${target}/${triple}/release/whiterctl" "${tree}/whiterctl"
install -Dm644 LICENSE "${tree}/LICENSE"
{
    echo "WhiteR VE is licensed under the Apache License 2.0."
    printf '\n---- Libraries ----\n\n'
    cargo tree --locked -p whiter-cli -e normal --target "${triple}" --prefix none -f '{p}: {l}' \
        | sed 's/ (\/[^)]*)//; s/ (\*)$//' | sed '/^$/d' | sort -u
} > "${tree}/NOTICES.txt"
chmod 644 "${tree}/NOTICES.txt"

archive="${out}/${name}.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner -C "${work}" -czf "${archive}" "${name}"
echo "${archive}"

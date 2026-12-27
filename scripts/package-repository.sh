#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Makes a signed directory from which `apt` installs and updates WhiteR VE.
#
# usage: WHITER_APT_KEY=<key> scripts/package-repository.sh <directory> [package.deb...]
#
# Adds the packages to the ones that are there already, and signs the list of all. The directory can
# then be copied to any web server as it is. Whoever has the private key can install anything on
# every host that uses the directory, so it stays with the person who makes the releases:
#
#   gpg --quick-generate-key "WhiteR VE packages" ed25519 sign 3y
#
# Environment:
#   WHITER_APT_KEY   fingerprint or name of the key in the keyring of gpg
#   WHITER_APT_URL   address where the directory will be, for the file that hosts need
#
# Needs: apt-utils gpg

[ $# -ge 1 ] || { sed -n '4,20s/^# \{0,1\}//p' "$0"; exit 1; }
: "${WHITER_APT_KEY:?The key that signs is missing.}"
url="${WHITER_APT_URL:-https://packages.example.com/whiter-ve}"
for tool in apt-ftparchive dpkg-deb gpg; do
    command -v "${tool}" > /dev/null || { echo "${tool} is missing." >&2; exit 1; }
done
root="$(realpath -m "$1")"
shift

pool="${root}/pool/main"
index="${root}/dists/stable/main/binary-amd64"
mkdir -p "${pool}" "${index}"
for package in "$@"; do
    dpkg-deb --field "${package}" Package Version > /dev/null
    install -m644 "${package}" "${pool}/$(basename "${package}")"
done

cd "${root}"
apt-ftparchive packages pool/main > "${index}/Packages"
gzip -9 --no-name --keep --force "${index}/Packages"
release="$(mktemp)"
trap 'rm -f -- "${release}"' EXIT
apt-ftparchive \
    -o APT::FTPArchive::Release::Origin="WhiteR VE" \
    -o APT::FTPArchive::Release::Label="WhiteR VE" \
    -o APT::FTPArchive::Release::Suite=stable \
    -o APT::FTPArchive::Release::Codename=stable \
    -o APT::FTPArchive::Release::Architectures=amd64 \
    -o APT::FTPArchive::Release::Components=main \
    release dists/stable > "${release}"
install -m644 "${release}" dists/stable/Release
gpg --batch --yes --local-user "${WHITER_APT_KEY}" --clearsign \
    --output dists/stable/InRelease dists/stable/Release
gpg --batch --yes --local-user "${WHITER_APT_KEY}" --armor --detach-sign \
    --output dists/stable/Release.gpg dists/stable/Release
gpg --batch --yes --export "${WHITER_APT_KEY}" > whiter-ve.gpg
cat > whiter-ve.sources << END
Types: deb
URIs: ${url}
Suites: stable
Components: main
Architectures: amd64
Signed-By: /usr/share/keyrings/whiter-ve.gpg
END
chmod 644 whiter-ve.gpg whiter-ve.sources dists/stable/InRelease dists/stable/Release.gpg

cat << END
The directory ${root} is ready. Every host needs these two files once:
  whiter-ve.gpg      as /usr/share/keyrings/whiter-ve.gpg
  whiter-ve.sources  as /etc/apt/sources.list.d/whiter-ve.sources
From then on, \`apt update && apt upgrade\` also updates WhiteR VE.
END

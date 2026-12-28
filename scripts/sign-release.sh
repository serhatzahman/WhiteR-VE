#!/usr/bin/env bash
set -euo pipefail

# WhiteR VE - Signs files of a release, so that hosts can update themselves with them.
#
# usage: scripts/sign-release.sh <file>...
#
# Writes <file>.sha256 and <file>.sha256.sig next to each file. Hosts accept only packages with
# both, signed with the key whose public part is in crates/whiter-api/src/update.rs.
#
# Environment:
#   WHITER_RELEASE_KEY   private Ed25519 key as PEM, which must never become part of the repository

key="${WHITER_RELEASE_KEY:?has to name the private key}"
[ $# -gt 0 ] || { echo "usage: $0 <file>..." >&2; exit 1; }
for file in "$@"; do
    (cd "$(dirname "${file}")" && sha256sum --text "$(basename "${file}")") > "${file}.sha256"
    openssl pkeyutl -sign -rawin -inkey "${key}" -in "${file}.sha256" -out "${file}.sha256.sig"
    echo "${file}.sha256.sig"
done

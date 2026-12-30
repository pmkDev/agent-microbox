#!/bin/sh
# Writes the install.sh of the release of $TAG (ticket #143): install/install.sh with the version,
# the SHA-256 of the program and of its signature, and Sigstore's keys filled in. Beside it goes
# install/install.ps1 for Windows (ticket #145) as it is: it starts the install.sh of the newest
# release, so there is nothing to fill in.
#
# Usage: install-script.sh <dir>, from the repository's root. <dir> holds microbox and
# microbox.sigstore.json, and gets install.sh and install.ps1.
set -eu

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <dir>" >&2
  exit 2
fi
dir="$1"
: "${TAG:?}"
template=install/install.sh
# The same file that microbox checks stored images with.
trusted_root=crates/microbox/src/image/sigstore-trusted-root.json

# -z: a tag of several lines is no tag.
if ! printf '%s' "$TAG" | grep -Ezqx 'v[0-9]+\.[0-9]+\.[0-9]+'; then
  echo "$0: '$TAG' is not of the form vX.Y.Z" >&2
  exit 1
fi
sha256() {
  test -s "$1"
  sha256sum "$1" | cut -d' ' -f1
}
microbox="$(sha256 "$dir/microbox")"
signature="$(sha256 "$dir/microbox.sigstore.json")"
jq -e .certificateAuthorities "$trusted_root" > /dev/null

sed -e "s/@VERSION@/${TAG#v}/" \
  -e "s/@MICROBOX_SHA256@/$microbox/" \
  -e "s/@SIGNATURE_SHA256@/$signature/" \
  -e "/^@TRUSTED_ROOT@\$/{
r $trusted_root
d
}" "$template" > "$dir/install.sh"

if grep -n '@[A-Z0-9_]*@' "$dir/install.sh" >&2; then
  echo "$0: $template has a gap that nothing fills" >&2
  exit 1
fi

cp install/install.ps1 "$dir/install.ps1"

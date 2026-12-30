#!/bin/sh
# The SHA-256 of the runtime and of cosign in install/install.sh (images/README.md, Updating
# versions). Raise a version there first, then run this from anywhere:
#
#   install/checksums.sh update   writes the checksums and the name of the runtime's library
#   install/checksums.sh check    fails when they are not the ones of the pinned versions
#
# Each file is downloaded, compared with the list of checksums that its maker publishes beside
# it, and only then written down. Needs curl and tar.
set -eu

script="$(dirname "$0")/install.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

pin() { sed -n "s/^$1=\"\(.*\)\"\$/\1/p" "$script"; }

# checked <address of the release> <file> <the maker's list>: downloads the file and prints its
# SHA-256.
checked() {
  for file in "$2" "$3"; do
    curl --fail --silent --show-error --location --retry 3 --output "$work/$file" "$1/$file"
  done
  sum="$(sha256sum < "$work/$2")"
  sum="${sum%% *}"
  if ! grep -Eqx "$sum +\*?$2" "$work/$3"; then
    echo "$0: $1/$3 does not list $2 with the SHA-256 $sum" >&2
    return 1
  fi
  echo "$sum"
}

# pinned <name> <value>: writes the value into the script, or compares it with what is there.
pinned() {
  if [ "$mode" = update ]; then
    sed -i "s/^$1=\".*\"\$/$1=\"$2\"/" "$script"
  fi
  if [ "$(pin "$1")" != "$2" ]; then
    echo "$0: $1 in $script must be \"$2\". Run \`install/checksums.sh update\`." >&2
    exit 1
  fi
  echo "$1=\"$2\""
}

case "$#:${1:-}" in
  1:update | 1:check) mode="$1" ;;
  *)
    echo "usage: $0 update | check" >&2
    exit 2
    ;;
esac

archive=microsandbox-linux-x86_64.tar.gz
sum="$(checked "https://github.com/superradcompany/microsandbox/releases/download/v$(pin runtime_version)" \
  "$archive" checksums.sha256)"
pinned runtime_sha256 "$sum"
# `msb` and the library that it loads, nothing else: a new file is a question for a person.
files="$(tar -tzf "$work/$archive" | sed 's|^\./||; /^$/d' | sort)"
library="$(echo "$files" | sed -n 's/^\(libkrunfw\.so\.[0-9.]*\)$/\1/p')"
if [ "$files" != "$(printf '%s\nmsb' "$library")" ]; then
  echo "$0: $archive does not hold msb and one libkrunfw, but:" >&2
  echo "$files" >&2
  exit 1
fi
pinned runtime_library "$library"

sum="$(checked "https://github.com/sigstore/cosign/releases/download/$(pin cosign_version)" \
  cosign-linux-amd64 cosign_checksums.txt)"
pinned cosign_sha256 "$sum"

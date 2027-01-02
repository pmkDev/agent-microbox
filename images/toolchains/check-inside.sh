#!/usr/bin/env bash
# The part of check.sh that runs in microbox-base as the user `agent`, without a network, with the
# bundle at its place, its smoke.sh at /smoke.sh and its project at /project.
#
# Usage: check-inside.sh <directory of the bundle> <version>
set -euo pipefail

home="$1" version="$2"

# Every program and library finds what it loads, and only glibc's are the image's.
command -v ldd > /dev/null
# shellcheck disable=SC2016 # expanded by the inner shell
find "$home" -type f \( -perm /111 -o -name '*.so*' \) -print0 \
    | xargs -0 -n 1 sh -c 'ldd "$1" 2> /dev/null || true' ldd > /tmp/loaded
grep -q ' => ' /tmp/loaded
glibc='(ld-linux-x86-64|lib(c|m|mvec|dl|pthread|rt|util|resolv|anl))[.]so[.][0-9]+'
if awk -v home="$home/" '/not found/ || ($2 == "=>" && index($3, home) != 1) { print $1, $2, $3 }' \
    /tmp/loaded | sort -u | grep -vE "^$glibc => /[^ ]*/$glibc\$"; then
    echo "these libraries are not in the bundle" >&2
    exit 1
fi

export PATH="$home/bin:$PATH"
# As the box's profile for toolchains does.
# shellcheck disable=SC1091 # only some bundles have the file
[ ! -f "$home/etc/microbox-env.sh" ] || . "$home/etc/microbox-env.sh"
sh /smoke.sh "$version"
cp -R /project /tmp/project
cd /tmp/project
./test.sh

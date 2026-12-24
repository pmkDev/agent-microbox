#!/usr/bin/env bash
# Moves the Python of the official image from /usr/local to its directory in the box, so that it
# needs nothing of the box's image but glibc. Runs in the build stage of the Dockerfile.
#
# Usage: relocate.sh <directory in the box>
set -euo pipefail
# shellcheck source=images/toolchains/debian.sh
. "$(dirname "$0")/debian.sh"

home="$1"
mkdir -p "$home"
cp -a /usr/local/bin /usr/local/include /usr/local/lib "$home/"
# The slim image has no Tk; without this file `import tkinter` says so plainly.
rm -f "$home"/lib/python3.*/lib-dynload/_tkinter.*.so

# Scripts (pip) and build settings name the old directory.
grep -rlIZ /usr/local "$home/bin" "$home/lib/pkgconfig" \
    "$home"/lib/python3.*/_sysconfigdata_*.py "$home"/lib/python3.*/config-* \
    | xargs -0 sed -i "s|/usr/local|$home|g"

bring_libraries "$home" "$home/lib" "$home/bin" "$home/lib"

# The agent cannot write into the bundle, so the compiled files have to be there already.
"$home/bin/python3" -m compileall -q -j 0 --invalidation-mode unchecked-hash "$home"/lib/python3.*

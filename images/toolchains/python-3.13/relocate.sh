#!/usr/bin/env bash
# Moves the Python of the official image from /usr/local to its directory in the box, so that it
# needs nothing of the box's image but glibc. Runs in the build stage of the Dockerfile.
#
# Usage: relocate.sh <directory in the box>
set -euo pipefail

home="$1"
mkdir -p "$home/etc" "$home/var/lib/dpkg/status.d"
cp -a /usr/local/bin /usr/local/include /usr/local/lib "$home/"
# The slim image has no Tk; without this file `import tkinter` says so plainly.
rm -f "$home"/lib/python3.*/lib-dynload/_tkinter.*.so

# Scripts (pip) and build settings name the old directory.
grep -rlIZ /usr/local "$home/bin" "$home/lib/pkgconfig" \
    "$home"/lib/python3.*/_sysconfigdata_*.py "$home"/lib/python3.*/config-* \
    | xargs -0 sed -i "s|/usr/local|$home|g"

# Every program and library with dynamic links.
elf=()
while IFS= read -r -d '' file; do
    if patchelf --print-needed "$file" > /dev/null 2>&1; then elf+=("$file"); fi
done < <(find "$home/bin" "$home/lib" -type f \( -path "$home/bin/*" -o -name '*.so*' \) -print0)

# The Debian libraries they need, except glibc, go into the bundle. So does what Debian says
# about each package: its licence, and its version where scanners and SBOM tools look for it.
ldd "${elf[@]}" > /tmp/ldd
if grep 'not found' /tmp/ldd; then exit 1; fi
while IFS= read -r library; do
    real="$(realpath "$library")"
    package="$(dpkg -S "$real" | cut -d: -f1)"
    if [ "$package" = libc6 ]; then continue; fi
    cp "$real" "$home/lib/$(basename "$library")"
    elf+=("$home/lib/$(basename "$library")")
    dpkg-query --status "$package" > "$home/var/lib/dpkg/status.d/$package"
    install -D -m 0644 "/usr/share/doc/$package/copyright" "$home/share/doc/$package/copyright"
done < <(awk '$2 == "=>" && $3 ~ /^\// && $3 !~ /^\/(usr\/local|opt)\// { print $3 }' /tmp/ldd | sort -u)
cp -L /etc/os-release "$home/etc/os-release"

for file in "${elf[@]}"; do
    up="$(realpath --relative-to="$(dirname "$file")" "$home/lib")"
    # shellcheck disable=SC2016 # $ORIGIN is for the dynamic linker
    patchelf --set-rpath '$ORIGIN/'"$up" "$file"
done

# The agent cannot write into the bundle, so the compiled files have to be there already.
"$home/bin/python3" -m compileall -q -j 0 --invalidation-mode unchecked-hash "$home"/lib/python3.*

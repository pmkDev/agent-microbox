#!/usr/bin/env bash
# Checks one built toolchain bundle before it is published (ADR-0013).
#
# Usage: images/toolchains/check.sh <bundle> <image-ref> <name>@<version> <microbox-base-ref>
#
# From the outside: one layer; only files, directories and links that stay inside; nothing
# set-id; no login state (INV-24). Then in microbox-base as the user `agent`, without a network,
# with the bundle read-only at its place in the box, check-inside.sh: every program finds its
# libraries, and only glibc's are the image's; the bundle's own smoke.sh runs; its small project
# builds and passes its tests. (That is a container mount for this check only; a box gets a copy,
# INV-30.)
set -euo pipefail

if [ "$#" -ne 4 ]; then
    echo "usage: $0 <bundle> <image-ref> <name>@<version> <microbox-base-ref>" >&2
    exit 2
fi
here="$(cd "$(dirname "$0")" && pwd)"
bundle="$1" image="$2" name="${3%@*}" version="${3#*@}" base="$4"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/image" "$work/root"
docker save "$image" -o "$work/image.tar"
tar -xf "$work/image.tar" -C "$work/image"

mapfile -t layers < <(jq -r '.[0].Layers[]' "$work/image/manifest.json")
if [ "${#layers[@]}" -ne 1 ]; then
    echo "$image has ${#layers[@]} layers, a bundle has one" >&2
    exit 1
fi
python3 - "$work/image/${layers[0]}" <<'PY'
import posixpath
import sys
import tarfile

problems = []
size = 0
with tarfile.open(sys.argv[1]) as layer:
    for entry in layer:
        size += entry.size
        inside = posixpath.normpath(entry.name)
        if entry.issym():
            target = posixpath.join(posixpath.dirname(entry.name), entry.linkname)
        else:
            target = entry.linkname if entry.islnk() else "."
        if not (entry.isfile() or entry.isdir() or entry.issym() or entry.islnk()):
            problems.append(f"{entry.name}: not a file, directory or link")
        if entry.mode & 0o6000:
            problems.append(f"{entry.name}: set-id")
        for path in (inside, posixpath.normpath(target)):
            if path.startswith(("/", "../")) or path == "..":
                problems.append(f"{entry.name}: leads outside the bundle ({path})")
for problem in problems:
    print(problem, file=sys.stderr)
print(f"unpacked size: {size / 2**20:.0f} MiB")
sys.exit(bool(problems))
PY
"$here/../check-no-login-state.sh" "$image"

tar -xf "$work/image/${layers[0]}" -C "$work/root" --no-same-owner
chmod 0755 "$work" "$work/root"
home="/opt/microbox/toolchains/$name/$version"
docker run --rm --network none \
    -v "$work/root:$home:ro" -v "$here/check-inside.sh:/check-inside.sh:ro" \
    -v "$here/$bundle/smoke.sh:/smoke.sh:ro" -v "$here/$bundle/project:/project:ro" \
    "$base" /check-inside.sh "$home" "$version"
echo "bundle $name@$version in $image is fine"

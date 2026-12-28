#!/usr/bin/env bash
# The CLI image (images/cli) holds the `microbox` binary, its third-party licences and nothing else.
#
# Usage: images/check-cli-image.sh <image-ref> <sha256-of-binary>
#
# Saves the image on the host and lists every layer from the outside: the only
# non-directory entries may be usr/local/bin/microbox and the licences. The binary
# must be executable and its sha256 must equal the binary the build job produced; the
# licences must not be empty. Fails (exit 1) on any other content. Exit 2: usage or
# tooling error.
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "usage: $0 <image-ref> <sha256-of-binary>" >&2
    exit 2
fi
image="$1"
want_sha="$2"
binary="usr/local/bin/microbox"
licences="usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

docker save "$image" -o "$work/image.tar"
mkdir "$work/img"
tar -xf "$work/image.tar" -C "$work/img"

: > "$work/files"
while IFS= read -r layer; do
    # Every entry that is not a directory (files, links, devices, whiteouts).
    tar -tvf "$work/img/$layer" | awk '$1 !~ /^d/ { print $NF }' \
        | sed -e 's|^\./||' >> "$work/files"
done < <(jq -r '.[0].Layers[]' "$work/img/manifest.json")

if [ "$(sort "$work/files")" != "$(printf '%s\n' "$binary" "$licences")" ]; then
    echo "CLI image $image must hold only $binary and $licences, found:" >&2
    sed 's/^/  /' "$work/files" >&2
    exit 1
fi

mkdir "$work/x"
while IFS= read -r layer; do
    for file in "$binary" "$licences"; do
        tar -xf "$work/img/$layer" -C "$work/x" "$file" 2>/dev/null \
            || tar -xf "$work/img/$layer" -C "$work/x" "./$file" 2>/dev/null || true
    done
done < <(jq -r '.[0].Layers[]' "$work/img/manifest.json")

if [ ! -x "$work/x/$binary" ]; then
    echo "$binary in $image is not executable" >&2
    exit 1
fi
if [ ! -s "$work/x/$licences" ]; then
    echo "$licences in $image is empty" >&2
    exit 1
fi
got_sha="$(sha256sum "$work/x/$binary" | cut -d' ' -f1)"
if [ "$got_sha" != "$want_sha" ]; then
    echo "$binary in $image has sha256 $got_sha, expected $want_sha" >&2
    exit 1
fi
echo "CLI image $image holds only $binary (sha256 $got_sha) and $licences"

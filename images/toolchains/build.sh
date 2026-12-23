#!/usr/bin/env bash
# Builds one toolchain bundle (ADR-0013).
#
# Usage: images/toolchains/build.sh <bundle> <image-ref> [<docker build option>...]
#
# <bundle> is a directory next to this script. Prints `<name>@<version>`, from the ARG lines of
# its Dockerfile, as the last line. With MICROBOX_L2_TOOLCHAINS set, also writes the bundle as an
# OCI image layout to $MICROBOX_L2_TOOLCHAINS/<name>@<version> for the L2 tests, compressed as
# a registry would hold it.
set -euo pipefail

if [ "$#" -lt 2 ]; then
    echo "usage: $0 <bundle> <image-ref> [<docker build option>...]" >&2
    exit 2
fi
context="$(dirname "$0")/$1"
image="$2"
shift 2

name="$(sed -n 's/^ARG NAME=//p' "$context/Dockerfile")"
version="$(sed -n 's/^ARG VERSION=//p' "$context/Dockerfile")"
if [ -z "$name" ] || [ -z "$version" ]; then
    echo "$context/Dockerfile needs ARG NAME=<name> and ARG VERSION=<version>" >&2
    exit 1
fi

docker build --provenance=false --sbom=false "$@" -t "$image" "$context" >&2

if [ -n "${MICROBOX_L2_TOOLCHAINS:-}" ]; then
    layout="$MICROBOX_L2_TOOLCHAINS/$name@$version"
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT
    docker save "$image" -o "$work/image.tar"
    mkdir -p "$layout"
    # The path of an `oci:` reference must not hold an `@` or `:`.
    skopeo copy "docker-archive:$work/image.tar" "oci:$work/layout" >&2
    cp -R "$work/layout/." "$layout/"
fi
echo "$name@$version"

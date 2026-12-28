#!/usr/bin/env bash
# Scans one toolchain bundle with Grype (ADR-0013).
#
# Usage: images/toolchains/scan.sh <image-ref> <name>@<version> <sbom.spdx.json>
#
# First makes sure that the scanner can see what is inside: the SBOM of the image has to list the
# toolchain in its version and every Debian package the bundle took a library from. For Rust it
# adds the toolchain to that file itself when Syft missed it, see below. Then fails on a HIGH or
# CRITICAL vulnerability that has a fix. An exception goes into .grype.yaml in the
# repository root, which Grype reads by itself, with the reason next to it.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: $0 <image-ref> <name>@<version> <sbom.spdx.json>" >&2
    exit 2
fi
# renovate: datasource=github-releases depName=anchore/grype
grype_version="v0.124.0"
# SHA-256 of grype_<version>_linux_amd64.tar.gz; a bump updates it by hand.
grype_sha256="eac3d7bfde660dcf286c32da3e470e1dd957fe5fe31bf4b32967587b35fb28fe"

image="$1" name="${2%@*}" version="${2#*@}" sbom="$3"

cid="$(docker create "$image" /bin/true)"
listed="$(docker export "$cid" | tar -t | sed -n 's|^var/lib/dpkg/status.d/\(..*\)|\1|p')"

work="$(mktemp -d)"
trap 'docker rm "$cid" > /dev/null; rm -rf "$work"' EXIT

# Syft finds Rust by the text "clang LLVM (rustc version ...)" in the debug information of
# libstd-*.so, and Grype finds it the same way. Rust 1.100 ships that library without it. The
# compiler's version is still in the library's .comment section, so it is read from there, and
# the package is added as Syft would write it. Grype then gets it by its CPE. Once Syft lists
# such a Rust by itself, this does nothing.
missed_cpe=""
if [ "$name" = rust ] && ! jq -e --arg version "$version" \
    'any(.packages[]; .name == "rust" and .versionInfo == $version)' "$sbom" > /dev/null; then
    mkdir "$work/std"
    docker export "$cid" | tar -x -C "$work/std" --wildcards 'lib/rustlib/*/lib/libstd-*.so'
    built_by="$(find "$work/std" -name 'libstd-*.so' -exec readelf --string-dump=.comment {} + \
        | sed -n 's/^.*\] *rustc version \([^ ]*\) (.*$/\1/p' | sort -u)"
    if [ "$built_by" != "$version" ]; then
        echo "the standard library says rustc '$built_by', not $version" >&2
        exit 1
    fi
    missed_cpe="cpe:2.3:a:rust-lang:rust:$version:*:*:*:*:*:*:*"
    jq --arg version "$version" --arg cpe "$missed_cpe" '
        "SPDXRef-Package-toolchain-rust" as $id
        | (.relationships[] | select(.relationshipType == "DESCRIBES").relatedSpdxElement) as $root
        | .packages += [{
            name: "rust", SPDXID: $id, versionInfo: $version,
            supplier: "NOASSERTION", downloadLocation: "NOASSERTION", filesAnalyzed: false,
            sourceInfo: "added by images/toolchains/scan.sh from the .comment section of libstd-*.so",
            licenseConcluded: "NOASSERTION", licenseDeclared: "NOASSERTION",
            copyrightText: "NOASSERTION",
            externalRefs: [
                {referenceCategory: "SECURITY", referenceType: "cpe23Type", referenceLocator: $cpe},
                {referenceCategory: "PACKAGE-MANAGER", referenceType: "purl",
                    referenceLocator: "pkg:generic/rust@\($version)"}
            ]
        }]
        | .relationships += [
            {spdxElementId: $root, relatedSpdxElement: $id, relationshipType: "CONTAINS"}]
    ' "$sbom" > "$work/sbom.json"
    cp "$work/sbom.json" "$sbom"
    echo "added rust $version to the SBOM, which Syft had not found"
fi

jq -e --arg name "$name" --arg version "$version" --arg packages "$listed" '
    [.packages[] | {name, versionInfo}] as $found
    | (any($found[]; .name == $name and .versionInfo == $version)
        or error("the SBOM does not list \($name) \($version)"))
    and all($packages | split("\n")[] | select(. != "");
        . as $package | any($found[]; .name == $package)
        or error("the SBOM does not list \($package)"))
' "$sbom" > /dev/null
echo "the SBOM lists $name $version and: $(echo "$listed" | tr '\n' ' ')"

curl --fail --silent --show-error --location --output "$work/grype.tar.gz" \
    "https://github.com/anchore/grype/releases/download/$grype_version/grype_${grype_version#v}_linux_amd64.tar.gz"
echo "$grype_sha256  $work/grype.tar.gz" | sha256sum --check --strict
tar -xzf "$work/grype.tar.gz" -C "$work" grype
"$work/grype" "docker:$image" --only-fixed --fail-on high
if [ -n "$missed_cpe" ]; then
    "$work/grype" "$missed_cpe" --only-fixed --fail-on high
fi

#!/usr/bin/env bash
# Scans one toolchain bundle with Grype (ADR-0013).
#
# Usage: images/toolchains/scan.sh <image-ref> <name>@<version> <sbom.spdx.json>
#
# First makes sure that the scanner can see what is inside: the SBOM of the image has to list the
# toolchain in its version and every Debian package the bundle took a library from. Then fails
# on a HIGH or CRITICAL vulnerability that has a fix. An exception goes into .grype.yaml in the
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
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# No scanner finds a Chromium in the image: the build Playwright drives comes without a package
# record, and nothing in the binary is recognised. So it is written into the SBOM here, and
# checked by its CPE below.
cpe=""
if [ "$name" = chromium ]; then
    cpe="cpe:2.3:a:google:chrome:$version:*:*:*:*:*:*:*"
    jq --arg version "$version" --arg cpe "$cpe" '.packages += [{
        name: "chromium", SPDXID: "SPDXRef-Package-chromium-headless-shell",
        versionInfo: $version, downloadLocation: "NOASSERTION",
        filesAnalyzed: false, licenseConcluded: "NOASSERTION", licenseDeclared: "BSD-3-Clause",
        externalRefs: [{referenceCategory: "SECURITY", referenceType: "cpe23Type",
                        referenceLocator: $cpe}]}]' "$sbom" > "$work/sbom.json"
    cp "$work/sbom.json" "$sbom"
fi

cid="$(docker create "$image" /bin/true)"
listed="$(docker export "$cid" | tar -t | sed -n 's|^var/lib/dpkg/status.d/\(..*\)|\1|p')"
docker rm "$cid" > /dev/null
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
if [ -n "$cpe" ]; then
    # The scanner has to know Chromium's vulnerabilities, recent ones too, or no finding means
    # nothing: a version a few releases older has to have some.
    older="$((${version%%.*} - 5)).0.0.0"
    known="$("$work/grype" "cpe:2.3:a:google:chrome:$older:*:*:*:*:*:*:*" --output json \
        | jq '.matches | length')"
    if [ "$known" -eq 0 ]; then
        echo "the scanner knows no vulnerability of Chrome $older" >&2
        exit 1
    fi
    echo "the scanner knows $known vulnerabilities of Chrome $older"
    # Without --only-fixed: the records for a CPE often do not say what fixes them.
    "$work/grype" "$cpe" --fail-on high
fi

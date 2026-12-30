#!/usr/bin/env bash
# Raises the agent bundle of Claude Code: version, SHA-256 and size in its recipe (ADR-0017).
#
# Usage: images/claude-code-bundle.sh [--vulnerability-fix] [<version>]
#
# Without a version it takes the one in the recipe, which is what a pull request of Renovate has
# raised. Downloads the archive once, compares it with the integrity value that the npm registry
# publishes, and writes what it computed itself. It never runs the downloaded program.
#
# A version has to be 3 days old. --vulnerability-fix takes a younger one; the pull request then
# names the advisories. Needs curl, jq and openssl.
set -euo pipefail

min_age_days=3
package="@anthropic-ai/claude-code-linux-x64"
program="package/claude"
recipe="$(dirname "$0")/../crates/microbox/src/agent/claude_code.rs"

fail() {
    echo "$0: $*" >&2
    exit 1
}

any_age=false
if [ "${1:-}" = "--vulnerability-fix" ]; then
    any_age=true
    shift
fi
if [ "$#" -gt 1 ]; then
    echo "usage: $0 [--vulnerability-fix] [<version>]" >&2
    exit 2
fi
version="${1:-$(sed -n 's/^    version: "\(.*\)",$/\1/p' "$recipe")}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "\"$version\" is no exact version"

dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
fetch() { curl -q --silent --show-error --fail --proto '=https' --output "$2" "$1"; }

fetch "https://registry.npmjs.org/$package" "$dir/registry.json"
published="$(jq -er --arg v "$version" '.time[$v]' "$dir/registry.json")" || fail "the registry has no $package $version"
age_days=$((($(date +%s) - $(date -d "$published" +%s)) / 86400))
if [ "$age_days" -lt "$min_age_days" ] && [ "$any_age" = false ]; then
    fail "$version was published at $published, less than $min_age_days days ago"
fi

fetch "https://registry.npmjs.org/$package/-/${package#*/}-$version.tgz" "$dir/archive.tgz"
expected="$(jq -er --arg v "$version" '.versions[$v].dist.integrity' "$dir/registry.json")"
found="sha512-$(openssl dgst -sha512 -binary "$dir/archive.tgz" | base64 --wrap=0)"
[ "$found" = "$expected" ] || fail "the archive has $found, the registry says $expected"
tar -tzf "$dir/archive.tgz" > "$dir/list"
grep -qxF "$program" "$dir/list" || fail "the archive holds no $program"

sha256="$(sha256sum "$dir/archive.tgz" | cut -d' ' -f1)"
size="$(stat -c %s "$dir/archive.tgz")"
# 165747343 -> 165_747_343, as clippy wants it.
grouped="$(sed ':a;s/\([0-9]\)\([0-9]\{3\}\)\(_\|$\)/\1_\2\3/;ta' <<< "$size")"

for field in version sha256 size; do
    [ "$(grep -c "^    $field: " "$recipe")" = 1 ] || fail "$recipe has no single line for $field"
done
sed -i \
    -e "s/^    version: .*/    version: \"$version\",/" \
    -e "s/^    sha256: .*/    sha256: \"$sha256\",/" \
    -e "s/^    size: .*/    size: $grouped,/" \
    "$recipe"
echo "claude-code $version, published $published ($age_days days ago)"
echo "sha256 $sha256, $size bytes"

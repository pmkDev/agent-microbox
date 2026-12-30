#!/usr/bin/env bash
# Writes the licences of the third-party crates in `microbox`, for the CLI image and the release.
#
# Usage: images/cli/third-party-licences.sh <output-file>
#
# cargo-about writes the list (about.toml, about.hbs) and fails for a licence that is not allowed.
# For a crate whose licence file it does not recognise, or that ships none, it puts in the
# standard text, which has `<year>` and `<owner>` where the notice belongs, and says nothing.
# So this script adds, word for word, every licence file with a copyright notice that is not in
# the list yet (but none for a licence that the list does not use), the files on code that a
# crate took from others and, for a crate without a licence file whose text has such a gap, the
# copyright lines of its sources.
# Needs jq. deny.yml runs it on every pull request, so an update cannot first fail in a release.
set -euo pipefail

# renovate: datasource=crate depName=cargo-about
CARGO_ABOUT_VERSION="0.9.3"
target="x86_64-unknown-linux-gnu"

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <output-file>" >&2
    exit 2
fi
out="$(realpath "$1")"
cd "$(dirname "$0")/../.."

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Built from crates.io with its own lockfile, at a pinned version. Does nothing if it is there.
cargo install --locked cargo-about --version "$CARGO_ABOUT_VERSION" --features cli
cargo about generate --locked --fail --manifest-path crates/microbox-cli/Cargo.toml \
    --config images/cli/about.toml --output-file "$work/list" images/cli/about.hbs

# "<name> <version>" of every crate in the list, and of those under a text with placeholders.
sed -nE 's|^  (\S+ \S+)  https://crates\.io/.*|\1|p' "$work/list" | sort -u > "$work/crates"
awk '
    function flush() { if (placeholder) printf "%s", users; users = ""; placeholder = 0 }
    /^={80}$/ { flush() }
    /^  [^ ]+ [^ ]+  https:\/\/crates\.io\// { users = users $1 " " $2 "\n" }
    /<year>|<owner>|<copyright holders>/ { placeholder = 1 }
    END { flush() }
' "$work/list" | sort -u > "$work/generic"
# msb_krun_* ship no licence file, so an empty list means that cargo-about changed its format.
if [ ! -s "$work/crates" ] || [ ! -s "$work/generic" ]; then
    echo "found no crates, or none with a gap in its text, in what cargo-about wrote" >&2
    exit 1
fi

cargo metadata --locked --format-version 1 --filter-platform "$target" \
    | jq -r '.packages[] | "\(.name) \(.version)\t\(.manifest_path)"' > "$work/manifests"

heading() {
    printf '\n%s\n%s\n\n' "$(printf '=%.0s' {1..80})" "$1"
    echo "$1" >> "$work/headings"
}

# Lines with a copyright notice, without the comment signs and spaces around them.
notices() {
    # grep's 1 is "no such line"; 2 is an error.
    { grep -hoiIE '(copyright|©).*(19|20)[0-9]{2}.*' "$@" || [ "$?" -eq 1 ]; } \
        | sed -E 's@[[:space:]]*(\*/)?[[:space:]]*$@@' | sort -u
}

while IFS= read -r crate; do
    manifest="$(awk -F'\t' -v c="$crate" '$1 == c { print $2 }' "$work/manifests")"
    if [ ! -f "$manifest" ]; then
        echo "no sources found for $crate" >&2
        exit 1
    fi
    dir="$(dirname "$manifest")"
    generic=false
    if grep -qxF "$crate" "$work/generic"; then generic=true; fi

    find "$dir" -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \
        -o -iname '*third*party*' \) ! -name '*.rs' | sort > "$work/files"
    while IFS= read -r file; do
        name="${file#"$dir"/}"
        notices "$file" > "$work/lines"
        # Not every licence that a crate offers is in the list: it has the first one that about.toml
        # accepts, Apache-2.0 where there is a choice. A file named after another one is left out,
        # and so is the GPL, which zstd and self_cell offer as an alternative and we never accept.
        case "$(basename "${name,,}")" in
            *mit* | *isc* | *bsd* | *zlib* | *llvm* | *unlicense*) "$generic" || continue ;;
        esac
        if grep -qi 'GNU GENERAL PUBLIC LICENSE' < <(head -n 5 "$file"); then continue; fi
        # Added: a file next to a text with gaps, one about code of others, and every one with a
        # notice that is not in the list yet.
        add=false
        if "$generic" && [ "$name" = "$(basename "$file")" ]; then add=true; fi
        case "${name,,}" in *third*party*) add=true ;; esac
        while IFS= read -r line; do
            grep -qF -- "$line" "$work/list" || add=true
        done < "$work/lines"
        if "$add"; then
            heading "$crate: its file $name"
            cat "$file"
        fi
    done < "$work/files"

    if "$generic" && [ ! -s "$work/files" ]; then
        heading "$crate: ships no licence file; the copyright lines in its sources"
        notices -r "$dir" > "$work/lines"
        [ -s "$work/lines" ] || echo "(none)" > "$work/lines"
        cat "$work/lines"
    fi
done < "$work/crates" > "$work/added"

cat "$work/list" "$work/added" > "$out"
# The release compares this file with what GitHub offers, and `gh` downloads no text with an escape
# or C1 control character: better to fail here.
if LC_ALL=C.UTF-8 grep -nP '[\x{1b}\x{80}-\x{9f}]' "$out"; then
    echo "$out holds an escape or C1 control character" >&2
    exit 1
fi
echo "$out: $(wc -l < "$work/crates") crates, $(wc -l < "$work/headings") files or notices added"

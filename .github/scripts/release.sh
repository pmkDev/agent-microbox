#!/bin/sh
# Makes the GitHub release of $TAG in .github/workflows/release.yml (ticket #137).
#
#   release.sh check           stops when $TAG already has a published release
#   release.sh publish <dir>   creates the release from the files in <dir>, and publishes it only
#                              when it offers exactly them, byte for byte
#
# A job can run again after it failed half-way, and GitHub allows several drafts with one tag.
# So a release is a draft of its own on every attempt and is addressed by its ID, never by its
# tag. This script deletes nothing: a draft that a failed attempt left behind is named, for a
# person to delete.
#
# Environment: GH_TOKEN, GITHUB_REPOSITORY, TAG and, to publish, SHA256 (of the program).
set -eu

usage() {
  echo "usage: $0 check | publish <dir>" >&2
  exit 2
}

: "${GITHUB_REPOSITORY:?}" "${TAG:?}"
releases="repos/$GITHUB_REPOSITORY/releases"
work="$(mktemp -d)"
draft=""

finish() {
  rm -rf "$work"
  if [ -n "$draft" ]; then
    echo "::error::$TAG is not published. Its draft is left, delete it by hand: $draft"
  fi
}
trap finish EXIT

stop() {
  echo "::error::$1"
  exit 1
}

# Goes through all releases, instead of asking for the one of the tag: there "not found" would
# have to be told from every other error.
stop_if_published() {
  gh api --paginate "$releases?per_page=100" > "$work/releases.json"
  jq -es 'length > 0 and all(type == "array")' "$work/releases.json" > /dev/null ||
    stop "GitHub's list of releases is not readable"
  jq -r --arg tag "$TAG" '.[] | select(.tag_name == $tag) | "\(.draft) \(.html_url)"' \
    "$work/releases.json" > "$work/same-tag"
  while read -r is_draft url; do
    [ "$is_draft" = true ] || stop "$TAG already has a published release: $url"
  done < "$work/same-tag"
  # Drafts are listed only for a token that may write releases.
  while read -r _ url; do
    echo "::warning::An earlier attempt left a draft of $TAG. It is not used, delete it by hand: $url"
  done < "$work/same-tag"
}

publish() {
  dir="$1"
  : "${SHA256:?}"
  set -- install.ps1 install.ps1.sigstore.json install.sh install.sh.sigstore.json \
    microbox microbox.sha256 microbox.sigstore.json THIRD-PARTY-LICENSES.txt
  for file in "$@" notes.md; do
    [ -s "$dir/$file" ] || stop "$dir/$file is missing or empty"
  done
  echo "$SHA256  $dir/microbox" | sha256sum -c -
  stop_if_published
  # Without the tag, GitHub would make one when the release is published.
  gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/$TAG" > /dev/null

  gh api --method POST "$releases" -f tag_name="$TAG" -f name="microbox $TAG" \
    -F body=@"$dir/notes.md" -F draft=true > "$work/draft.json"
  draft="$(jq -er .html_url "$work/draft.json")"
  id="$(jq -er '.id | numbers' "$work/draft.json")"
  upload="$(jq -er '.upload_url | sub("\\{.*"; "")' "$work/draft.json")"
  for file in "$@"; do
    gh api --method POST -H "Content-Type: application/octet-stream" --input "$dir/$file" \
      "$upload?name=$file" > /dev/null
  done

  # What the draft offers now: these files, no other, none twice.
  gh api "$releases/$id" > "$work/offered.json"
  jq -e '.draft == true and ([.assets[].name] | sort) == ($ARGS.positional | sort)' \
    "$work/offered.json" --args "$@" > /dev/null ||
    stop "the draft does not offer exactly these files: $*"
  for file in "$@"; do
    asset="$(jq -er --arg name "$file" '.assets[] | select(.name == $name) | .id' "$work/offered.json")"
    gh api -H "Accept: application/octet-stream" "$releases/assets/$asset" > "$work/file"
    cmp "$dir/$file" "$work/file" || stop "the draft offers another $file"
  done

  # From here on it may be public, also when the answer gets lost.
  url="$draft"
  draft=""
  gh api --method PATCH "$releases/$id" -F draft=false > "$work/published.json" ||
    stop "GitHub did not confirm that $TAG is published, look before another attempt: $url"
  echo "Published: $(jq -r .html_url "$work/published.json")"
}

case "$#:${1:-}" in
  1:check) stop_if_published ;;
  2:publish) publish "$2" ;;
  *) usage ;;
esac

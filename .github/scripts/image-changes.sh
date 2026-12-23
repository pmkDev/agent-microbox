#!/bin/sh
# Whether a run of images.yml has to build the images (ticket #38): writes `images=true` or
# `images=false` to $GITHUB_OUTPUT.
#
# `false` only for a pull request into main that changes files, none of which the image
# build reads or is decided by. The root's `.gitattributes` is one of them: it can change the
# line endings of the scripts in the images. `.grype.yaml` is another: it holds the exceptions
# of the scan. Every other event, and every doubt, is `true`: a mistake
# here costs time, never a check. A pull request into another branch is a doubt too:
# pointed at main later, it would keep its check and bring that branch's changes along,
# because GitHub starts no new run for that.
#
# Needs `actions/checkout` with `fetch-depth: 2`: a pull request is checked out as the merge
# into its base, so the diff to HEAD's first parent is the pull request's change.
set -eu

# Run from the repository's root. `git diff --quiet` exits 0 only when nothing differs, so a
# git error builds as well.
images=true
if [ "${GITHUB_EVENT_NAME:-}" = pull_request ] && [ "${GITHUB_BASE_REF:-}" = main ] &&
  git rev-parse --verify --quiet 'HEAD^2' > /dev/null &&
  ! git diff --quiet --no-renames HEAD^1 HEAD &&
  git diff --quiet --no-renames HEAD^1 HEAD -- \
    images .gitattributes .grype.yaml .github/workflows/images.yml .github/scripts/image-changes.sh \
    crates/microbox-recorder Cargo.toml Cargo.lock; then
  images=false
fi
echo "images=$images" | tee -a "$GITHUB_OUTPUT"

#!/bin/sh
# Whether a run of l2.yml has to start the boxes (ticket #45): writes `boxes=true` or
# `boxes=false` to $GITHUB_OUTPUT.
#
# `false` only for a pull request into main that changes nothing but text and images. What
# counts as text and images is written down in AGENTS.md, the same rule as in
# agent-microbox-platform (.github/t2/changes.py there), less the files that a test here reads.
# Every other event, and every doubt, is `true`: a mistake here costs time, never a check. A
# pull request into another branch is a doubt too: pointed at main later, it would keep its
# checks and bring that branch's changes along, because GitHub starts no new run for that.
#
# Needs `actions/checkout` with `fetch-depth: 2`: a pull request is checked out as the merge
# into its base, so the diff to HEAD's first parent is the pull request's change.
set -eu

# Succeeds when every line of `git diff-tree`, ":<old mode> <new mode> <objects and status>",
# a tab and the path, is text or an image. The modes are a regular file's, or 000000 for no
# file: a link can point anywhere, and a submodule holds anything. git quotes a path with
# unusual characters, which then matches nothing and counts as code.
only_text() {
  LC_ALL=C awk -F '\t' '
    $1 !~ /^:(100644|100755|000000) (100644|100755|000000) / { code = 1 }

    # Read by a test: exit_codes.rs, release_artefact.rs, install/test/run.sh and
    # install/test/windows.ps1.
    $2 == "docs/configuration.md" || $2 == "docs/architecture.md" { code = 1 }
    $2 == "docs/install.md" { code = 1 }

    # Markdown in the root, Markdown and images under docs/.
    $2 ~ /^[^\/]+\.md$/ { next }
    $2 ~ /^docs\/.+\.(md|gif|jpeg|jpg|png|svg|webp)$/ { next }
    # Files that no test, build or run reads, GitHub alone does.
    $2 == "LICENSE" || $2 == ".github/FUNDING.yml" { next }
    $2 ~ /^\.github\/(pull_request_template|PULL_REQUEST_TEMPLATE)\.md$/ { next }
    $2 ~ /^\.github\/ISSUE_TEMPLATE\/[^\/]+\.(md|yml)$/ { next }
    $2 ~ /^\.github\/PULL_REQUEST_TEMPLATE\/[^\/]+\.md$/ { next }
    { code = 1 }

    END { exit code }
  '
}

# Run from the repository's root. An error of git or awk, and an empty list, start the boxes.
# --no-renames: a moved file counts at its old and its new path.
boxes=true
if [ "${GITHUB_EVENT_NAME:-}" = pull_request ] && [ "${GITHUB_BASE_REF:-}" = main ] &&
  git rev-parse --verify --quiet 'HEAD^2' > /dev/null &&
  changed="$(git diff-tree -r --no-renames --ignore-submodules=none HEAD^1 HEAD)" &&
  [ -n "$changed" ] &&
  printf '%s\n' "$changed" | only_text; then
  boxes=false
fi
echo "boxes=$boxes" | tee -a "$GITHUB_OUTPUT"

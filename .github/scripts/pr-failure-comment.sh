#!/bin/sh
# Posts the last 200 lines of an L2 job's log ($RUNNER_TEMP/l2.log) as a comment on its pull
# request, so a failure can be read without access to the Actions logs. Used by every job of
# .github/workflows/l2.yml, only for same-repository pull requests. L2 uses no secrets; the log
# holds dummy values only.
#
# Usage: pr-failure-comment.sh <label>   (e.g. "contract", "run()", "binary")
# Environment: GH_TOKEN, GH_REPO, PR (number), SHA (head commit), RUNNER_TEMP.
set -eu

label=$1
log="$RUNNER_TEMP/l2.log"
body="$RUNNER_TEMP/comment.md"
short=$(printf '%s' "$SHA" | cut -c1-7)

{
  echo "### L2 $label failure on \`$short\`"
  echo
  echo '<details><summary>last 200 lines</summary>'
  echo
  echo '```'
  if [ -f "$log" ]; then
    tail -n 200 "$log" | cut -c1-1000
  else
    echo "no log captured"
  fi
  echo '```'
  echo '</details>'
} > "$body"
gh pr comment "$PR" --body-file "$body"

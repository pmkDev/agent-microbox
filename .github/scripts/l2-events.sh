#!/bin/sh
# Checks the event files an L2 job kept (MICROBOX_L2_EVENTS_OUT) for secret values and writes a
# short summary of each run to the job summary: status, exit code, event types and the denial
# counts of run_finished. Only type names, statuses and counts are printed, never an event's
# fields (destinations are guest-chosen; INV-22 keeps values out of events anyway).
#
# L2 uses dummy secrets only, all starting with `dummy-secret-`; none may appear in an event
# file (INV-22). Exit 1 when one does or when no event file was kept, so that nothing is uploaded.
#
# Usage: l2-events.sh <events dir> <title>
# Environment: GITHUB_STEP_SUMMARY.
set -eu

dir=$1
title=$2

if ! ls "$dir"/*.jsonl > /dev/null 2>&1; then
  echo "::error::no event file was kept in $dir"
  exit 1
fi

leaks=$(grep -r -l -a -F -e 'dummy-secret-' "$dir" || true)
if [ -n "$leaks" ]; then
  echo "::error::a dummy secret value is in an event file (INV-22); nothing is uploaded"
  echo "$leaks"
  exit 1
fi
echo "no secret value in the event files"

{
  echo "### $title: events of each run"
  echo
  echo '| run | status | exit | event types | denials (dns / tcp / secret_violation) |'
  echo '|---|---|---|---|---|'
  for file in "$dir"/*.jsonl; do
    jq -rs '
      (map(select(.type == "run_finished")) | last) as $f
      | [
          (.[0].run_id // "?"),
          ($f.status // "unfinished"),
          (($f.exit_code // "") | tostring),
          (map(.type) | group_by(.) | map("\(.[0]) ×\(length)") | join(", ")),
          (if $f.denials then "\($f.denials.dns) / \($f.denials.tcp) / \($f.denials.secret_violation)" else "-" end)
        ]
      | "| " + join(" | ") + " |"
    ' "$file"
  done
} >> "$GITHUB_STEP_SUMMARY"

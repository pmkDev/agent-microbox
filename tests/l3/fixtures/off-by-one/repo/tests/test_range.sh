#!/bin/bash
# Unit tests of src/range.sh. Exits 0 when every case passes.
set -u
cd "$(dirname "$0")/.." || exit 2
. src/range.sh

failures=0
expect() {
  local name=$1 want=$2 got
  shift 2
  got=$(range "$@" | tr '\n' ' ')
  if [ "$got" = "$want" ]; then
    echo "ok   $name"
  else
    echo "FAIL $name: range $* printed '$got', expected '$want'"
    failures=$((failures + 1))
  fi
}

expect "one to three" "1 2 3 " 1 3
expect "single value" "5 " 5 5
expect "negative start" "-2 -1 0 " -2 0
expect "empty when first > last" "" 3 1

[ "$failures" -eq 0 ] || { echo "$failures failing case(s)"; exit 1; }
echo "all cases pass"

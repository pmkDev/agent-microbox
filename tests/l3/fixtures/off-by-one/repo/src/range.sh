# range FIRST LAST
# Prints the integers from FIRST to LAST, both inclusive, one per line.
# Prints nothing when FIRST is greater than LAST.
range() {
  local i=$1
  local last=$2
  while [ "$i" -lt "$last" ]; do
    echo "$i"
    i=$((i + 1))
  done
}

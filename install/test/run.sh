#!/usr/bin/env bash
# Runs install.sh in a fresh Ubuntu 24.04 as a user does, piped from its address into `sh`
# (ticket #143). It needs Docker, OpenSSL, curl, jq and network, and leaves only Docker images.
#
#   run.sh built <microbox>   install.sh as a release of this checkout would have it, with this
#                             program. Such a program has no signature of the release workflow, so a
#                             stand-in for cosign accepts it. What the real one refuses is tested
#                             here too, with a signature that somebody else made.
#   run.sh released <dir>     the files of a release, install.sh included, with nothing replaced
#
# install.sh has no option and no variable that points it to another server, because whoever
# could set it could bring other programs. So here the network lies, not the script: the
# container sits in a network without a way out, where `github.com` is a server of this test, and
# it trusts the certificate authority that this test makes for itself and throws away. Doing that
# to a user takes root on the user's machine.
#
# DOWNLOADS may name a directory that keeps the runtime and cosign for the next time. install.sh
# checks them anyway.
set -euo pipefail

usage() {
  sed -n '2,/^set /{s/^# \{0,1\}//;/^set /d;p}' "$0" >&2
  exit 2
}
[ "$#" -eq 2 ] || usage
mode="$1"
given="$(realpath "$2")"
cd "$(dirname "$0")/../.."

work="$(mktemp -d)"
name="microbox-install-test-$$"
image=microbox-install-test
clean_up() {
  docker rm --force "$name-server" "$name" > /dev/null 2>&1 || true
  docker network rm "$name" > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap clean_up EXIT

scenario() { printf '\n== %s\n' "$1"; }
fail() {
  printf 'FAILED: %s\n' "$1" >&2
  exit 1
}

# --- What github.com serves -------------------------------------------------------------------

pin() { sed -n "s/^$1=\"\(.*\)\"\$/\1/p" install/install.sh; }
cosign_version="$(pin cosign_version)"
runtime_version="$(pin runtime_version)"
cosign_file="sigstore/cosign/releases/download/$cosign_version/cosign-linux-amd64"
runtime_file="superradcompany/microsandbox/releases/download/v$runtime_version/microsandbox-linux-x86_64.tar.gz"
latest=pmkDev/agent-microbox/releases/latest/download/install.sh

downloads="${DOWNLOADS:-$work/downloads}"
# get <path at github.com>
get() {
  local file="$downloads/${1##*/}"
  if [ ! -s "$file" ]; then
    curl --fail --silent --show-error --location --retry 3 --output "$file.part" "https://github.com/$1"
    mv "$file.part" "$file"
  fi
}
mkdir -p "$downloads" "$work/dist"
get "$runtime_file"
get "$cosign_file"
get "$cosign_file.sigstore.json"
# A small file that cosign's makers signed.
checksums="${cosign_file%/*}/cosign_checksums.txt"
get "$checksums"
get "$checksums.sigstore.json"

# github <dir> <directory with the files of a release> <cosign>: what github.com has.
github() {
  local version
  version="$(sed -n "s/^version='\(.*\)'\$/\1/p" "$2/install.sh")"
  mkdir -p "$1/${cosign_file%/*}" "$1/${runtime_file%/*}" "$1/${latest%/*}" \
    "$1/pmkDev/agent-microbox/releases/download/v$version"
  cp "$2/install.sh" "$1/$latest"
  # Links where possible, because the files are big. None of them is changed in its place.
  cp -l "$2/microbox" "$2/microbox.sigstore.json" "$1/pmkDev/agent-microbox/releases/download/v$version/"
  cp -lL "$3" "$1/$cosign_file" 2> /dev/null || cp "$3" "$1/$cosign_file"
  cp -lL "$downloads/${runtime_file##*/}" "$1/$runtime_file" 2> /dev/null ||
    cp "$downloads/${runtime_file##*/}" "$1/$runtime_file"
}

# Stands in for cosign and accepts everything.
agreeing="$work/cosign"
cat > "$agreeing" <<'EOF'
#!/bin/sh
echo "stand-in for cosign: $1"
EOF
chmod 755 "$agreeing"
# agreed <install.sh>: the script takes that stand-in for the pinned cosign.
agreed() {
  local sum
  sum="$(sha256sum < "$agreeing")"
  sed -i "s/^cosign_sha256=.*/cosign_sha256=\"${sum%% *}\"/" "$1"
}

case "$mode" in
  built)
    cp "$given" "$work/dist/microbox"
    chmod 755 "$work/dist/microbox"
    version="$("$work/dist/microbox" --version)"
    version="${version#microbox }"
    echo "no signature: this program is no release" > "$work/dist/microbox.sigstore.json"
    TAG="v$version" sh .github/scripts/install-script.sh "$work/dist"
    cosign="$agreeing"
    agreed "$work/dist/install.sh"
    ;;
  released)
    cp "$given/microbox" "$given/microbox.sigstore.json" "$given/install.sh" "$work/dist/"
    version="$(sed -n "s/^version='\(.*\)'\$/\1/p" "$work/dist/install.sh")"
    cosign="$downloads/${cosign_file##*/}"
    ;;
  *) usage ;;
esac
github "$work/github" "$work/dist" "$cosign"
own="pmkDev/agent-microbox/releases/download/v$version"

# --- The network and the machines --------------------------------------------------------------

mkdir "$work/ca" "$work/tls" "$work/test"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=install test" \
  -keyout "$work/ca/ca.key" -out "$work/ca/ca.crt" 2> /dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=github.com" \
  -addext "subjectAltName=DNS:github.com" -addext "basicConstraints=critical,CA:FALSE" \
  -CA "$work/ca/ca.crt" -CAkey "$work/ca/ca.key" \
  -keyout "$work/tls/server.key" -out "$work/tls/server.crt" 2> /dev/null
rm "$work/ca/ca.key"
for system in supported old-glibc no-glibc; do
  docker build --quiet --file install/test/Dockerfile --target "$system" --tag "$image:$system" \
    "$work/ca" > /dev/null
done
docker network create --internal "$name" > /dev/null

# start_server <dir> [option]: from now on this is github.com. Without an option it only writes
# down what it is asked.
start_server() {
  docker rm --force "$name-server" > /dev/null 2>&1 || true
  docker run --detach --interactive --name "$name-server" --network "$name" \
    --network-alias github.com --volume "$1:/srv:ro" --volume "$work/tls:/tls:ro" --workdir /srv \
    "$image:supported" openssl s_server -quiet -accept 443 -cert /tls/server.crt \
    -key /tls/server.key "${@:2}" > /dev/null
}
# serve <dir> [option]: serves files (-WWW), or files that begin with the headers of their answer
# (-HTTP).
serve() {
  start_server "$1" "${2:--WWW}"
  # Any answer will do: the server is up.
  docker run --rm --network "$name" "$image:supported" \
    curl --silent --retry 20 --retry-delay 1 --retry-all-errors --output /dev/null https://github.com/
}

# A fresh machine, on which `as_user` runs what stands on its standard input. It has no KVM, or
# with `with-kvm` something in its place that microbox can open: a run then gets as far as
# starting the box.
machine() {
  local kvm=()
  if [ "${1:-}" = with-kvm ]; then
    kvm=(--device /dev/null:/dev/kvm)
  fi
  docker rm --force "$name" > /dev/null 2>&1 || true
  docker run --detach --init --name "$name" --network "$name" --volume "$work/test:/test:ro" \
    "${kvm[@]}" "$image:supported" sleep infinity > /dev/null
}
as_user() {
  docker exec --interactive --user user --workdir /home/user --env HOME=/home/user \
    --env "VERSION=$version" --env "RUNTIME_VERSION=$runtime_version" "$name" \
    bash -euo pipefail -c "$(cat "$work/test/functions.sh"; cat)"
}

# What the documents tell users to type, both ways.
documented() {
  awk -v section="$1" '
    /^## / { inside = ($0 == "## " section) }
    inside && /^```sh$/ { code = 1; next }
    /^```$/ { code = 0 }
    code' docs/install.md
}
documented "Install" > "$work/test/install"
documented "Remove microbox" > "$work/test/remove"
grep -qx "curl -fsSL https://github.com/$latest | sh" "$work/test/install" ||
  fail "docs/install.md does not install from $latest"
grep -q 'rm ' "$work/test/remove" || fail "docs/install.md does not say how to remove microbox"

cat > "$work/test/functions.sh" <<'EOF'
root="$HOME/.local/share/microbox"
install() { sh /test/install; }
# refused <text>: the installation fails and says so.
refused() {
  if install > /tmp/said 2>&1; then
    cat /tmp/said
    echo "FAILED: it was installed"
    exit 1
  fi
  cat /tmp/said
  grep -qF -- "$1" /tmp/said || { echo "FAILED: expected: $1"; exit 1; }
  rm /tmp/said
}
nothing_installed() {
  [ ! -e "$HOME/.local/bin/microbox" ]
  [ -z "$(find "$root" -mindepth 1 ! -name .lock)" ]
}
files() { find "$@" -printf '%p %y %m %s %T@ %l\n' | sort; }
project() {
  git init --quiet ~/project
  # Without git's own maintenance, which would go on beside the test.
  git -C ~/project -c maintenance.auto=false -c user.name=user -c user.email=user@example.org \
    commit --quiet --allow-empty --message start
}
# Everything but a box: no image is in reach here, and no KVM, only what machine() puts in its
# place. The run does all that comes before the box, and then fails to start it.
use_microbox() {
  if microbox fetch --image microbox-base --store ~/store; then return 1; fi
  rm -rf ~/store
  if (cd ~/project && microbox run --task true --dev-image example.org/none:1) > /tmp/said 2>&1; then
    return 1
  fi
  cat /tmp/said
  grep -qF "cannot create the box" /tmp/said
  rm /tmp/said
  microbox stop --all
}
EOF

# --- The scenarios ----------------------------------------------------------------------------

serve "$work/github"

scenario "it installs, a second time changes nothing, and removing it leaves nothing"
machine with-kvm
as_user <<'EOF'
# All that this user can see; what is only root's is nothing that this user made.
everything() {
  { find / -xdev \( -path /proc -o -path /sys -o -path /dev \) -prune -o -print 2> /dev/null || true
    find /dev/shm; } | sort
}
project
touch /tmp/before /tmp/after
everything > /tmp/before
install
# The next login has it on its PATH, as Ubuntu's own profile does it.
[ "$(bash -lc 'microbox --version')" = "microbox $VERSION" ]
[ "$("$root/$VERSION/microbox-private/msb" --version)" = "msb $RUNTIME_VERSION" ]
files "$root" "$HOME/.local/bin" > /tmp/first
install
files "$root" "$HOME/.local/bin" | diff /tmp/first -
rm /tmp/first
export PATH="$HOME/.local/bin:$PATH"
use_microbox
echo "What it left:"
everything | comm -13 /tmp/before - | tee /tmp/left
grep -qx "$HOME/project/.git/microbox-worktrees.lock" /tmp/left
rm /tmp/left
# Only a run that had its image, or that was killed, leaves these.
mkdir -p ~/.microbox/cache/x ~/.microbox/01234567/x "/tmp/microbox-worktrees-$(id -u)/x" ~/.sigstore/x
echo "Removing it:"
cat /test/remove
sh -eu /test/remove
everything > /tmp/after
# What the document says that stays: the events of the runs, in the project, and the empty lock
# file in its git directory. And directories that belong to no program, and that were not there
# on this machine.
comm -13 /tmp/before /tmp/after |
  grep -v "^$HOME/project/.microbox-runs\(/[^/]*[.]jsonl\)\{0,1\}$" |
  grep -vx "$HOME/project/.git/microbox-worktrees.lock" > /tmp/stays
printf '%s\n' ~/.local ~/.local/bin ~/.local/share ~/.local/state | sort | diff /tmp/stays -
EOF

scenario "without KVM, or without the right to use it, it says so and installs"
machine
as_user <<'EOF'
install 2>&1 | tee /tmp/said
grep -qF "/dev/kvm is missing" /tmp/said
[ "$(~/.local/bin/microbox --version)" = "microbox $VERSION" ]
EOF
machine with-kvm
as_user <<'EOF'
install 2>&1 | tee /tmp/said
if grep -F /dev/kvm /tmp/said; then exit 1; fi
EOF
docker exec "$name" chmod 660 /dev/kvm
as_user <<'EOF'
install 2>&1 | tee /tmp/said
grep -qF "/dev/kvm is not open to you" /tmp/said
EOF

scenario "microbox setup: the group for KVM, and the login that it needs"
machine with-kvm
echo install | as_user
docker exec "$name" sh -c 'groupadd kvm && chgrp kvm /dev/kvm && chmod 660 /dev/kvm'
as_user <<'EOF' &
# This login stays until the end. The user has no `sudo`, so root runs the command.
~/.local/bin/microbox setup --check --json > /tmp/looked && exit 1
grep -qF '"commands":["usermod -aG kvm user"]' /tmp/looked
# Without an answer it changes nothing, and with `--yes` it cannot.
~/.local/bin/microbox setup < /dev/null 2> /tmp/said && exit 1
grep -qF 'microbox setup --yes' /tmp/said
~/.local/bin/microbox setup --yes 2> /tmp/said && exit 1
cat /tmp/said
grep -qF 'run it as root yourself' /tmp/said
touch /tmp/shown
until [ -e /tmp/joined ]; do sleep 0.1; done
~/.local/bin/microbox setup --yes 2> /tmp/said && exit 1
cat /tmp/said
grep -qF 'YOU HAVE TO LOG IN AGAIN' /tmp/said
EOF
login="$!"
until docker exec "$name" test -e /tmp/shown; do
  kill -0 "$login" 2> /dev/null || fail "setup did not show the command"
  sleep 0.1
done
docker exec "$name" usermod -aG kvm user
docker exec "$name" touch /tmp/joined
wait "$login"
# A new login. Now everything is there but the image of the demo.
as_user <<'EOF'
~/.local/bin/microbox setup --check | tee /tmp/said
if grep -E 'MISSING|NEW LOGIN' /tmp/said; then exit 1; fi
if ~/.local/bin/microbox setup --yes 2> /tmp/said; then exit 1; fi
cat /tmp/said
grep -qF 'this machine is ready' /tmp/said
EOF

scenario "an installation that was killed can be repeated"
# The server opens the runtime for the download and then waits for somebody to write to it.
cp -Rl "$work/github" "$work/stuck"
rm "$work/stuck/$runtime_file"
mkfifo "$work/stuck/$runtime_file"
serve "$work/stuck"
machine
as_user <<'EOF'
# The pattern does not find itself in the command line of this shell.
setsid sh /test/install &
until grep -qsa '[m]icrosandbox-linux' /proc/[0-9]*/cmdline; do sleep 0.1; done
kill -KILL -- "-$!"
wait "$!" || true
[ -n "$(find "$root" -name '.install-*')" ]
[ ! -e ~/.local/bin/microbox ] && [ ! -e "$root/$VERSION" ]
EOF
serve "$work/github"
as_user <<'EOF'
install
[ "$(~/.local/bin/microbox --version)" = "microbox $VERSION" ]
[ -z "$(find "$root" -name '.install-*')" ]
EOF

scenario "another microsandbox and another cosign on the machine are neither used nor changed"
machine with-kvm
as_user <<'EOF'
project
mkdir -p ~/.microsandbox/bin ~/.microsandbox/sandboxes/theirs ~/other
echo '{"theirs": true}' > ~/.microsandbox/config.json
for program in ~/.microsandbox/bin/msb ~/other/msb ~/other/cosign; do
  printf '#!/bin/sh\ntouch /tmp/started\n' > "$program"
  chmod 755 "$program"
done
export PATH="$HOME/.local/bin:$HOME/other:$PATH"
files ~/.microsandbox ~/other > /tmp/theirs
install
use_microbox
files ~/.microsandbox ~/other | diff /tmp/theirs -
[ ! -e /tmp/started ]
EOF

for changed in "$own/microbox" "$own/microbox.sigstore.json" "$cosign_file" "$runtime_file"; do
  scenario "one byte more in ${changed##*/}: refused"
  rm -rf "$work/changed"
  cp -Rl "$work/github" "$work/changed"
  rm "$work/changed/$changed"
  { cat "$work/github/$changed"; echo; } > "$work/changed/$changed"
  serve "$work/changed"
  machine
  as_user <<EOF
refused "https://github.com/$changed is not the file that this release was made with"
nothing_installed
EOF
done
rm -rf "$work/changed" "$work/stuck"

scenario "a genuine signature that somebody else made: refused by the real cosign"
# cosign itself serves as the program: its makers sign it the same way.
mkdir "$work/foreign"
cp "$downloads/cosign-linux-amd64" "$work/foreign/microbox"
cp "$downloads/cosign-linux-amd64.sigstore.json" "$work/foreign/microbox.sigstore.json"
TAG="v$version" sh .github/scripts/install-script.sh "$work/foreign"
github "$work/foreign-github" "$work/foreign" "$downloads/cosign-linux-amd64"
serve "$work/foreign-github"
machine
as_user <<'EOF'
refused "the signature of microbox is not the one of its release workflow"
nothing_installed
EOF
# The control: only the name of the signer was wrong. With the right one it gets to the next
# check, where cosign is not microbox.
sed -i -e 's|--certificate-identity "[^"]*"|--certificate-identity keyless@projectsigstore.iam.gserviceaccount.com|' \
  -e 's|--certificate-oidc-issuer [^ ]*|--certificate-oidc-issuer https://accounts.google.com|' \
  "$work/foreign-github/$latest"
as_user <<'EOF'
refused "microbox does not start on this system"
nothing_installed
EOF

# The next release, whose program is a script. Nobody signed it for this repository, so where the
# update has to get past that check, a stand-in replaces the installed cosign.
next=99.0.0
mkdir "$work/next"
printf '#!/bin/sh\necho "microbox %s"\n' "$next" > "$work/next/microbox"
echo "no signature: this program is no release" > "$work/next/microbox.sigstore.json"
TAG="v$next" sh .github/scripts/install-script.sh "$work/next"
agreed "$work/next/install.sh"
github "$work/next-files" "$work/next" "$agreeing"
rm -r "$work/next-files/pmkDev/agent-microbox/releases/latest"
newer="$work/next-files/pmkDev/agent-microbox/releases/download/v$next"
cp "$work/next/install.sh" "$newer/"
echo "no signature either" > "$newer/install.sh.sigstore.json"

# answers <files> <dir>: the same files with headers before them, and the way to the newest
# release.
answers() {
  local file
  while IFS= read -r file; do
    mkdir -p "$2/${file%/*}"
    { printf 'HTTP/1.0 200 OK\r\n\r\n'; cat "$1/$file"; } > "$2/$file"
  done < <(cd "$1" && find . -type f)
  printf 'HTTP/1.0 302 Found\r\nLocation: https://github.com/%s/tag/v%s\r\n\r\n' \
    pmkDev/agent-microbox/releases "$next" > "$2/pmkDev/agent-microbox/releases/latest"
}
answers "$work/next-files" "$work/next-github"

# installed_with <cosign>: a fresh machine with this version, which has this cosign.
installed_with() {
  local place="/home/user/.local/share/microbox/$version/microbox-private/cosign"
  serve "$work/github"
  machine
  echo install | as_user
  docker cp --quiet "$1" "$name:$place"
  docker exec "$name" sh -c "chown user:user '$place' && chmod 755 '$place'"
}

scenario "the pinned cosign, without network and with microbox's keys, accepts a genuine signature"
# As `microbox update` calls it. Before a release this is the signature of its install.sh, which every
# installed microbox will look at. Here nobody can make one, so it is one of cosign's makers.
if [ "$mode" = released ]; then
  cp "$given/install.sh" "$work/test/signed"
  cp "$given/install.sh.sigstore.json" "$work/test/signed.sigstore.json"
  identity="https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v$version"
  issuer=https://token.actions.githubusercontent.com
else
  cp "$downloads/cosign_checksums.txt" "$work/test/signed"
  cp "$downloads/cosign_checksums.txt.sigstore.json" "$work/test/signed.sigstore.json"
  identity=keyless@projectsigstore.iam.gserviceaccount.com
  issuer=https://accounts.google.com
fi
cp crates/microbox/src/image/sigstore-trusted-root.json "$work/test/"
installed_with "$downloads/cosign-linux-amd64"
as_user <<EOF
"\$root/\$VERSION/microbox-private/cosign" verify-blob \
  --trusted-root /dev/stdin --bundle /test/signed.sigstore.json \
  --certificate-identity "$identity" --certificate-oidc-issuer "$issuer" \
  -- /test/signed < /test/sigstore-trusted-root.json
EOF

scenario "microbox update installs the next release beside this one"
installed_with "$agreeing"
serve "$work/next-github" -HTTP
as_user <<'EOF'
files "$root/$VERSION" > /tmp/before
~/.local/bin/microbox update 2>&1 | tee /tmp/said
grep -qF "microbox 99.0.0 is installed" /tmp/said
[ "$(~/.local/bin/microbox --version)" = "microbox 99.0.0" ]
[ "$("$root/$VERSION/microbox" --version)" = "microbox $VERSION" ]
files "$root/$VERSION" | diff /tmp/before -
EOF

scenario "the next install.sh, genuinely signed by somebody else: refused by the real cosign"
cp "$downloads/cosign_checksums.txt" "$newer/install.sh"
cp "$downloads/cosign_checksums.txt.sigstore.json" "$newer/install.sh.sigstore.json"
answers "$work/next-files" "$work/next-foreign"
installed_with "$downloads/cosign-linux-amd64"
serve "$work/next-foreign" -HTTP
as_user <<'EOF'
if ~/.local/bin/microbox update > /tmp/said 2>&1; then exit 1; fi
cat /tmp/said
# The signature is good, only not this repository's.
grep -qF 'got "keyless@projectsigstore.iam.gserviceaccount.com"' /tmp/said
[ "$(~/.local/bin/microbox --version)" = "microbox $VERSION" ]
[ ! -e "$root/99.0.0" ]
rm -r ~/.local/state/microbox/update
EOF

scenario "what the question for a newer release sends, and how long it waits for the answer"
start_server "$work/github"
as_user <<'EOF'
sleep 1
# On a terminal, which `script` gives it. The run itself fails at once: there is no KVM.
run() {
  local from="$EPOCHREALTIME"
  script --quiet --return --command "$HOME/.local/bin/microbox run --task true" /dev/null > /tmp/said || true
  cat /tmp/said
  grep -qF "KVM is not available" /tmp/said
  if grep -i release /tmp/said; then exit 1; fi
  took="$(((${EPOCHREALTIME/./} - ${from/./}) / 1000))"
  echo "It took $took ms."
}
run
[ "$took" -ge 1000 ] && [ "$took" -lt 2500 ]
# Not again today.
run
[ "$took" -lt 1000 ]
EOF
docker logs "$name-server" 2> /dev/null | tr -d '\r' | tee "$work/sent"
diff "$work/sent" - <<'EOF' || fail "it sent something else"
GET /pmkDev/agent-microbox/releases/latest HTTP/1.1
Host: github.com
User-Agent: microbox
Accept: */*

EOF
rm -rf "$work"/next*

for system in old-glibc no-glibc; do
  scenario "a system that is not supported ($system): refused, and nothing changes"
  docker rm --force "$name" > /dev/null
  if docker run --interactive --name "$name" --network none "$image:$system" sh \
    < "$work/dist/install.sh" > "$work/said" 2>&1; then
    fail "it was installed"
  fi
  cat "$work/said"
  grep -qF https://amp-live-demo.philippkoulen.workers.dev "$work/said" || fail "no live demo named"
  changes="$(docker diff "$name")"
  [ -z "$changes" ] || fail "it changed: $changes"
done

printf '\nAll scenarios passed (%s, microbox %s).\n' "$mode" "$version"

#!/bin/sh
# Installs microbox for this user, with the runtime and the cosign it needs:
#
#   curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh
#
# What it does, what you trust and how to remove it:
# https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md
#
# It takes no options, and no variable changes what it installs. Everything is in functions, and
# the last line starts them: a script that arrived only in part does nothing.

# Filled in when a release is made (.github/scripts/install-script.sh).
version='@VERSION@'
microbox_sha256='@MICROBOX_SHA256@'
signature_sha256='@SIGNATURE_SHA256@'

# The versions are raised here, the rest by install/checksums.sh (images/README.md, Updating
# versions).
# renovate: datasource=crate depName=microsandbox
runtime_version="0.8.7"
runtime_sha256="7a7b6914f58bc0806585b128ce99b26088b2572a42be87531ef4424281b42572"
runtime_library="libkrunfw.so.5.6.1"
# renovate: datasource=github-releases depName=sigstore/cosign
cosign_version="v3.1.7"
cosign_sha256="51c91de4d1a42872db0067b48518175e8cb08f6c1d53c21bdc8cb1c552f53afe"

# In bytes. It follows from the paths of the runtime (LONGEST_BOXES_DIR in the adapter).
home_limit=36

# The keys that Sigstore signs with, so that the signature is checked without network and without
# asking anybody but this script.
trusted_root() {
  cat <<'TRUSTED_ROOT'
@TRUSTED_ROOT@
TRUSTED_ROOT
}

stop() {
  printf 'microbox: %s\n' "$*" >&2
  exit 1
}

unsupported() {
  cat >&2 <<EOF
microbox: it cannot be installed here: $1.

It needs Linux on x86_64 with glibc 2.39 or newer, for example Ubuntu 24.04, also in WSL2.
Nothing was changed. The live demo shows boxes at work without an installation:
https://amp-live-demo.philippkoulen.workers.dev
EOF
  exit 1
}

check_system() {
  system="$(uname -s)"
  [ "$system" = Linux ] || unsupported "this is $system, not Linux"
  machine="$(uname -m)"
  [ "$machine" = x86_64 ] || unsupported "this machine is $machine, not x86_64"
  libc="$(getconf GNU_LIBC_VERSION 2> /dev/null)" || libc=""
  case "$libc" in
    "glibc "[0-9]*.[0-9]*) ;;
    *) unsupported "this system has no glibc" ;;
  esac
  libc="${libc#glibc }"
  major="${libc%%.*}"
  minor="${libc#*.}"
  minor="${minor%%[!0-9]*}"
  if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -lt 39 ]; }; then
    unsupported "this system has glibc $libc"
  fi
  [ "$(getconf LONG_BIT)" = 64 ] || unsupported "the programs of this system are 32-bit"
}

# Everything that can stop the installation and is known before it changes anything.
check_user() {
  for tool in curl find flock gzip sha256sum tar wc; do
    command -v "$tool" > /dev/null ||
      stop "it needs the program \`$tool\`, which is not here. Nothing was changed."
  done
  case "${HOME:-}" in
    /*) [ -d "$HOME" ] || stop "HOME is no directory: $HOME" ;;
    *) stop "HOME is not an absolute path" ;;
  esac
  # microbox keeps its boxes in ~/.microbox, and the runtime makes sockets below that. Linux
  # allows 107 bytes for the path of a socket; microbox itself has the same limit.
  length="$(($(printf '%s' "$HOME" | wc -c)))"
  [ "$length" -le "$home_limit" ] ||
    stop "your home directory has too long a path: $HOME has $length bytes, and microbox can start boxes only below one of at most $home_limit bytes. Nothing was changed."
  root="$HOME/.local/share/microbox"
  bin="$HOME/.local/bin"
  link="$bin/microbox"
  linked=""
  if [ -L "$link" ]; then
    linked="$(readlink "$link")"
  fi
  case "$linked" in
    "$root"/*) ;;
    *)
      if [ -L "$link" ] || [ -e "$link" ]; then
        stop "$link is there already and not from this script. Move it away first. Nothing was changed."
      fi
      ;;
  esac
}

# Without KVM there is no box (ADR-0007), but it can be set up later, so this is no reason to stop.
note_kvm() {
  if [ ! -e /dev/kvm ]; then
    kvm="this machine has no KVM (/dev/kvm is missing)"
  elif [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; then
    kvm="you may not use KVM on this machine (/dev/kvm is not open to you)"
  else
    return 0
  fi
  cat >&2 <<EOF
Note: $kvm, and microbox starts no box without it.
The installation does not need it and goes on. What you can do:
https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md#kvm

EOF
}

# Removes what an unfinished installation left. It never counted as one.
clean_up() {
  if [ -n "$stage" ]; then
    rm -rf "$stage"
  fi
  rm -f "$bin/.microbox-new"
}

# Whether the directory of this version is as it was installed. A program that others can write
# to is refused by microbox, so it counts as damaged.
intact() {
  [ -d "$root/$version" ] && (
    cd "$root/$version" &&
      grep -qxF "$microbox_sha256  microbox" SHA256SUMS &&
      grep -qxF "$cosign_sha256  microbox-private/cosign" SHA256SUMS &&
      sha256sum --check --strict --status SHA256SUMS &&
      [ -x microbox ] && [ -x microbox-private/msb ] && [ -x microbox-private/cosign ] &&
      odd="$(find . ! -type d ! -type f -o ! -user "$(id -u)" -o -perm /022)" &&
      [ -z "$odd" ]
  ) 2> /dev/null
}

# download <what> <address> <SHA-256> <file>
download() {
  printf 'Downloading %s\n' "$1"
  # Descriptor 9 is the lock, which must not outlive this script. The name is not curl's own, which
  # would tell the server its version. A slow download takes as long as it needs, but one that gets
  # nothing for 30 seconds is tried again, and then given up.
  curl --fail --location --proto '=https' --connect-timeout 30 --speed-limit 1 --speed-time 30 \
    --retry 3 "$progress" --show-error --user-agent microbox --output "$4" "$2" 9>&- ||
    stop "cannot download $2. What was installed before is unchanged."
  found="$(sha256sum < "$4")"
  found="${found%% *}"
  [ "$found" = "$3" ] ||
    stop "$2 is not the file that this release was made with, so it was not used: its SHA-256 is $found, not $3. What was installed before is unchanged."
}

# Puts this version together in $stage and moves it to its place as a whole.
install_version() {
  new="$stage/$version"
  mkdir "$new" "$new/microbox-private" "$stage/home"
  # The umask does not count in a directory with a default ACL.
  chmod 755 "$new" "$new/microbox-private"
  release="https://github.com/pmkDev/agent-microbox/releases/download/v$version"

  download "microbox $version" "$release/microbox" "$microbox_sha256" "$new/microbox"
  download "its signature" "$release/microbox.sigstore.json" "$signature_sha256" \
    "$stage/microbox.sigstore.json"
  download "cosign $cosign_version (about 150 MB)" \
    "https://github.com/sigstore/cosign/releases/download/$cosign_version/cosign-linux-amd64" \
    "$cosign_sha256" "$new/microbox-private/cosign"
  download "the runtime, microsandbox $runtime_version" \
    "https://github.com/superradcompany/microsandbox/releases/download/v$runtime_version/microsandbox-linux-x86_64.tar.gz" \
    "$runtime_sha256" "$stage/runtime.tar.gz"

  printf 'Checking the signature of microbox\n'
  chmod 755 "$new/microbox-private/cosign"
  trusted_root > "$stage/trusted_root.json"
  # An empty environment: cosign reads options from it.
  env -i HOME="$stage/home" "$new/microbox-private/cosign" verify-blob \
    --trusted-root "$stage/trusted_root.json" \
    --bundle "$stage/microbox.sigstore.json" \
    --certificate-identity "https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/v$version" \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    "$new/microbox" > "$stage/cosign.log" 2>&1 9>&- || {
    cat "$stage/cosign.log" >&2
    stop "the signature of microbox is not the one of its release workflow, so it was not used. What was installed before is unchanged."
  }

  tar -xzf "$stage/runtime.tar.gz" -C "$new/microbox-private" --no-same-owner \
    msb "$runtime_library"
  chmod 644 "$new/microbox-private/$runtime_library"
  chmod 755 "$new/microbox" "$new/microbox-private/msb"
  "$new/microbox" --version > /dev/null 9>&- ||
    stop "microbox does not start on this system. What was installed before is unchanged."
  (cd "$new" && sha256sum microbox microbox-private/* > SHA256SUMS)
  chmod 644 "$new/SHA256SUMS"

  # Only a damaged one is there already.
  if [ -e "$root/$version" ]; then
    mv "$root/$version" "$stage/replaced"
  fi
  mv "$new" "$root/$version"
}

report() {
  if [ -n "$changed" ]; then
    printf '\nmicrobox %s is installed: %s\n' "$version" "$link"
  else
    printf 'microbox %s is already installed: %s\n' "$version" "$link"
  fi
  case ":${PATH:-}:" in
    *":$bin:"*)
      first="$(command -v microbox)" || first=""
      if [ "$first" != "$link" ]; then
        printf 'Another microbox comes first on your PATH: %s\n' "$first"
      fi
      ;;
    *)
      # The user's shell expands $HOME, not this script.
      # shellcheck disable=SC2016
      printf '\n%s is not on your PATH. Ubuntu adds it when you log in again. For this terminal:\n\n  %s\n' \
        "$bin" 'export PATH="$HOME/.local/bin:$PATH"'
      ;;
  esac
  if [ -n "$changed" ]; then
    # The name of the command, not its output.
    # shellcheck disable=SC2016
    printf '\n`microbox setup` looks at what a box needs on this machine, and brings what is missing after you say yes.\n'
  fi
  printf '\nHow to remove it: https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md#remove-microbox\n'
}

main() {
  set -eu
  # Whatever the user's umask is: microbox refuses programs that others can write to.
  umask 022
  unset CDPATH TAR_OPTIONS
  [ "$#" -eq 0 ] || stop "install.sh takes no options"
  case "$version" in
    [0-9]*) ;;
    *) stop "this is the template of install.sh. Take the one of a release: https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh" ;;
  esac
  check_system
  check_user
  note_kvm

  mkdir -p "$root" "$bin"
  exec 9>> "$root/.lock"
  flock -n 9 || stop "another installation is running"
  stage=""
  trap clean_up EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  # Of runs that were killed: only one runs at a time.
  rm -rf "$root"/.install-*

  progress=--silent
  if [ -t 2 ]; then
    progress=--progress-bar
  fi
  changed=""
  if ! intact; then
    stage="$(mktemp -d "$root/.install-XXXXXX")"
    install_version
    changed=yes
  fi
  # Last, and in one step: until here the version from before is the one that runs.
  if [ "$linked" != "$root/$version/microbox" ]; then
    ln -sfn "$root/$version/microbox" "$bin/.microbox-new"
    mv -fT "$bin/.microbox-new" "$link"
    changed=yes
  fi
  report
}

# Not the terminal, and not the rest of this script when it comes through a pipe.
main "$@" < /dev/null

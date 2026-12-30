#!/bin/sh
# Writes the notes of the release of $TAG to the file given as argument (ticket #137).
#
# They start with what is new, what breaks and how to update, which a person writes in
# release-notes/$TAG.md: exactly those three sections, in that order, none of them empty. Without
# them nothing is written and the release fails. Then come the installation, the download of the
# program, the CLI image and the agent images that the program pins.
#
# Usage: release-notes.sh <output file>, from the repository's root, with TAG, REPOSITORY, IMAGE,
# DIGEST (of the pushed CLI image), SHA256 and GLIBC (of the program) and RUSTC set.
set -eu

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <output file>" >&2
  exit 2
fi
out="$1"
: "${TAG:?}" "${REPOSITORY:?}" "${IMAGE:?}" "${DIGEST:?}" "${SHA256:?}" "${GLIBC:?}" "${RUSTC:?}"

written="release-notes/$TAG.md"
# Lines in a code block are text, also those that start with "#".
if ! { [ -f "$written" ] && LC_ALL=C awk '
  function refuse(why) { print FILENAME ":" FNR ": " why > "/dev/stderr"; bad = 1 }
  function text() { if (n) filled = 1; else refuse("text before the first section") }
  function end_section() { if (n && !filled) refuse("the section \047" want[n] "\047 has no text") }
  BEGIN { want[1] = "## What is new"; want[2] = "## What breaks"; want[3] = "## How to update" }
  { line = $0; sub(/^ ? ? ?/, "", line) }
  match(line, /^(```+|~~~+)/) {
    mark = substr(line, 1, 1); rest = substr(line, RLENGTH + 1)
    if (!fence && !(mark == "`" && rest ~ /`/)) { fence = RLENGTH; fence_mark = mark; text(); next }
    if (fence && mark == fence_mark && RLENGTH >= fence && rest !~ /[^ \t]/) { fence = 0; next }
  }
  fence { next }
  /<!--/ { refuse("an HTML comment hides what follows it") }
  line ~ /^##?([ \t]|$)/ {
    end_section()
    if (line != want[++n]) refuse("\047" line "\047 is not expected here")
    filled = 0
    next
  }
  line ~ /^###/ { next }
  NF { text() }
  END {
    end_section()
    if (fence) refuse("a code block is not closed")
    if (n != 3) refuse("not all sections are there")
    exit bad
  }
' "$written"; }; then
  echo "$written must hold the sections '## What is new', '## What breaks' and '## How to update'," >&2
  echo "in that order, each with text, and nothing before them or beside them." >&2
  exit 1
fi

ref="$IMAGE@$DIGEST"
copy="COPY --from=$IMAGE:$TAG@$DIGEST"
licences="/usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt"
download="https://github.com/$REPOSITORY/releases/download/$TAG"
identity="https://github.com/$REPOSITORY/.github/workflows/release.yml@refs/tags/$TAG"
issuer="https://token.actions.githubusercontent.com"

{
  cat "$written"
  cat <<EOF

Only the newest 0.x release gets fixes.

## Install

On Linux x86_64 with glibc 2.39 or newer, for one user and without \`sudo\`, together with the runtime and \`cosign\` that it needs:

\`\`\`sh
curl -fsSL $download/install.sh | sh
\`\`\`

On Windows 11 x86_64 this command in PowerShell brings WSL2 and Ubuntu 24.04, asks before each step, and installs the newest release there:

\`\`\`powershell
powershell -NoProfile -Command "irm https://github.com/$REPOSITORY/releases/latest/download/install.ps1 | iex"
\`\`\`

What the scripts check and how to remove it: [docs/install.md](https://github.com/$REPOSITORY/blob/$TAG/docs/install.md).

## The program

\`microbox\` for linux x86_64, attached to this release: sha256 \`$SHA256\`, needs glibc >= $GLIBC and libgcc_s. It is byte for byte the program in the CLI image below. To run boxes, the host also needs what is listed there.

Download it, check it and run it. The checksum only shows that the download is whole. The signature, checked with cosign 3, shows that the release workflow of this repository made the file on the tag $TAG.

\`\`\`sh
curl -fLO $download/microbox
curl -fLO $download/microbox.sha256
curl -fLO $download/microbox.sigstore.json
sha256sum -c microbox.sha256
cosign verify-blob --bundle microbox.sigstore.json \\
  --certificate-identity $identity \\
  --certificate-oidc-issuer $issuer \\
  microbox
chmod +x microbox
./microbox --version
\`\`\`

To verify on a host without network, bring Sigstore's keys along. On a machine with network:

\`\`\`sh
cosign initialize
cp ~/.sigstore/root/tuf-repo-cdn.sigstore.dev/targets/trusted_root.json .
\`\`\`

Then, with \`trusted_root.json\` beside the two downloaded files:

\`\`\`sh
cosign verify-blob --trusted-root trusted_root.json --bundle microbox.sigstore.json \\
  --certificate-identity $identity \\
  --certificate-oidc-issuer $issuer \\
  microbox
\`\`\`

## CLI image

\`$ref\`

Contains the program \`/usr/local/bin/microbox\` (linux x86_64, sha256 \`$SHA256\`, needs glibc >= $GLIBC and libgcc_s, built with $RUSTC). Not runnable on its own: copy the binary, with the licences of the crates in it, into your image.

\`\`\`dockerfile
$copy /usr/local/bin/microbox /usr/local/bin/microbox
$copy $licences $licences
\`\`\`

The host or image that runs it also needs KVM, the microsandbox runtime \`msb\` 0.8.7 (INV-03), \`cosign\` and \`git\`.

The licences of the third-party crates in the binary, and where to get their source, are in \`THIRD-PARTY-LICENSES.txt\`, in the image and attached to this release. Pass that file on when you pass on the binary.

## Verify

\`\`\`sh
cosign verify $ref \\
  --certificate-identity $identity \\
  --certificate-oidc-issuer $issuer
gh attestation verify oci://$ref --repo $REPOSITORY \\
  --signer-workflow $REPOSITORY/.github/workflows/release.yml --source-ref refs/tags/$TAG
\`\`\`

## Agent images pinned in this binary

\`\`\`json
EOF
  cat images/image-digests.json
  echo '```'
} > "$out"

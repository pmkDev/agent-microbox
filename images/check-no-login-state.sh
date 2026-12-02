#!/usr/bin/env bash
# INV-24: no interactive agent login state may be baked into an image.
#
# Usage: images/check-no-login-state.sh <image-ref>
#
# Exports the image filesystem on the host and scans it from the outside, so the
# check does not depend on any tool inside the image. Fails (exit 1) when a
# known login or credential file exists anywhere, or when a Claude Code user
# config (.claude.json) carries an account or API key entry. Exit 2: usage or
# tooling error.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <image-ref>" >&2
    exit 2
fi
image="$1"

work="$(mktemp -d)"
cid=""
cleanup() {
    [ -n "$cid" ] && docker rm -f "$cid" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

cid="$(docker create "$image" /bin/true)"
docker export "$cid" > "$work/rootfs.tar"
tar -tf "$work/rootfs.tar" | sed -e 's|^\./||' -e 's|/$||' > "$work/paths"

# Login and credential files of agents and the tools they drive.
forbidden='(^|/)(\.claude/\.credentials\.json|\.codex/auth\.json|\.config/gh/hosts\.yml|\.git-credentials|\.netrc|\.docker/config\.json|\.config/gcloud/credentials\.db|\.config/gcloud/application_default_credentials\.json|\.aws/credentials|\.anthropic/[^/]+|\.config/anthropic/[^/]+)$'

status=0
if grep -E "$forbidden" "$work/paths" > "$work/hits"; then
    echo "INV-24 violation: login state found in $image:" >&2
    sed 's/^/  /' "$work/hits" >&2
    status=1
fi

# .claude.json is Claude Code's user config; it may exist, but must not hold an
# account or an API key.
grep -E '(^|/)\.claude\.json$' "$work/paths" > "$work/configs" || true
while IFS= read -r path; do
    mkdir -p "$work/x"
    tar -xf "$work/rootfs.tar" -C "$work/x" "$path" 2>/dev/null \
        || tar -xf "$work/rootfs.tar" -C "$work/x" "./$path"
    if grep -E -q '"(oauthAccount|primaryApiKey|apiKey|customApiKeyResponses)"' "$work/x/$path"; then
        echo "INV-24 violation: $path in $image holds account or API key data" >&2
        status=1
    fi
done < "$work/configs"

# .npmrc with an auth token.
grep -E '(^|/)\.npmrc$' "$work/paths" > "$work/npmrcs" || true
while IFS= read -r path; do
    mkdir -p "$work/x"
    tar -xf "$work/rootfs.tar" -C "$work/x" "$path" 2>/dev/null \
        || tar -xf "$work/rootfs.tar" -C "$work/x" "./$path"
    if grep -E -q '_authToken|_auth|_password' "$work/x/$path"; then
        echo "INV-24 violation: $path in $image holds a registry token" >&2
        status=1
    fi
done < "$work/npmrcs"

if [ "$status" -eq 0 ]; then
    echo "INV-24: no login state in $image ($(wc -l < "$work/paths") paths scanned)"
fi
exit "$status"

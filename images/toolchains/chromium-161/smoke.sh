#!/bin/sh
# Runs in microbox-base as the user `agent`, without a network, with the bundle at its place and
# `bin` on PATH (images/toolchains/check.sh). $1 is the bundle's version.
set -eu

chrome-headless-shell --version | grep -wF "$1"
# A page renders: its script runs, and its text has a width, which takes a font. Without a
# sandbox of its own: the box is the one (docs/limits.md).
mkdir -p /tmp/smoke
cat > /tmp/smoke/page.html <<'PAGE'
<p><span id="text">a box in a box</span></p>
<script>
  const width = document.getElementById("text").getBoundingClientRect().width;
  document.body.append(width > 40 ? "text-has-a-width" : "no-font");
</script>
PAGE
chrome-headless-shell --headless --no-sandbox --dump-dom file:///tmp/smoke/page.html \
    > /tmp/smoke/dom.html 2> /tmp/smoke/log || { cat /tmp/smoke/log >&2; exit 1; }
grep -q text-has-a-width /tmp/smoke/dom.html
# A Playwright of another version is told so, in words of ours.
for other in "$PLAYWRIGHT_BROWSERS_PATH"/chromium_headless_shell-1259/*/*headless*shell \
    "$PLAYWRIGHT_BROWSERS_PATH"/chromium-1140/chrome-linux/chrome; do
    if "$other" 2> /tmp/smoke/other; then exit 1; fi
    grep -q 'which only Playwright' /tmp/smoke/other
done

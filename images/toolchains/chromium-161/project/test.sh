#!/bin/sh
# Renders the page of this project and checks what its script made of it. Offline, and with
# nothing but the bundle; the box tests run a Playwright test on top (tests/run_l2.rs).
set -eu
chrome-headless-shell --headless --no-sandbox --dump-dom "file://$PWD/page.html" > dom.html
grep -q '<li>box</li><li>bundle</li><li>browser</li>' dom.html
rm dom.html

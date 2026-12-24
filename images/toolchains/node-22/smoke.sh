#!/bin/sh
# Runs in microbox-base as the user `agent`, without a network, with the bundle at its place and
# `bin` on PATH (images/toolchains/check.sh). $1 is the bundle's version.
set -eu

test "$(node --version)" = "v$1"
npm --version
npx --version
tsc --version
# The programs of an installed package run, and their scripts find this node.
mkdir -p /tmp/smoke/node_modules/.bin
cd /tmp/smoke
printf '#!/usr/bin/env node\nconsole.log(process.version)\n' > node_modules/.bin/version
chmod +x node_modules/.bin/version
echo '{"name": "smoke", "private": true, "scripts": {"version-of": "version"}}' > package.json
test "$(npm run --silent version-of)" = "v$1"
node -e '
  const crypto = require("node:crypto");
  const zlib = require("node:zlib");
  const text = Buffer.from("a box in a box");
  if (!zlib.gunzipSync(zlib.gzipSync(text)).equals(text)) process.exit(1);
  if (crypto.createHash("sha256").update(text).digest("hex").length !== 64) process.exit(1);
  new Intl.DateTimeFormat("de-DE").format(new Date());
'

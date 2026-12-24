#!/usr/bin/env bash
# Puts the Node of the official image and a TypeScript compiler into their directory in the box,
# so that they need nothing of the box's image but glibc. Runs in the build stage of the
# Dockerfile.
#
# Usage: relocate.sh <directory in the box> <npm package of the TypeScript compiler> <npm package of npm>
set -euo pipefail
# shellcheck source=images/toolchains/debian.sh
. "$(dirname "$0")/debian.sh"

home="$1"
modules="$home/lib/node_modules"
mkdir -p "$home/bin" "$modules/typescript"
cp -a /usr/local/bin/node /usr/local/LICENSE "$home/"
mv "$home/node" "$home/bin/node"
# Without corepack, which only downloads other package managers.
mkdir "$modules/npm"
tar -xzf "$3" -C "$modules/npm" --strip-components=1 --no-same-owner
chmod 0755 "$modules/npm/bin/npm-cli.js" "$modules/npm/bin/npx-cli.js"
tar -xzf "$2" -C "$modules/typescript" --strip-components=1 --no-same-owner
ln -s ../lib/node_modules/npm/bin/npm-cli.js "$home/bin/npm"
ln -s ../lib/node_modules/npm/bin/npx-cli.js "$home/bin/npx"
ln -s ../lib/node_modules/typescript/bin/tsc "$home/bin/tsc"
ln -s ../lib/node_modules/typescript/bin/tsserver "$home/bin/tsserver"
chmod 0755 "$modules/typescript/bin/tsc" "$modules/typescript/bin/tsserver"
# npm would look for a newer npm, which every offline box denies and records.
echo 'update-notifier=false' > "$modules/npm/npmrc"

bring_libraries "$home" "$home/lib" "$home/bin"

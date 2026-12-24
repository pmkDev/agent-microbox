#!/bin/sh
# Builds and tests this project offline.
set -eu
npm run build
npm test

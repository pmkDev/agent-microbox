#!/bin/sh
# Runs the Playwright test of this project. The test in ../../run_l2.rs puts Playwright into
# node_modules first.
set -eu
node node_modules/@playwright/test/cli.js test --reporter=line

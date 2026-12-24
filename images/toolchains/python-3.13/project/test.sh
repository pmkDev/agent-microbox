#!/bin/sh
# Builds and tests this project offline.
set -eu
python3 -m venv /tmp/words-venv
/tmp/words-venv/bin/python -m compileall -q .
/tmp/words-venv/bin/python -m unittest

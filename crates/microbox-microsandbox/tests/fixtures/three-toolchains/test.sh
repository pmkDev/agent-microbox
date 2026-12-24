#!/bin/sh
# Builds and tests the project offline. The Python tests load the Rust library and run the
# compiled TypeScript, so none of the three toolchains can be missing.
set -eu
(cd engine && cargo fmt --check && cargo clippy --offline --locked --all-targets -- -D warnings &&
    cargo test --offline --locked && cargo build --offline --locked --release)
npm --prefix web run build
python3 -m unittest -v

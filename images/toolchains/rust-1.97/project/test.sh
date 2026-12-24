#!/bin/sh
# Builds and tests this project offline.
set -eu
cargo fmt --all --check
cargo clippy --offline --locked --workspace --all-targets -- -D warnings
cargo test --offline --locked --workspace
cargo build --offline --locked --release
test "$(target/release/words)" = "A BOX IN A BOX: 5 words"

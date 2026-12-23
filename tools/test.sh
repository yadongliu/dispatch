#!/bin/sh
# Every check that needs no other checkout: format, lints, Rust tests, and the JavaScript CLI tests.
# Needs Node 22 or newer, Python 3, and OpenSSL for the JavaScript tests.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy --quiet --all-targets -- -D warnings
cargo test --quiet
cargo build --quiet --bins --examples
node --test js-tests/*.test.mjs

#!/bin/sh
# Builds the website grind tracker's status bar reader into web/grind/reader.wasm.
# Needs only: rustup target add wasm32-unknown-unknown (no wasm-bindgen; the glue is web/grind/reader-worker.js).
# After a rebuild, bump READER_VERSION in web/grind/reader-worker.js and frontend/src/lib/grind-screen.ts.
set -eu
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
cargo build --release --locked --target wasm32-unknown-unknown -p grind-reader-wasm
mkdir -p ../web/grind
cp "$target/wasm32-unknown-unknown/release/grind_reader_wasm.wasm" ../web/grind/reader.wasm
ls -l ../web/grind/reader.wasm

#!/usr/bin/env bash
# Builds the guest page for the internet (#336): the UI with relative paths,
# plus the wasm iroh client (crates/weblink) in weblink/, into apps/ui/dist-web
# (or $1). Publish that folder's contents as a static site (README, "The jam
# page").
#
# Needs the wasm32-unknown-unknown Rust target, wasm-bindgen-cli 0.2.129
# (`cargo install wasm-bindgen-cli --version =0.2.129 --locked`) and a clang
# that builds for wasm (ring's C), here the Android NDK's ($NDK_HOME).
# wasm-opt (binaryen) shrinks the wasm further where installed.
set -euo pipefail
cd "$(dirname "$0")/.."
out=$(realpath -m "${1:-apps/ui/dist-web}")
llvm="${NDK_HOME:?set NDK_HOME to the Android NDK}/toolchains/llvm/prebuilt/linux-x86_64/bin"

# The wasm is published: keep the builder's home folder out of its panic paths.
CC_wasm32_unknown_unknown="$llvm/clang" AR_wasm32_unknown_unknown="$llvm/llvm-ar" \
  CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=." \
  CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
  cargo build -p weblink --release --target wasm32-unknown-unknown

(cd apps/ui && npx vite build --base ./ --outDir "$out" --emptyOutDir)
wasm-bindgen --target web --no-typescript --out-dir "$out/weblink" \
  target/wasm32-unknown-unknown/release/weblink.wasm
if command -v wasm-opt > /dev/null; then
  wasm-opt -Os "$out/weblink/weblink_bg.wasm" -o "$out/weblink/weblink_bg.wasm"
fi
# Jam links open …/jam, which static hosts serve from jam.html.
cp "$out/index.html" "$out/jam.html"
# GitHub Pages: serve the files as they are, without Jekyll.
touch "$out/.nojekyll"
du -sh "$out/weblink/weblink_bg.wasm"

#!/bin/sh
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
# Builds the web page into apps/native/web/dist. Run from apps/native/:
#   LINA_WEB_FONT=<absolute path of a .ttf or .otf with Hangul> LINA_WEB_FONT_FAMILY=<its family> app/web/build.sh
# Needs wasm-bindgen-cli in the version of the wasm-bindgen crate in Cargo.lock; WASM_BINDGEN names
# another binary for it, CARGO another cargo. Any static file server can serve the result.
set -eu

: "${LINA_WEB_FONT:?set LINA_WEB_FONT to a font file with Hangul}"
: "${LINA_WEB_FONT_FAMILY:?set LINA_WEB_FONT_FAMILY to the family name of that font}"
export LINA_WEB_FONT LINA_WEB_FONT_FAMILY

target=wasm32-unknown-unknown
rustup target add "$target"
"${CARGO:-cargo}" build --locked --release -p lina-native-app --bin lina-proto-web --target "$target"

rm -rf web/dist
mkdir -p web/dist
"${WASM_BINDGEN:-wasm-bindgen}" --target web --no-typescript --out-dir web/dist --out-name lina_web \
  "${CARGO_TARGET_DIR:-target}/$target/release/lina-proto-web.wasm"
cp app/web/index.html web/dist/index.html
echo "built: web/dist"

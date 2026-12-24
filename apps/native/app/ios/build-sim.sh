#!/bin/sh
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
# Builds the iPhone simulator app, bundles it and signs it ad-hoc. Run from apps/native/:
#   app/ios/build-sim.sh
# CARGO names another cargo to build with.
set -eu

target=aarch64-apple-ios-sim
rustup target add "$target"
IPHONEOS_DEPLOYMENT_TARGET=15.0 "${CARGO:-cargo}" build --locked -p lina-native-app --bin lina-proto-ios --target "$target"
debug="${CARGO_TARGET_DIR:-target}/$target/debug"
app="$debug/LINA Proto.app"

rm -rf "$app"
mkdir -p "$app"
cp app/ios/Info.plist "$app/Info.plist"
cp "$debug/lina-proto-ios" "$app/lina-proto-ios"
codesign --force --sign - "$app"
echo "built: $app"

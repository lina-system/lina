#!/bin/sh
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
# Builds the macOS app, bundles and signs it. Run from apps/native/:
#   app/macos/bundle.sh
# The signature is ad-hoc unless LINA_SIGN_IDENTITY names an identity in the keychain. The identity
# is never printed. CARGO names another cargo to build with.
set -eu

"${CARGO:-cargo}" build --locked --release -p lina-native-app --bin lina-proto
release="${CARGO_TARGET_DIR:-target}/release"
app="$release/LINA Proto.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp app/macos/Info.plist "$app/Contents/Info.plist"
cp "$release/lina-proto" "$app/Contents/MacOS/lina-proto"

if [ -n "${LINA_SIGN_IDENTITY:-}" ]; then
  # codesign names the identity in its errors, so they are not shown.
  codesign --force --options runtime --timestamp --sign "$LINA_SIGN_IDENTITY" "$app" 2>/dev/null || {
    echo "signing with LINA_SIGN_IDENTITY failed" >&2
    exit 1
  }
  signed="with the given identity"
else
  codesign --force --sign - "$app"
  signed="ad-hoc"
fi
codesign --verify --deep --strict "$app"
echo "signed $signed: $app"

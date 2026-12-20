#!/usr/bin/env bash
# CodeQL traces these compiles. Bundling, codesign and the driver download are not Swift.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
swift="${SWIFT:-swift}"
package="$root/services/helper/macos/app"

"$swift" test --package-path "$package" --disable-keychain
"$swift" build --package-path "$package" -c release --disable-keychain

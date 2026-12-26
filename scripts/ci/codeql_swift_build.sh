#!/usr/bin/env bash
# CodeQL traces these compiles. Bundling, codesign and the driver download are not Swift.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
swift="${SWIFT:-swift}"
package="$root/services/helper/macos/app"

case "${1:-all}" in
    test|release|all) ;;
    *) echo 'Expected test, release or all' >&2; exit 2 ;;
esac
if [[ ${1:-all} != release ]]; then
    "$swift" test --package-path "$package" --disable-keychain
fi
if [[ ${1:-all} != test ]]; then
    "$swift" build --package-path "$package" -c release --disable-keychain
fi

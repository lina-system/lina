#!/usr/bin/env bash
# CodeQL traces these compiles. Bundling, codesign and the driver download are not Swift.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
swift="${SWIFT:-swift}"
package="$root/services/helper/macos/app"

# SwiftPM compiles Package.swift before the targets, which takes seven minutes under CodeQL's tracer.
# Leave SwiftPM untraced and hand the tracer to the compilers it starts for the targets.
if [[ -n ${DYLD_INSERT_LIBRARIES:-} ]]; then
    compiler="$(xcrun -f swiftc)"
    wrapper="$(mktemp -d)/swiftc"
    printf '#!/bin/bash\nexport DYLD_INSERT_LIBRARIES=%q\nexec %q "$@"\n' "$DYLD_INSERT_LIBRARIES" "$compiler" > "$wrapper"
    chmod +x "$wrapper"
    export SWIFT_EXEC="$wrapper" SWIFT_EXEC_MANIFEST="$compiler"
    unset DYLD_INSERT_LIBRARIES
fi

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

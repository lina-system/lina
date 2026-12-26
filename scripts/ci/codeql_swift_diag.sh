#!/usr/bin/env bash
set -euo pipefail

mode="${1:?expected mode}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
package="$root/services/helper/macos/app"

case "$mode" in
    baseline-release|prewarm-x86-release)
        exec swift build --package-path "$package" -c release --disable-keychain
        ;;
    baseline-test)
        exec swift test --package-path "$package" --disable-keychain
        ;;
    untraced-swiftpm-release|untraced-swiftpm-test)
        start_tracing="$RUNNER_TEMP/codeql_databases/temp/tracingEnvironment/start-tracing.sh"
        end_tracing="$RUNNER_TEMP/codeql_databases/temp/tracingEnvironment/end-tracing.sh"
        compiler="$(xcrun -f swiftc)"
        wrapper_dir="$(mktemp -d)"
        wrapper="$wrapper_dir/swiftc"
        log_file="$RUNNER_TEMP/swift_exec_wrapper.log"
        : > "$log_file"

        cat > "$wrapper" <<EOF
#!/bin/bash
set -euo pipefail
echo "\$(date -u +%Y-%m-%dT%H:%M:%SZ) wrapper arch=\$(uname -m) args=\$*" >> $(printf '%q' "$log_file")
if [[ -f $(printf '%q' "$start_tracing") ]]; then
    source $(printf '%q' "$start_tracing")
fi
exec $(printf '%q' "$compiler") "\$@"
EOF
        chmod +x "$wrapper"

        if [[ -f "$end_tracing" ]]; then
            source "$end_tracing"
        fi
        unset DYLD_INSERT_LIBRARIES SEMMLE_PRELOAD_libtrace SEMMLE_COPY_EXECUTABLES_ROOT CODEQL_RUNNER CODEQL_TRACER_LOG CODEQL_TRACER_LANGUAGES CODEQL_TRACER_DIAGNOSTICS_DIR

        echo "After end-tracing: uname -m=$(uname -m), DYLD_INSERT_LIBRARIES=${DYLD_INSERT_LIBRARIES:-<unset>}, SEMMLE_PRELOAD_libtrace=${SEMMLE_PRELOAD_libtrace:-<unset>}"
        export SWIFT_EXEC="$wrapper"
        export SWIFT_EXEC_MANIFEST="$compiler"

        if [[ "$mode" == "untraced-swiftpm-release" ]]; then
            exec arch -arm64 swift build --package-path "$package" -c release --disable-keychain
        else
            exec arch -arm64 swift test --package-path "$package" --disable-keychain
        fi
        ;;
    *)
        echo "Unknown mode: $mode" >&2
        exit 2
        ;;
esac

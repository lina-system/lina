#!/usr/bin/env bash
# CodeQL extracts Swift by compiling with -driver-use-frontend-path instead of
# running SwiftPM and Xcode binaries under libtrace.dylib (which copies/re-signs
# ~2.2 GB into copy-root and forces Rosetta translation on arm64 runners).
set -euo pipefail

# Clear tracer variables once and re-exec cleanly on arm64 before parsing args.
if [[ ${1:-} == --extract || -n ${CODEQL_DIST:-}${CODEQL_EXTRACTOR_SWIFT_ROOT:-}${SEMMLE_PRELOAD_libtrace:-}${CODEQL_TRACER_LANGUAGES:-} ]]; then
    unset DYLD_INSERT_LIBRARIES SEMMLE_PRELOAD_libtrace SEMMLE_COPY_EXECUTABLES_ROOT \
          CODEQL_RUNNER CODEQL_TRACER_LOG CODEQL_TRACER_LANGUAGES CODEQL_TRACER_DIAGNOSTICS_DIR
    if [[ ${LINA_SWIFT_CLEAN_EXEC:-0} != 1 ]]; then
        export LINA_SWIFT_CLEAN_EXEC=1
        if command -v arch >/dev/null && arch -arm64 true 2>/dev/null; then
            exec arch -arm64 /bin/bash "$0" ${1+"$@"}
        fi
        exec /bin/bash "$0" ${1+"$@"}
    fi
fi

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
swift="${SWIFT:-swift}"
package="$root/services/helper/macos/app"
extract_py="$root/scripts/ci/codeql_swift_extract.py"

require_extract=0
if [[ ${1:-} == --extract ]]; then
    require_extract=1
    shift
fi
if [[ $# -gt 1 ]]; then
    echo 'Usage: codeql_swift_build.sh [--extract] [test|release|all]' >&2
    exit 2
fi
part="${1:-all}"
case "$part" in
    test|release|all) ;;
    *) echo 'Expected test, release or all' >&2; exit 2 ;;
esac

use_arm64=0
arch_cmd=""
if command -v arch >/dev/null && arch -arm64 true 2>/dev/null; then
    use_arm64=1
    arch_cmd="arch -arm64 "
fi

run_native() {
    if [[ $use_arm64 -eq 1 ]]; then
        arch -arm64 "$@"
    else
        "$@"
    fi
}

run_builds() {
    if [[ $part != release ]]; then
        run_native "$swift" build --build-tests --package-path "$package" --disable-keychain \
            -Xswiftc -enable-batch-mode \
            -Xswiftc -driver-batch-count -Xswiftc 3
    fi
    if [[ $part != test ]]; then
        run_native "$swift" build --package-path "$package" -c release --disable-keychain \
            -Xswiftc -no-whole-module-optimization \
            -Xswiftc -enable-batch-mode \
            -Xswiftc -driver-batch-count -Xswiftc 3
    fi
}

# Plain local runs without --extract or CodeQL variables just build.
if [[ $require_extract -eq 0 && -z ${CODEQL_DIST:-}${CODEQL_EXTRACTOR_SWIFT_ROOT:-}${SEMMLE_PRELOAD_libtrace:-}${CODEQL_TRACER_LANGUAGES:-} ]]; then
    run_builds
    exit 0
fi

# Fail closed if required CodeQL variables, layout, or tracing-config.lua drifted.
python3 -I "$extract_py" preflight

lsof_bin="$(command -v lsof || true)"
if [[ -z $lsof_bin && -x /usr/sbin/lsof ]]; then
    lsof_bin=/usr/sbin/lsof
fi
lsof_out=""
if [[ -n $lsof_bin ]]; then
    lsof_out="$("$lsof_bin" -p "$$" 2>/dev/null || true)"
fi
if [[ -z $lsof_out ]]; then
    echo "ERROR: could not inspect loaded libraries for shell pid=$$" >&2
    exit 1
fi
if grep -qi 'libtrace\.dylib' <<< "$lsof_out"; then
    echo "ERROR: libtrace.dylib is still loaded in shell pid=$$" >&2
    exit 1
fi

extractor="$CODEQL_EXTRACTOR_SWIFT_ROOT/tools/osx64/extractor"
codeql_resource_dir="$CODEQL_EXTRACTOR_SWIFT_ROOT/resource-dir/osx64"
stable_res_dir=""
if [[ -n ${RUNNER_TEMP:-} ]]; then
    # Stage resource-dir at a fixed path so per-job CodeQL UUID directories do not
    # invalidate Clang/Swift ModuleCache hashes across runners.
    stable_res_dir="$RUNNER_TEMP/codeql-swift-resource-dir"
    rm -rf "$stable_res_dir"
    if ! cp -cR "$codeql_resource_dir" "$stable_res_dir" 2>/dev/null; then
        rm -rf "$stable_res_dir"
        cp -R "$codeql_resource_dir" "$stable_res_dir"
    fi
    codeql_resource_dir="$stable_res_dir"
fi
real_swiftc="$(run_native xcrun -f swiftc)"
real_frontend="$(run_native xcrun -f swift-frontend)"
real_resource_dir="$(cd "$(dirname "$real_frontend")/.." && pwd)/lib/swift"

wrap_dir="$(mktemp -d)"
cleanup() {
    rm -rf "$wrap_dir"
    if [[ -n $stable_res_dir ]]; then
        rm -rf "$stable_res_dir"
    fi
}
trap cleanup EXIT
frontend_wrap="$wrap_dir/swift-frontend"
swiftc_wrap="$wrap_dir/swiftc"

cat > "$frontend_wrap" <<EOF
#!/usr/bin/env bash
set -euo pipefail
real_frontend=$(printf '%q' "$real_frontend")
extractor=$(printf '%q' "$extractor")
codeql_res_dir=$(printf '%q' "$codeql_resource_dir")
extract_py=$(printf '%q' "$extract_py")

${arch_cmd}"\$real_frontend" "\$@"

if [[ \$# -ge 2 && \$1 == -frontend ]]; then
    python3 -I "\$extract_py" extract "\$extractor" "\$codeql_res_dir" "\$real_frontend" -- "\$@"
fi
EOF
chmod +x "$frontend_wrap"

cat > "$swiftc_wrap" <<EOF
#!/usr/bin/env bash
set -euo pipefail
real_swiftc=$(printf '%q' "$real_swiftc")
frontend_wrap=$(printf '%q' "$frontend_wrap")
real_resource_dir=$(printf '%q' "$real_resource_dir")

has_module=0
has_resdir=0
for arg in "\$@"; do
    [[ \$arg == -module-name ]] && has_module=1
    [[ \$arg == -resource-dir ]] && has_resdir=1
done

if [[ \$has_module -eq 1 ]]; then
    if [[ \$has_resdir -eq 0 ]]; then
        exec ${arch_cmd}"\$real_swiftc" -driver-use-frontend-path "\$frontend_wrap" -resource-dir "\$real_resource_dir" "\$@"
    fi
    exec ${arch_cmd}"\$real_swiftc" -driver-use-frontend-path "\$frontend_wrap" "\$@"
fi
exec ${arch_cmd}"\$real_swiftc" "\$@"
EOF
chmod +x "$swiftc_wrap"

export SWIFT_EXEC="$swiftc_wrap"
export SWIFT_EXEC_MANIFEST="$swiftc_wrap"
export LINA_SWIFT_EXTRACTOR_PIDS_FILE="$wrap_dir/extractor_pids.txt"
: > "$LINA_SWIFT_EXTRACTOR_PIDS_FILE"

modcache_config="debug"
if [[ $part == release ]]; then
    modcache_config="release"
fi
modcache_dir="$package/.build/$(uname -m)-apple-macosx/$modcache_config/ModuleCache"
count_modcache() {
    if [[ ! -d $modcache_dir ]]; then
        echo 0
        return
    fi
    if [[ $# -eq 1 ]]; then
        find "$modcache_dir" -type f \( -name '*.pcm' -o -name '*.swiftmodule' \) -newer "$1" | wc -l | tr -d ' '
    else
        find "$modcache_dir" -type f \( -name '*.pcm' -o -name '*.swiftmodule' \) | wc -l | tr -d ' '
    fi
}
pre_mods="$(count_modcache)"
modcache_marker="$wrap_dir/modcache_marker"
touch "$modcache_marker"

run_builds

python3 -I "$extract_py" verify "$root" "$part"
post_mods="$(count_modcache)"
rebuilt_mods="$(count_modcache "$modcache_marker")"
echo "ModuleCache: $pre_mods modules before, $post_mods after ($rebuilt_mods rebuilt)."

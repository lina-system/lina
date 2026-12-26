#!/usr/bin/env bash
set -euo pipefail

mode="${1:?expected mode}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
package="$root/services/helper/macos/app"

case "$mode" in
    macos15-release)
        exec bash "$root/scripts/ci/codeql_swift_build.sh" release
        ;;
    macos15-test)
        exec bash "$root/scripts/ci/codeql_swift_build.sh" test
        ;;
    direct-release|direct-release-parallel|direct-test)
        ;;
    *)
        echo "Unknown mode: $mode" >&2
        exit 2
        ;;
esac

end_tracing="${RUNNER_TEMP}/codeql_databases/temp/tracingEnvironment/end-tracing.sh"
if [[ -f "$end_tracing" ]]; then
    # shellcheck source=/dev/null
    source "$end_tracing"
fi
unset DYLD_INSERT_LIBRARIES SEMMLE_PRELOAD_libtrace SEMMLE_COPY_EXECUTABLES_ROOT CODEQL_RUNNER CODEQL_TRACER_LOG CODEQL_TRACER_LANGUAGES CODEQL_TRACER_DIAGNOSTICS_DIR

# Re-check required CodeQL extractor env vars after clearing tracer vars.
: "${CODEQL_EXTRACTOR_SWIFT_ROOT:?CODEQL_EXTRACTOR_SWIFT_ROOT must be set}"
: "${CODEQL_EXTRACTOR_SWIFT_WIP_DATABASE:?CODEQL_EXTRACTOR_SWIFT_WIP_DATABASE must be set}"
: "${CODEQL_EXTRACTOR_SWIFT_TRAP_DIR:?CODEQL_EXTRACTOR_SWIFT_TRAP_DIR must be set}"
: "${CODEQL_EXTRACTOR_SWIFT_SOURCE_ARCHIVE_DIR:?CODEQL_EXTRACTOR_SWIFT_SOURCE_ARCHIVE_DIR must be set}"

extractor="$CODEQL_EXTRACTOR_SWIFT_ROOT/tools/osx64/extractor"
if [[ -d "$CODEQL_EXTRACTOR_SWIFT_ROOT/resource-dir/osx64" ]]; then
    codeql_resource_dir="$CODEQL_EXTRACTOR_SWIFT_ROOT/resource-dir/osx64"
else
    codeql_resource_dir="$(find "$CODEQL_EXTRACTOR_SWIFT_ROOT/resource-dir" -mindepth 1 -maxdepth 1 -type d | sort | head -n 1)"
fi
: "${codeql_resource_dir:?Could not locate CodeQL Swift resource-dir}"

real_swiftc="$(arch -arm64 xcrun -f swiftc)"
real_frontend="$(arch -arm64 xcrun -f swift-frontend)"
real_resource_dir="$(cd "$(dirname "$real_frontend")/.." && pwd)/lib/swift"

wrap_dir="$(mktemp -d)"
frontend_wrap="$wrap_dir/swift-frontend"
swiftc_wrap="$wrap_dir/swiftc"
filter_py="$wrap_dir/filter_and_extract.py"
log_file="$RUNNER_TEMP/direct_extract.log"
: > "$log_file"

cat > "$filter_py" <<'PY'
import os
import subprocess
import sys
import time

extractor = sys.argv[1]
codeql_res_dir = sys.argv[2]
real_frontend = sys.argv[3]
log_file = sys.argv[4]
compile_dt = sys.argv[5]
args = sys.argv[6:]

def strip_arg(a, flag, count):
    try:
        i = a.index(flag)
    except ValueError:
        return
    del a[i : i + 1 + count]

def strip_xcc_arg(a, flag, count):
    try:
        i = a.index(flag)
    except ValueError:
        return
    if i > 0 and a[i - 1] == "-Xcc":
        start = i - 1
        total = 2 * (count + 1)
        del a[start : start + total]

def find_original_resource_dir(compiler_path, a):
    try:
        i = a.index("-resource-dir")
    except ValueError:
        i = -1
    if i != -1 and i + 1 < len(a):
        if i == 0 or a[i - 1] != "-Xcc":
            return a[i + 1]
        if a[i + 1] == "-Xcc" and i + 2 < len(a) and a[i + 2].endswith("/clang"):
            return a[i + 2][:-len("/clang")]
    parts = compiler_path.rsplit("/", 2)
    if len(parts) == 3:
        return parts[0] + "/lib/swift"
    return ""

# Exact port of github/codeql swift/tools/tracing-config.lua
strip_arg(args, "-emit-localized-strings", 0)
strip_arg(args, "-emit-localized-strings-path", 1)
strip_arg(args, "-stack-check", 0)
strip_arg(args, "-experimental-skip-non-inlinable-function-bodies-without-types", 0)
strip_xcc_arg(args, "-ivfsstatcache", 1)
strip_xcc_arg(args, "-fno-odr-hash-protocols", 0)
strip_xcc_arg(args, "-fobjc-msgsend-selector-stubs", 0)
strip_xcc_arg(args, "-fstack-check", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+disableNonDependentMemberExprInCurrentInstantiation", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+enableAggressiveVLAFolding", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+revert09abecef7bbf", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+thisNoAlignAttr", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+thisNoNullAttr", 0)
strip_xcc_arg(args, "-clang-vendor-feature=+disableAtImportPrivateFrameworkInImplementationError", 0)
strip_xcc_arg(args, "-Werror=allocator-wrappers", 0)
strip_xcc_arg(args, "-Wno-error=allocator-wrappers", 0)
strip_arg(args, "-disable-implicit-swift-modules", 0)
strip_xcc_arg(args, "-fno-implicit-modules", 0)
strip_xcc_arg(args, "-fno-implicit-module-maps", 0)
strip_arg(args, "-explicit-swift-module-map-file", 1)

orig_res = find_original_resource_dir(real_frontend, args)
if orig_res:
    for idx, val in enumerate(args):
        if val.startswith(orig_res):
            args[idx] = codeql_res_dir + val[len(orig_res):]
if "-resource-dir" not in args:
    args.extend(["-resource-dir", codeql_res_dir])

mod = "<unknown>"
for idx, val in enumerate(args):
    if val == "-module-name" and idx + 1 < len(args):
        mod = args[idx + 1]
        break

emit = " ".join(a for a in args if a in ("-c", "-emit-module", "-emit-object", "-parse", "-typecheck"))
t0 = time.monotonic()
env = os.environ.copy()
for k in (
    "DYLD_INSERT_LIBRARIES",
    "SEMMLE_PRELOAD_libtrace",
    "SEMMLE_COPY_EXECUTABLES_ROOT",
    "CODEQL_RUNNER",
    "CODEQL_TRACER_LOG",
    "CODEQL_TRACER_LANGUAGES",
    "CODEQL_TRACER_DIAGNOSTICS_DIR",
):
    env.pop(k, None)
rc = subprocess.call([extractor, *args], env=env)
dt = time.monotonic() - t0
prim = [args[i + 1] for i in range(len(args) - 1) if args[i] == "-primary-file"]
line = f"EXTRACT module={mod} mode=[{emit}] primary={len(prim)} rc={rc} compile={compile_dt}s extract={dt:.2f}s argc={len(args)}\n"
with open(log_file, "a", encoding="utf-8") as f:
    f.write(line)
sys.exit(rc)
PY

cat > "$frontend_wrap" <<EOF
#!/usr/bin/env bash
set -euo pipefail
real_frontend=$(printf '%q' "$real_frontend")
extractor=$(printf '%q' "$extractor")
codeql_res_dir=$(printf '%q' "$codeql_resource_dir")
filter_py=$(printf '%q' "$filter_py")
log_file=$(printf '%q' "$log_file")

t0=\$(date +%s)
arch -arm64 "\$real_frontend" "\$@"
t1=\$(date +%s)

if [[ \$# -ge 2 && "\$1" == "-frontend" ]]; then
    case "\$2" in
        -print-target-info|-emit-supported-features|-scan-dependencies)
            exit 0
            ;;
    esac
    shift
    python3 "\$filter_py" "\$extractor" "\$codeql_res_dir" "\$real_frontend" "\$log_file" "\$((t1 - t0))" "\$@"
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
    [[ "\$arg" == "-module-name" ]] && has_module=1
    [[ "\$arg" == "-resource-dir" ]] && has_resdir=1
done

if [[ \$has_module -eq 1 ]]; then
    extra=(-driver-use-frontend-path "\$frontend_wrap")
    if [[ \$has_resdir -eq 0 ]]; then
        extra+=(-resource-dir "\$real_resource_dir")
    fi
    exec arch -arm64 "\$real_swiftc" "\${extra[@]}" "\$@"
fi
exec arch -arm64 "\$real_swiftc" "\$@"
EOF
chmod +x "$swiftc_wrap"

export SWIFT_EXEC="$swiftc_wrap"
export SWIFT_EXEC_MANIFEST="$swiftc_wrap"

echo "Direct extraction setup: swiftc=$real_swiftc frontend=$real_frontend codeql_res=$codeql_resource_dir"
case "$mode" in
    direct-release)
        exec arch -arm64 swift build --package-path "$package" -c release --disable-keychain
        ;;
    direct-release-parallel)
        exec arch -arm64 swift build --package-path "$package" -c release --disable-keychain -Xswiftc -no-whole-module-optimization
        ;;
    direct-test)
        exec arch -arm64 swift test --package-path "$package" --disable-keychain
        ;;
esac

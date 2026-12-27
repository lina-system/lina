"""Direct CodeQL Swift extractor helpers, tracing-config drift checks, and guards.

Mirrors ``swift/tools/tracing-config.lua`` from CodeQL 2.27.7 so SwiftPM can run
natively outside ``libtrace.dylib`` while still failing closed if a CodeQL
upgrade changes the extractor layout, environment variables, stripped flags, or
per-file extraction output.
"""

from __future__ import annotations

import hashlib
import os
import platform
import re
import subprocess
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

MIRRORED_CODEQL_VERSION = "2.27.7"
MIRRORED_TRACING_CONFIG = "swift/tools/tracing-config.lua"

TRACER_ENV_VARS = (
    "DYLD_INSERT_LIBRARIES",
    "SEMMLE_PRELOAD_libtrace",
    "SEMMLE_COPY_EXECUTABLES_ROOT",
    "CODEQL_RUNNER",
    "CODEQL_TRACER_LOG",
    "CODEQL_TRACER_LANGUAGES",
    "CODEQL_TRACER_DIAGNOSTICS_DIR",
)

REQUIRED_CODEQL_ENV_VARS = (
    "CODEQL_EXTRACTOR_SWIFT_ROOT",
    "CODEQL_EXTRACTOR_SWIFT_WIP_DATABASE",
    "CODEQL_EXTRACTOR_SWIFT_TRAP_DIR",
    "CODEQL_EXTRACTOR_SWIFT_SOURCE_ARCHIVE_DIR",
    "CODEQL_EXTRACTOR_SWIFT_LOG_DIR",
)

SKIPPED_FRONTEND_FLAGS = (
    "-print-target-info",
    "-emit-supported-features",
    "-scan-dependencies",
)

STRIPPED_ARGS: tuple[tuple[str, str, int], ...] = (
    ("swift", "-emit-localized-strings", 0),
    ("swift", "-emit-localized-strings-path", 1),
    ("swift", "-stack-check", 0),
    ("swift", "-experimental-skip-non-inlinable-function-bodies-without-types", 0),
    ("clang", "-ivfsstatcache", 1),
    ("clang", "-fno-odr-hash-protocols", 0),
    ("clang", "-fobjc-msgsend-selector-stubs", 0),
    ("clang", "-fstack-check", 0),
    ("clang", "-clang-vendor-feature=+disableNonDependentMemberExprInCurrentInstantiation", 0),
    ("clang", "-clang-vendor-feature=+enableAggressiveVLAFolding", 0),
    ("clang", "-clang-vendor-feature=+revert09abecef7bbf", 0),
    ("clang", "-clang-vendor-feature=+thisNoAlignAttr", 0),
    ("clang", "-clang-vendor-feature=+thisNoNullAttr", 0),
    ("clang", "-clang-vendor-feature=+disableAtImportPrivateFrameworkInImplementationError", 0),
    ("clang", "-Werror=allocator-wrappers", 0),
    ("clang", "-Wno-error=allocator-wrappers", 0),
    ("swift", "-disable-implicit-swift-modules", 0),
    ("clang", "-fno-implicit-modules", 0),
    ("clang", "-fno-implicit-module-maps", 0),
    ("swift", "-explicit-swift-module-map-file", 1),
)

_TRAP_SUFFIXES = (".trap", ".trap.gz", ".trap.br")
_IMPORT_LINE_RE = re.compile(r"^\s*(?:@[A-Za-z_]+\s+)*import\s+.+$")
_LOG_PID_RE = re.compile(r"-(\d+)\.log$")
_KEY_TOKEN_RE = re.compile(r"[^A-Za-z0-9._-]+")
_STRIP_FUNC_RE = re.compile(
    r"^\s*function\s+strip_unsupported_args\s*\(\s*args\s*\)(.*?)^\s*end\s*$",
    re.MULTILINE | re.DOTALL,
)
_STRIP_CALL_RE = re.compile(
    r"^(strip_unsupported_(?:clang_)?arg)\s*\(\s*args\s*,\s*(['\"])([^'\"]+)\2\s*,\s*(\d+)\s*\)$"
)
_SWIFT_MATCHER_RE = re.compile(
    r"^\s*function\s+SwiftMatcher\s*\([^)]*\)(.*?)^\s*return\s*\{",
    re.MULTILINE | re.DOTALL,
)
_SKIP_CHECK_RE = re.compile(
    r"if\s+compilerArguments\.argv\[1\]\s*==\s*(['\"])([^'\"]+)\1\s+then\s+return\s+nil\s+end",
    re.DOTALL,
)
_FRONTEND_DROP_RE = re.compile(
    r"table\.remove\s*\(\s*compilerArguments\.argv\s*,\s*1\s*\)"
)


def _strip_lua_comments(lua_text: str) -> str:
    cleaned = []
    for line in lua_text.splitlines():
        in_quote: str | None = None
        escaped = False
        cut = len(line)
        for idx, ch in enumerate(line):
            if escaped:
                escaped = False
                continue
            if in_quote is not None:
                if ch == "\\":
                    escaped = True
                elif ch == in_quote:
                    in_quote = None
                continue
            if ch in ("'", '"'):
                in_quote = ch
            elif ch == "-" and idx + 1 < len(line) and line[idx + 1] == "-":
                cut = idx
                break
        cleaned.append(line[:cut])
    return "\n".join(cleaned)


def parse_tracing_config(lua_text: str) -> tuple[tuple[str, ...], tuple[tuple[str, str, int], ...]]:
    """Parse skipped frontend commands and stripped args from tracing-config.lua."""
    cleaned = _strip_lua_comments(lua_text)

    strip_match = _STRIP_FUNC_RE.search(cleaned)
    if not strip_match:
        raise ValueError(
            f"Could not find strip_unsupported_args(args) in {MIRRORED_TRACING_CONFIG} "
            f"(mirrored from CodeQL {MIRRORED_CODEQL_VERSION})"
        )

    stripped: list[tuple[str, str, int]] = []
    for raw_line in strip_match.group(1).splitlines():
        line = raw_line.strip()
        if not line:
            continue
        call_match = _STRIP_CALL_RE.match(line)
        if not call_match:
            raise ValueError(
                f"Unrecognized line in strip_unsupported_args() of {MIRRORED_TRACING_CONFIG}: {line!r}"
            )
        func_name, _, flag, count_str = call_match.groups()
        kind = "clang" if func_name == "strip_unsupported_clang_arg" else "swift"
        stripped.append((kind, flag, int(count_str)))

    matcher_match = _SWIFT_MATCHER_RE.search(cleaned)
    if not matcher_match:
        raise ValueError(
            f"Could not find SwiftMatcher() in {MIRRORED_TRACING_CONFIG} "
            f"(mirrored from CodeQL {MIRRORED_CODEQL_VERSION})"
        )
    matcher_body = matcher_match.group(1)

    drop_match = _FRONTEND_DROP_RE.search(matcher_body)
    if not drop_match:
        raise ValueError(
            f"Could not find table.remove(compilerArguments.argv, 1) in SwiftMatcher() of {MIRRORED_TRACING_CONFIG}"
        )
    if "strip_unsupported_args(compilerArguments.argv)" not in matcher_body:
        raise ValueError(
            f"SwiftMatcher() in {MIRRORED_TRACING_CONFIG} no longer calls strip_unsupported_args(compilerArguments.argv)"
        )
    if "replace_resource_dir(compilerPath, compilerArguments.argv)" not in matcher_body:
        raise ValueError(
            f"SwiftMatcher() in {MIRRORED_TRACING_CONFIG} no longer calls "
            "replace_resource_dir(compilerPath, compilerArguments.argv)"
        )

    skipped = tuple(m.group(2) for m in _SKIP_CHECK_RE.finditer(matcher_body[drop_match.end() :]))
    return skipped, tuple(stripped)


def check_tracing_config(codeql_swift_root: Path) -> None:
    """Fail closed if installed tracing-config.lua drifts from the mirrored CodeQL rules."""
    config_path = codeql_swift_root / "tools" / "tracing-config.lua"
    if not config_path.is_file():
        raise ValueError(
            f"Expected CodeQL Swift tracing config at {config_path} "
            f"(mirrored from {MIRRORED_TRACING_CONFIG}, CodeQL {MIRRORED_CODEQL_VERSION})"
        )

    skipped, stripped = parse_tracing_config(config_path.read_text(encoding="utf-8"))
    errors: list[str] = []
    if skipped != SKIPPED_FRONTEND_FLAGS:
        errors.append(
            f"skipped frontend flags drifted: expected {SKIPPED_FRONTEND_FLAGS!r}, got {skipped!r}"
        )
    if stripped != STRIPPED_ARGS:
        expected_set = set(STRIPPED_ARGS)
        actual_set = set(stripped)
        added = [item for item in stripped if item not in expected_set]
        removed = [item for item in STRIPPED_ARGS if item not in actual_set]
        details = []
        if added:
            details.append(f"added/changed={added!r}")
        if removed:
            details.append(f"removed/changed={removed!r}")
        if not details:
            details.append(f"order changed: expected {STRIPPED_ARGS!r}, got {stripped!r}")
        errors.append(f"stripped args drifted ({'; '.join(details)})")

    if errors:
        raise ValueError(
            f"{config_path} no longer matches {MIRRORED_TRACING_CONFIG} from CodeQL "
            f"{MIRRORED_CODEQL_VERSION}: {'; '.join(errors)}. Update scripts/ci/codeql_swift_extract.py "
            "after reviewing the CodeQL change."
        )


def preflight(env: Mapping[str, str]) -> tuple[Path, Path]:
    """Validate required CodeQL environment variables, layout, and tracing-config.lua."""
    for name in REQUIRED_CODEQL_ENV_VARS:
        if not env.get(name):
            raise ValueError(f"{name} must be set")

    codeql_root = Path(env["CODEQL_EXTRACTOR_SWIFT_ROOT"])
    extractor = codeql_root / "tools" / "osx64" / "extractor"
    resource_dir = codeql_root / "resource-dir" / "osx64"

    if not (extractor.is_file() and os.access(extractor, os.X_OK)):
        raise ValueError(f"Expected executable CodeQL Swift extractor at: {extractor}")
    if not resource_dir.is_dir():
        raise ValueError(f"Expected CodeQL Swift resource-dir at: {resource_dir}")

    check_tracing_config(codeql_root)
    return extractor, resource_dir


def _strip_arg(items: list[str], flag: str, count: int) -> None:
    try:
        idx = items.index(flag)
    except ValueError:
        return
    del items[idx : idx + 1 + count]


def _strip_xcc_arg(items: list[str], flag: str, count: int) -> None:
    try:
        idx = items.index(flag)
    except ValueError:
        return
    if idx > 0 and items[idx - 1] == "-Xcc":
        del items[idx - 1 : idx - 1 + 2 * (count + 1)]


def _find_original_resource_dir(compiler_path: str, items: Sequence[str]) -> str:
    try:
        idx = items.index("-resource-dir")
    except ValueError:
        idx = -1
    if idx != -1 and idx + 1 < len(items):
        if idx == 0 or items[idx - 1] != "-Xcc":
            return items[idx + 1]
        if items[idx + 1] == "-Xcc" and idx + 2 < len(items) and items[idx + 2].endswith("/clang"):
            return items[idx + 2][: -len("/clang")]
    parts = compiler_path.rsplit("/", 2)
    return parts[0] + "/lib/swift" if len(parts) == 3 else ""


def filter_frontend_args(compiler_path: str, codeql_resource_dir: str, args: Sequence[str]) -> list[str]:
    """Filter unsupported args and rewrite -resource-dir to match tracing-config.lua."""
    filtered = list(args)
    for kind, flag, count in STRIPPED_ARGS:
        if kind == "clang":
            _strip_xcc_arg(filtered, flag, count)
        else:
            _strip_arg(filtered, flag, count)

    orig_res = _find_original_resource_dir(compiler_path, filtered)
    if orig_res:
        for idx, val in enumerate(filtered):
            if val.startswith(orig_res):
                filtered[idx] = codeql_resource_dir + val[len(orig_res) :]
    if "-resource-dir" not in filtered:
        filtered.extend(["-resource-dir", codeql_resource_dir])
    return filtered


def run_extract(
    extractor: str,
    codeql_resource_dir: str,
    real_frontend: str,
    frontend_args: Sequence[str],
    env: Mapping[str, str] | None = None,
) -> int:
    """Invoke the CodeQL Swift extractor for extractable -frontend calls."""
    if len(frontend_args) < 2 or frontend_args[0] != "-frontend":
        return 0
    rest = frontend_args[1:]
    if rest[0] in SKIPPED_FRONTEND_FLAGS:
        return 0

    active_env = os.environ if env is None else env
    filtered = filter_frontend_args(real_frontend, codeql_resource_dir, rest)
    clean_env = dict(active_env)
    for key in TRACER_ENV_VARS:
        clean_env.pop(key, None)
    proc = subprocess.Popen([extractor, *filtered], env=clean_env)
    pids_file = active_env.get("LINA_SWIFT_EXTRACTOR_PIDS_FILE")
    if pids_file:
        fd = os.open(pids_file, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
        try:
            os.write(fd, f"{proc.pid}\n".encode("ascii"))
        finally:
            os.close(fd)
    return proc.wait()


def resolve_codeql_path(path: Path, env: Mapping[str, str]) -> str:
    """Match swift/extractor/infra/file/Path.cpp canonicalization behavior."""
    if env.get("CODEQL_PRESERVE_SYMLINKS") == "true" or env.get("SEMMLE_PRESERVE_SYMLINKS") == "true":
        return os.path.abspath(path)
    return os.path.realpath(path)


def _has_committed_source_trap(trap_dir: Path, rel_resolved: str) -> bool:
    sources_dir = trap_dir / "sources"
    for suffix in _TRAP_SUFFIXES:
        candidate = sources_dir / f"{rel_resolved}{suffix}"
        if candidate.is_file() and candidate.stat().st_size > 0:
            return True
    return False


def verify_extraction(
    root: Path,
    part: str,
    source_archive_dir: Path,
    trap_dir: Path,
    env: Mapping[str, str] | None = None,
) -> tuple[int, int]:
    """Fail closed unless every tracked Swift source is archived and has a committed TRAP file.

    In upstream CodeQL's Swift extractor (swift/extractor/SwiftExtractor.cpp), archiveFile()
    copies a source file into sourceArchiveDir *before* extractDeclarations() runs. By contrast,
    TargetFile (swift/extractor/infra/file/TargetFile.cpp) creates a 0-byte lock file at
    <trap_dir>/sources/<resolved_path>.trap and atomically renames the completed TRAP file onto
    it only in ~TargetFile() -> commit() after extraction finishes.
    """
    active_env = os.environ if env is None else env
    paths = ["services/helper/macos/app/Sources"]
    if part != "release":
        paths.append("services/helper/macos/app/Tests")

    raw = subprocess.check_output(["git", "-C", str(root), "ls-files", "--", *paths], text=True)
    expected = sorted(line for line in raw.splitlines() if line.endswith(".swift"))
    if not expected:
        raise ValueError(f"no tracked Swift files found under {paths}")

    missing_archive: list[str] = []
    missing_trap: list[str] = []
    for rel in expected:
        rel_resolved = resolve_codeql_path(root / rel, active_env).lstrip("/")
        archived = source_archive_dir / rel_resolved
        if not archived.is_file() or archived.stat().st_size == 0:
            missing_archive.append(rel)
        if not _has_committed_source_trap(trap_dir, rel_resolved):
            missing_trap.append(rel)

    if missing_archive or missing_trap:
        lines = []
        if missing_archive:
            lines.append(
                f"{len(missing_archive)}/{len(expected)} tracked Swift files missing from "
                f"source archive ({source_archive_dir}):"
            )
            lines.extend(f"  MISSING_ARCHIVE {rel}" for rel in missing_archive)
        if missing_trap:
            lines.append(
                f"{len(missing_trap)}/{len(expected)} tracked Swift files missing non-empty "
                f"source TRAP file under {trap_dir / 'sources'}:"
            )
            lines.extend(f"  MISSING_TRAP {rel}" for rel in missing_trap)
        raise ValueError("\n".join(lines))

    return len(expected), len(expected)


def _sanitize_key_token(value: str) -> str:
    return _KEY_TOKEN_RE.sub("-", value.strip()).strip("-") or "unknown"


def collect_swift_imports(root: Path, part: str) -> tuple[str, ...]:
    """Return sorted unique import statements across tracked helper Swift sources."""
    paths = ["services/helper/macos/app/Sources"]
    if part != "release":
        paths.append("services/helper/macos/app/Tests")
    raw = subprocess.check_output(["git", "-C", str(root), "ls-files", "--", *paths], text=True)
    imports: set[str] = set()
    for rel in raw.splitlines():
        if not rel.endswith(".swift"):
            continue
        file_path = root / rel
        if not file_path.is_file():
            continue
        for line in file_path.read_text(encoding="utf-8").splitlines():
            if _IMPORT_LINE_RE.match(line):
                imports.add(line.strip())
    return tuple(sorted(imports))


def build_cache_key(
    *,
    root: Path,
    part: str,
    runner_image: str,
    os_build: str,
    arch: str,
    xcode_version: str,
    swift_version: str,
    codeql_version: str,
    imports: Sequence[str],
) -> tuple[str, str]:
    """Compute a deterministic ModuleCache key and relative path for one build part."""
    config = "release" if part == "release" else "debug"
    hasher = hashlib.sha256()
    for label, value in (
        ("runner_image", runner_image),
        ("os_build", os_build),
        ("arch", arch),
        ("config", config),
        ("xcode_version", xcode_version),
        ("swift_version", swift_version),
        ("codeql_version", codeql_version),
        ("imports", "\n".join(imports)),
    ):
        hasher.update(label.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(value.encode("utf-8"))
        hasher.update(b"\0")
    for rel in (
        "services/helper/macos/app/Package.swift",
        "scripts/ci/codeql_swift_build.sh",
        "scripts/ci/codeql_swift_extract.py",
    ):
        hasher.update(rel.encode("utf-8"))
        hasher.update(b"\0")
        hasher.update((root / rel).read_bytes())
        hasher.update(b"\0")

    digest = hasher.hexdigest()[:16]
    arch_tok = _sanitize_key_token(arch)
    codeql_tok = _sanitize_key_token(codeql_version)
    os_tok = _sanitize_key_token(os_build)
    key = f"codeql-swift-modcache-v2-{arch_tok}-{config}-{codeql_tok}-{os_tok}-{digest}"
    cache_path = f"services/helper/macos/app/.build/{arch}-apple-macosx/{config}/ModuleCache"
    return key, cache_path


def compute_cache_key(root: Path, part: str, env: Mapping[str, str] | None = None) -> tuple[str, str]:
    """Gather host toolchain metadata and return (cache_key, cache_path)."""
    if part not in ("test", "release"):
        raise ValueError(f"expected test or release, got {part!r}")
    active_env = os.environ if env is None else env
    codeql_dist = active_env.get("CODEQL_DIST")
    if not codeql_dist:
        raise ValueError("CODEQL_DIST must be set")

    runner_image = f"{active_env.get('ImageOS', 'unknown')}-{active_env.get('ImageVersion', 'unknown')}"
    os_build = subprocess.check_output(["sw_vers", "-buildVersion"], text=True).strip()
    arch = platform.machine()
    xcode_version = subprocess.check_output(["xcodebuild", "-version"], text=True).strip()
    swift_version = subprocess.check_output(["swift", "--version"], text=True).strip()
    codeql_version = subprocess.check_output(
        [str(Path(codeql_dist) / "codeql"), "version", "--format=terse"],
        text=True,
    ).strip()
    imports = collect_swift_imports(root, part)
    return build_cache_key(
        root=root,
        part=part,
        runner_image=runner_image,
        os_build=os_build,
        arch=arch,
        xcode_version=xcode_version,
        swift_version=swift_version,
        codeql_version=codeql_version,
        imports=imports,
    )


def verify_extractor_logs(log_dir: Path, pids_file: Path) -> int:
    """Fail closed if any extractor log was created by a process we did not launch."""
    recorded_pids: set[int] = set()
    if pids_file.is_file():
        for raw in pids_file.read_text(encoding="utf-8").splitlines():
            entry = raw.strip()
            if entry:
                recorded_pids.add(int(entry))

    ext_log_dir = log_dir / "swift" / "extractor"
    log_files = sorted(ext_log_dir.rglob("*.log")) if ext_log_dir.is_dir() else []
    if not log_files:
        raise ValueError(f"no extractor log files found under {ext_log_dir}")

    unexpected: list[str] = []
    for log_file in log_files:
        match = _LOG_PID_RE.search(log_file.name)
        if not match:
            unexpected.append(f"  UNPARSEABLE_LOG {log_file.name}")
            continue
        log_pid = int(match.group(1))
        if log_pid not in recorded_pids:
            unexpected.append(f"  UNEXPECTED_PID pid={log_pid} file={log_file.name}")

    if unexpected:
        lines = [
            f"{len(unexpected)}/{len(log_files)} extractor logs were not started by direct calls "
            f"(recorded pids={sorted(recorded_pids)}):"
        ]
        lines.extend(unexpected)
        raise ValueError("\n".join(lines))

    return len(log_files)


def main(argv: Sequence[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args:
        print(
            "Usage: codeql_swift_extract.py <preflight|cache-key|extract|verify> ...",
            file=sys.stderr,
        )
        return 2

    cmd = args[0]
    try:
        if cmd == "preflight":
            if len(args) != 1:
                raise ValueError("preflight takes no arguments")
            preflight(os.environ)
            return 0
        if cmd == "cache-key":
            if len(args) != 3:
                raise ValueError("Usage: codeql_swift_extract.py cache-key <root> <part>")
            key, cache_path = compute_cache_key(Path(args[1]), args[2])
            output = f"key={key}\npath={cache_path}\n"
            github_output = os.environ.get("GITHUB_OUTPUT")
            if github_output:
                with open(github_output, "a", encoding="utf-8") as fh:
                    fh.write(output)
            print(output, end="")
            return 0
        if cmd == "extract":
            if len(args) < 5 or args[4] != "--":
                raise ValueError(
                    "Usage: codeql_swift_extract.py extract <extractor> <resource-dir> <real-frontend> -- <args...>"
                )
            extractor, codeql_res_dir, real_frontend = args[1:4]
            return run_extract(extractor, codeql_res_dir, real_frontend, args[5:])
        if cmd == "verify":
            if len(args) != 3:
                raise ValueError("Usage: codeql_swift_extract.py verify <root> <part>")
            root = Path(args[1])
            part = args[2]
            src_archive = Path(os.environ["CODEQL_EXTRACTOR_SWIFT_SOURCE_ARCHIVE_DIR"])
            trap_dir = Path(os.environ["CODEQL_EXTRACTOR_SWIFT_TRAP_DIR"])
            log_dir = Path(os.environ["CODEQL_EXTRACTOR_SWIFT_LOG_DIR"])
            pids_file = Path(os.environ["LINA_SWIFT_EXTRACTOR_PIDS_FILE"])
            total, trapped = verify_extraction(root, part, src_archive, trap_dir)
            print(
                f"Verified extraction: {total}/{total} tracked Swift files archived, "
                f"{trapped}/{total} non-empty source TRAP files committed."
            )
            log_count = verify_extractor_logs(log_dir, pids_file)
            print(
                f"Verified extractor logs: {log_count}/{log_count} started by direct calls "
                "(0 unexpected)."
            )
            return 0
    except (KeyError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    print(f"Unknown command: {cmd}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())

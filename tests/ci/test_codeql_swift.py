from __future__ import annotations

import os
import re
import subprocess
import time
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import codeql_swift_extract as extract

_ROOT = Path(__file__).resolve().parents[2]
_WORKFLOW = _ROOT / ".github" / "workflows" / "codeql-swift.yml"
_CI_WORKFLOW = _ROOT / ".github" / "workflows" / "ci.yml"
_BUILD_SCRIPT = _ROOT / "scripts" / "ci" / "codeql_swift_build.sh"
_SWIFT = "services/helper/macos/app/Sources/HelperApp/main.swift"
_BATCH_FLAGS = "-Xswiftc -enable-batch-mode -Xswiftc -driver-batch-count -Xswiftc 3"
_RELEASE_FLAGS = f"-Xswiftc -no-whole-module-optimization {_BATCH_FLAGS}"

_TRACING_CONFIG_LUA = """\
function configure(id)
    function strip_unsupported_args(args)
        strip_unsupported_arg(args, '-emit-localized-strings', 0)
        strip_unsupported_arg(args, '-emit-localized-strings-path', 1)
        strip_unsupported_arg(args, '-stack-check', 0)
        strip_unsupported_arg(args, '-experimental-skip-non-inlinable-function-bodies-without-types', 0)
        strip_unsupported_clang_arg(args, '-ivfsstatcache', 1)
        strip_unsupported_clang_arg(args, '-fno-odr-hash-protocols', 0)
        strip_unsupported_clang_arg(args, '-fobjc-msgsend-selector-stubs', 0)
        strip_unsupported_clang_arg(args, '-fstack-check', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+disableNonDependentMemberExprInCurrentInstantiation', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+enableAggressiveVLAFolding', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+revert09abecef7bbf', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+thisNoAlignAttr', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+thisNoNullAttr', 0)
        strip_unsupported_clang_arg(args, '-clang-vendor-feature=+disableAtImportPrivateFrameworkInImplementationError', 0)
        strip_unsupported_clang_arg(args, '-Werror=allocator-wrappers', 0)
        strip_unsupported_clang_arg(args, '-Wno-error=allocator-wrappers', 0)
        -- Explicit modules workaround
        strip_unsupported_arg(args, '-disable-implicit-swift-modules', 0)
        strip_unsupported_clang_arg(args, '-fno-implicit-modules', 0)
        strip_unsupported_clang_arg(args, '-fno-implicit-module-maps', 0)
        strip_unsupported_arg(args, '-explicit-swift-module-map-file', 1)
    end

    function SwiftMatcher(compilerName, compilerPath, compilerArguments, lang)
        if compilerName ~= 'swift-frontend' then
            return nil
        end
        if compilerArguments.argv[1] ~= '-frontend' then
            return nil
        end

        table.remove(compilerArguments.argv, 1)

        if compilerArguments.argv[1] == '-print-target-info' then
            return nil
        end
        if compilerArguments.argv[1] == '-emit-supported-features' then
            return nil
        end
        if compilerArguments.argv[1] == '-scan-dependencies' then
            return nil
        end

        strip_unsupported_args(compilerArguments.argv)
        replace_resource_dir(compilerPath, compilerArguments.argv)

        return {
            trace = true,
            replace = false,
            order = ORDER_AFTER,
            invocation = { path = swiftExtractor, arguments = compilerArguments }
        }
    end
    return {
        SwiftMatcher,
    }
end
"""


def _workflow(path: Path = _WORKFLOW) -> dict:
    return YAML(typ="safe").load(path.read_text(encoding="utf-8"))


def _glob(pattern: str, value: str) -> bool:
    """GitHub's filter patterns: ``*`` stays within a segment, ``**`` crosses them."""
    regex = "".join(
        ".*" if part == "**" else "[^/]*" if part == "*" else re.escape(part)
        for part in re.split(r"(\*\*|\*)", pattern)
    )
    return re.fullmatch(regex, value) is not None


def _starts(event: str, target_branch: str = "", changed: tuple[str, ...] = ()) -> bool:
    triggers = _workflow()["on"]
    if event not in triggers:
        return False
    if event == "schedule":
        return True
    filters = triggers[event] or {}
    if "branches" in filters and not any(_glob(p, target_branch) for p in filters["branches"]):
        return False
    if "paths" not in filters:
        return True
    for file in changed:
        selected = False
        for pattern in filters["paths"]:
            if _glob(pattern.removeprefix("!"), file):
                selected = not pattern.startswith("!")
        if selected:
            return True
    return False


def _step(action: str) -> dict:
    (step,) = [s for s in _workflow()["jobs"]["analyze"]["steps"] if s.get("uses", "").startswith(action + "@")]
    return step


def _stub(directory: Path, name: str, body: str) -> Path:
    path = directory / name
    path.write_text(f"#!/usr/bin/env bash\nset -euo pipefail\n{body}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


def _clean_codeql_env() -> dict[str, str]:
    env = os.environ.copy()
    for var in (
        *extract.REQUIRED_CODEQL_ENV_VARS,
        *extract.TRACER_ENV_VARS,
        "CODEQL_DIST",
        "RUNNER_TEMP",
        "LINA_SWIFT_CLEAN_EXEC",
        "LINA_SWIFT_EXTRACTOR_PIDS_FILE",
    ):
        env.pop(var, None)
    return env


def _codeql_env(
    tmp_path: Path,
    extractor_body: str = 'printf "ok\\n" > "$CODEQL_EXTRACTOR_SWIFT_LOG_DIR/swift/extractor/1000-$$.log"',
    tracing_config: str = _TRACING_CONFIG_LUA,
) -> tuple[dict[str, str], Path, Path, Path]:
    codeql_root = tmp_path / "codeql-swift"
    ext_dir = codeql_root / "tools" / "osx64"
    res_dir = codeql_root / "resource-dir" / "osx64"
    ext_dir.mkdir(parents=True)
    res_dir.mkdir(parents=True)
    _stub(ext_dir, "extractor", extractor_body)
    (codeql_root / "tools" / "tracing-config.lua").write_text(tracing_config, encoding="utf-8")

    src_archive = tmp_path / "src"
    trap_dir = tmp_path / "trap"
    log_dir = tmp_path / "log"
    src_archive.mkdir()
    trap_dir.mkdir()
    (log_dir / "swift" / "extractor").mkdir(parents=True)

    env = _clean_codeql_env()
    env.update({
        "CODEQL_DIST": str(tmp_path / "codeql"),
        "CODEQL_EXTRACTOR_SWIFT_ROOT": str(codeql_root),
        "CODEQL_EXTRACTOR_SWIFT_WIP_DATABASE": str(tmp_path / "db"),
        "CODEQL_EXTRACTOR_SWIFT_TRAP_DIR": str(trap_dir),
        "CODEQL_EXTRACTOR_SWIFT_SOURCE_ARCHIVE_DIR": str(src_archive),
        "CODEQL_EXTRACTOR_SWIFT_LOG_DIR": str(log_dir),
        "SEMMLE_PRELOAD_libtrace": str(tmp_path / "libtrace.dylib"),
        "SEMMLE_COPY_EXECUTABLES_ROOT": str(tmp_path / "copy-root"),
        "CODEQL_RUNNER": str(tmp_path / "runner"),
        "CODEQL_TRACER_LOG": str(tmp_path / "build-tracer.log"),
        "CODEQL_TRACER_LANGUAGES": "swift",
        "CODEQL_TRACER_DIAGNOSTICS_DIR": str(tmp_path / "diag"),
    })
    return env, codeql_root, src_archive, trap_dir


def _tracked_swift(part: str) -> list[str]:
    dirs = ["services/helper/macos/app/Sources"]
    if part != "release":
        dirs.append("services/helper/macos/app/Tests")
    out = subprocess.check_output(["git", "-C", str(_ROOT), "ls-files", "--", *dirs], text=True)
    return [line for line in out.splitlines() if line.endswith(".swift")]


def _populate_archive(src_archive: Path, files: list[str]) -> None:
    for rel in files:
        real = os.path.realpath(_ROOT / rel)
        dest = src_archive / real.lstrip("/")
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text("// archived\n", encoding="utf-8")


def _populate_traps(trap_dir: Path, files: list[str], suffix: str = ".trap", content: str = "trap-data") -> None:
    for rel in files:
        real = os.path.realpath(_ROOT / rel)
        dest = trap_dir / "sources" / f"{real.lstrip('/')}{suffix}"
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content, encoding="utf-8")


def _stub_toolchain(
    tmp_path: Path,
    swift_body: str = '"$SWIFT_EXEC" -module-name HelperCore -c Foo.swift\n',
    swiftc_body: str = (
        'wrap=""\n'
        'while [[ $# -gt 0 ]]; do\n'
        '  if [[ $1 == -driver-use-frontend-path ]]; then wrap="$2"; shift 2; else shift; fi\n'
        'done\n'
        'if [[ -n $wrap ]]; then\n'
        '  "$wrap" -frontend -c -primary-file Foo.swift -module-name HelperCore -o Foo.o\n'
        'fi\n'
    ),
) -> Path:
    if not (tmp_path / "lsof").exists():
        _stub(tmp_path, "lsof", 'echo "bash $$ user txt REG /bin/bash"')
    frontend = _stub(tmp_path, "swift-frontend", "exit 0")
    swiftc = _stub(tmp_path, "swiftc", swiftc_body)
    _stub(tmp_path, "xcrun", f'if [[ $2 == swiftc ]]; then echo "{swiftc}"; else echo "{frontend}"; fi')
    return _stub(tmp_path, "swift", swift_body)


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", (_SWIFT,)),
    ("pull_request", "main", (_SWIFT,)),
    ("pull_request", "dev", ("README.md", _SWIFT)),
    ("pull_request", "main", ("services/helper/macos/AGENTS.md", _SWIFT)),
    ("push", "dev", (_SWIFT,)),
    ("push", "main", (_SWIFT,)),
    ("schedule", "", ()),
])
def test_a_run_starts_with_the_prepare_and_analyze_macos_jobs(event, branch, changed):
    assert _starts(event, branch, changed)
    jobs = _workflow()["jobs"]
    assert list(jobs) == ["prepare", "analyze"]

    prepare = jobs["prepare"]
    analyze = jobs["analyze"]
    assert prepare["name"] == "Prepare Swift module cache (${{ matrix.part }})"
    assert prepare["runs-on"] == "macos-latest"
    assert prepare["strategy"] == {"fail-fast": False, "matrix": {"part": ["test", "release"]}}
    assert prepare["timeout-minutes"] <= 15

    assert analyze["name"] == "Analyze (swift, ${{ matrix.part }})"
    assert analyze["needs"] == "prepare"
    assert analyze["if"] == "${{ !cancelled() }}"
    assert analyze["runs-on"] == "macos-latest"
    assert analyze["strategy"] == {"fail-fast": False, "matrix": {"part": ["test", "release"]}}
    assert analyze["timeout-minutes"] <= 15
    assert _step("github/codeql-action/analyze")["with"]["category"] == "/language:swift/${{ matrix.part }}"


def test_prepare_and_analyze_clear_tracer_env_and_use_safe_cache_fallback():
    jobs = _workflow()["jobs"]
    prep_steps = jobs["prepare"]["steps"]
    check_step = next(s for s in prep_steps if s.get("id") == "cache-check")
    fill_step = next(s for s in prep_steps if s.get("name") == "Fill module cache")
    save_step = next(s for s in prep_steps if s.get("name") == "Save module cache")
    assert check_step["uses"].startswith("actions/cache/restore@")
    assert check_step["with"]["lookup-only"] is True
    assert fill_step["if"] == "steps.cache-check.outputs.cache-hit != 'true'"
    assert save_step["uses"].startswith("actions/cache/save@")
    assert save_step["if"] == "steps.cache-check.outputs.cache-hit != 'true'"

    an_steps = jobs["analyze"]["steps"]
    restore_step = next(s for s in an_steps if s.get("name") == "Restore module cache")
    assert restore_step["uses"].startswith("actions/cache/restore@")
    assert restore_step["with"].get("fail-on-cache-miss", False) is False

    for job_steps in (prep_steps, an_steps):
        init_idx = next(
            i for i, s in enumerate(job_steps) if s.get("uses", "").startswith("github/codeql-action/init@")
        )
        for step in job_steps[init_idx + 1 :]:
            env = step.get("env") or {}
            for var in extract.TRACER_ENV_VARS:
                assert env.get(var) == "", f"{step.get('name') or step.get('uses')} must clear {var}"


@pytest.mark.parametrize(("event", "branch", "changed"), [
    ("pull_request", "dev", ("README.md",)),
    ("pull_request", "main", ("services/helper/macos/AGENTS.md",)),
    ("pull_request", "dev", (".github/workflows/codeql-swift.yml",)),
    ("pull_request", "release", (_SWIFT,)),
    ("push", "dev", ("README.md",)),
    ("push", "release", (_SWIFT,)),
    ("workflow_dispatch", "dev", ()),
])
def test_no_run_starts(event, branch, changed):
    assert not _starts(event, branch, changed)


def test_only_pr_push_and_schedule_can_start_swift_analysis():
    assert set(_workflow()["on"]) == {"pull_request", "push", "schedule"}


def test_plain_local_build_compiles_without_codeql_vars(tmp_path):
    env = _clean_codeql_env()
    log = tmp_path / "calls"
    stub = _stub(tmp_path, "swift", 'printf "%s\\n" "$*" >> "$CALLS"')
    env["SWIFT"] = str(stub)
    env["CALLS"] = str(log)
    subprocess.run(["bash", _BUILD_SCRIPT], check=True, cwd=_ROOT, env=env)
    calls = log.read_text().splitlines() if log.exists() else []
    package = str(_ROOT / "services/helper/macos/app")
    assert calls == [
        f"build --build-tests --package-path {package} --disable-keychain {_BATCH_FLAGS}",
        f"build --package-path {package} -c release --disable-keychain {_RELEASE_FLAGS}",
    ]
    job = _workflow()["jobs"]["analyze"]
    steps = job["steps"]
    build = next(s for s in steps if "codeql_swift_build.sh" in s.get("run", ""))
    assert steps.index(_step("github/codeql-action/init")) < steps.index(build) < steps.index(_step("github/codeql-action/analyze"))
    assert build["env"]["PART"] == "${{ matrix.part }}"
    assert "--extract" in build["run"]


@pytest.mark.parametrize("part", ["test", "release"])
def test_workflow_build_fails_without_codeql_vars(tmp_path, part):
    """If a CodeQL upgrade drops or renames its env vars, the workflow must fail closed."""
    job = _workflow()["jobs"]["analyze"]
    build = next(s for s in job["steps"] if "codeql_swift_build.sh" in s.get("run", ""))
    env = _clean_codeql_env()
    env["SWIFT"] = str(_stub(tmp_path, "swift", "exit 0"))
    env["PART"] = part
    proc = subprocess.run(["bash", "-ec", build["run"]], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert "CODEQL_EXTRACTOR_SWIFT_ROOT must be set" in proc.stderr


def test_bash_32_without_arch_arm64(tmp_path):
    """macOS /bin/bash (3.2) under set -u must work when arch -arm64 is unavailable."""
    _stub(tmp_path, "arch", "exit 1")
    local_env = _clean_codeql_env()
    local_env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    local_env["SWIFT"] = str(_stub(tmp_path, "swift", "exit 0"))
    subprocess.run(["/bin/bash", _BUILD_SCRIPT, "release"], check=True, cwd=_ROOT, env=local_env)

    env, _, src_archive, trap_dir = _codeql_env(tmp_path)
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)
    swift = _stub_toolchain(tmp_path)
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(swift)
    subprocess.run(["/bin/bash", _BUILD_SCRIPT, "--extract", "release"], check=True, cwd=_ROOT, env=env)


def test_lina_helper_still_runs_swift_test_under_pr_ok():
    """The analysis test part uses --build-tests only because LINA Helper (macOS) executes swift test."""
    ci = _workflow(_CI_WORKFLOW)
    helper = ci["jobs"]["helper-macos"]
    assert helper["runs-on"] == "macos-latest"
    assert any("make -C services/helper/macos swift-test" in s.get("run", "") for s in helper["steps"])
    assert "helper-macos" in ci["jobs"]["pr-ok"]["needs"]


def test_direct_extractor_happy_path_and_flag_rewrite(tmp_path):
    ext_log = tmp_path / "ext.log"
    env, _, src_archive, trap_dir = _codeql_env(
        tmp_path,
        extractor_body=(
            'printf "DYLD=%s\\nSEMMLE=%s\\nCOPY=%s\\nRUNNER=%s\\nTRACER_LANG=%s\\n" '
            '"${DYLD_INSERT_LIBRARIES:-UNSET}" "${SEMMLE_PRELOAD_libtrace:-UNSET}" '
            '"${SEMMLE_COPY_EXECUTABLES_ROOT:-UNSET}" "${CODEQL_RUNNER:-UNSET}" '
            '"${CODEQL_TRACER_LANGUAGES:-UNSET}" > "$EXT_LOG"\n'
            'printf "%s\\n" "$@" >> "$EXT_LOG"\n'
            'printf "ok\\n" > "$CODEQL_EXTRACTOR_SWIFT_LOG_DIR/swift/extractor/1000-$$.log"\n'
        ),
    )
    files = _tracked_swift("test")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)

    swift = _stub_toolchain(
        tmp_path,
        swift_body='"$SWIFT_EXEC" -module-name HelperCore -c Foo.swift\n',
        swiftc_body=(
            'wrap=""\n'
            'while [[ $# -gt 0 ]]; do\n'
            '  if [[ $1 == -driver-use-frontend-path ]]; then wrap="$2"; shift 2; else shift; fi\n'
            'done\n'
            '[[ -n $wrap ]]\n'
            '"$wrap" -frontend -c -primary-file Foo.swift -module-name HelperCore '
            '-stack-check -Xcc -ivfsstatcache -Xcc /tmp/vfs '
            '-resource-dir /Xcode/usr/lib/swift -I /Xcode/usr/lib/swift/macosx '
            '-disable-implicit-swift-modules -explicit-swift-module-map-file /tmp/map.json -o Foo.o\n'
            '"$wrap" -frontend -print-target-info\n'
        ),
    )
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(swift)
    env["EXT_LOG"] = str(ext_log)

    subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "test"], check=True, cwd=_ROOT, env=env)
    lines = ext_log.read_text(encoding="utf-8").splitlines()
    assert "DYLD=UNSET" in lines
    assert "SEMMLE=UNSET" in lines
    assert "COPY=UNSET" in lines
    assert "RUNNER=UNSET" in lines
    assert "TRACER_LANG=UNSET" in lines
    assert "-stack-check" not in lines
    assert "-ivfsstatcache" not in lines
    assert "-disable-implicit-swift-modules" not in lines
    assert "-explicit-swift-module-map-file" not in lines
    assert str(tmp_path / "codeql-swift/resource-dir/osx64/macosx") in lines
    assert not any(line.startswith("/Xcode/usr/lib/swift") for line in lines)


@pytest.mark.parametrize("part", ["release", "test"])
def test_fails_when_a_tracked_swift_file_is_missing_from_archive(tmp_path, part):
    env, _, src_archive, trap_dir = _codeql_env(tmp_path)
    files = _tracked_swift(part)
    missing = files[-1]
    _populate_archive(src_archive, files[:-1])
    _populate_traps(trap_dir, files)

    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(_stub_toolchain(tmp_path))

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", part], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert missing in proc.stderr


@pytest.mark.parametrize("part", ["release", "test"])
def test_fails_when_a_tracked_file_is_archived_without_its_source_trap(tmp_path, part):
    """archiveFile() runs before extraction, so archive-only files must fail verification."""
    env, _, src_archive, trap_dir = _codeql_env(tmp_path)
    files = _tracked_swift(part)
    missing = files[-1]
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files[:-1])
    (trap_dir / "unrelated.trap").write_text("other-trap", encoding="utf-8")

    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(_stub_toolchain(tmp_path))

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", part], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert "MISSING_TRAP" in proc.stderr
    assert missing in proc.stderr


def test_verify_extraction_rejects_zero_byte_trap_lock_file(tmp_path):
    src_archive = tmp_path / "src"
    trap_dir = tmp_path / "trap"
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files[:-1])
    _populate_traps(trap_dir, files[-1:], content="")

    with pytest.raises(ValueError, match=re.escape(files[-1])):
        extract.verify_extraction(_ROOT, "release", src_archive, trap_dir, env={})


def test_verify_extraction_accepts_gzipped_source_traps(tmp_path):
    src_archive = tmp_path / "src"
    trap_dir = tmp_path / "trap"
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files, suffix=".trap.gz")

    total, trapped = extract.verify_extraction(_ROOT, "release", src_archive, trap_dir, env={})
    assert total == len(files)
    assert trapped == len(files)


def test_fails_when_extractor_exits_nonzero(tmp_path):
    env, _, src_archive, trap_dir = _codeql_env(tmp_path, extractor_body="exit 17")
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)

    swift = _stub_toolchain(
        tmp_path,
        swift_body='"$SWIFT_EXEC" -module-name HelperCore -c Foo.swift\n',
        swiftc_body=(
            'wrap=""\n'
            'while [[ $# -gt 0 ]]; do\n'
            '  if [[ $1 == -driver-use-frontend-path ]]; then wrap="$2"; shift 2; else shift; fi\n'
            'done\n'
            '"$wrap" -frontend -c -primary-file Foo.swift -module-name HelperCore -o Foo.o\n'
        ),
    )
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(swift)

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0


@pytest.mark.parametrize("broken", ["no_root", "no_extractor", "no_resource_dir", "no_tracing_config", "no_log_dir"])
def test_fails_closed_if_codeql_layout_changes(tmp_path, broken):
    env, codeql_root, _, _ = _codeql_env(tmp_path)
    if broken == "no_root":
        env.pop("CODEQL_EXTRACTOR_SWIFT_ROOT")
    elif broken == "no_extractor":
        (codeql_root / "tools" / "osx64" / "extractor").unlink()
    elif broken == "no_resource_dir":
        (codeql_root / "resource-dir" / "osx64").rmdir()
    elif broken == "no_tracing_config":
        (codeql_root / "tools" / "tracing-config.lua").unlink()
    elif broken == "no_log_dir":
        env.pop("CODEQL_EXTRACTOR_SWIFT_LOG_DIR")
    env["SWIFT"] = str(_stub(tmp_path, "swift", "exit 0"))

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0


def test_fails_closed_when_libtrace_is_still_loaded(tmp_path):
    env, _, src_archive, trap_dir = _codeql_env(tmp_path)
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)
    _stub(tmp_path, "lsof", 'echo "bash 123 runner txt REG /tmp/libtrace.dylib"; exit 1')
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(_stub_toolchain(tmp_path))

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert "libtrace.dylib" in proc.stderr


def test_fails_closed_when_lsof_returns_empty(tmp_path):
    env, _, src_archive, trap_dir = _codeql_env(tmp_path)
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)
    _stub(tmp_path, "lsof", "exit 1")
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(_stub_toolchain(tmp_path))

    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert "could not inspect loaded libraries" in proc.stderr


def test_verify_extractor_logs_rejects_unexpected_unparseable_and_empty(tmp_path):
    log_dir = tmp_path / "log"
    ext_dir = log_dir / "swift" / "extractor"
    ext_dir.mkdir(parents=True)
    pids_file = tmp_path / "pids.txt"
    pids_file.write_text("42\n99\n", encoding="utf-8")

    with pytest.raises(ValueError, match="no extractor log files"):
        extract.verify_extractor_logs(log_dir, pids_file)

    (ext_dir / "100-42.log").write_text("ok", encoding="utf-8")
    assert extract.verify_extractor_logs(log_dir, pids_file) == 1

    rogue = ext_dir / "101-77.log"
    rogue.write_text("traced", encoding="utf-8")
    with pytest.raises(ValueError, match="UNEXPECTED_PID pid=77"):
        extract.verify_extractor_logs(log_dir, pids_file)
    rogue.unlink()

    (ext_dir / "mystery.log").write_text("bad", encoding="utf-8")
    with pytest.raises(ValueError, match="UNPARSEABLE_LOG mystery.log"):
        extract.verify_extractor_logs(log_dir, pids_file)


def test_build_cache_key_changes_with_every_input_and_ignores_body_edits(tmp_path):
    repo = tmp_path / "repo"
    for rel, content in (
        ("services/helper/macos/app/Package.swift", "// manifest v1\n"),
        ("scripts/ci/codeql_swift_build.sh", "#!/bin/bash\n"),
        ("scripts/ci/codeql_swift_extract.py", "# extract v1\n"),
    ):
        p = repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")

    base_kwargs = {
        "root": repo,
        "part": "release",
        "runner_image": "macos26-20261201.1",
        "os_build": "25G342",
        "arch": "arm64",
        "xcode_version": "Xcode 26.6\nBuild version 17F113",
        "swift_version": "Apple Swift version 6.3.3",
        "codeql_version": "2.27.7",
        "imports": ("import AppKit", "import Foundation"),
    }
    base_key, base_path = extract.build_cache_key(**base_kwargs)
    assert base_path == "services/helper/macos/app/.build/arm64-apple-macosx/release/ModuleCache"
    assert "," not in base_key
    assert extract.build_cache_key(**base_kwargs) == (base_key, base_path)

    for field, alt in (
        ("part", "test"),
        ("runner_image", "macos26-20261215.1"),
        ("os_build", "25G400"),
        ("arch", "x86_64"),
        ("xcode_version", "Xcode 26.7\nBuild version 17G10"),
        ("swift_version", "Apple Swift version 6.4.0"),
        ("codeql_version", "2.27.8"),
        ("imports", ("import AppKit", "import Foundation", "import Vision")),
    ):
        alt_key, _ = extract.build_cache_key(**{**base_kwargs, field: alt})
        assert alt_key != base_key, f"cache key must change when {field} changes"

    (repo / "services/helper/macos/app/Package.swift").write_text("// manifest v2\n", encoding="utf-8")
    assert extract.build_cache_key(**base_kwargs)[0] != base_key


def test_frontend_wrapper_preserves_nonzero_exit_code(tmp_path):
    """A failing swift-frontend call must fail the build with the same exit code."""
    ext_marker = tmp_path / "extractor_ran"
    env, _, src_archive, trap_dir = _codeql_env(
        tmp_path,
        extractor_body=f'touch "{ext_marker}"\n',
    )
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)
    if not (tmp_path / "lsof").exists():
        _stub(tmp_path, "lsof", 'echo "bash $$ user txt REG /bin/bash"')
    _stub(tmp_path, "swift-frontend", "exit 7")
    swiftc = _stub(
        tmp_path,
        "swiftc",
        (
            'wrap=""\n'
            'while [[ $# -gt 0 ]]; do\n'
            '  if [[ $1 == -driver-use-frontend-path ]]; then wrap="$2"; shift 2; else shift; fi\n'
            'done\n'
            '"$wrap" -frontend -c -primary-file Foo.swift -o Foo.o\n'
        ),
    )
    _stub(tmp_path, "xcrun", f'if [[ $2 == swiftc ]]; then echo "{swiftc}"; else echo "{tmp_path / "swift-frontend"}"; fi')
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(_stub(tmp_path, "swift", '"$SWIFT_EXEC" -module-name HelperCore -c Foo.swift\n'))

    proc = subprocess.run(
        ["/bin/bash", _BUILD_SCRIPT, "--extract", "release"],
        cwd=_ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    assert proc.returncode == 7
    assert not ext_marker.exists()


def test_module_cache_marker_reports_rebuilt_count(tmp_path):
    arch = subprocess.check_output(["uname", "-m"], text=True).strip()
    modcache = _ROOT / f"services/helper/macos/app/.build/{arch}-apple-macosx/release/ModuleCache"
    existed = modcache.exists()
    created_files: list[Path] = []
    try:
        modcache.mkdir(parents=True, exist_ok=True)
        old_pcm = modcache / "TestOld.pcm"
        old_pcm.write_bytes(b"old")
        old_ts = time.time() - 120
        os.utime(old_pcm, (old_ts, old_ts))
        created_files.append(old_pcm)

        env, _, src_archive, trap_dir = _codeql_env(tmp_path)
        files = _tracked_swift("release")
        _populate_archive(src_archive, files)
        _populate_traps(trap_dir, files)
        env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
        env["SWIFT"] = str(_stub_toolchain(tmp_path))

        proc = subprocess.run(
            ["/bin/bash", _BUILD_SCRIPT, "--extract", "release"],
            cwd=_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        assert "(0 rebuilt)." in proc.stdout

        new_mod = modcache / "TestNew.swiftmodule"
        created_files.append(new_mod)
        env2, _, src2, trap2 = _codeql_env(tmp_path / "run2")
        _populate_archive(src2, files)
        _populate_traps(trap2, files)
        env2["PATH"] = f"{tmp_path}:/usr/bin:/bin"
        env2["SWIFT"] = str(
            _stub_toolchain(
                tmp_path,
                swift_body=(
                    f'sleep 1\nprintf "new" > "{new_mod}"\n'
                    '"$SWIFT_EXEC" -module-name HelperCore -c Foo.swift\n'
                ),
            )
        )
        proc2 = subprocess.run(
            ["/bin/bash", _BUILD_SCRIPT, "--extract", "release"],
            cwd=_ROOT,
            env=env2,
            capture_output=True,
            text=True,
            check=True,
        )
        assert "(1 rebuilt)." in proc2.stdout
    finally:
        for path in created_files:
            path.unlink(missing_ok=True)
        if not existed and modcache.exists():
            try:
                modcache.rmdir()
            except OSError:
                pass


def test_stable_resource_dir_staged_and_cleaned_up_under_runner_temp(tmp_path):
    ext_log = tmp_path / "ext.log"
    runner_temp = tmp_path / "runner-temp"
    stale_dir = runner_temp / "codeql-swift-resource-dir"
    stale_dir.mkdir(parents=True)
    (stale_dir / "stale.txt").write_text("stale", encoding="utf-8")
    env, codeql_root, src_archive, trap_dir = _codeql_env(
        tmp_path,
        extractor_body=(
            f'printf "%s\\n" "$@" > "{ext_log}"\n'
            f'test -f "{stale_dir / "marker.txt"}"\n'
            f'test ! -e "{stale_dir / "stale.txt"}"\n'
            'printf "ok\\n" > "$CODEQL_EXTRACTOR_SWIFT_LOG_DIR/swift/extractor/1000-$$.log"\n'
        ),
    )
    (codeql_root / "resource-dir" / "osx64" / "marker.txt").write_text("ok", encoding="utf-8")
    files = _tracked_swift("release")
    _populate_archive(src_archive, files)
    _populate_traps(trap_dir, files)
    env["RUNNER_TEMP"] = str(runner_temp)
    env["PATH"] = f"{tmp_path}:/usr/bin:/bin"
    env["SWIFT"] = str(
        _stub_toolchain(
            tmp_path,
            swiftc_body=(
                'wrap=""\n'
                'while [[ $# -gt 0 ]]; do\n'
                '  if [[ $1 == -driver-use-frontend-path ]]; then wrap="$2"; shift 2; else shift; fi\n'
                'done\n'
                '"$wrap" -frontend -c -primary-file Foo.swift -resource-dir /Xcode/usr/lib/swift -o Foo.o\n'
            ),
        )
    )

    subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], check=True, cwd=_ROOT, env=env)
    staged = runner_temp / "codeql-swift-resource-dir"
    assert str(staged) in ext_log.read_text(encoding="utf-8").splitlines()
    assert not staged.exists()

    # Preflight reads live tracing-config.lua even if a stale staged directory existed.
    stale_dir.mkdir(parents=True)
    (stale_dir / "marker.txt").write_text("stale", encoding="utf-8")
    drifted = _TRACING_CONFIG_LUA.replace(
        "strip_unsupported_arg(args, '-stack-check', 0)",
        "strip_unsupported_arg(args, '-stack-check', 1)",
        1,
    )
    (codeql_root / "tools" / "tracing-config.lua").write_text(drifted, encoding="utf-8")
    proc = subprocess.run(
        ["bash", _BUILD_SCRIPT, "--extract", "release"],
        cwd=_ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    assert proc.returncode != 0
    assert "tracing-config.lua" in proc.stderr


def test_filter_frontend_args_rewrites_xcc_and_fallback_resource_dir():
    args = [
        "-c",
        "-emit-localized-strings-path",
        "/tmp/strings",
        "-Xcc",
        "-resource-dir",
        "-Xcc",
        "/Xcode/usr/lib/swift/clang",
        "-I",
        "/Xcode/usr/lib/swift/macosx",
        "-Xcc",
        "-Wno-error=allocator-wrappers",
        "Foo.swift",
    ]
    filtered = extract.filter_frontend_args("/Other/usr/bin/swift-frontend", "/codeql/res", args)
    assert filtered == [
        "-c",
        "-Xcc",
        "-resource-dir",
        "-Xcc",
        "/codeql/res/clang",
        "-I",
        "/codeql/res/macosx",
        "Foo.swift",
    ]

    fallback = extract.filter_frontend_args("/Fallback/usr/bin/swift-frontend", "/codeql/res", ["-c", "Bar.swift"])
    assert fallback == ["-c", "Bar.swift", "-resource-dir", "/codeql/res"]


def test_tracing_config_check_matches_mirrored_codeql_2277(tmp_path):
    codeql_root = tmp_path / "codeql-swift"
    (codeql_root / "tools").mkdir(parents=True)
    (codeql_root / "tools" / "tracing-config.lua").write_text(_TRACING_CONFIG_LUA, encoding="utf-8")
    extract.check_tracing_config(codeql_root)


@pytest.mark.parametrize(("old", "new"), [
    (
        "strip_unsupported_arg(args, '-stack-check', 0)",
        "strip_unsupported_arg(args, '-stack-check', 0)\n        strip_unsupported_arg(args, '-new-flag', 1)",
    ),
    (
        "strip_unsupported_clang_arg(args, '-fstack-check', 0)",
        "strip_unsupported_clang_arg(args, '-fstack-check', 1)",
    ),
    (
        "strip_unsupported_clang_arg(args, '-fstack-check', 0)",
        "strip_unsupported_custom_arg(args, '-fstack-check')",
    ),
    (
        "if compilerArguments.argv[1] == '-scan-dependencies' then\n            return nil\n        end",
        "if compilerArguments.argv[1] == '-new-info-query' then\n            return nil\n        end",
    ),
])
def test_tracing_config_check_fails_on_drift(tmp_path, old, new):
    assert old in _TRACING_CONFIG_LUA
    drifted = _TRACING_CONFIG_LUA.replace(old, new, 1)
    env, codeql_root, _, _ = _codeql_env(tmp_path, tracing_config=drifted)
    with pytest.raises(ValueError, match=r"tracing-config\.lua"):
        extract.check_tracing_config(codeql_root)

    env["SWIFT"] = str(_stub(tmp_path, "swift", "exit 0"))
    proc = subprocess.run(["bash", _BUILD_SCRIPT, "--extract", "release"], cwd=_ROOT, env=env, capture_output=True, text=True)
    assert proc.returncode != 0
    assert "tracing-config.lua" in proc.stderr


def test_every_action_is_pinned_to_a_commit():
    workflow = _workflow()
    uses = [
        step["uses"]
        for job in workflow["jobs"].values()
        for step in job["steps"]
        if "uses" in step
    ]
    assert uses
    for ref in uses:
        assert re.fullmatch(r"[^@]+@[0-9a-f]{40}", ref), ref

"""Run the Rust tests with several test binaries at a time.

Usage: cargo_test_parallel.py --jobs N [--limit SECONDS] <cargo test selection, such as --workspace or --package NAME>
       cargo_test_parallel.py --jobs 1 --engine-only
       cargo_test_parallel.py --jobs N --write-archive FILE <selection>   (doc tests, then a build other machines can test)
       TEST_PARTITION=hash:1/2 cargo_test_parallel.py --jobs N --from-archive FILE   (in a checkout of the same commit)
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import re
import selectors
import signal
import subprocess
import sys
import time
from collections.abc import Iterable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# Runs alone after the parallel batch so concurrent binaries do not skew timing (lina#232).
ALONE = (("lina-core forge", "the_listing_of_2000_files_and_200_commits_takes_at_most_half_again_the_bare_tree"),)
CLEANUP = 30.0  # seconds a process outside the group of a hung binary has to end by itself
Run = tuple[str, str, str, list[str]]
Binary = tuple[str, str, str]
_IGNORED = re.compile(rb"^test result: .*; (\d+) ignored;", re.MULTILINE)
_LIBTEST_LINE = re.compile(rb"^test (.+?) \.\.\.(?: (.*))?$", re.MULTILINE)
_LIBTEST_DONE = re.compile(rb"^(?:ok|FAILED|ignored\b)")
# With several threads libtest names a test before its result only in this line.
_LIBTEST_SLOW = re.compile(rb"^test (.+?) has been running for over \d+ seconds$", re.MULTILINE)

def binaries(messages: Iterable[str]) -> list[Binary]:
    out = []
    for line in messages:
        msg = json.loads(line)
        if msg["reason"] == "compiler-artifact" and msg["executable"] and msg["profile"]["test"]:
            folder = Path(msg["manifest_path"]).parent
            # The lina-core crate lives in core/, while nextest and engine_only() key by package name.
            package = "lina-core" if folder.name == "core" else folder.name
            out.append((f"{package} {msg['target']['name']}", msg["executable"], str(folder)))
    return out

def schedule(built: list[Binary]) -> tuple[list[Run], list[Run]]:
    names_for: dict[str, list[str]] = {}
    for label, name in ALONE:
        names_for.setdefault(label, []).append(name)
    parallel, after = [], []
    for label, executable, folder in built:
        names = names_for.get(label, [])
        parallel.append((label, executable, folder, [arg for name in names for arg in ("--skip", name)]))
        after.extend((label, executable, folder, [name, "--exact"]) for name in names)
    # Cargo can finish linking the longest goal tests last, leaving one worker idle at the end.
    parallel.sort(key=lambda run: run[0] not in ("lina-core goal_suite", "lina-core voice"))
    return parallel, after

def unfinished(output: bytes) -> list[str]:
    done: set[bytes] = set()
    started: list[bytes] = []
    for match in _LIBTEST_LINE.finditer(output):
        name, rest = match[1], match[2] or b""
        if name not in started:
            started.append(name)
        if _LIBTEST_DONE.match(rest):
            done.add(name)
    slow = [match[1] for match in _LIBTEST_SLOW.finditer(output)]
    return [name.decode() for name in dict.fromkeys(started + slow) if name not in done]


def _read_fd(fd: int, bucket: bytearray) -> bool:
    try:
        chunk = os.read(fd, 65536)
    except BlockingIOError:
        return True
    if chunk:
        bucket.extend(chunk)
        return True
    return False


def _drain(fd: int, bucket: bytearray) -> None:
    # Non-blocking: keep bytes already in the pipe and return if a writer still holds it open.
    while True:
        try:
            chunk = os.read(fd, 65536)
        except BlockingIOError:
            return
        if not chunk:
            return
        bucket.extend(chunk)


def _pump(proc: subprocess.Popen[bytes], limit: float) -> tuple[bytearray, bytearray, bool]:
    stdout_buf, stderr_buf = bytearray(), bytearray()
    buckets = {proc.stdout.fileno(): stdout_buf, proc.stderr.fileno(): stderr_buf}
    selector = selectors.DefaultSelector()
    for fd in buckets:
        os.set_blocking(fd, False)
        selector.register(fd, selectors.EVENT_READ)
    deadline = time.monotonic() + limit
    timed_out = False
    try:
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                timed_out = True
                break
            events = selector.select(remaining)
            if not events:
                timed_out = True
                break
            for key, _mask in events:
                if not _read_fd(key.fd, buckets[key.fd]):
                    selector.unregister(key.fd)
    finally:
        selector.close()
    return stdout_buf, stderr_buf, timed_out


def _processes() -> dict[int, tuple[int, str]]:
    """The parent and the start time of every process that has not ended."""
    listed = subprocess.run(["ps", "-A", "-o", "pid=,ppid=,stat=,lstart="], check=True, capture_output=True, text=True,
                            env={**os.environ, "LC_ALL": "C"})
    rows = (line.split(None, 3) for line in listed.stdout.splitlines())
    return {int(pid): (int(parent), started) for pid, parent, stat, started in rows if not stat.startswith("Z")}


def _still_there(pids: list[int], before: dict[int, tuple[int, str]]) -> list[int]:
    now = _processes()
    return [pid for pid in pids if pid in now and now[pid][1] == before[pid][1]]


def _end(proc: subprocess.Popen[bytes]) -> None:
    before = _processes()
    family = [proc.pid]
    for pid in family:
        family.extend(child for child, (parent, _) in before.items() if parent == pid)
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        proc.kill()
    proc.wait()
    # A child in a group of its own is still there. The one that removes a test's container starts
    # when the binary has ended, so each gets a moment before it is ended too.
    deadline = time.monotonic() + CLEANUP
    while left := _still_there(family[1:], before):
        if time.monotonic() > deadline:
            for pid in left:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pid, signal.SIGKILL)
            return
        time.sleep(0.2)


def _run(binary: Run, limit: float | None = None) -> tuple[str, int, float, bytes]:
    label, executable, folder, extra = binary
    start = time.monotonic()
    env = {**os.environ, "CARGO_MANIFEST_DIR": folder}
    # Bytes, never decoded: the macOS job runs with no locale.
    # Keep stderr separate so child logs cannot split libtest's `test ... ok` lines.
    if limit is None:
        done = subprocess.run([executable, *extra], check=False, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              env=env)
        return label, finished(done.returncode, done.stdout, extra), time.monotonic() - start, done.stdout + done.stderr
    proc = subprocess.Popen([executable, *extra], cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env=env, start_new_session=True)
    stdout_buf, stderr_buf, timed_out = _pump(proc, limit)
    if not timed_out:
        remaining = limit - (time.monotonic() - start)
        try:
            proc.wait(timeout=max(remaining, 0))
        except subprocess.TimeoutExpired:
            timed_out = True
    if timed_out:
        _end(proc)
        _drain(proc.stdout.fileno(), stdout_buf)
        _drain(proc.stderr.fileno(), stderr_buf)
        proc.stdout.close()
        proc.stderr.close()
        output = bytes(stdout_buf) + bytes(stderr_buf)
        names = unfinished(bytes(stdout_buf))
        report = f"::error::{label} ran longer than --limit {limit:g}s\n".encode() + output
        if names:
            if not report.endswith(b"\n"):
                report += b"\n"
            report += f"::error::{label} tests started without a result: {', '.join(names)}\n".encode()
        return label, 1, time.monotonic() - start, report
    proc.stdout.close()
    proc.stderr.close()
    stdout, stderr = bytes(stdout_buf), bytes(stderr_buf)
    return label, finished(proc.returncode, stdout, extra), time.monotonic() - start, stdout + stderr

def finished(code: int, output: bytes, extra: list[str]) -> int:
    if code == 0 and extra[:1] == ["--exact"]:
        # A child harness in forge_pulls shares stdout with concurrent siblings.
        # Only the parent prints its summary after every child has exited.
        passed = {m[1].decode() for m in re.finditer(rb"^test (.+?)(?: - should panic)? \.\.\. ok$", output, re.MULTILINE)}
        counts = re.findall(rb"^test result: ok\. (\d+) passed;", output, re.MULTILINE)
        expected = set(extra[1:])
        total = int(counts[-1]) if len(counts) > 1 else len(passed)
        if not expected or total != len(expected) or expected - passed:
            print(f"::error::Exact test selection mismatch: expected {len(expected)}, passed {total}, "
                  f"missing {sorted(expected - passed)}, unexpected {sorted(passed - expected)}")
            return 1
    return 1 if code == 0 and ((extra and extra[0] != "--skip" and b"ok. 0 passed" in output) or ignored(output)) else code

def ignored(output: bytes) -> int:
    return sum(int(count) for count in _IGNORED.findall(output))

def _report(results: Iterable[tuple[str, int, float, bytes]]) -> list[str]:
    failed = []
    for label, code, seconds, output in results:
        if code:
            failed.append(label)
            if count := ignored(output):
                print(f"::error::{label} ignored {count} tests: none may be skipped (lina#117)")
        else:
            print(f"::group::{label} ({seconds:.0f}s)", flush=True)
        sys.stdout.buffer.write(output)
        sys.stdout.buffer.flush()
        if not code:
            print("::endgroup::", flush=True)
    return failed

def build(selection: list[str]) -> list[Binary]:
    built = subprocess.run(
        ["cargo", "test", "--locked", *selection, "--no-run", "--message-format=json-render-diagnostics"],
        check=True, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    )
    return binaries(built.stdout.splitlines())

def listed(binary: Binary) -> set[str]:
    _, executable, folder = binary
    result = subprocess.run([executable, "--list"], cwd=folder, check=True, stdout=subprocess.PIPE, text=True)
    return {line.removesuffix(": test") for line in result.stdout.splitlines() if line.endswith(": test")}

def engine_targets(core: Path) -> list[str]:
    import tomllib

    manifest = tomllib.loads((core / "Cargo.toml").read_text())
    full = {t["name"] for t in manifest["test"] if "engine" in t.get("required-features", [])}
    tests = core / "tests"
    # A gate can be in tests/name.rs or in a module under tests/name/.
    gated = {
        path.relative_to(tests).parts[0].removesuffix(".rs")
        for path in tests.rglob("*.rs")
        if path != tests / "server/mod.rs"  # Shared fixture switches engines for the same tests.
        and re.search(r'feature\s*=\s*"engine"', path.read_text())
    }
    return sorted(gated - full)

def engine_only() -> list[Run]:
    targets = engine_targets(Path(__file__).resolve().parents[2] / "core")
    if not targets:
        sys.exit("::error::No engine-only targets")
    # List before rebuilding: the feature build can replace the package's executables.
    selection = ["--package", "lina-core", *(arg for target in targets for arg in ("--test", target))]
    default = {binary[0]: listed(binary) for binary in build(selection)}
    engine = {binary[0]: binary for binary in build([*selection, "--features", "engine"])}
    runs: list[Run] = []
    for target in targets:
        label = f"lina-core {target}"
        binary = engine[label]
        names = sorted(listed(binary) - default[label])
        if not names:
            sys.exit(f"::error::{label} has no engine-only tests")
        runs.append((*binary, ["--exact", *names]))
    return runs

def last_part(partition: str) -> bool:
    """The last part runs the doc tests, since the first already takes the longest."""
    part, _, parts = partition.removeprefix("hash:").partition("/")
    return part == parts


def partitioned(source: list[str], partition: str) -> tuple[list[Run], list[Run]]:
    # A separate process per case would bootstrap Postgres hundreds of times.
    # Let nextest assign cases, then run each binary's exact batch in one process.
    listing = subprocess.run(
        ["cargo", "nextest", "list", *source, "--partition", partition, "--message-format", "json"],
        check=True, stdout=subprocess.PIPE,
    )
    parallel: list[Run] = []
    after: list[Run] = []
    for suite in json.loads(listing.stdout)["rust-suites"].values():
        label = f"{suite['package-name']} {suite['binary-name']}"
        binary = label, suite["binary-path"], suite["cwd"]
        if suite["status"] != "listed":
            sys.exit(f"::error::Unlisted test binary: {label}")
        cases = suite["testcases"]
        for target, name in ALONE:
            if label == target and name not in cases:
                sys.exit(f"::error::Missing isolated test: {label} {name}")
        names = []
        for name, case in cases.items():
            match = case["filter-match"]
            if case["ignored"]:
                sys.exit(f"::error::Ignored test: {label} {name}")
            if match.get("reason") == "partition":
                continue
            if match["status"] != "matches":
                sys.exit(f"::error::Unexpected test filter: {label} {name} {match}")
            if (label, name) in ALONE:
                after.append((*binary, ["--exact", name]))
            else:
                names.append(name)
        if names:
            parallel.append((*binary, ["--exact", *names]))
    if not parallel and not after:
        sys.exit(f"::error::Empty test partition: {partition}")
    return parallel, after


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--jobs", type=int, required=True)
    parser.add_argument("--limit", type=float, metavar="SECONDS")
    archive = parser.add_mutually_exclusive_group()
    archive.add_argument("--write-archive", metavar="FILE")
    archive.add_argument("--from-archive", metavar="FILE")
    args, selection = parser.parse_known_args()
    engine_batch = selection == ["--engine-only"]
    partition = os.environ.get("TEST_PARTITION")
    if args.from_archive and (selection or not partition):
        parser.error("--from-archive takes TEST_PARTITION and no selection: the archive keeps the one it was built with")
    if args.write_archive and partition:
        parser.error("--write-archive takes no TEST_PARTITION: the archive holds every test")
    # An archive holds no doc tests: the run that writes it runs them.
    if not engine_batch and "--test" not in selection and not args.from_archive and (not partition or last_part(partition)):
        docs = subprocess.run(["cargo", "test", "--locked", *selection, "--doc"], check=True, stdout=subprocess.PIPE)
        sys.stdout.buffer.write(docs.stdout)
        sys.stdout.buffer.flush()
        if count := ignored(docs.stdout):
            print(f"::error::the doc tests ignored {count} tests: none may be skipped (lina#117)")
            return 1
    if args.write_archive:
        subprocess.run(["cargo", "nextest", "archive", "--locked", *selection, "--archive-file", args.write_archive], check=True)
        return 0
    if partition:
        # Unpacked into this checkout, where the paths compiled into the tests point.
        source = ["--archive-file", args.from_archive, "--extract-to", "."] if args.from_archive else ["--locked", *selection]
        parallel, after = partitioned(source, partition)
        if args.from_archive:
            # Cargo makes CARGO_TARGET_TMPDIR while it builds and the archive leaves it out. Unpacking wants no target/ before it.
            Path("target/tmp").mkdir(parents=True, exist_ok=True)
    else:
        parallel, after = (engine_only(), []) if engine_batch else schedule(build(selection))
    runner = _run if args.limit is None else lambda binary: _run(binary, args.limit)
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        failed = _report(pool.map(runner, parallel))
    failed.extend(_report(map(runner, after)))
    for label in failed:
        print(f"::error::Rust tests failed: {label}")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())

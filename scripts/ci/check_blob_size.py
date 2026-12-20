#!/usr/bin/env python3
"""Fail when a change adds a large binary, or a large new file, to the repository.

    python scripts/ci/check_blob_size.py                    # working tree vs merge-base with origin/main
    python scripts/ci/check_blob_size.py --base HEAD^1      # CI: PR merge commit vs main
    python scripts/ci/check_blob_size.py --base A --head B
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from collections import namedtuple
from collections.abc import Collection
from pathlib import Path

MAX_BYTES = 500 * 1024
ALLOWLIST = ".github/blob-size-allowlist.txt"
UPSTREAM_TREE = "agent-runtime/"  # Vendored agent engine fork; history holds large tokenizer/model fixtures.
_GITLINK = "160000"
_ZERO_SHA = "0" * 40
_SNIFF_BYTES = 8000  # Matches git xdiff buffer_is_binary NUL check.

class GitError(RuntimeError):
    pass

Change = namedtuple("Change", "status path old_path blob")
Offender = namedtuple("Offender", "path size kind status")

def _git(repo: Path, *args: str, check: bool = True, input_text: str | None = None) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=repo, input=input_text, capture_output=True, text=True,
        encoding="utf-8", errors="surrogateescape",
        stdin=None if input_text is not None else subprocess.DEVNULL, timeout=300, check=False,
    )
    if check and proc.returncode != 0:
        raise GitError(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout

def default_base(repo: Path, head: str | None) -> str:
    tip = head if head and _git(repo, "rev-parse", "--verify", "--quiet", f"{head}^{{commit}}", check=False).strip() else "HEAD"
    for ref in ("origin/main", "main"):
        if out := _git(repo, "merge-base", tip, ref, check=False).strip():
            return out
    raise GitError("no merge-base with origin/main or main; pass --base")

def _parse_raw(out: str) -> list[Change]:
    fields, changes, i = out.split("\0"), [], 0
    while i < len(fields) and fields[i].startswith(":"):
        meta = fields[i][1:].split()
        new_mode, new_sha, code = meta[1], meta[3], meta[4][0]
        old_path, path, i = (fields[i + 1], fields[i + 2], i + 3) if code in "RC" else (None, fields[i + 1], i + 2)
        if code not in "DU" and new_mode != _GITLINK:
            changes.append(Change("A" if code == "C" else code, path, old_path, None if new_sha == _ZERO_SHA else new_sha))
    return changes

def _binary_paths(repo: Path, base: str, head: str | None) -> set[str]:
    fields = _git(repo, "diff", "--numstat", "-z", "-M", "-C", base, *([head] if head else [])).split("\0")
    paths, i = set(), 0
    while i < len(fields) and fields[i]:
        added, deleted, path = fields[i].split("\t", 2)
        path, i = (path, i + 1) if path else (fields[i + 2], i + 3)
        if added == "-" and deleted == "-":
            paths.add(path)
    return paths

def parse_allowlist(text: str) -> set[str]:
    return {s for line in text.lstrip("\ufeff").splitlines() if (s := line.strip()) and not s.startswith("#")}

def read_allowlist(path: Path) -> set[str]:
    return parse_allowlist(path.read_text(encoding="utf-8-sig")) if path.is_file() else set()

def allowlist_at(repo: Path, rev: str) -> set[str]:
    if not _git(repo, "rev-parse", "--verify", "--quiet", f"{rev}:{ALLOWLIST}", check=False).strip():
        _git(repo, "rev-parse", "--verify", f"{rev}^{{tree}}")
        return set()
    return parse_allowlist(_git(repo, "cat-file", "blob", f"{rev}:{ALLOWLIST}"))

def find_offenders(repo: Path, base: str, head: str | None, limit: int = MAX_BYTES,
                   allowlist: Collection[str] = frozenset()) -> list[Offender]:
    known = {e.split("\t", 1)[0].split()[2] for e in _git(repo, "ls-tree", "-r", "-z", "--full-tree", base).split("\0") if e}
    raw = _git(repo, "diff", "--raw", "-z", "-M", "-C", "--no-abbrev", base, *([head] if head else []))
    changes = [c for c in _parse_raw(raw) if c.blob not in known and c.path not in allowlist and not c.path.startswith(UPSTREAM_TREE)]
    binary = _binary_paths(repo, base, head)
    blobs = sorted({c.blob for c in changes if c.blob})
    out = _git(repo, "cat-file", "--batch-check=%(objectname) %(objectsize)", input_text="\n".join(blobs) + "\n") if blobs else ""
    sizes = {p[0]: int(p[1]) for line in out.splitlines() if len(p := line.split()) == 2 and p[1].isdigit()}
    offenders: list[Offender] = []
    for c in changes:
        disk = repo / c.path
        size = sizes.get(c.blob, 0) if c.blob is not None else (disk.stat().st_size if disk.is_file() and not disk.is_symlink() else 0)
        is_bin = c.path in binary
        if size > limit and (is_bin or c.status == "A"):
            offenders.append(Offender(c.path, size, "binary" if is_bin else "new file", c.status))
    if head is None:
        for rel in (p for p in _git(repo, "ls-files", "--others", "--exclude-standard", "-z").split("\0") if p):
            disk = repo / rel
            if rel in allowlist or rel.startswith(UPSTREAM_TREE) or not disk.is_file() or disk.is_symlink():
                continue
            if (size := disk.stat().st_size) > limit and _git(repo, "hash-object", "--", rel).strip() not in known:
                with disk.open("rb") as fh:
                    kind = "binary" if b"\0" in fh.read(_SNIFF_BYTES) else "new file"
                offenders.append(Offender(rel, size, kind, "A"))
    return sorted(offenders, key=lambda o: (-o.size, o.path))

def _kib(size: int) -> str:
    return f"{size / 1024:,.0f} KiB"

def render(offenders: list[Offender], limit: int) -> list[str]:
    return [
        *[f"::error file={o.path}::{o.path} is {_kib(o.size)} ({o.kind}); the limit is {_kib(limit)}" for o in offenders],
        "",
        f"{len(offenders)} file(s) over the {_kib(limit)} blob limit. Fix by moving assets out of git,",
        f"compressing images, generating test data in tmp, or adding the exact path to {ALLOWLIST}.",
        "Reproduce locally: python scripts/ci/check_blob_size.py",
    ]

def summary_table(offenders: list[Offender], limit: int) -> str:
    if not offenders:
        return f"### Blob size\n\nNo added or modified file is over {_kib(limit)}.\n"
    rows = "\n".join(f"| `{o.path}` | {o.kind} | {o.status} | {_kib(o.size)} |" for o in offenders)
    return (f"### Blob size: {len(offenders)} file(s) over {_kib(limit)}\n\n"
            f"| Path | Kind | Status | Size |\n|---|---|---|---|\n{rows}\n\n"
            f"Compress the file, move it out of git, or add its exact path to `{ALLOWLIST}`.\n")

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", help="base revision (default: merge-base with origin/main)")
    parser.add_argument("--head", help="head revision or tree (default: the working tree)")
    parser.add_argument("--limit", type=int, default=MAX_BYTES, help=f"bytes (default {MAX_BYTES})")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base = args.base or default_base(repo, args.head)
        allowlist = allowlist_at(repo, args.head) if args.head else read_allowlist(repo / ALLOWLIST)
        offenders = find_offenders(repo, base, args.head, args.limit, allowlist)
    except GitError as exc:
        print(f"check_blob_size: {exc}", file=sys.stderr)
        return 2
    if step_summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(step_summary, "a", encoding="utf-8") as fh:
            fh.write(summary_table(offenders, args.limit))
    if not offenders:
        print(f"check_blob_size: no added or modified file over {_kib(args.limit)}")
        return 0
    print("\n".join(render(offenders, args.limit)))
    return 1

if __name__ == "__main__":
    sys.exit(main())

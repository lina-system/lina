"""Prove a single failing merge and prepare its inverse without changing the checkout."""

from __future__ import annotations

import re
import subprocess
from collections.abc import Callable
from dataclasses import dataclass


class Unproved(ValueError):
    """A maintainer must investigate before reverting."""


def _git(*args: str) -> bytes:
    try:
        return subprocess.run(["git", "--no-replace-objects", *args], check=True,
                              capture_output=True, timeout=60).stdout
    except (OSError, subprocess.SubprocessError) as error:
        raise Unproved(f"Cannot verify history with git {args[0]}.") from error


def _validate(*commits: str) -> None:
    if not all(re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", sha) for sha in commits):
        raise Unproved("Supply full commit SHAs.")
    if _git("rev-parse", "--is-shallow-repository").strip() != b"false":
        raise Unproved("Fetch full history before investigating.")


def _changes(base: str, head: str) -> dict[bytes, bytes]:
    # Keep both sides of renames and compare modes and blob IDs as well as paths.
    raw = _git("diff-tree", "-r", "--raw", "--no-abbrev", "--no-commit-id", "--no-renames",
               "--no-ext-diff", "--no-textconv", "--ignore-submodules=none", "-z", base, head, "--")
    fields = raw.split(b"\0")[:-1]
    return dict(zip(fields[1::2], fields[::2], strict=True))


@dataclass(frozen=True)
class _Merge:
    sha: str
    parent: str
    side: str
    changes: dict[bytes, bytes]


def _history(green: str, tip: str) -> list[_Merge]:
    history = _git("rev-list", "--first-parent", "--parents", "--reverse", f"{green}..{tip}", "--")
    merges = []
    previous = green
    for line in history.decode("ascii").splitlines():
        row = line.split()
        if len(row) != 3 or row[1] != previous:
            raise Unproved("Expected only two-parent merges on the first-parent chain.")
        sha, parent, side = row
        changes = _changes(parent, sha)
        if not changes:
            raise Unproved("Empty merge. Cannot isolate a change.")
        for path in changes:
            parts = path.lower().split(b"/")
            if b"migrations" in parts:
                raise Unproved("Repair migrations manually.")
            if parts[:2] == [b".github", b"workflows"]:
                raise Unproved("Review workflow changes manually.")
        merges.append(_Merge(sha, parent, side, changes))
        previous = sha
    if not merges or previous != tip:
        raise Unproved("Green must precede tip on the first-parent chain.")
    return merges


def _base(parent: str, side: str) -> str:
    bases = _git("merge-base", "--all", parent, side).decode("ascii").split()
    if len(bases) != 1:
        raise Unproved("Ambiguous PR base.")
    return bases[0]


def _directories(path: bytes):
    while b"/" in path:
        path = path.rsplit(b"/", 1)[0]
        yield path


def _check(merges: list[_Merge], index: int) -> None:
    green = merges[0].parent
    passed = {green, *(merge.sha for merge in merges[:index])}
    touched = merges[index].changes
    directories = {directory for path in touched for directory in _directories(path)}
    if directories.intersection(touched):
        raise Unproved("File and directory replacement conflicts require manual review.")
    for i, merge in enumerate(merges[index:], index):
        if i > index:
            for path in merge.changes:
                if path in touched or path in directories or any(p in touched for p in _directories(path)):
                    raise Unproved("A later merge conflicts with the revert.")
        base = _base(merge.parent, merge.side)
        if base not in passed or (i == index and base != green):
            raise Unproved("Possible dependency on another merge.")
        if _changes(base, merge.side) != merge.changes:
            raise Unproved("Merge resolution differs from the isolated PR changes.")


def search(green: str, tip: str, probe_all: Callable[[list[str]], list[str]], failure: str) -> str:
    """Probe each revision afresh, in two rounds. Success is '', failure is an exact signature."""
    if not failure or not failure.strip():
        raise Unproved("Missing failure signature.")
    _validate(green, tip)
    merges = _history(green, tip)
    first, *results = probe_all([green, *(merge.sha for merge in merges)])
    if first != "":
        raise Unproved("The last green also fails.")
    if failure not in results:
        raise Unproved("The failure did not reproduce.")
    index = results.index(failure)
    if any(result != "" for result in results[:index]) or any(result != failure for result in results[index:]):
        raise Unproved("Unstable results or multiple failure signatures.")
    culprit = merges[index]
    _check(merges, index)
    repeated, alone, *later = probe_all([culprit.sha, culprit.side, *(merge.side for merge in merges[index + 1:])])
    if repeated != failure:
        raise Unproved("The candidate did not repeat the same failure.")
    if alone != failure:
        raise Unproved("Several merges cause it together or the PR alone fails differently.")
    if any(result != "" for result in later):
        raise Unproved("A later PR also fails independently.")
    return culprit.sha


def inverse(tip: str, culprit: str) -> tuple[str, list[dict]]:
    """Recheck Git evidence in the publishing job and restore only the culprit's files."""
    _validate(tip, culprit)
    # Search requires the culprit PR to branch from green. Recover that boundary
    # here so even protected edits before the culprit are checked again.
    green = _base(f"{culprit}^1", f"{culprit}^2")
    merges = _history(green, tip)
    for index, merge in enumerate(merges):
        if merge.sha == culprit:
            break
    else:
        raise Unproved("Culprit is outside first-parent history.")
    _check(merges, index)
    entries = []
    for path, raw in merge.changes.items():
        old, new, blob, _, _ = raw[1:].decode("ascii").split()
        if {old, new} - {"000000", "100644", "100755"}:
            raise Unproved("Only regular files can be restored automatically.")
        try:
            name = path.decode("utf-8")
        except UnicodeDecodeError as error:
            raise Unproved("GitHub tree paths must be UTF-8.") from error
        # GitHub deletes an added blob with a null SHA and its current mode.
        added = old == "000000"
        entries.append({"path": name, "type": "blob", "mode": new if added else old,
                        "sha": None if added else blob})
    return merge.side, entries

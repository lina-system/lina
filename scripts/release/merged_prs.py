#!/usr/bin/env python3
"""List pull requests merged between two git refs.

Finds ``Merge pull request #N`` merge commits on the first-parent history of
``<base>..<head>`` and queries GitHub via ``gh pr view --json`` for each PR's
title, labels, and closing issue references.

Examples:
    python3 scripts/release/merged_prs.py
    python3 scripts/release/merged_prs.py 91afbd5e76 origin/dev --format tsv
    python3 scripts/release/merged_prs.py v0.0.1-alpha.1 origin/dev
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import json
import re
import subprocess
import sys

DEFAULT_BASE = "91afbd5e76"
DEFAULT_HEAD = "origin/dev"
MERGE_RE = re.compile(r"^Merge pull request #(\d+)\b")


@dataclass(frozen=True)
class MergedPr:
    number: int
    title: str
    labels: tuple[str, ...]
    closes: tuple[int, ...]


def find_merged_pr_numbers(base: str, head: str) -> list[int]:
    """Return PR numbers from first-parent merge commits in ``base..head``."""
    proc = subprocess.run(
        ["git", "log", "--first-parent", "--merges", "--reverse", "--format=%s", f"{base}..{head}"],
        capture_output=True,
        text=True,
        check=True,
    )
    numbers: list[int] = []
    seen: set[int] = set()
    for line in proc.stdout.splitlines():
        match = MERGE_RE.match(line.strip())
        if not match:
            continue
        number = int(match.group(1))
        if number not in seen:
            seen.add(number)
            numbers.append(number)
    return numbers


def fetch_pr(number: int, gh_bin: str, repo: str | None) -> MergedPr:
    """Fetch PR metadata via ``gh pr view --json``."""
    cmd = [
        gh_bin,
        "pr",
        "view",
        str(number),
        "--json",
        "number,title,labels,closingIssuesReferences",
    ]
    if repo:
        cmd.extend(["--repo", repo])
    proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
    data = json.loads(proc.stdout)
    labels = tuple(
        item["name"] for item in data.get("labels", []) if isinstance(item, dict) and "name" in item
    )
    closes = tuple(
        int(item["number"])
        for item in data.get("closingIssuesReferences", [])
        if isinstance(item, dict) and "number" in item
    )
    return MergedPr(
        number=int(data["number"]),
        title=str(data["title"]).strip(),
        labels=labels,
        closes=closes,
    )


def format_markdown(prs: list[MergedPr]) -> str:
    lines = [
        "| PR | Title | Labels | Closes |",
        "| --- | --- | --- | --- |",
    ]
    for pr in prs:
        title = pr.title.replace("|", "\\|").replace("\n", " ")
        labels = ", ".join(pr.labels)
        closes = ", ".join(f"#{n}" for n in pr.closes)
        lines.append(f"| #{pr.number} | {title} | {labels} | {closes} |")
    return "\n".join(lines) + "\n"


def format_tsv(prs: list[MergedPr]) -> str:
    lines = ["pr\ttitle\tlabels\tcloses"]
    for pr in prs:
        title = pr.title.replace("\t", " ").replace("\n", " ")
        labels = ",".join(pr.labels)
        closes = ",".join(f"#{n}" for n in pr.closes)
        lines.append(f"{pr.number}\t{title}\t{labels}\t{closes}")
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="List PRs merged between two git refs.")
    parser.add_argument("base", nargs="?", default=DEFAULT_BASE, help="Base git ref (exclusive).")
    parser.add_argument("head", nargs="?", default=DEFAULT_HEAD, help="Head git ref (inclusive).")
    parser.add_argument(
        "--format",
        choices=("markdown", "tsv"),
        default="markdown",
        help="Output format (default: markdown).",
    )
    parser.add_argument("--gh", default="gh", help="Path to the gh executable (default: gh).")
    parser.add_argument("--repo", default=None, help="GitHub repo (OWNER/REPO) for gh pr view.")
    parser.add_argument(
        "--workers",
        type=int,
        default=8,
        help="Parallel gh pr view workers (default: 8).",
    )
    args = parser.parse_args(argv)

    numbers = find_merged_pr_numbers(args.base, args.head)
    if not numbers:
        return 0

    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        prs = list(pool.map(lambda n: fetch_pr(n, args.gh, args.repo), numbers))

    output = format_markdown(prs) if args.format == "markdown" else format_tsv(prs)
    sys.stdout.write(output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

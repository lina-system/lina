#!/usr/bin/env python3
"""List pull requests merged between two git refs."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import namedtuple
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from trunk import default_ref

DEFAULT_BASE = "91afbd5e76"
MERGE_RE = re.compile(r"^Merge pull request #(\d+)\b")
MergedPr = namedtuple("MergedPr", "number title labels closes")

def find_merged_pr_numbers(base: str, head: str) -> list[int]:
    out = subprocess.run(["git", "log", "--first-parent", "--merges", "--reverse", "--format=%s", f"{base}..{head}"],
                         capture_output=True, text=True, check=True).stdout
    return list(dict.fromkeys(int(m.group(1)) for line in out.splitlines() if (m := MERGE_RE.match(line.strip()))))

def fetch_pr(number: int, gh_bin: str, repo: str | None) -> MergedPr:
    cmd = [gh_bin, "pr", "view", str(number), "--json", "number,title,labels,closingIssuesReferences", *(["--repo", repo] if repo else [])]
    data = json.loads(subprocess.run(cmd, capture_output=True, text=True, check=True).stdout)
    return MergedPr(
        int(data["number"]), str(data["title"]).strip(),
        tuple(i["name"] for i in data.get("labels", []) if isinstance(i, dict) and "name" in i),
        tuple(int(i["number"]) for i in data.get("closingIssuesReferences", []) if isinstance(i, dict) and "number" in i),
    )

def format_output(prs: list[MergedPr], fmt: str) -> str:
    if fmt == "markdown":
        rows = [f"| #{p.number} | {p.title.replace('|', '\\|').replace(chr(10), ' ')} | {', '.join(p.labels)} | {', '.join(f'#{n}' for n in p.closes)} |" for p in prs]
        return "\n".join(["| PR | Title | Labels | Closes |", "| --- | --- | --- | --- |", *rows]) + "\n"
    rows = [f"{p.number}\t{p.title.replace(chr(9), ' ').replace(chr(10), ' ')}\t{','.join(p.labels)}\t{','.join(f'#{n}' for n in p.closes)}" for p in prs]
    return "\n".join(["pr\ttitle\tlabels\tcloses", *rows]) + "\n"

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="List PRs merged between two git refs.")
    parser.add_argument("base", nargs="?", default=DEFAULT_BASE, help="Base git ref (exclusive).")
    parser.add_argument("head", nargs="?", help="Head git ref (inclusive, default: origin/HEAD).")
    parser.add_argument("--format", choices=("markdown", "tsv"), default="markdown", help="Output format (default: markdown).")
    parser.add_argument("--gh", default="gh", help="Path to the gh executable (default: gh).")
    parser.add_argument("--repo", default=None, help="GitHub repo (OWNER/REPO) for gh pr view.")
    parser.add_argument("--workers", type=int, default=8, help="Parallel gh pr view workers (default: 8).")
    args = parser.parse_args(argv)
    if not (numbers := find_merged_pr_numbers(args.base, args.head or default_ref(Path.cwd()))):
        return 0
    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        prs = list(pool.map(lambda n: fetch_pr(n, args.gh, args.repo), numbers))
    sys.stdout.write(format_output(prs, args.format))
    return 0

if __name__ == "__main__":
    raise SystemExit(main())

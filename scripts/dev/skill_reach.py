#!/usr/bin/env python3
"""Audit toolbox/skills/ indexing, run BM25 shortlist diagnostics, and verify positive/negative reach controls.

Usage:
    python3 scripts/dev/skill_reach.py --check-reach
    python3 scripts/dev/skill_reach.py --diagnose
    python3 scripts/dev/skill_reach.py --query "write the migration"
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
from collections import Counter
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_SKILLS = REPO_ROOT / "toolbox" / "skills"
DEFAULT_CASES = Path(__file__).resolve().parent / "skill_reach_cases.json"
NOTE_DESCRIPTION = 100

STOPWORDS = frozenset({
    "a", "an", "and", "are", "as", "at", "be", "before", "but", "by", "can", "do", "does",
    "for", "from", "get", "have", "how", "i", "if", "in", "into", "is", "it", "its", "just",
    "me", "my", "need", "no", "not", "of", "on", "one", "or", "our", "out", "please", "should",
    "so", "some", "that", "the", "their", "them", "then", "there", "these", "this", "to", "up",
    "use", "want", "was", "we", "what", "when", "where", "which", "who", "will", "with", "would",
    "you", "your",
})

CURRENT_NOTE_HEADER = (
    "[LINA skills]\n\n"
    "Skills new to this conversation. Scan them before you reply, and load each one "
    "that fits the task, even partly, with skill_view(name): a skill holds the steps and conventions "
    "for its kind of work.\n"
)

DIAGNOSTIC_QUERIES = (
    "write the migration",
    "마이그레이션 작성해줘",
    "Write the migration plan for partitioning our billing PostgreSQL tables without downtime.",
    "결제 PostgreSQL 테이블을 무중단으로 파티셔닝하는 마이그레이션 작성해줘.",
)


def load_skills(skills_root: Path = DEFAULT_SKILLS) -> list[dict[str, Any]]:
    skills: list[dict[str, Any]] = []
    for name in sorted(os.listdir(skills_root)):
        path = skills_root / name / "SKILL.md"
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        match = re.match(r"^---\n(.*?)\n---\n(.*)", text, re.S)
        frontmatter = match.group(1) if match else ""
        dmi = bool(re.search(r"disable-model-invocation:\s*true", frontmatter))
        desc_match = re.search(r"^description:\s*(.+)$", frontmatter, re.M)
        desc = desc_match.group(1).strip().strip("\"'") if desc_match else ""
        desc = " ".join(desc.split())
        note_match = re.search(r'^session-note:\s*"(.+)"$', frontmatter, re.M)
        name_match = re.search(r"^name:\s*(.+)$", frontmatter, re.M)
        skill_name = name_match.group(1).strip().strip("\"'") if name_match else name
        skills.append({
            "folder": name,
            "name": skill_name,
            "description": desc,
            "note": note_match.group(1) if note_match else "",
            "dmi": dmi,
        })
    return skills


def tokenize(text: str) -> list[str]:
    raw = re.findall(r"[A-Za-z0-9][A-Za-z0-9_-]*|[가-힣]+", text.lower())
    tokens: list[str] = []
    for tok in raw:
        if tok in STOPWORDS or len(tok) < 2:
            continue
        tokens.append(tok)
        if "-" in tok or "_" in tok:
            for part in re.split(r"[-_]", tok):
                if part and part not in STOPWORDS and len(part) >= 2:
                    tokens.append(part)
    return tokens


class BM25Index:
    """Minimal BM25 ranker over skill names and descriptions."""

    def __init__(self, docs: list[dict[str, Any]], k1: float = 1.5, b: float = 0.75) -> None:
        self.docs = docs
        self.k1 = k1
        self.b = b
        self.tokens = [tokenize(f"{d['name']} {d['name']} {d['description']}") for d in docs]
        self.lens = [len(t) for t in self.tokens]
        self.avgdl = sum(self.lens) / max(1, len(self.lens))
        self.df: Counter[str] = Counter()
        self.tfs: list[Counter[str]] = []
        for toks in self.tokens:
            tf = Counter(toks)
            self.tfs.append(tf)
            for term in tf:
                self.df[term] += 1
        self.n = len(docs)

    def rank(self, query: str, top_k: int = 3) -> list[tuple[str, float]]:
        q_toks = tokenize(query)
        if not q_toks:
            return []
        scores: list[tuple[str, float]] = []
        for idx, doc in enumerate(self.docs):
            tf = self.tfs[idx]
            dl = self.lens[idx]
            score = 0.0
            for term in q_toks:
                freq = tf.get(term, 0)
                if freq == 0:
                    continue
                df = self.df.get(term, 0)
                idf = math.log(1.0 + (self.n - df + 0.5) / (df + 0.5))
                denom = freq + self.k1 * (1.0 - self.b + self.b * dl / max(1.0, self.avgdl))
                score += idf * (freq * (self.k1 + 1.0)) / denom
            if score > 0.0:
                scores.append((doc["name"], score))
        scores.sort(key=lambda item: (-item[1], item[0]))
        return scores[:top_k]


def truncate_desc(desc: str, limit: int = NOTE_DESCRIPTION) -> str:
    if len(desc) <= limit:
        return desc
    return desc[: limit - 3].rstrip() + "..."


def render_note(skills: list[dict[str, Any]]) -> str:
    lines = [
        f"- {s['name']}: {truncate_desc(s['note'] or s['description'])}" if s["note"] or s["description"] else f"- {s['name']}"
        for s in skills
    ]
    return CURRENT_NOTE_HEADER + "\n".join(lines)


def check_reach(skills_root: Path, cases_path: Path, top_k: int = 3) -> tuple[bool, dict[str, Any]]:
    skills = load_skills(skills_root)
    names = {s["name"] for s in skills}
    cases = json.loads(cases_path.read_text(encoding="utf-8"))
    seen: list[str] = [c["skill"] for c in cases]
    duplicates = sorted({name for name in seen if seen.count(name) > 1})
    case_names = set(seen)
    missing = sorted(names - case_names)
    extra = sorted(case_names - names)

    failures: list[str] = []
    if duplicates:
        failures.append(f"Duplicate cases: {duplicates}")
    if missing:
        failures.append(f"Missing cases: {missing}")
    if extra:
        failures.append(f"Extra cases: {extra}")

    for s in skills:
        if not s["dmi"] and not (0 < len(s["note"]) <= NOTE_DESCRIPTION and re.search(r"[가-힣]", s["note"])):
            failures.append(f"NOTE {s['name']}: needs a session-note of 1 to {NOTE_DESCRIPTION} characters with a Korean cue")

    index = BM25Index(skills)
    pos_hit = 0
    neg_clean = 0
    for case in cases:
        skill = case["skill"]
        pos_top = [name for name, _ in index.rank(case["positive"], top_k=top_k)]
        neg_top = [name for name, _ in index.rank(case["negative"], top_k=top_k)]
        if skill in pos_top:
            pos_hit += 1
        else:
            failures.append(f"POS MISS {skill}: top{top_k}={pos_top}")
        if skill not in neg_top:
            neg_clean += 1
        else:
            failures.append(f"NEG LEAK {skill}: top{top_k}={neg_top}")

    report = {
        "skills": len(skills),
        "cases": len(cases),
        "pos_top_hit": f"{pos_hit}/{len(cases)}",
        "neg_clean": f"{neg_clean}/{len(cases)}",
        "failures": failures,
    }
    return not failures, report


def diagnose(skills_root: Path) -> dict[str, Any]:
    all_skills = load_skills(skills_root)
    invocable = [s for s in all_skills if not s["dmi"]]
    bm25_inv = BM25Index(invocable)
    bm25_all = BM25Index(all_skills)
    queries = {
        q: {
            "bm25_invocable": [[n, round(sc, 2)] for n, sc in bm25_inv.rank(q, top_k=3)],
            "bm25_all": [[n, round(sc, 2)] for n, sc in bm25_all.rank(q, top_k=3)],
        }
        for q in DIAGNOSTIC_QUERIES
    }
    return {
        "total_skills": len(all_skills),
        "model_invocable": len(invocable),
        "dmi_hidden": len(all_skills) - len(invocable),
        "missing_descriptions": sum(1 for s in all_skills if not s["description"]),
        "invocable_desc_over_limit": sum(1 for s in invocable if len(s["description"]) > NOTE_DESCRIPTION),
        "all_desc_over_limit": sum(1 for s in all_skills if len(s["description"]) > NOTE_DESCRIPTION),
        "korean_descriptions": sum(1 for s in all_skills if re.search(r"[가-힣]", s["description"])),
        "current_note_chars": len(render_note(invocable)),
        "all_skills_note_chars": len(render_note(all_skills)),
        "diagnostic_queries": queries,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_SKILLS)
    parser.add_argument("--cases", type=Path, default=DEFAULT_CASES)
    parser.add_argument("--check-reach", action="store_true")
    parser.add_argument("--diagnose", action="store_true")
    parser.add_argument("--query", help="Rank a single query against invocable and all skills.")
    args = parser.parse_args(argv)

    if not (args.check_reach or args.diagnose or args.query):
        args.check_reach = True

    exit_code = 0
    if args.diagnose:
        print(json.dumps(diagnose(args.root), indent=2, ensure_ascii=False))
    if args.query:
        all_skills = load_skills(args.root)
        invocable = [s for s in all_skills if not s["dmi"]]
        print(json.dumps({
            "query": args.query,
            "bm25_invocable": [[n, round(sc, 2)] for n, sc in BM25Index(invocable).rank(args.query, top_k=3)],
            "bm25_all": [[n, round(sc, 2)] for n, sc in BM25Index(all_skills).rank(args.query, top_k=3)],
        }, indent=2, ensure_ascii=False))
    if args.check_reach:
        ok, report = check_reach(args.root, args.cases)
        print(json.dumps(report, indent=2, ensure_ascii=False))
        if not ok:
            exit_code = 1
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())

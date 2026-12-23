from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "dev" / "skill_reach.py"


def _run(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        cwd=REPO,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=30,
        check=False,
    )


def _write_skill(root: Path, name: str, description: str, *, dmi: bool = False) -> None:
    folder = root / name
    folder.mkdir(parents=True, exist_ok=True)
    flag = "disable-model-invocation: true\n" if dmi else ""
    (folder / "SKILL.md").write_text(
        f'---\nname: {name}\ndescription: "{description}"\n{flag}---\n# {name}\n',
        encoding="utf-8",
    )


def test_toolbox_skills_reach_controls_pass():
    proc = _run("--check-reach")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    report = json.loads(proc.stdout)
    assert report["skills"] == report["cases"]
    assert report["pos_top_hit"] == f"{report['skills']}/{report['skills']}"
    assert report["neg_clean"] == f"{report['skills']}/{report['skills']}"
    assert report["failures"] == []


def test_reach_check_catches_missing_extra_pos_miss_and_neg_leak(tmp_path: Path):
    skills = tmp_path / "skills"
    _write_skill(skills, "alpha", "Audit database migrations for rollback safety.")
    _write_skill(skills, "beta", "Compress video recordings into subtitles.", dmi=True)

    cases = tmp_path / "cases.json"
    cases.write_text(
        json.dumps([
            {
                "skill": "alpha",
                "positive": "Summarize a recipe for soup.",
                "negative": "Audit database migrations for rollback safety.",
            },
            {
                "skill": "gamma",
                "positive": "Anything.",
                "negative": "Nothing.",
            },
        ]),
        encoding="utf-8",
    )
    proc = _run("--root", str(skills), "--cases", str(cases), "--check-reach")
    assert proc.returncode == 1
    failures = "\n".join(json.loads(proc.stdout)["failures"])
    assert "Missing cases: ['beta']" in failures
    assert "Extra cases: ['gamma']" in failures
    assert "POS MISS alpha" in failures
    assert "NEG LEAK alpha" in failures
    assert "NOTE alpha" in failures
    assert "NOTE beta" not in failures


def test_diagnose_reports_korean_and_dmi_gaps(tmp_path: Path):
    skills = tmp_path / "skills"
    _write_skill(skills, "alpha", "Verify claims against external sources before you write.")
    _write_skill(skills, "figure", "Plan a large migration with an auditable playbook.", dmi=True)

    proc = _run("--root", str(skills), "--diagnose")
    assert proc.returncode == 0, proc.stderr
    diag = json.loads(proc.stdout)
    assert diag["total_skills"] == 2
    assert diag["model_invocable"] == 1
    assert diag["dmi_hidden"] == 1
    assert diag["korean_descriptions"] == 0
    assert diag["diagnostic_queries"]["마이그레이션 작성해줘"]["bm25_all"] == []
    assert diag["diagnostic_queries"]["write the migration"]["bm25_invocable"][0][0] == "alpha"
    assert diag["diagnostic_queries"]["write the migration"]["bm25_all"][0][0] == "figure"

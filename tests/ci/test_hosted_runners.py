"""Every workflow job runs on a GitHub-hosted runner only (docs/ci.md)."""

from __future__ import annotations

from pathlib import Path

from ruamel.yaml import YAML

REPO = Path(__file__).resolve().parents[2]
WORKFLOWS = sorted((REPO / ".github" / "workflows").glob("*.yml"))
HOSTED_RUNNERS = frozenset({"ubuntu-24.04", "ubuntu-24.04-arm", "macos-latest", "macos-15"})
FORBIDDEN_TOKENS = (
    "self-hosted",
    "lina-ci",
    "LINA_CI_TRUSTED_ACTORS",
    "LINA_CI_SELF_HOSTED_JOBS",
    "runner.environment",
)


def _load(path: Path) -> dict:
    return YAML(typ="safe").load(path.read_text(encoding="utf-8-sig"))


def test_every_workflow_job_uses_a_github_hosted_runner():
    assert WORKFLOWS
    for path in WORKFLOWS:
        workflow = _load(path)
        for job_id, body in (workflow.get("jobs") or {}).items():
            if "uses" in body:
                continue
            runs_on = body.get("runs-on")
            if runs_on == "${{ matrix.os }}":
                entries = ((body.get("strategy") or {}).get("matrix") or {}).get("include") or []
                assert entries, f"{path.name}:{job_id} uses matrix.os without matrix.include"
                for entry in entries:
                    assert entry.get("os") in HOSTED_RUNNERS, f"{path.name}:{job_id} -> {entry!r}"
            else:
                assert runs_on in HOSTED_RUNNERS, f"{path.name}:{job_id} -> {runs_on!r}"


def test_no_workflow_references_self_hosted_routing():
    for path in WORKFLOWS:
        text = path.read_text(encoding="utf-8")
        for token in FORBIDDEN_TOKENS:
            assert token not in text, f"{path.name} still mentions {token}"
    assert not (REPO / ".github" / "actionlint.yaml").exists()

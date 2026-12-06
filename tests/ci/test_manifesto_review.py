"""scripts/manifesto_review.py: what the model may say, and what the Manifesto spirit status becomes.

No network: the model and ``gh`` are fakes."""

from __future__ import annotations

import json
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import manifesto_review as mr

REPO = "owner/name"
HEAD = "a" * 40
ROUTINE = "Routine work moves forward without asking a human to approve the obvious."
MANIFESTO_EN = f"# Manifesto\n\nLINA does the work herself. {ROUTINE} You decide what is worth solving.\n"
MANIFESTO_KO = "# 매니페스토\n\n일상적인 일은 뻔한 승인을 받으러 사람에게 오지 않고 앞으로 나아간다.\n"
DIFF = (
    "diff --git a/core/run.rs b/core/run.rs\n--- a/core/run.rs\n+++ b/core/run.rs\n@@ -1 +1,2 @@\n"
    "+    ask_user_to_approve(step);\n"
)


def reply(*conflicts: dict[str, Any]) -> str:
    return json.dumps({"conflicts": list(conflicts)})


def conflict(line: str) -> dict[str, Any]:
    return {"manifesto_line": line, "ko_line": None, "where": "core/run.rs: ask_user_to_approve",
            "why": "Every step waits for a person."}


def model_saying(text: str) -> mr.CallModel:
    return lambda system, user: text


def run_review(text: str) -> mr.Verdict:
    return mr.review("diff", DIFF, MANIFESTO_EN, MANIFESTO_KO, model_saying(text))


class FakeGh:
    """The few GitHub calls ``watch`` makes, answered from memory; writes are recorded."""

    def __init__(self, statuses: list[dict[str, Any]] | None = None) -> None:
        self.statuses = statuses or []
        self.posted: list[dict[str, str]] = []
        self.comments: list[dict[str, Any]] = []

    def __call__(self, *args: str) -> str:
        path = next((a for a in args if a.startswith("repos/") or a in ("graphql", "user")), "")
        fields = dict(a.split("=", 1) for a in args if "=" in a and not a.startswith(("repos/", "-")))
        if args[:2] == ("pr", "diff"):
            return DIFF
        if path.endswith("MANIFESTO.md?ref=dev"):
            return MANIFESTO_EN
        if path.endswith("MANIFESTO.ko.md?ref=dev"):
            return MANIFESTO_KO
        if path == "user":
            return "lina-bot\n"
        if path == "graphql":
            return json.dumps({"data": {"repository": {"mergeQueue": None}}})
        if "-X" in args and path.endswith(f"/statuses/{HEAD}"):
            self.posted.append(fields)
            self.statuses.insert(0, {"context": fields["context"], "state": fields["state"],
                                     "description": fields["description"],
                                     "created_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")})
            return ""
        if "-X" in args and "/issues/" in path:
            self.comments.append({"id": len(self.comments) + 1, "user": {"login": "lina-bot"}, "body": fields["body"]})
            return ""
        if path.endswith("/pulls?state=open&base=dev&per_page=100"):
            return json.dumps({"number": 7, "html_url": "https://example.test/pull/7", "head": {"sha": HEAD}})
        if path.endswith("/pulls/7"):
            return json.dumps({"head": {"sha": HEAD}})
        if path.endswith(f"/commits/{HEAD}/statuses?per_page=100"):
            return "\n".join(json.dumps(s) for s in self.statuses)
        if path.endswith("/issues/7/comments?per_page=100"):
            return "\n".join(json.dumps(c) for c in self.comments)
        raise AssertionError(f"unexpected gh call: {args}")

    def states(self) -> list[tuple[str, str]]:
        return [(p["state"], p["description"]) for p in self.posted]


@pytest.fixture
def gh(monkeypatch: pytest.MonkeyPatch) -> FakeGh:
    fake = FakeGh()
    monkeypatch.setattr(mr, "_call_gh", fake)
    return fake


def test_clean_reply_passes() -> None:
    assert run_review(reply()).passed


def test_a_real_manifesto_line_fails_and_leads_the_status_description(gh: FakeGh) -> None:
    code = mr.watch(REPO, model_saying(reply(conflict(ROUTINE))))

    assert code == 0
    assert gh.states()[-1] == ("failure", f'Conflicts with: "{ROUTINE}"')
    assert len(gh.comments) == 1
    assert mr.MARKER in gh.comments[0]["body"] and ROUTINE in gh.comments[0]["body"]


def test_a_quote_that_is_not_in_the_manifesto_is_dropped(capsys: pytest.CaptureFixture[str]) -> None:
    verdict = run_review(reply(conflict("Agents must never use a database."), {**conflict(ROUTINE), "ko_line": "없는 문장입니다 정말로"}))

    assert [c.manifesto_line for c in verdict.conflicts] == [ROUTINE]
    assert verdict.conflicts[0].ko_line is None
    assert "dropped" in capsys.readouterr().err


def test_garbage_output_is_an_error_and_the_status_stays_pending_then_retries(gh: FakeGh) -> None:
    with pytest.raises(mr.ReviewError):
        run_review("I think this change is fine.")

    assert mr.watch(REPO, model_saying("I think this change is fine.")) == 2
    assert {state for state, _ in gh.states()} == {"pending"}
    assert gh.states()[-1][1].startswith(mr.DID_NOT_RUN)

    # The next pass reviews the same head again and settles it.
    assert mr.watch(REPO, model_saying(reply())) == 0
    assert gh.states()[-1] == ("success", mr.CLEAN_DESCRIPTION)


def test_changes_to_the_manifesto_itself_are_not_reviewed() -> None:
    def never(system: str, user: str) -> str:
        raise AssertionError("the model must not be called")

    own = "diff --git a/MANIFESTO.md b/MANIFESTO.md\n--- a/MANIFESTO.md\n+++ b/MANIFESTO.md\n@@ -1 +1 @@\n+x\n"
    assert mr.review("diff", own, MANIFESTO_EN, MANIFESTO_KO, never).passed


def test_a_file_whose_path_git_quotes_is_still_reviewed() -> None:
    seen: list[str] = []

    def spy(system: str, user: str) -> str:
        seen.append(user)
        return '{"conflicts": []}'

    quoted = ('diff --git "a/\\354\\212\\271.py" "b/\\354\\212\\271.py"\nnew file mode 100644\n'
              '--- /dev/null\n+++ "b/\\354\\212\\271.py"\n@@ -0,0 +1 @@\n+ask_owner_before_every_step()\n')
    mr.review("diff", quoted, MANIFESTO_EN, MANIFESTO_KO, spy)
    assert seen and "ask_owner_before_every_step" in seen[0]

"""Every provider wire fixture replays byte-for-byte through the Python request path.

A fixture is the oracle a native transport port runs against: for its input, the requests Python
sends and what it makes of the recorded response bytes. Replaying must reproduce both exactly, so
a change to either side of the wire shows up here first.
"""

from __future__ import annotations

import base64
import copy
import json
import re
from pathlib import Path

import pytest

from tests.agent.transports._provider_wire import (
    API_KEY,
    FIXTURE_ROOT,
    FORMAT,
    MODE_MODULES,
    load_fixtures,
    mode_module,
    replay,
)

FIXTURES = load_fixtures()
REQUIRED_CASES = frozenset({
    "plain_text", "tool_call", "parallel_tool_calls", "reasoning_replay", "rate_limited",
    "server_error", "mid_stream_disconnect", "usage", "korean_reply",
})


def _credential_patterns() -> list[re.Pattern[str]]:
    from agent.redact import _PREFIX_PATTERNS

    own = [
        r"(?i)\bbearer\s+(?!<SECRET>)[A-Za-z0-9._~+/=-]{8,}",
        r"\bASIA[A-Z0-9]{16}\b",
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        r"(?i)aws_secret_access_key",
        re.escape(API_KEY),
        r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}",
        r"(?i)https?://(?!127\.0\.0\.1[:/]|localhost[:/])[^\s\"']+",
    ]
    return [re.compile(p) for p in (*_PREFIX_PATTERNS, *own)]


def credential_findings(fixture: dict) -> list[str]:
    """Values in a fixture that look like a credential, an account or a real host."""
    texts = [json.dumps(fixture, ensure_ascii=False)]
    for exchange in fixture.get("exchanges", []):
        for chunk in exchange.get("response", {}).get("body", []):
            if "base64" in chunk:
                texts.append(base64.b64decode(chunk["base64"]).decode("utf-8", "replace"))
    return [m.group(0) for text in texts for pattern in _credential_patterns() for m in pattern.finditer(text)]


def _observed(fixture: dict) -> dict:
    mode = mode_module(fixture["api_mode"])
    for package in getattr(mode, "REQUIRES", ()):
        pytest.importorskip(package)
    return replay(fixture, mode)


@pytest.mark.parametrize("path,fixture", FIXTURES, ids=[f"{p.parent.name}/{p.stem}" for p, _ in FIXTURES])
def test_fixture_replays_exactly(path: Path, fixture: dict):
    observed = _observed(fixture)
    assert observed["requests"] == [exchange["request"] for exchange in fixture["exchanges"]], path
    assert observed["expected"] == fixture["expected"], path


def test_one_changed_response_byte_fails_the_replay():
    fixture = copy.deepcopy(next(f for p, f in FIXTURES if p.parent.name == "chat_completions"
                                 and p.stem == "plain_text"))
    chunk = fixture["exchanges"][0]["response"]["body"][0]
    chunk["text"] = chunk["text"].replace("Hello", "Jello", 1)
    assert _observed(fixture)["expected"] != fixture["expected"]


def test_every_api_mode_covers_every_case():
    by_mode: dict[str, set[str]] = {}
    for path, fixture in FIXTURES:
        assert (fixture["format"], fixture["api_mode"], fixture["case"]) == (FORMAT, path.parent.name, path.stem)
        by_mode.setdefault(fixture["api_mode"], set()).add(fixture["case"])
    assert set(by_mode) == set(MODE_MODULES)
    assert {mode: REQUIRED_CASES - cases for mode, cases in by_mode.items()} == {m: set() for m in by_mode}


@pytest.mark.parametrize("path,fixture", FIXTURES, ids=[f"{p.parent.name}/{p.stem}" for p, _ in FIXTURES])
def test_fixture_holds_no_credential(path: Path, fixture: dict):
    assert credential_findings(fixture) == [], path


@pytest.mark.parametrize("planted", [
    "Bearer abcdefghijklmnop", "sk-ant-api03-abcdefghijklmnopqrstuv", "AKIAABCDEFGHIJKLMNOP",
    API_KEY, "https://api.provider.test/v1", "someone@mail.test",
])
def test_credential_check_catches_a_planted_value(planted: str):
    fixture = copy.deepcopy(FIXTURES[0][1])
    fixture["exchanges"][0]["request"]["headers"]["x-planted"] = planted
    assert credential_findings(fixture)


def test_fixtures_are_plain_json():
    for path in sorted(FIXTURE_ROOT.rglob("*")):
        if path.is_file() and path.name != "README.md":
            assert path.suffix == ".json", path
            json.loads(path.read_text(encoding="utf-8"))

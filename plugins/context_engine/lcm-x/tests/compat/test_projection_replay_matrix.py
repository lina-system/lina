"""Replay of emitted views, including the name-only tool-result floor."""

import json

import pytest

from tests.compat import codec_adapter
from tests.compat.helpers import CASES, GOLDEN, emit_case, open_engine


class ReplayMismatch(AssertionError):
    """Only the proven duplicate-row failure may satisfy a strict xfail."""


def replay_cases():
    cases = []
    for case in CASES:
        reason = None
        if case.endswith("-named_tool_result"):
            reason = "S6-F1: name-only tool result loses tool_name; cold replay stores the tool pair again"
        marks = pytest.mark.xfail(strict=True, raises=ReplayMismatch, reason=reason) if reason else ()
        cases.append(pytest.param(case, marks=marks, id=case))
    return cases


def assert_added_rows(rows, messages):
    from hermes_lcm.message_content import normalize_content_value

    keys = ("role", "content", "tool_calls", "tool_call_id", "tool_name", "observed_at")
    expected = [{"role": message["role"], "content": normalize_content_value(message.get("content")),
                 "tool_calls": message.get("tool_calls"), "tool_call_id": message.get("tool_call_id"),
                 "tool_name": message.get("tool_name"), "observed_at": message.get("timestamp")}
                for message in messages]
    assert [{key: row.get(key) for key in keys} for row in rows] == expected


@pytest.mark.parametrize("frozen", [False, True], ids=["emitted", "frozen"])
@pytest.mark.parametrize("case", replay_cases())
def test_candidate_warm_and_cold_replay(tmp_path, case, frozen):
    engine = open_engine(tmp_path)
    try:
        emitted, before = emit_case(engine, case)
        if frozen:
            emitted = json.loads(json.loads(GOLDEN.read_text())[case])
        engine.ingest(emitted)
        assert engine._store.get_session_messages("S") == before
    finally:
        engine.shutdown()
    engine = open_engine(tmp_path)
    try:
        engine.ingest(emitted)
        engine.ingest(emitted)
        after = engine._store.get_session_messages("S")
        assert after[:len(before)] == before
        if len(after) != len(before):
            assert_added_rows(after[len(before):], emitted[-2:])
            raise ReplayMismatch(f"cold replay added {len(after) - len(before)} rows")
    finally:
        engine.shutdown()


def test_unprojected_fit_has_no_reader_floor(tmp_path):
    from hermes_lcm.diagnostics import survival_fit_projection_floor_applies

    engine = open_engine(tmp_path)
    try:
        view = [{"role": "user", "content": "earlier " * 1200, "timestamp": 1.0},
                {"role": "assistant", "content": "", "timestamp": 2.0},
                {"role": "user", "content": "Next request.", "timestamp": 3.0}]
        engine.ingest(view)
        assert codec_adapter.fit(engine, view, 650) == view[-1:]
        detail = engine._store.read_metadata_json("survival_fit:counter")
        assert detail["count"] == 1 and detail["projected_count"] == 0
        assert not survival_fit_projection_floor_applies(detail)
    finally:
        engine.shutdown()

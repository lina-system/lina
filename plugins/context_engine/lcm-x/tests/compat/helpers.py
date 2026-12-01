"""Shared fixtures for LCM-X tests."""

import base64
import json
from pathlib import Path

from tests.compat import codec_adapter
from tests.harness import make_engine

FORMS = ("mark_only", "head_mark", "head_mark_tail")
VARIANTS = ("text", "structured", "tool_call", "tool_result", "named_tool_result")
CASES = tuple(f"{form}-{variant}" for form in FORMS for variant in VARIANTS) + (
    "bounded_calls-empty", "bounded_calls-text", "bounded_calls-structured",
    "stored_calls-empty", "stored_calls-text", "stored_calls-structured",
    "head_mark-user", "head_mark_tail-user", "followers-text", "keep_reply-text",
)


FLEET_POLICY = {
    "context_threshold": 0.75,
    "fresh_tail_count": 24,
    "fresh_tail_max_tokens": 24000,
    "leaf_chunk_tokens": 8000,
    "threshold_full_sweep_enabled": True,
    "large_output_externalization_enabled": True,
    "large_output_externalization_threshold_chars": 12000,
    "large_output_active_replay_stubbing_enabled": True,
    "large_output_active_replay_stub_threshold_tokens": 10000,
    "temporal_rollups_enabled": True,
}


def open_engine(directory):
    return make_engine(directory, window=200_000, conversation_id="conv", embeddings_enabled=False,
                       temporal_rollups_enabled=False,
                       large_output_externalization_path=str(directory / "payloads"))


def call(arguments):
    return {"id": "call", "type": "function", "function": {"name": "tool", "arguments": arguments}}


def emit_case(engine, case):
    """Ingest real source rows, then exercise emission (not just the codec helper)."""
    from hermes_lcm.message_content import normalize_content_value

    if case.startswith(("followers-", "keep_reply-")):
        return emit_fit_case(engine, case)
    form, variant = case.split("-")
    text = "word " * (1200 if form == "head_mark_tail" else 400)
    content = [{"type": "text", "text": text}] if variant == "structured" else text
    source = {"role": "assistant", "content": content, "timestamp": 2.0}
    view = [{"role": "user", "content": "Run the requested task.", "timestamp": 1.0}, source]
    if variant == "tool_call" or form in ("bounded_calls", "stored_calls"):
        arguments = "argument " * 1500
        if form in ("bounded_calls", "stored_calls"):
            content = "" if variant == "empty" else "Calling the tool."
            source["content"] = [{"type": "text", "text": content}] if variant == "structured" else content
        if form == "stored_calls":
            image = base64.b64encode(b"synthetic image " * 1000).decode("ascii")
            arguments = json.dumps({"image": "data:image/png;base64," + image})
        source["tool_calls"] = [call(arguments)]
        view.append({"role": "tool", "content": "done", "tool_call_id": "call", "timestamp": 3.0})
    elif variant in ("tool_result", "named_tool_result"):
        source.update(role="tool", tool_call_id="call", name="tool", timestamp=3.0)
        if variant == "tool_result":
            source["tool_name"] = "tool"
        view.insert(1, {"role": "assistant", "content": "", "tool_calls": [call("{}")], "timestamp": 2.0})
    if variant == "user":
        source["role"] = "user"
        view = [source]
    engine.ingest(view)
    before = engine._store.get_session_messages("S")
    row = next(row for row in before if row["role"] == source["role"] and row["observed_at"] == source["timestamp"])
    text = normalize_content_value(row["content"]) or ""
    fields = codec_adapter.projected_fields(engine, row, source, stored_calls=form == "stored_calls")
    expected = {**source, **{key: value for key, value in fields.items() if value is not None}}
    limit = 0 if form == "mark_only" else codec_adapter.measure(engine, [expected])
    projected = codec_adapter.project(engine, source, row["store_id"], limit)
    assert projected != source, case
    projected_text = normalize_content_value(projected["content"]) or ""
    if form == "mark_only":
        assert codec_adapter.is_mark_only(projected_text), case
    elif form == "head_mark":
        assert projected_text.startswith(text[:1200] + "\n...\n") and projected_text.endswith("1200/600)]"), case
    elif form == "head_mark_tail":
        assert projected_text.startswith(text[:1200] + "\n...\n") and projected_text.endswith(text[-600:]), case
    elif form == "bounded_calls":
        assert projected["content"] == source["content"]
        assert "lcm_survival_fit" in projected["tool_calls"][0]["function"]["arguments"]
    else:
        assert "[LCM" in projected_text and projected["tool_calls"] == row["tool_calls"]
        if variant == "empty":
            assert codec_adapter.is_mark_only(projected_text), "#959 mark-only content plus stored calls"
    emitted = [projected if message is source else message for message in view]
    return json.loads(json.dumps(emitted)), before


def emit_fit_case(engine, case):
    """Exercise user projection/followers and the separate keep_reply emission site."""
    if case == "followers-text":
        view = [{"role": "user", "content": "request " * 1200, "timestamp": 1.0},
                {"role": "assistant", "content": "", "tool_calls": [call("{}")]},
                {"role": "tool", "content": "done", "tool_call_id": "call", "tool_name": "tool"},
                {"role": "assistant", "content": "Task complete."}]
        limit = 1000
    else:
        view = [{"role": "user", "content": "old request " * 1600, "timestamp": 1.0},
                {"role": "assistant", "content": "reply " * 1200, "timestamp": 2.0},
                {"role": "user", "content": "Next request.", "timestamp": 3.0}]
        limit = 650
    engine.ingest(view)
    before = engine._store.get_session_messages("S")
    emitted = codec_adapter.fit(engine, view, limit)
    assert codec_adapter.measure(engine, emitted) <= limit
    if case == "followers-text":
        assert emitted[0] != view[0] and emitted[0]["role"] == "user"
        assert emitted[1:] == view[1:] and all("timestamp" not in row for row in emitted[1:])
    else:
        assert [row["role"] for row in emitted] == ["assistant", "user"]
        assert emitted[0]["content"].startswith(view[1]["content"][:1200] + "\n...\n")
        assert emitted[0]["content"].endswith(view[1]["content"][-600:])
        assert emitted[1] == view[-1]
    assert engine._store.get_session_messages("S") == before
    return json.loads(json.dumps(emitted)), before


# Frozen protocol fixture: add keys only; changed emissions require a new golden file.
GOLDEN = Path(__file__).with_name("golden") / "projections.json"

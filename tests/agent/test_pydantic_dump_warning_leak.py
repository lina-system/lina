"""Serializer-warning leak regression tests (#82xxx).

SDK streaming accumulators build snapshots whose content blocks don't match
the type pydantic expects at serialization time. ``model_dump()`` on those
objects emits ``PydanticSerializationUnexpectedValue`` UserWarnings that leak
straight into the user's terminal mid-response.

Every Hermes serialization helper that dumps arbitrary SDK models must pass
``warnings=False`` (with a TypeError fallback for duck-typed models). These
tests pin that contract for each helper.
"""

import warnings

from pydantic import BaseModel


class TextBlock(BaseModel):
    type: str
    text: str


class Message(BaseModel):
    content: list[TextBlock]


class MessageStopEvent(BaseModel):
    type: str
    message: Message


def _accumulated_stop_event():
    """A message_stop event whose snapshot holds a block of the wrong type, as an SDK stream builds it."""
    snapshot = Message.model_construct(content=[{"type": "text", "text": "hello"}])
    return MessageStopEvent.model_construct(type="message_stop", message=snapshot), snapshot


def _pydantic_warnings(recorded):
    return [w for w in recorded if "Pydantic serializer warnings" in str(w.message)]


def test_relay_llm_jsonable_no_warning_leak():
    from agent.relay_llm import _jsonable

    stop_event, _ = _accumulated_stop_event()
    with warnings.catch_warnings(record=True) as recorded:
        warnings.simplefilter("always")
        payload = _jsonable(stop_event)
    assert not _pydantic_warnings(recorded)
    assert payload["message"]["content"][0]["text"] == "hello"


def test_relay_tools_jsonable_no_warning_leak():
    from agent.relay_tools import _jsonable

    stop_event, _ = _accumulated_stop_event()
    with warnings.catch_warnings(record=True) as recorded:
        warnings.simplefilter("always")
        payload = _jsonable(stop_event)
    assert not _pydantic_warnings(recorded)
    assert payload["message"]["content"][0]["text"] == "hello"


def test_hook_jsonable_no_warning_leak():
    from run_agent import AIAgent

    stop_event, _ = _accumulated_stop_event()
    with warnings.catch_warnings(record=True) as recorded:
        warnings.simplefilter("always")
        payload = AIAgent._hook_jsonable(stop_event)
    assert not _pydantic_warnings(recorded)
    assert payload["message"]["content"][0]["text"] == "hello"


def test_duck_typed_model_dump_fallback():
    """Non-pydantic objects with a bare model_dump() must still serialize."""
    from agent.relay_llm import _jsonable as rl_jsonable
    from agent.relay_tools import _jsonable as rt_jsonable

    class Duck:
        def model_dump(self):  # no mode/warnings kwargs
            return {"quack": True}

    assert rl_jsonable(Duck()) == {"quack": True}
    assert rt_jsonable(Duck()) == {"quack": True}

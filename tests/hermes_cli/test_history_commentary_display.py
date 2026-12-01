"""Public Codex commentary is a display projection, never a replay mutation."""

from tui_gateway.server import _history_to_messages
from hermes_constants import get_hermes_home_override


def _row(text="I will inspect the files."):
    return {
        "role": "assistant",
        "content": "",
        "reasoning": f"Private summary.\n\n{text}",
        "reasoning_content": f"Private summary.\n\n{text}",
        "codex_message_items": [
            {
                "type": "message",
                "role": "assistant",
                "phase": "commentary",
                "content": [{"type": "output_text", "text": text}],
            },
            {
                "type": "message",
                "role": "assistant",
                "phase": "analysis",
                "content": [{"type": "output_text", "text": "private analysis"}],
            },
        ],
        "tool_calls": [
            {
                "id": "call-1",
                "type": "function",
                "function": {"name": "terminal", "arguments": "{}"},
            }
        ],
        "timestamp": 1,
    }


def test_gateway_history_uses_same_display_projection():
    row = _row()
    projected = _history_to_messages([row])[0]

    assert projected["display_commentary"] == ["I will inspect the files."]
    assert projected["display_reasoning"] == "Private summary."
    assert projected["codex_message_items"] == row["codex_message_items"]
    assert row["reasoning"].endswith("I will inspect the files.")


def test_cold_resume_uses_the_resumed_session_home(monkeypatch, tmp_path):
    from hermes_cli import config as config_mod
    from tui_gateway.server import _Resume

    home = tmp_path / "disabled"
    monkeypatch.setattr(
        config_mod,
        "load_config",
        lambda: {
            "display": {"show_commentary": str(get_hermes_home_override()) != str(home)}
        },
    )
    resume = _Resume.__new__(_Resume)
    resume.omit_messages = False
    resume.profile_home = home

    assert resume.messages([_row()])[0]["display_commentary"] == []

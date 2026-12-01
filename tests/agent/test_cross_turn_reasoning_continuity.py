"""Earlier-turn reasoning sidecars survive compaction so a later route that renders them still has them."""
from agent.context_compressor import _prune_stale_reasoning_replay

_OPENAI = "https://api.openai.com/v1"


def _history(model, issuer=f"other:{_OPENAI}"):
    item = {"type": "reasoning", "encrypted_content": "BLOB-1", "id": "rs_1", "_issuer_kind": issuer, "_issuer_model": model}
    return [
        {"role": "user", "content": "turn 1"},
        {"role": "assistant", "content": "a1", "codex_reasoning_items": [item]},
        {"role": "user", "content": "turn 2"},
    ]


def test_compaction_keeps_prior_turn_reasoning_on_every_route():
    kept = _history("o4-mini")
    assert _prune_stale_reasoning_replay(kept) == 0
    assert kept[1]["codex_reasoning_items"][0]["encrypted_content"] == "BLOB-1"

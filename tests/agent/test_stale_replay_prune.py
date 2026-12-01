"""Tests for compaction's codex_reasoning_items handling (#71058, #71077 by @webtecnica).

Per-turn reasoning items are never pruned (they are replay continuity). Only
checkpoints (type="compaction") that a newer carrier shadows are pruned: the
wire builder discards them anyway
(#102374; the durable twin lives in tests/hermes_state/test_append_messages_batch.py).
"""

from agent.context_compressor import (
    _STALE_REPLAY_PRUNE_KEYS,
    _prune_stale_reasoning_replay,
)


def _reasoning(item_id="rs_1"):
    return {"type": "reasoning", "encrypted_content": "blob-" + item_id, "id": item_id}


def _compaction():
    return {"type": "compaction", "encrypted_content": "checkpoint-blob"}


def test_prior_turn_reasoning_items_survive_compaction():
    """Encrypted reasoning is continuity, not dead weight: the compacted list becomes canonical history and
    the wire builder filters per issuer/model, so no turn's items are pruned (only shadowed checkpoints)."""
    messages = [
        {"role": "user", "content": "turn 1"},
        {"role": "assistant", "content": "a1", "codex_reasoning_items": [_compaction(), _reasoning("rs_a")]},
        {"role": "user", "content": "turn 2"},
        {"role": "assistant", "content": "a2", "codex_reasoning_items": [_reasoning("rs_b")]},
    ]
    assert _prune_stale_reasoning_replay(messages) == 0
    assert messages[1]["codex_reasoning_items"] == [_compaction(), _reasoning("rs_a")]
    assert messages[3]["codex_reasoning_items"] == [_reasoning("rs_b")]


def test_checkpoint_only_sidecar_untouched_and_uncounted():
    messages = [
        {"role": "user", "content": "turn 1"},
        {"role": "assistant", "content": "a1", "codex_reasoning_items": [_compaction()]},
        {"role": "user", "content": "turn 2"},
        {"role": "assistant", "content": "a2"},
    ]
    pruned = _prune_stale_reasoning_replay(messages)
    assert pruned == 0
    assert messages[1]["codex_reasoning_items"] == [_compaction()]


def test_no_user_boundary_prunes_nothing():
    messages = [
        {"role": "assistant", "content": "a1", "codex_reasoning_items": [_reasoning("rs_a")]},
        {"role": "assistant", "content": "a2", "codex_reasoning_items": [_reasoning("rs_b")]},
    ]
    assert _prune_stale_reasoning_replay(messages) == 0
    assert messages[0]["codex_reasoning_items"]
    assert messages[1]["codex_reasoning_items"]


def test_non_codex_messages_untouched():
    messages = [
        {"role": "user", "content": "u1"},
        {"role": "assistant", "content": "plain"},
        {"role": "user", "content": "u2"},
        {"role": "assistant", "content": "plain2"},
    ]
    assert _prune_stale_reasoning_replay(messages) == 0
    assert messages == [
        {"role": "user", "content": "u1"},
        {"role": "assistant", "content": "plain"},
        {"role": "user", "content": "u2"},
        {"role": "assistant", "content": "plain2"},
    ]


def test_prune_keys_contract():
    """codex_message_items are replayed for prefix-cache continuity and must
    NOT be in the prune set; the prune targets reasoning blobs only."""
    assert "codex_reasoning_items" in _STALE_REPLAY_PRUNE_KEYS
    assert "codex_message_items" not in _STALE_REPLAY_PRUNE_KEYS


class TestShadowedCheckpointsArePruned:
    """A checkpoint that a newer carrier shadows can never reach a request:
    only the newest checkpoint run was ever replayed.  Retaining
    the shadowed copies carried ~120 KB of unreachable ciphertext per
    assistant row into the compacted transcript and every child session.
    """

    @staticmethod
    def _checkpoint(tag):
        return {"type": "compaction", "encrypted_content": f"ckpt-{tag}"}

    def _transcript(self, turns, size=1):
        messages = []
        for t in range(turns):
            messages.append({"role": "user", "content": f"u{t} " + "z" * size})
            messages.append({
                "role": "assistant",
                "content": f"a{t} " + "z" * size,
                "codex_reasoning_items": [
                    _reasoning(f"rs_{t}"),
                    self._checkpoint(t),
                ],
            })
        messages.append({"role": "user", "content": "now"})
        return messages

    @staticmethod
    def _retained_checkpoints(messages):
        return [
            item
            for msg in messages
            for item in (msg.get("codex_reasoning_items") or [])
            if item.get("type") == "compaction"
        ]

    def test_newest_carrier_inside_the_active_turn_shadows_every_stale_one(self):
        messages = self._transcript(2)
        # Active turn (after the last user message) mints its own checkpoint.
        messages.append({
            "role": "assistant",
            "content": "live",
            "codex_reasoning_items": [self._checkpoint("live")],
        })
        _prune_stale_reasoning_replay(messages)
        # Shadowed checkpoints go; each turn's own reasoning stays (continuity, not dead weight).
        assert messages[1]["codex_reasoning_items"] == [_reasoning("rs_0")]
        assert messages[3]["codex_reasoning_items"] == [_reasoning("rs_1")]
        assert messages[-1]["codex_reasoning_items"] == [self._checkpoint("live")]

    def test_compress_retains_only_the_newest_checkpoint(self):
        """Through the production entry point: ``ContextCompressor.compress()`` hands back a
        transcript whose only checkpoint is the newest one."""
        from agent.context_compressor import ContextCompressor

        cc = ContextCompressor(
            model="test-model", threshold_percent=0.75, protect_first_n=1, protect_last_n=12,
            quiet_mode=True, config_context_length=40960, provider="test",
        )
        cc._generate_summary = lambda *a, **k: "Summary of earlier turns."
        messages = self._transcript(12, size=1500)
        before = self._retained_checkpoints(messages)

        compressed = cc.compress(messages, current_tokens=100_000, force=True)

        retained = self._retained_checkpoints(compressed)
        assert len(before) > len(retained) >= 1, "the protected tail must carry several shadowed checkpoints"
        assert retained == [self._checkpoint(11)]

"""Tests for the context-halving bugfix.

Background
----------
When the API returns "max_tokens too large given prompt" (input is fine,
but input_tokens + requested max_tokens > context_window), the old code
incorrectly halved context_length via get_next_probe_tier().

The fix introduces:
  * parse_available_output_tokens_from_error() — detects this specific
    error class and returns the available output token budget.
  * _ephemeral_max_output_tokens on AIAgent — a one-shot override that
    caps the output for one retry without touching context_length.
  * get_context_length_from_provider_error() — accepts only concrete
    provider-reported lower context limits and refuses guessed probe-tier
    step-downs when the provider gives no maximum.

Naming note
-----------
  max_tokens     = OUTPUT token cap (a single response).
  context_length = TOTAL context window (input + output combined).
These are different and the old code conflated them; the fix keeps them
separate.
"""

from unittest.mock import patch

# ---------------------------------------------------------------------------
# parse_available_output_tokens_from_error — unit tests
# ---------------------------------------------------------------------------

class TestParseAvailableOutputTokens:
    """Pure-function tests; no I/O required."""

    def _parse(self, msg):
        from agent.model_metadata import parse_available_output_tokens_from_error
        return parse_available_output_tokens_from_error(msg)

    # ── Should detect and extract ────────────────────────────────────────

    def test_anthropic_canonical_format(self):
        """Canonical Anthropic error: max_tokens: X > context_window: Y - input_tokens: Z = available_tokens: W"""
        msg = (
            "max_tokens: 32768 > context_window: 200000 "
            "- input_tokens: 190000 = available_tokens: 10000"
        )
        assert self._parse(msg) == 10000

    def test_available_tokens_natural_language(self):
        """'available tokens: N' wording (no underscore)."""
        msg = "max_tokens must be at most 10000 given your prompt (available tokens: 10000)"
        assert self._parse(msg) == 10000

    # ── Should NOT detect (returns None) ─────────────────────────────────

    def test_prompt_too_long_is_not_output_cap_error(self):
        """'prompt is too long' errors must NOT be caught — they need context-overflow recovery."""
        msg = "prompt is too long: 205000 tokens > 200000 maximum"
        assert self._parse(msg) is None

    def test_no_max_tokens_keyword(self):
        """Error not related to max_tokens at all."""
        msg = "invalid_api_key: the API key is invalid"
        assert self._parse(msg) is None

# ---------------------------------------------------------------------------
# Context-overflow recovery — only trust provider-reported limits
# ---------------------------------------------------------------------------

class TestContextOverflowLimitSelection:
    """Context-overflow recovery must not invent a lower window size.

    Some providers only say "input exceeds the context window" without telling
    Hermes what the actual maximum is.  In that case we may compress the
    conversation, but must not silently probe-step from a user-configured 1M
    window down to 256K/128K/64K/etc.
    """

    def test_generic_overflow_without_provider_limit_keeps_context_length(self):
        from agent.model_metadata import get_context_length_from_provider_error
        from agent.model_metadata import parse_context_limit_from_error

        old_ctx = 1_000_000
        error_msg = (
            "Your input exceeds the context window of this model. "
            "Please adjust your input and try again."
        )

        assert parse_context_limit_from_error(error_msg) is None
        assert get_context_length_from_provider_error(error_msg, old_ctx) is None

    def test_explicit_provider_limit_still_selects_that_limit(self):
        from agent.model_metadata import get_context_length_from_provider_error

        error_msg = "prompt is too long: 300000 tokens > 272000 maximum"

        assert get_context_length_from_provider_error(error_msg, 1_000_000) == 272_000

    def test_reported_limit_not_lower_than_current_is_ignored(self):
        from agent.model_metadata import get_context_length_from_provider_error

        error_msg = "maximum context length is 1000000 tokens"

        assert get_context_length_from_provider_error(error_msg, 272_000) is None

# ---------------------------------------------------------------------------
# build_anthropic_kwargs — output cap clamping
# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# Ephemeral max_tokens mechanism — _build_api_kwargs
# ---------------------------------------------------------------------------

class TestEphemeralMaxOutputTokens:
    """_build_api_kwargs consumes _ephemeral_max_output_tokens exactly once
    and falls back to self.max_tokens on subsequent calls.
    """

    def _make_agent(self):
        """Return a chat-completions AIAgent on a generic relay."""
        from run_agent import AIAgent
        with (
            patch("model_tools.get_tool_definitions", return_value=[]),
            patch("model_tools.check_toolset_requirements", return_value={}),
            patch("agent.process_bootstrap.OpenAI"),
        ):
            agent = AIAgent(api_key="test-key", base_url="https://relay.example/v1", provider="custom",
                            model="test-model", quiet_mode=True, skip_context_files=True, skip_memory=True)
        agent._ephemeral_max_output_tokens = None
        return agent

    def test_ephemeral_override_is_used_on_first_call(self):
        """When _ephemeral_max_output_tokens is set, it overrides self.max_tokens."""
        agent = self._make_agent()
        agent._ephemeral_max_output_tokens = 5_000

        kwargs = agent._build_api_kwargs([{"role": "user", "content": "hi"}])
        assert kwargs.get("max_tokens", kwargs.get("max_completion_tokens")) == 5_000

    def test_ephemeral_override_is_consumed_after_one_call(self):
        """After one call the ephemeral override is cleared to None."""
        agent = self._make_agent()
        agent._ephemeral_max_output_tokens = 5_000

        agent._build_api_kwargs([{"role": "user", "content": "hi"}])
        kwargs = agent._build_api_kwargs([{"role": "user", "content": "hi"}])
        assert kwargs.get("max_tokens", kwargs.get("max_completion_tokens")) != 5_000

# ---------------------------------------------------------------------------
# Integration: error handler does NOT halve context_length for output-cap errors
# ---------------------------------------------------------------------------

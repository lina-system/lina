"""The expression evaluator the workflow tests render ``if:`` and ``runs-on`` with (tests/ci/_gha_expr.py)."""

from __future__ import annotations

import pytest

from tests.ci import _gha_expr as gha


def test_replay_evaluator_follows_actions_semantics():
    ctx = {"needs": {"detect": {"outputs": {"core": "false", "e2e": "true"}}}, "inputs": {"flag": True}}
    assert gha.condition("needs.detect.outputs.core == 'true' || needs.detect.outputs.e2e == 'true'", ctx)
    assert not gha.condition("needs.detect.outputs.core == 'true'", ctx)
    assert not gha.evaluate("'true' == true", ctx)  # a string output is not the boolean
    assert gha.render('x "${{ inputs.flag }}" y', ctx) == 'x "true" y'
    assert gha.render("${{ inputs.flag && '1' || '' }}", ctx) == "1"
    assert gha.render("${{ inputs.missing && '1' || '' }}", ctx) == ""
    with pytest.raises(gha.Unsupported):
        gha.condition("hashFiles('x') != ''", ctx)  # unmodelled: fail, never guess

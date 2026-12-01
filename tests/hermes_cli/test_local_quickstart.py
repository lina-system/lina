"""Quickstart route: one POST from nothing to a working local default.

Contract, not implementation: the route must (a) preflight-fail
synchronously when automatic setup has no recommendation, (b) report which legs the job will run
(runtime install / model download), skipping legs already satisfied,
and (c) run install -> download -> activate through the same code paths
the individual routes use. The slow legs are stubbed at their module
boundaries; the sequencing and job bookkeeping are real.
"""

from __future__ import annotations


def test_assign_default_reaches_model_assignment(monkeypatch):
    """late() must resolve _apply_model_assignment_sync on web_server_config, the
    sibling that defines it. Only the leaf is stubbed; the default web_server lookup
    raised AttributeError at the quickstart's 'making it your default' step."""
    import hermes_cli.web_routers.local_models as lm

    seen: list[tuple] = []
    monkeypatch.setattr(
        "hermes_cli.web_server_config._apply_model_assignment_sync",
        lambda *a, **k: seen.append(a))
    lm._assign_default({}, "some-model")
    assert seen == [("main", "llamacpp", "some-model", "", "", "")]

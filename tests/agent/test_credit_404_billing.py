"""Regression for #115702: a paid Nous model behind an empty credit balance answers HTTP 404
``insufficient_credits_for_paid_model``. The code must classify as billing (no retry burn).
"""

from agent.error_classifier import FailoverReason, classify_api_error


class _StatusError(Exception):
    def __init__(self, message, status_code, body):
        super().__init__(message)
        self.status_code = status_code
        self.body = body


def test_404_insufficient_credits_code_is_billing_with_fallback():
    # Structured code only, message carries no billing wording (message-pattern rules cannot save it).
    err = _StatusError(
        "Not Found", 404, {"error": {"code": "insufficient_credits_for_paid_model", "message": "Not Found"}},
    )
    verdict = classify_api_error(err, provider="nous", model="z-ai/glm-5.2")
    assert verdict.reason == FailoverReason.billing
    assert verdict.should_fallback and not verdict.retryable
    # Control: an unrelated 404 body keeps its generic verdict — nothing to fall back for.
    other = classify_api_error(
        _StatusError("Not Found", 404, {"error": {"code": "route_not_found", "message": "Not Found"}}),
        provider="nous", model="z-ai/glm-5.2",
    )
    assert other.reason == FailoverReason.unknown

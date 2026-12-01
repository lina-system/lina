"""Invariants for the shared send-retry path.

Adapters override hooks instead of forking ``BasePlatformAdapter._send_with_retry``, so every
adapter keeps the landed fixes (server ``retry_after`` honoured, the inline wait cap, no failure
notice inside a flood penalty).
"""

from typing import Any, Dict

import pytest

from gateway.config import Platform, PlatformConfig
from gateway.platforms.base import BasePlatformAdapter, SendResult


class _Adapter(BasePlatformAdapter):
    """Sends fail with a scripted list of results; records every call."""

    def __init__(self, results):
        super().__init__(PlatformConfig(enabled=True), Platform.TELEGRAM)
        self._results = list(results)
        self.sent: list = []

    async def connect(self, *, is_reconnect: bool = False) -> bool:
        return True

    async def disconnect(self) -> None:
        pass

    async def get_chat_info(self, chat_id: str) -> dict[str, Any]:
        return {}

    async def send(self, chat_id, content, reply_to=None, metadata=None) -> SendResult:
        self.sent.append(content)
        return self._results.pop(0) if self._results else SendResult(success=True, message_id="ok")


class _FinalOnRefusal(_Adapter):
    def _send_retry_is_final(self, result: SendResult) -> bool:
        return isinstance(result.raw_response, dict) and result.raw_response.get("error_class") == "target_not_allowed"


@pytest.mark.asyncio
async def test_final_failure_skips_retry_and_plain_text_fallback(monkeypatch):
    """A structured refusal must come back untouched: no backoff sleep, no second send."""
    slept = []

    async def _sleep(d):
        slept.append(d)
    monkeypatch.setattr("gateway.platforms.base.asyncio.sleep", _sleep)
    refusal = SendResult(success=False, error="Target not allowed", retryable=True,
                         raw_response={"error_class": "target_not_allowed", "retryable": False})
    adapter = _FinalOnRefusal([refusal])
    result = await adapter._send_with_retry("c", "hello")
    assert result is refusal
    assert adapter.sent == ["hello"] and slept == []


@pytest.mark.asyncio
async def test_server_retry_after_is_honoured_by_every_adapter(monkeypatch):
    """Via the base every adapter waits what the server asked (plus jitter), not base_delay*2**n."""
    slept = []

    async def _sleep(d):
        slept.append(d)
    monkeypatch.setattr("gateway.platforms.base.asyncio.sleep", _sleep)
    monkeypatch.setattr("gateway.platforms.base.random.uniform", lambda a, b: 0.0)
    adapter = _FinalOnRefusal([SendResult(success=False, error="429 rate limited", retryable=True, retry_after=7.0)])
    result = await adapter._send_with_retry("c", "hello", base_delay=2.0)
    assert result.success and adapter.sent == ["hello", "hello"]
    assert slept == [7.0]

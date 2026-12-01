"""Request-local worker lifecycle, watchdog polling, and wait status."""

from agent import chat_completion_helpers as h
from agent import chat_completion_wait_notice as wn


class _NonStreamRequest:
    """One non-streaming request on a worker thread, polled by the caller.

    State shared between the worker (``_call``) and the poll loop lives on the
    instance; ``_abort_request`` may run from the poll (stranger) thread.
    """

    def __init__(self, agent, api_kwargs: dict):
        self.agent = agent
        self.api_kwargs = api_kwargs
        self.result = {"response": None, "error": None}
        self.clients = h._RequestClientRegistry(agent)
        # Request-local cancel flag: agent._interrupt_requested is cleared at turn
        # boundaries but this daemon worker can outlive the turn, so it must know THIS
        # request was force-closed and not surface the transport error as a bug (#6600).
        self.cancelled = False
        self.stale_timeout = agent._compute_non_stream_stale_timeout(api_kwargs)
        self.call_start = h.time.time()
        self.wait_notice = wn.WaitNoticeState()
        self.thread = None

    def _make_client(self, reason: str, kind: str = "openai"):
        # Per-request clients are registered with the abort machinery so the watchdogs
        # force-close the worker's connection, never the shared client (#67142).
        if kind == "anthropic_messages":
            client = self.agent._create_request_anthropic_client(reason=reason)
        else:
            client = self.agent._create_request_openai_client(reason=reason, api_kwargs=self.api_kwargs)
        return self.clients.set_client(client, kind=kind)

    def _call(self):
        try:
            self.result["response"] = h._dispatch_nonstreaming_api_request(
                self.agent, self.api_kwargs, make_client=self._make_client)
        except Exception as e:
            # Our own force-close caused this error: swallow it, the main
            # thread raises InterruptedError (#6600).
            if self.cancelled:
                h.logger.debug("Non-streaming worker caught %s after request "
                    "cancellation — exiting without surfacing a network error.", type(e).__name__)
                return
            self.result["error"] = e
        finally:
            # Reuse reason only on a clean response; error or cancel-swallow
            # really closes so the next attempt builds a fresh pool.
            self.clients.close_once(
                "request_complete" if self.result["response"] is not None else "request_error_cleanup")

    def _abort_request(self, reason: str) -> None:
        """Watchdog/interrupt kill: abort the request client (kind-aware, #67142);
        the worker sees its own forced close via the cancel flags."""
        with h.contextlib.suppress(Exception):
            self.clients.close_once(reason)

    def _await_worker_after_kill(self, timeout_message: str) -> None:
        # Wait briefly for the worker to notice the closed connection.
        self.thread.join(timeout=2.0)
        if self.result["error"] is None and self.result["response"] is None:
            self.result["error"] = TimeoutError(timeout_message)

    def _model(self) -> str:
        return self.api_kwargs.get("model", "unknown")

    def _emit_wait_notice(self, elapsed: float, *, heartbeat: bool = True) -> None:
        if not heartbeat:
            return
        try:
            if elapsed < 60.0:
                self.agent._touch_activity("waiting for provider response")
                return
            remaining = self.stale_timeout - elapsed
            watchdog = ("wall-clock stale", remaining) if h.math.isfinite(remaining) and remaining > 0 else None
            # One neutral notice per silence; repeating it every heartbeat made
            # healthy long calls read as provider trouble (#92550).
            if not self.wait_notice.should_emit("first_event", watchdog):
                self.agent._touch_activity(f"waiting for provider response ({int(elapsed)}s, first_event)")
                return
            self.agent._emit_wait_notice(wn.wait_notice_text(
                self.api_kwargs.get('model', 'the provider'), elapsed, "first_event", watchdog))
        except Exception:
            h.logger.debug("wait-notice construction failed", exc_info=True)

    def _stale_kill(self, elapsed: float) -> None:
        """No response within the stale timeout: kill and count toward the
        circuit breaker (#58962, see ``_stale_streak``)."""
        agent = self.agent
        h._report_stale_nonstream_kill(agent, self.api_kwargs, elapsed, self.stale_timeout)
        self._abort_request("stale_call_kill")
        h._bump_stale_streak(agent)
        h._touch_stale_kill_activity(agent, elapsed)
        self._await_worker_after_kill(
            f"Non-streaming API call timed out after {int(elapsed)}s with no response "
            f"(threshold: {int(self.stale_timeout)}s)")

    def _interrupt(self, elapsed: float) -> None:
        agent = self.agent
        h._record_interrupted_provider_wait(agent, elapsed, response_started=False)
        # Mark cancelled BEFORE force-closing so the worker treats the transport
        # error as a cancel (#6600). Never close the shared client (releasing a
        # TLS FD mid-SSL-BIO corrupted an unrelated SQLite DB, #67142). Then let
        # the worker unwind Relay scopes before raising (#81521).
        self.cancelled = True
        h.logger.debug("Force-closing httpx client due to interrupt (not a network error).")
        self._abort_request("interrupt_abort")
        h._join_worker_for_relay_teardown(self.thread, label="Non-streaming")
        raise InterruptedError("Agent interrupted during API call")

    def run(self):
        agent = self.agent
        agent._touch_activity("waiting for non-streaming API response")

        self.thread = t = h.threading.Thread(target=h._context_thread_target(self._call), daemon=True)
        t.start()
        poll_count = 0
        while t.is_alive():
            t.join(timeout=0.3)
            poll_count += 1
            # Keep the quiet gateway heartbeat; only silence warrants a notice.
            elapsed = h.time.time() - self.call_start
            self._emit_wait_notice(elapsed, heartbeat=poll_count % 100 == 0)
            if elapsed > self.stale_timeout:
                self._stale_kill(elapsed)
                break
            if agent._interrupt_requested:
                self._interrupt(elapsed)
        if self.result["error"] is not None:
            raise self.result["error"]
        # Success — the provider proved responsive: clear the breaker (#58962).
        if self.result["response"] is not None:
            h._reset_stale_streak(agent)
        return self.result["response"]

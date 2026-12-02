import asyncio
import threading
import time
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock

import pytest

from gateway.config import GatewayConfig, Platform, PlatformConfig
from gateway.run import GatewayRunner
from gateway.session import SessionSource
from hermes_cli import anon_auth
from hermes_cli.commands import resolve_command


def _source(*, chat_type="dm", chat_id="chat-1", user_id="user-1", platform=Platform.TELEGRAM):
    return SessionSource(
        platform=platform, chat_id=chat_id, chat_type=chat_type, user_id=user_id)


def _runner(monkeypatch, *, extra=None):
    runner = object.__new__(GatewayRunner)
    runner.config = GatewayConfig(platforms={
        Platform.TELEGRAM: PlatformConfig(enabled=True, token="token", extra=extra or {})})
    runner.adapters = {}
    runner._agent_cache = {}
    runner._agent_cache_lock = threading.Lock()
    runner._session_model_overrides = {}
    runner.session_store = MagicMock()
    runner._async_session_store = MagicMock(set_model_override=AsyncMock())
    runner._async_session_store._store = runner.session_store
    runner._deliver_platform_notice = AsyncMock()
    runner._evict_cached_agent = MagicMock()

    async def inline(func):
        return func()

    runner._run_login_blocking = inline
    monkeypatch.setattr(anon_auth, "current_nous_state", lambda: None)
    return runner


def _event(**source_kwargs):
    return SimpleNamespace(source=_source(**source_kwargs))


async def _finish_tasks(runner):
    tasks = list(getattr(runner, "_background_tasks", ()))
    if tasks:
        await asyncio.gather(*tasks, return_exceptions=True)


@pytest.mark.asyncio
@pytest.mark.parametrize("chat_type", ["group", "channel", "thread", "webhook"])
async def test_non_direct_chats_are_refused_without_starting_anything(monkeypatch, chat_type):
    runner = _runner(monkeypatch)
    flow = MagicMock()
    monkeypatch.setattr(anon_auth, "run_sign_in", flow)

    result = await runner._handle_login_command(_event(chat_type=chat_type))

    assert result == anon_auth.LOGIN_DM_ONLY
    flow.assert_not_called()
    assert not hasattr(runner, "_background_tasks")


@pytest.mark.asyncio
async def test_a_dm_without_a_chat_id_is_refused(monkeypatch):
    runner = _runner(monkeypatch)
    assert await runner._handle_login_command(_event(chat_id="")) == anon_auth.LOGIN_DM_ONLY


@pytest.mark.asyncio
@pytest.mark.parametrize("platform", ["ntfy", "raft", "a2a"])
async def test_broadcast_shaped_platforms_are_refused(monkeypatch, platform):
    runner = _runner(monkeypatch)
    flow = MagicMock()
    monkeypatch.setattr(anon_auth, "run_sign_in", flow)

    source = SimpleNamespace(
        platform=SimpleNamespace(value=platform), chat_id="chat-1", chat_type="dm", user_id="user-1")
    assert await runner._handle_login_command(SimpleNamespace(source=source)) == anon_auth.LOGIN_DM_ONLY
    flow.assert_not_called()


@pytest.mark.asyncio
async def test_a_private_chat_type_is_accepted(monkeypatch):
    runner = _runner(monkeypatch)
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter([anon_auth.TimedOut()]))

    assert await runner._handle_login_command(_event(chat_type="private")) == anon_auth.UPGRADE_START
    assert "login" in runner._login_attempts
    await _finish_tasks(runner)


@pytest.mark.asyncio
async def test_a_dm_posts_the_code_as_three_messages_then_the_terminal_copy(monkeypatch):
    runner = _runner(monkeypatch)
    states = [
        anon_auth.Code("https://example.test/sign-in", "CODE-1", 900, 5),
        anon_auth.Waiting(),
        anon_auth.TimedOut(),
    ]
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter(states))

    assert await runner._handle_login_command(_event()) == anon_auth.UPGRADE_START
    await _finish_tasks(runner)

    notices = [call.args[1] for call in runner._deliver_platform_notice.await_args_list]
    # URL and code arrive as their own messages (copyable), then one waiting notice, then the outcome.
    assert len(notices) == 4
    assert notices[:2] == ["https://example.test/sign-in", "CODE-1"]
    assert notices[-1] == anon_auth.TimedOut().copy


@pytest.mark.asyncio
async def test_the_start_ack_arrives_before_the_flow_is_advanced(monkeypatch):
    runner = _runner(monkeypatch)
    advanced = False

    def flow(**_kwargs):
        nonlocal advanced
        advanced = True
        yield anon_auth.TimedOut()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)

    assert await runner._handle_login_command(_event()) == anon_auth.UPGRADE_START
    assert advanced is False
    await _finish_tasks(runner)


@pytest.mark.asyncio
@pytest.mark.parametrize("state", [
    anon_auth.Cancelled(),
    anon_auth.TimedOut(),
    anon_auth.Failed(anon_auth.ANON_UNREACHABLE),
    anon_auth.Failed(),
])
async def test_each_terminal_outcome_is_pushed_to_the_same_dm(monkeypatch, state):
    runner = _runner(monkeypatch)
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter([state]))
    event = _event()

    await runner._handle_login_command(event)
    await _finish_tasks(runner)

    runner._deliver_platform_notice.assert_awaited_once_with(event.source, state.copy)


@pytest.mark.asyncio
async def test_a_drain_that_raises_still_pushes_a_terminal_notice(monkeypatch):
    runner = _runner(monkeypatch)

    def flow(**_kwargs):
        yield anon_auth.Code("https://example.test/sign-in", "CODE", 60, 1)
        raise ValueError("broken flow")

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    await _finish_tasks(runner)

    assert runner._deliver_platform_notice.await_args_list[-1].args[1] == anon_auth.UPGRADE_NOT_COMPLETED


@pytest.mark.asyncio
async def test_a_failed_code_push_does_not_abort_the_drain(monkeypatch):
    runner = _runner(monkeypatch)
    delivered = []

    async def deliver(_source, text):
        delivered.append(text)
        if len(delivered) == 2:
            raise RuntimeError("transport unavailable")

    runner._deliver_platform_notice = deliver
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter([
        anon_auth.Code("https://example.test/sign-in", "CODE-1", 45, 5),
        anon_auth.Completed(email="person@example.test",
                            handoff=("Your apps moved to person@example.test: gmail.",)),
    ]))

    await runner._handle_login_command(_event())
    await _finish_tasks(runner)

    assert len(delivered) == 4
    assert "Your apps moved to person@example.test: gmail." in delivered[-1]


@pytest.mark.asyncio
async def test_already_signed_in_starts_no_task(monkeypatch):
    runner = _runner(monkeypatch)
    monkeypatch.setattr(anon_auth, "current_nous_state", lambda: {"auth_method": "oauth"})
    flow = MagicMock()
    monkeypatch.setattr(anon_auth, "run_sign_in", flow)

    assert await runner._handle_login_command(_event()) == anon_auth.UPGRADE_ALREADY_SIGNED_IN
    flow.assert_not_called()
    assert not hasattr(runner, "_background_tasks")


@pytest.mark.asyncio
async def test_a_non_admin_is_refused_when_gating_is_on(monkeypatch):
    runner = _runner(monkeypatch, extra={"allow_admin_from": ["operator"]})
    flow = MagicMock()
    monkeypatch.setattr(anon_auth, "run_sign_in", flow)

    assert await runner._handle_login_command(_event(user_id="other")) == anon_auth.LOGIN_NOT_ALLOWED
    flow.assert_not_called()


@pytest.mark.asyncio
async def test_a_different_identity_cannot_supersede_the_live_attempt(monkeypatch):
    runner = _runner(monkeypatch)
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter(()))
    assert await runner._handle_login_command(_event(user_id="one")) == anon_auth.UPGRADE_START
    live = runner._login_attempts["login"]

    assert await runner._handle_login_command(_event(user_id="two")) == anon_auth.LOGIN_BUSY_ELSEWHERE
    assert live.cancelled is False
    for task in list(runner._background_tasks):
        task.cancel()
    await _finish_tasks(runner)


@pytest.mark.asyncio
async def test_a_second_login_from_the_same_identity_supersedes_the_first(monkeypatch):
    runner = _runner(monkeypatch)
    seen = []

    def flow(**kwargs):
        seen.append(kwargs)
        yield anon_auth.Code("https://example.test/sign-in", "CODE", 60, 1)
        yield anon_auth.Cancelled() if kwargs["cancelled"]() else anon_auth.TimedOut()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    first = runner._login_attempts["login"]
    await runner._handle_login_command(_event())

    assert first.cancelled is True
    assert runner._login_attempts["login"] is not first
    await _finish_tasks(runner)
    # The replaced attempt tells its own DM that its code stopped working.
    assert any(
        pushed.args[0] is first.source and pushed.args[1] == anon_auth.Cancelled().copy
        for pushed in runner._deliver_platform_notice.await_args_list)


@pytest.mark.asyncio
async def test_a_superseded_attempt_that_already_completed_still_pushes_its_completion(monkeypatch):
    runner = _runner(monkeypatch)
    seen = []
    completed = anon_auth.Completed(
        email="person@example.test")

    def flow(**kwargs):
        seen.append(kwargs)
        yield anon_auth.Code("https://example.test/sign-in", "CODE", 60, 1)
        # This attempt saved the account before the replacement's cancel reached it.
        yield completed if kwargs["cancelled"]() else anon_auth.TimedOut()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    first = runner._login_attempts["login"]
    await runner._handle_login_command(_event())
    assert runner._login_attempts["login"] is not first
    await _finish_tasks(runner)

    assert any(
        pushed.args[0] is first.source and pushed.args[1] == completed.copy
        for pushed in runner._deliver_platform_notice.await_args_list)
    # Completing after the race is lost never puts the loser back in the registry.
    assert runner._login_attempts.get("login") is not first


@pytest.mark.asyncio
async def test_a_replacement_reaches_a_poll_running_on_the_private_executor(monkeypatch):
    runner = _runner(monkeypatch)
    del runner.__dict__["_run_login_blocking"]
    polling = threading.Event()

    def flow(**kwargs):
        yield anon_auth.Code("https://example.test/sign-in", "CODE", 60, 1)
        yield anon_auth.Waiting()
        polling.set()
        while not kwargs["cancelled"]():
            time.sleep(0.01)
        yield anon_auth.Cancelled()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    assert await asyncio.to_thread(polling.wait, 2)

    assert await asyncio.wait_for(
        runner._handle_login_command(_event()), timeout=2) == anon_auth.UPGRADE_START

    for task in list(runner._background_tasks):
        task.cancel()
    await _finish_tasks(runner)
    runner._login_exec.shutdown(wait=True)


@pytest.mark.asyncio
async def test_shutdown_cancellation_marks_the_attempt_cancelled(monkeypatch):
    runner = _runner(monkeypatch)
    started = asyncio.Event()
    release = asyncio.Event()

    async def blocked(_func):
        started.set()
        await release.wait()

    runner._run_login_blocking = blocked
    attempt = SimpleNamespace(
        attempt_id="attempt", key=("telegram", "chat-1", "user-1"),
        source=_source(), cancelled=False)
    task = asyncio.create_task(runner._run_login(attempt))
    await started.wait()
    task.cancel()

    with pytest.raises(asyncio.CancelledError):
        await task
    assert attempt.cancelled is True


@pytest.mark.asyncio
async def test_the_drain_never_touches_the_shared_executor(monkeypatch):
    runner = _runner(monkeypatch)
    runner._get_executor = MagicMock(side_effect=AssertionError("shared executor used"))
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter([anon_auth.TimedOut()]))
    del runner.__dict__["_run_login_blocking"]

    await runner._run_login(SimpleNamespace(
        attempt_id="attempt", key=("telegram", "chat-1", "user-1"),
        source=_source(), cancelled=False))

    runner._get_executor.assert_not_called()
    runner._login_exec.shutdown(wait=True)






@pytest.mark.asyncio
async def test_login_dispatches_mid_turn():
    runner = object.__new__(GatewayRunner)
    runner._handle_login_command = AsyncMock(return_value="started")
    command = resolve_command("login")
    event = _event()

    assert await runner._dispatch_busy_slash_command(event, command, "", event.source) == "started"
    runner._handle_login_command.assert_awaited_once_with(event)


@pytest.mark.asyncio
async def test_a_local_session_gets_the_sign_in_code_on_its_event_stream(monkeypatch):
    """A local CLI/TUI/Desktop session is a DM on the LOCAL adapter, whose ``send`` is a no-op: the
    link, code and outcome reach its viewers as ``notification.show`` events, never the platform push."""
    from gateway import session_authorities
    runner = _runner(monkeypatch)
    published = []
    live = SimpleNamespace(event_stream=SimpleNamespace(
        publish=lambda sid, payload, event_type: published.append((sid, event_type, payload["text"]))))
    authority = SimpleNamespace(sessions={"local-1": live})
    monkeypatch.setattr(session_authorities, "active_authority", lambda _runner: authority)
    states = [anon_auth.Code("https://example.test/sign-in", "CODE-1", 900, 5), anon_auth.TimedOut()]
    monkeypatch.setattr(anon_auth, "run_sign_in", lambda **_kwargs: iter(states))

    event = SimpleNamespace(source=_source(platform=Platform.LOCAL, chat_id="local-1"))
    assert await runner._handle_login_command(event) == anon_auth.UPGRADE_START
    await _finish_tasks(runner)

    assert [(sid, kind) for sid, kind, _ in published] == [("local-1", "notification.show")] * 4
    assert [text for *_, text in published][:2] == ["https://example.test/sign-in", "CODE-1"]
    assert published[-1][2] == anon_auth.TimedOut().copy
    runner._deliver_platform_notice.assert_not_awaited()


@pytest.mark.asyncio
async def test_a_replacing_login_never_lands_between_the_final_check_and_the_save(monkeypatch):
    runner = _runner(monkeypatch)
    seen = []

    def flow(**kwargs):
        seen.append(kwargs)
        yield anon_auth.TimedOut()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    attempt = runner._login_attempts["login"]
    await _finish_tasks(runner)
    lock, attempts = runner._login_registry()
    with lock:
        attempts["login"] = attempt   # the attempt is still live while its save runs
    guard = seen[0]["persist_guard"]
    with guard() as may_persist:
        # The save runs without the registry lock (the event loop takes it), and a replacing
        # /login while it runs is told a sign-in is finishing instead of cancelling a done deal.
        assert may_persist is True and not lock.locked()
        assert await runner._handle_login_command(_event()) == anon_auth.LOGIN_BUSY_ELSEWHERE
        assert attempt.cancelled is False


@pytest.mark.asyncio
async def test_a_cancelled_attempt_never_claims_the_save(monkeypatch):
    runner = _runner(monkeypatch)
    seen = []

    def flow(**kwargs):
        seen.append(kwargs)
        yield anon_auth.TimedOut()

    monkeypatch.setattr(anon_auth, "run_sign_in", flow)
    await runner._handle_login_command(_event())
    attempt = runner._login_attempts["login"]
    await _finish_tasks(runner)
    attempt.cancelled = True
    with seen[0]["persist_guard"]() as may_persist:
        assert may_persist is False

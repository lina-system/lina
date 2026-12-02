"""``GET /api/lina/events`` (lina#150): one WebSocket for the work record, ``lina worker`` run state changes and kanban
task events, with a resumable cursor, over a scratch LINA root. Messages validate against
``docs/api/board-client.yaml`` (``ChangeMessage``); cursors are taken from the server only (they are opaque)."""

from __future__ import annotations

import time
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutureTimeout
from pathlib import Path

import httpx
import jsonschema
import pytest
from fastapi.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

import hermes_yaml
from hermes_cli import lina_deps
from tests.hermes_cli._work_env import NOW, WorkEnv
from tests.hermes_cli.test_lina_agent_talk_api import KEYS, AgentGateway, Multiplexed
from tests.hermes_cli.test_lina_talk_api import fake_model

pytestmark = pytest.mark.platforms("posix")

REPO = Path(__file__).resolve().parents[2]
WITHIN_S = 2.0


def _jsonschema(node):
    if isinstance(node, list):
        return [_jsonschema(n) for n in node]
    if not isinstance(node, dict):
        return node
    out = {k: _jsonschema(v) for k, v in node.items() if k != "nullable"}
    if node.get("nullable") and "type" in out:
        out["type"] = [out["type"], "null"]
    elif node.get("nullable"):
        out = {"anyOf": [out, {"type": "null"}]}
    return out


_COMPONENTS = _jsonschema(
    hermes_yaml.safe_load((REPO / "docs/api/board-client.yaml").read_text(encoding="utf-8"))["components"])


def _valid(schema_name: str, data):
    jsonschema.Draft7Validator({"$ref": f"#/components/schemas/{schema_name}", "components": _COMPONENTS}).validate(data)
    return data


@pytest.fixture
def work(tmp_path, monkeypatch):
    env = WorkEnv(tmp_path, monkeypatch)
    monkeypatch.setattr(lina_deps, "lina_root", lambda: env.root)
    env.goal_and_todos(todos=2)
    return env


@pytest.fixture
def client():
    from hermes_cli import web_server
    test_client = TestClient(web_server.app)
    test_client.headers[web_server._SESSION_HEADER_NAME] = web_server._SESSION_TOKEN
    return test_client


@pytest.fixture
def pool():
    with ThreadPoolExecutor(max_workers=1) as executor:
        yield executor


def _url(since: str | None = None) -> str:
    from hermes_cli import web_server
    return f"/api/lina/events?token={web_server._SESSION_TOKEN}" + (f"&since={since}" if since is not None else "")


def _next(ws, pool, within: float = WITHIN_S) -> dict:
    """The next message, or a failure when none comes in *within* seconds."""
    try:
        return _valid("ChangeMessage", pool.submit(ws.receive_json).result(timeout=within))
    except FutureTimeout:
        pytest.fail(f"no message within {within}s")


def _events(message: dict) -> list[tuple[str, str, str]]:
    return [(e["source"], e["kind"], e["id"]) for e in message["events"]]


def _card(title: str) -> str:
    from hermes_cli import kanban_db
    from hermes_cli import kanban_db_connect as kbc
    conn = kbc.connect()
    try:
        return kanban_db.create_task(conn, title=title)
    finally:
        conn.close()


def test_the_first_message_is_the_tail_and_a_write_through_lina_work_arrives_within_two_seconds(work, client, pool):
    with client.websocket_connect(_url()) as ws:
        first = _next(ws, pool)
        assert first["events"] == [] and first["cursor"]

        work.ok("comment", "T1", "1번부터 봐 줘")
        written = time.monotonic()
        cli = _next(ws, pool)
        assert time.monotonic() - written < WITHIN_S
        assert _events(cli) == [("work", "comment", "T1")]
        assert cli["events"][0]["at"] == NOW and set(cli["events"][0]) == {"source", "kind", "id", "at"}

        assert client.post("/api/lina/work/items/T2/comments", json={"text": "로그도 남겨 줘"}).status_code == 200
        written = time.monotonic()
        api = _next(ws, pool)
        assert time.monotonic() - written < WITHIN_S
        assert _events(api) == [("work", "comment", "T2")] and api["cursor"] != cli["cursor"]


def test_an_owner_s_to_do_made_through_the_app_arrives_as_a_work_event(work, client, pool):
    with client.websocket_connect(_url()) as ws:
        assert _next(ws, pool)["events"] == []
        response = client.post("/api/lina/work/items", json={"text": "회의 자료 보기"})
        assert response.status_code == 200, response.text
        assert _events(_next(ws, pool)) == [("work", "created", response.json()["id"])]


def test_an_unreadable_or_unkept_since_gets_one_resync_and_the_stream_goes_on(work, client, pool):
    with client.websocket_connect(_url("not-a-cursor")) as ws:
        resync = _next(ws, pool)
        assert resync["resync"] is True
        work.ok("comment", "T1", "봐 줘")
        assert _events(_next(ws, pool)) == [("work", "comment", "T1")]

    for n in range(3):
        work.ok("note", "T1", f"메모 {n}")
    with client.websocket_connect(_url()) as ws:
        later = _next(ws, pool)["cursor"]
    (work.work / "work.db").unlink()  # the record is reset: the cursor points past what it holds now
    work.goal_and_todos(todos=1)
    with client.websocket_connect(_url(later)) as ws:
        assert _next(ws, pool)["resync"] is True


def test_a_kanban_cursor_before_pruned_events_gets_a_resync(work, client, pool):
    from hermes_cli import kanban_db_connect as kbc
    _card("첫 카드")
    with client.websocket_connect(_url()) as ws:
        cursor = _next(ws, pool)["cursor"]
    for n in range(3):
        _card(f"카드 {n}")
    conn = kbc.connect()
    try:
        first = conn.execute("SELECT min(id) FROM task_events WHERE id > (SELECT min(id) FROM task_events)").fetchone()[0]
        with conn:
            conn.execute("DELETE FROM task_events WHERE id <= ?", (first + 1,))
    finally:
        conn.close()
    with client.websocket_connect(_url(cursor)) as ws:
        assert _next(ws, pool)["resync"] is True


def test_a_cursor_of_the_old_format_gets_one_resync(work, client, pool):
    import base64
    old = "c1." + base64.urlsafe_b64encode(b"1.0.0").decode().rstrip("=")
    with client.websocket_connect(_url(old)) as ws:
        assert _next(ws, pool)["resync"] is True
        work.ok("comment", "T1", "봐 줘")
        assert _events(_next(ws, pool)) == [("work", "comment", "T1")]


@pytest.mark.parametrize(("receipt", "sent"), [
    *[({"kind": kind}, True) for kind in ("submitted", "placed", "queued", "run_started", "start_failed_requeued",
                                          "follow_up", "answer", "exec_end", "delivery", "verdict")],
    *[({"kind": kind}, False) for kind in ("card_linked", "card_link_failed", "card_noticed", "card_notice_failed",
                                           "card_notice_waiting", "card_wake_expired",
                                           "award", "publish_failed_resumes", "fetch_failed", "group_notified",
                                           "cancel_requested", "steer")],
    ({"kind": "notified", "state": "human"}, True),
    ({"kind": "notified", "state": "done"}, False),
    ({"kind": "notified", "state": "cancelled"}, False),
    ({"kind": "a_kind_added_later"}, True),
])
def test_every_receipt_is_streamed_except_the_noise_and_unknown_kinds_are_streamed(receipt, sent):
    from hermes_cli.lina_board_events import streamed
    assert streamed({"task": "OT-ALP0001", **receipt}) is sent


def test_an_idle_stream_sends_an_empty_batch_every_keepalive_and_stays_open(work, client, pool, monkeypatch):
    """lina#692: a stream with nothing to say was silent until the next change, and an idle limit on the way (a
    front proxy, the app's own read timeout) closed it, so the app reconnected with a new ticket every few seconds."""
    from hermes_cli import lina_board_events as events
    monkeypatch.setattr(events, "KEEPALIVE_SECONDS", 0.5, raising=False)
    with client.websocket_connect(_url()) as ws:
        cursor = _next(ws, pool)["cursor"]
        for _ in range(3):  # three keepalive spans with no change: silent before, an empty batch each now
            assert _next(ws, pool) == {"cursor": cursor, "events": []}
        work.ok("comment", "T1", "아직 열려 있지?")
        message = _next(ws, pool)
        while not message["events"]:  # a keepalive may land between the write and its batch
            message = _next(ws, pool)
        assert _events(message) == [("work", "comment", "T1")]


class StoredAtTheEnd(AgentGateway):
    """An agent's api_server that stores a turn when its run ends, before the stream's last frame: the gateway
    persists the turn inside ``_run_agent`` and sends ``done`` after it (``_handle_session_chat_stream``)."""

    def handle(self, request: httpx.Request) -> httpx.Response:
        response = super().handle(request)
        if request.method != "POST" or not request.url.path.endswith("/chat/stream") or response.status_code != 200:
            return response
        turn = self.turns.pop()
        head, done, tail = response.content.rpartition(b"event: done")

        async def frames():
            yield head
            self.turns.append(turn)
            yield done + tail
        return httpx.Response(200, headers={"content-type": "text/event-stream"}, content=frames())


@pytest.fixture
def gateways(work, monkeypatch) -> dict[str, StoredAtTheEnd]:
    """Each agent's gateway behind the multiplexed listener of ``test_lina_agent_talk_api``."""
    from hermes_cli import lina_talk, web_server_cron
    listener = Multiplexed({name: work.root / "profiles" / name for name in KEYS})
    listener.agents = {name: StoredAtTheEnd(key) for name, key in KEYS.items()}
    for home in listener.homes.values():
        home.mkdir(parents=True)
    monkeypatch.setattr(lina_talk, "profile_home", lambda agent: listener.homes[agent])
    monkeypatch.setattr(web_server_cron, "_gateway_fire_endpoint",
                        lambda agent, home: f"http://127.0.0.1:8642/p/{agent}/api/cron/fire")
    monkeypatch.setattr(lina_talk, "http_client",
                        lambda: httpx.AsyncClient(transport=httpx.MockTransport(listener.handle)))
    for name, key in KEYS.items():
        monkeypatch.setenv(f"LINA_GATEWAY_KEY_{name.upper()}", key)
    return listener.agents


def test_a_talk_turn_arrives_for_its_agent_once_the_history_shows_it(work, gateways, client, pool, monkeypatch):
    from hermes_cli import lina_board_events as events
    stored_then, announce = [], events.announce

    def announced(root, source, kind, item, **extra):
        if source == "talk":
            stored_then.append([turn["message"] for turn in gateways[item].turns])
        announce(root, source, kind, item, **extra)
    monkeypatch.setattr(events, "announce", announced)
    with client.websocket_connect(_url()) as ws:
        _next(ws, pool)
        assert client.post("/api/lina/agents/beta/talk", json={"message": "하나"}).status_code == 200
        message = _next(ws, pool)
    assert _events(message) == [("talk", "message", "beta")] and set(message["events"][0]) == {
        "source", "kind", "id", "message_id", "at"}
    assert stored_then == [["[LINA app]\n\n하나"]]  # written after the gateway stored the turn, not before
    history = client.get("/api/lina/agents/beta/talk").json()["messages"]
    assert [m["content"] for m in history] == ["[LINA app]\n\n하나", fake_model("하나")]
    assert message["events"][0]["message_id"] == history[-1]["id"]  # the reply: the last message the turn added


def test_a_talk_turn_is_announced_without_a_message_id_when_its_history_does_not_read_back(
        work, gateways, client, pool, monkeypatch):
    from hermes_cli import lina_talk
    read = lina_talk._messages
    calls = []

    async def unreadable_after_the_send(*args, **kwargs):
        calls.append(1)
        if len(calls) > 1:  # the read before the send answers; the read-back after the stream does not
            raise ValueError("not json")
        return await read(*args, **kwargs)
    monkeypatch.setattr(lina_talk, "_messages", unreadable_after_the_send)
    with client.websocket_connect(_url()) as ws:
        _next(ws, pool)
        assert client.post("/api/lina/agents/beta/talk", json={"message": "하나"}).status_code == 200
        message = _next(ws, pool)
    assert _events(message) == [("talk", "message", "beta")] and "message_id" not in message["events"][0]


def test_a_report_written_and_updated_by_an_agent_arrives_as_reports_events(work, client, pool):
    import importlib
    import json

    from tools.registry import registry
    importlib.import_module("tools.report_tool")
    report = {"title": "Costs", "summary": "Costs fell.", "body": "Details."}

    def next_events(ws):
        message = _next(ws, pool)
        while not message["events"]:  # a keepalive may land before the write's batch
            message = _next(ws, pool)
        return _events(message)
    with client.websocket_connect(_url()) as ws:
        _next(ws, pool)
        made = json.loads(registry.dispatch("report", report))
        assert next_events(ws) == [("reports", "created", made["id"])]
        registry.dispatch("report", {**report, "id": made["id"], "body": "Corrected."})
        assert next_events(ws) == [("reports", "updated", made["id"])]


def test_the_stream_is_behind_the_dashboard_socket_credential(work, client, pool):
    with pytest.raises(WebSocketDisconnect), client.websocket_connect("/api/lina/events?token=wrong") as ws:
        ws.receive_json()
    with client.websocket_connect(_url()) as ws:
        assert _next(ws, pool)["events"] == []

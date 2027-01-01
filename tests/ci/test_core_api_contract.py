"""Compare the answers of a running `lina-core --local-demo` with contracts/openapi/."""

from __future__ import annotations

import base64
import hashlib
import http.client
import json
import re
import secrets
import socket
import ssl
import subprocess
import time
import uuid
from collections.abc import Iterator
from concurrent.futures import Future, ThreadPoolExecutor
from pathlib import Path
from typing import Any
from urllib.parse import quote

import pytest
from ruamel.yaml import YAML

ROOT = Path(__file__).resolve().parents[2]
SPECS = {
    name: YAML(typ="safe").load(ROOT / "contracts/openapi" / f"{name}.yaml") for name in ("channels", "talk", "goals", "permissions", "platform", "world")
}
# The core gives work only to a worker of the Psyche that it was built with.
_PSYCHE_VERSION = YAML(typ="safe").load(ROOT / "agents/product/product.yaml")["made_for"]
TYPES = {"object": dict, "array": list, "string": str, "boolean": bool, "integer": int, "number": (int, float)}
IGNORED = {"description", "discriminator", "default", "maxLength", "minLength"}


def mismatch(spec: dict, schema: dict, value: Any, at: str = "$") -> str | None:
    """The first way `value` breaks `schema`. An unknown keyword is an error, so that no rule is skipped silently."""
    if "$ref" in schema:
        target = spec
        for part in schema["$ref"].removeprefix("#/").split("/"):
            target = target[part]
        return mismatch(spec, target, value, at)
    unknown = schema.keys() - IGNORED - {
        "type", "nullable", "enum", "oneOf", "allOf", "required", "properties", "additionalProperties", "items",
        "minItems", "maxItems", "minimum", "maximum", "format", "pattern",
    }  # fmt: skip
    if unknown:
        raise NotImplementedError(f"{at}: {unknown}")
    if value is None and schema.get("nullable"):
        return None
    if "enum" in schema and value not in schema["enum"]:
        return f"{at}: {value!r} is not in {schema['enum']}"
    for part in schema.get("allOf", []):
        if error := mismatch(spec, part, value, at):
            return error
    if "oneOf" in schema:
        errors = [mismatch(spec, part, value, at) for part in schema["oneOf"]]
        if errors.count(None) != 1:
            return f"{at}: matches {errors.count(None)} of {errors}"
    kind = schema.get("type")
    if kind and (not isinstance(value, TYPES[kind]) or (isinstance(value, bool) and kind != "boolean")):
        return f"{at}: {value!r} is not {kind}"
    if isinstance(value, str):
        if schema.get("format") == "uuid" and str(uuid.UUID(value)) != value:
            return f"{at}: {value!r} is not a UUID"
        if "pattern" in schema and not re.search(schema["pattern"], value):
            return f"{at}: {value!r} does not match"
    if isinstance(value, (int, float)) and not schema.get("minimum", value) <= value <= schema.get("maximum", value):
        return f"{at}: {value} is out of range"
    if isinstance(value, list):
        if not schema.get("minItems", 0) <= len(value) <= schema.get("maxItems", len(value)):
            return f"{at}: {len(value)} items"
        for i, item in enumerate(value):
            if error := mismatch(spec, schema.get("items", {}), item, f"{at}[{i}]"):
                return error
    if isinstance(value, dict):
        known = schema.get("properties", {})
        if missing := set(schema.get("required", [])) - value.keys():
            return f"{at}: {missing} missing"
        others = schema.get("additionalProperties", True)
        for name, item in value.items():
            if name not in known and others is False:
                return f"{at}: {name} is not in the contract"
            rule = known.get(name, others if isinstance(others, dict) else {})
            if error := mismatch(spec, rule, item, f"{at}.{name}"):
                return error
    return None


class Worker:
    """A machine that works for the core, in the protocol of Psyche's Phoebe."""

    def __init__(self, address: str, invitation: str) -> None:
        self.address = address
        invite, secret, self.pin = invitation.strip().split(".")
        key = secrets.token_hex(32)
        digest = hashlib.sha256(key.encode()).hexdigest()
        joining = {"invite": invite, "secret": secret, "key": digest, "name": "contract", "facts": {}}
        self.key = ""
        self.key = f"{self.ask('enroll', joining)['node']}.{key}"

    def ask(self, route: str, body: object) -> Any:
        # The certificate is self-made, and the invitation says which one it is.
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
        connection = http.client.HTTPSConnection(self.address, timeout=20, context=context)
        connection.connect()
        assert hashlib.sha256(connection.sock.getpeercert(binary_form=True)).hexdigest() == self.pin
        headers = {"Content-Type": "application/json", "Authorization": f"Bearer {self.key}"}
        connection.request("POST", f"/fleet/unstable-1/{route}", json.dumps(body), headers)
        response = connection.getresponse()
        text = response.read().decode()
        assert response.status == 200, text
        return json.loads(text)

    def take(self) -> dict:
        until = time.monotonic() + 20
        poll = {"version": _PSYCHE_VERSION, "held": [], "room": 1, "wait": 0}
        while not (offers := self.ask("poll", poll)["offers"]):
            assert time.monotonic() < until, "the core gave no work"
            time.sleep(0.02)
        return offers[0]

    def end(self, offer: dict, result: str) -> str:
        finished = {"ok": True, "result": {"exit_code": 0, "result": result}}
        report = {"job": offer["job"], "epoch": offer["epoch"], "n": 1, "body": {"finished": finished}}
        return self.ask("report", [report])[0]


class Core:
    def __init__(self, address: str, token: str, worker: Worker) -> None:
        self.address = address
        self.app = {"X-Lina-Token": token, "X-Lina-Client": "terminal"}
        self.worker = worker
        self.etag = ""

    def call(
        self, spec: str, method: str, route: str, status: int, body: object = None, query: str = "",
        headers: dict[str, str] | None = None, **path: str,
    ) -> Any:  # fmt: skip
        """Ask one route of the contract, and check the status and the body against what it promises."""
        document = SPECS[spec]
        operation = document["paths"][route][method.lower()]
        prefix = document["paths"][route].get("servers", document["servers"])[0]["url"].rstrip("/")
        headers = {**self.app, **(headers or {})}
        connection = http.client.HTTPConnection(self.address, timeout=20)
        content = body if body is None or isinstance(body, bytes) else json.dumps(body)
        connection.request(method, prefix + route.format(**path) + query, content, headers)
        response = connection.getresponse()
        text = response.read().decode()
        self.etag = response.headers.get("ETag", "")
        assert response.status == status, text
        promised = operation["responses"][str(status)]
        if "$ref" in promised:
            promised = document["components"]["responses"][promised["$ref"].rsplit("/", 1)[1]]
        if not promised.get("content"):
            assert text == ""
            return None
        ((media, content),) = promised["content"].items()
        assert response.headers["Content-Type"] == media
        if media == "text/event-stream":
            answer = [
                {"event": event, "data": json.loads(data)}
                for event, data in re.findall(r"event: (.+)\ndata: (.+)\n\n", text)
            ]
            assert answer[-1]["event"] == "done"
            errors = [mismatch(document, content["schema"], event) for event in answer]
        else:
            answer = json.loads(text)
            errors = [mismatch(document, content["schema"], answer)]
        assert not any(errors), errors
        return answer

    def talk(self, text: str) -> str:
        """Send a message and return its id."""
        body = {"id": str(uuid.uuid4()), "parts": [{"type": "text", "text": text}]}
        events = self.call("talk", "POST", "/agents/{agent}/talk", 200, body, agent="lina")
        return events[0]["data"]["message_id"]

    def items(self, query: str = "") -> list[dict]:
        return self.call("goals", "GET", "/goals/items", 200, query=query)["items"]

    def first_change(self, since: str = "") -> dict:
        ticket = self.call("platform", "POST", "/events/ticket", 200)["ticket"]
        host, port = self.address.split(":")
        key = base64.b64encode(bytes(16)).decode()
        with socket.create_connection((host, int(port)), timeout=20) as stream, stream.makefile("rb") as answer:
            stream.sendall(
                f"GET /api/lina/events?ticket={ticket}{since} HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\n"
                f"Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n".encode()
            )
            assert b" 101 " in answer.readline()
            while answer.readline() != b"\r\n":
                pass
            head, length = answer.read(2)
            assert head == 0x81
            if length == 126:
                length = int.from_bytes(answer.read(2))
            change = json.loads(answer.read(length))
        platform = SPECS["platform"]
        assert mismatch(platform, platform["components"]["schemas"]["ChangeMessage"], change) is None
        return change


@pytest.fixture(scope="module")
def core(tmp_path_factory: pytest.TempPathFactory) -> Iterator[Core]:
    manifest = ROOT / "crates/Cargo.toml"
    subprocess.run(["cargo", "build", "--locked", "--manifest-path", manifest, "-p", "lina-core"], check=True)
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version=1", "--manifest-path", manifest]
    )
    binary = Path(json.loads(metadata)["target_directory"]) / "debug/lina-core"
    token = tmp_path_factory.mktemp("core") / "token"
    command = [binary, "--local-demo", "--listen", "127.0.0.1:0", "--token-file", token]
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
        try:
            assert process.stdout
            lines = [process.stdout.readline() for _ in range(4)]
            hub = re.search(r"worker join https://(\S+)", lines[3])
            assert hub, lines
            worker = Worker(hub[1], token.with_name("token.worker").read_text())
            yield Core(lines[0].rsplit("/", 1)[1].strip(), token.read_text(), worker)
        finally:
            process.kill()


def test_talk_answers_match_the_contract(core: Core) -> None:
    core.call("platform", "GET", "/health/live", 200)
    core.call("platform", "GET", "/health/ready", 200)
    first = core.talk("hello")
    body = {"id": str(uuid.uuid4()), "parts": [{"type": "text", "text": "goodbye"}]}
    correct = "/agents/{agent}/talk/messages/{message}/correct"
    core.call("talk", "POST", correct, 200, body, agent="lina", message=first)
    core.call("talk", "POST", correct, 200, body, agent="lina", message=first)
    late = {**body, "id": str(uuid.uuid4())}
    core.call("talk", "POST", correct, 409, late, agent="lina", message=first)
    core.call("talk", "POST", correct, 400, {**late, "parts": []}, agent="lina", message=first)
    core.call("talk", "POST", correct, 404, late, agent="lina", message=first.replace("lina", "other"))
    core.call("talk", "POST", correct, 404, late, agent="other", message=first)
    core.call("talk", "POST", "/agents/{agent}/talk", 400, {"parts": []}, agent="lina")
    core.call("talk", "POST", "/agents/{agent}/talk/stop", 204, agent="lina")
    history = core.call("talk", "GET", "/agents/{agent}/talk", 200, agent="lina")
    assert [message["content"] for message in history["messages"]] == ["hello", "goodbye", "[local demo] You said: goodbye"]
    page = core.call("talk", "GET", "/agents/{agent}/talk", 200, agent="lina", query="?limit=1")
    assert page["next_before"] == page["messages"][0]["id"]


def test_the_edit_of_a_waiting_message_matches_the_contract(core: Core) -> None:
    def start(pool: ThreadPoolExecutor, text: str, **fields: object) -> tuple[Future, str]:
        name = str(uuid.uuid4())
        body = {"id": name, "parts": [{"type": "text", "text": text}], **fields}
        return pool.submit(core.call, "talk", "POST", "/agents/{agent}/talk", 200, body, agent="lina"), f"agent:lina:{name.replace('-', '')}"

    def shown(message: str) -> dict:
        history = core.call("talk", "GET", "/agents/{agent}/talk", 200, agent="lina")
        return next((entry for entry in history["messages"] if entry["id"] == message), {})

    def until(message: str, state: str) -> None:
        end = time.monotonic() + 20
        while shown(message).get("state") != state:
            assert time.monotonic() < end, f"the message was never {state}"
            time.sleep(0.02)

    def edit(act: str, status: int, message: str, body: object = None) -> dict:
        route = f"/agents/{{agent}}/talk/messages/{{message}}/edit/{act}"
        return core.call("talk", "POST", route, status, body, agent="lina", message=message)

    with ThreadPoolExecutor() as pool:
        running, first = start(pool, "wait")
        until(first, "running")
        joined, added = start(pool, "also this")
        assert joined.result()[-2]["data"]["delivery"] == "steered"
        assert shown(added)["steered_into"] == first
        queued, later = start(pool, "for later", after_this=True)
        until(later, "queued")

        given = edit("hold", 200, later)["edit_id"]
        assert edit("cancel", 200, later, {"edit_id": given})["state"] == "cancelled"
        name = {"edit_id": "one"}
        assert edit("hold", 200, later, name) == edit("hold", 200, later, name)
        assert shown(later)["edit_held"] is True
        edit("hold", 409, later)
        words = {**name, "parts": [{"type": "text", "text": "new words"}]}
        edit("save", 400, later, name)
        edit("save", 413, later, {**name, "parts": [{"type": "text", "text": "x" * 4001}]})
        assert edit("save", 200, later, words)["content"] == "new words"
        assert edit("save", 200, later, words)["replayed"] is True
        edit("cancel", 409, later, name)
        edit("cancel", 400, later, {"edit_id": ""})
        edit("hold", 400, later, {"edit_id": "a b"})
        for act, body in (("hold", None), ("save", words), ("cancel", name)):
            edit(act, 404, "agent:lina:nobody", body)
        assert (shown(later)["content"], shown(later)["edit_version"]) == ("new words", 1)
        core.call("talk", "POST", "/agents/{agent}/talk/stop", 204, agent="lina")
        assert running.result()[-2]["event"] == queued.result()[-2]["event"] == "run.cancelled"


def test_goals_and_approvals_match_the_contract_in_every_state(core: Core) -> None:
    core.talk("send approved")
    (card,) = core.items("?kind=todo&on_person=true")
    answer = "/goals/items/{id}/answer"
    core.call("goals", "POST", answer, 400, {"text": "yes"}, id=card["id"])
    core.call("goals", "POST", answer, 200, {"option": "approve"}, id=card["id"])
    core.call("goals", "POST", answer, 409, {"option": "approve"}, id=card["id"])
    core.talk("send rejected")
    (card,) = core.items("?kind=todo&on_person=true")
    core.call("goals", "POST", answer, 200, {"option": "reject"}, id=card["id"])
    old = core.talk("send corrected")
    body = {"id": str(uuid.uuid4()), "parts": [{"type": "text", "text": "never mind"}]}
    core.call("talk", "POST", "/agents/{agent}/talk/messages/{message}/correct", 200, body, agent="lina", message=old)
    core.talk("send open")
    until = time.monotonic() + 20
    while all(item["state"] != "done" for item in core.items("?kind=goal")):
        assert time.monotonic() < until, "the approved goal did not complete"
        time.sleep(0.02)
    items = core.items()
    states = sorted((item["kind"], item["state"]) for item in items)
    goals = [("goal", "done"), ("goal", "stopped"), ("goal", "stuck"), ("goal", "waiting")]
    assert states == [*goals, ("todo", "done"), ("todo", "done"), ("todo", "dropped"), ("todo", "waiting")]
    for item in items:
        assert core.call("goals", "GET", "/goals/items/{id}", 200, id=item["id"]) == item
    core.call("goals", "GET", "/goals/items/{id}", 404, id=str(uuid.uuid4()))


def test_the_reports_and_their_sources_match_the_contract(core: Core) -> None:
    core.talk("research the opening hours")
    (report,) = core.call("goals", "GET", "/reports", 200)["reports"]
    goal = report["item_id"]
    assert core.call("goals", "GET", "/reports", 200, query=f"?item={goal}")["reports"] == [report]
    assert core.call("goals", "GET", "/reports", 200, query="?item=none")["reports"] == []
    whole = core.call("goals", "GET", "/reports/{id}", 200, id=report["id"])
    assert {name: whole[name] for name in report} == report
    (version,) = whole["versions"]
    assert version["version"] == whole["shownVersion"]
    assert core.call("goals", "GET", "/reports/{id}", 200, query="?version=1", id=report["id"]) == whole
    core.call("goals", "GET", "/reports/{id}", 400, query="?version=0", id=report["id"])
    core.call("goals", "GET", "/reports/{id}", 404, query="?version=9", id=report["id"])
    core.call("goals", "GET", "/reports/{id}", 404, id="none")

    (page,) = core.call("talk", "GET", "/agents/{agent}/talk/sources", 200, agent="lina")
    assert page["origin"] in whole["body"]
    core.call("talk", "GET", "/agents/{agent}/talk/sources", 404, agent="nobody")
    core.call("talk", "GET", "/agents/{agent}/talk/references", 200, agent="lina", query="?q=a")
    core.call("talk", "GET", "/agents/{agent}/talk/references", 404, agent="nobody")
    sources = core.call("goals", "GET", "/goals/items/{id}/sources", 200, id=goal)
    assert sources == {"goal": goal, "sources": []}
    core.call("goals", "GET", "/goals/items/{id}/sources", 404, id=str(uuid.uuid4()))


def test_the_result_of_a_worker_reaches_the_conversation_once(core: Core) -> None:
    core.talk("work on the contract")
    offer = core.worker.take()
    assert offer["payload"] == {"tool": "demo", "brief": "on the contract"}
    assert core.worker.end({**offer, "epoch": offer["epoch"] + 1}, "wrong") == "stale"
    assert core.worker.end(offer, "the contract is done") == "committed"
    # By now the core may have forgotten the finished work.
    assert core.worker.end(offer, "the contract is done") in ("repeated", "stale")

    def results() -> list[dict]:
        history = core.call("talk", "GET", "/agents/{agent}/talk", 200, agent="lina")
        return [message for message in history["messages"] if message["content"].endswith("the contract is done")]

    until = time.monotonic() + 20
    while not results():
        assert time.monotonic() < until, "the result did not arrive"
        time.sleep(0.02)
    assert len(results()) == 1


def test_messenger_answers_match_the_contract(core: Core) -> None:
    export = (ROOT / "crates/lina-channels/tests/fixtures/imessage.jsonl").read_bytes()
    source = "?source=imessage/contract"
    result = core.call("channels", "POST", "/channels/batches", 200, export, f"{source}&format=imessage")
    assert (result["status"], result["stored"]) == ("complete", 2)
    failed = core.call("channels", "POST", "/channels/batches", 200, b"broken", "?source=example/broken")
    assert failed["status"] == "failed"
    core.call("channels", "POST", "/channels/batches", 400, export)
    rooms = core.call("channels", "GET", "/channels/rooms", 200)
    assert rooms["incomplete"] == [{"source": "example/broken", "code": failed["code"]}]
    room = {"source": rooms["rooms"][0]["source"], "room": rooms["rooms"][0]["room"]}
    (plan,) = core.call("channels", "GET", "/channels/messages", 200, query="?text=plan")["messages"]
    context = core.call("channels", "GET", "/channels/context", 200, query=f"?message={quote(plan['id'])}")
    assert len(context["before"]) == 1
    core.call("channels", "GET", "/channels/messages", 400, query="?limit=many")
    assert core.call("channels", "POST", "/channels/exclude", 200, room) == {"changed": True, "excluded": True}
    assert core.call("channels", "GET", "/channels/exclusions", 200)["exclusions"] == [room]
    assert core.call("channels", "GET", "/channels/messages", 200, query="?text=plan")["messages"] == []
    core.call("channels", "GET", "/channels/context", 404, query=f"?message={quote(plan['id'])}")
    core.call("channels", "POST", "/channels/exclude", 400, {"source": ""})
    core.call("channels", "POST", "/channels/allow", 200, room)


def test_the_reads_of_the_first_screen_match_the_contract(core: Core) -> None:
    core.talk("send the contract reads")
    (card,) = [item for item in core.items("?kind=todo&on_person=true") if "contract reads" in item["todo"]["material"]]
    core.call("goals", "POST", "/goals/items/{id}/answer", 200, {"option": "reject"}, id=card["id"])

    (agent,) = core.call("world", "GET", "/agents", 200)["agents"]
    assert agent["id"] == "lina" and agent["last_message_at"] > 0

    # Work that ends leaves a report.
    core.talk("work on the report")
    before = len(core.call("talk", "GET", "/notices", 200)["notices"])
    core.worker.end(core.worker.take(), "done")
    until = time.monotonic() + 20
    while len((notices := core.call("talk", "GET", "/notices", 200))["notices"]) == before:
        assert time.monotonic() < until, "the work left no report"
        time.sleep(0.02)
    assert notices["unread"] == len(notices["notices"]) > 0
    last = notices["notices"][-1]["id"]
    assert core.call("talk", "GET", "/notices", 200, query=f"?before={last}")["notices"] == []
    core.call("talk", "GET", "/notices", 404, query=f"?before={uuid.uuid4()}")
    assert core.call("talk", "POST", "/notices/{id}/read", 200, id=last)["read"] is True
    core.call("talk", "POST", "/notices/{id}/read", 404, id=str(uuid.uuid4()))
    newest = notices["notices"][0]["id"]
    assert core.call("talk", "POST", "/notices/read", 200, {"through": newest}) == {"unread": 0}
    core.call("talk", "POST", "/notices/read", 404, {"through": str(uuid.uuid4())})
    assert all(notice["read"] for notice in core.call("talk", "GET", "/notices", 200)["notices"])

    for spec, route in (("talk", "/talk/search"), ("goals", "/goals/search")):
        assert core.call(spec, "POST", route, 200, {"query": "CONTRACT reads"})["matches"]
        assert core.call(spec, "POST", route, 200, {"query": "is nowhere"})["matches"] == []
        core.call(spec, "POST", route, 400, {"query": " "})

    newest = core.call("permissions", "GET", "/decisions", 200, query="?kind=approval_answer&limit=1")["decisions"][0]
    assert (newest["choice"], newest["evidence"]) == ("reject", {"card": card["id"]})
    one = core.call("permissions", "GET", "/decisions/{id}", 200, id=str(newest["id"]))
    assert one == {**newest, "label": card["title"]}
    core.call("permissions", "GET", "/decisions", 400, query="?kind=unknown")
    core.call("permissions", "GET", "/decisions/{id}", 404, id="999999")


def test_the_settings_match_the_contract(core: Core) -> None:
    def change(method: str, route: str, status: int, body: object = None, held: str | None = None) -> Any:
        core.call("platform", "GET", "/settings", 200)
        headers = {"If-Match": held or core.etag, "Content-Type": "application/merge-patch+json"}
        return core.call("platform", method, route, status, body, headers=headers)

    first = core.call("platform", "GET", "/settings", 200)
    core.call("platform", "GET", "/settings", 304, headers={"If-None-Match": core.etag})
    old = core.etag
    wanted = {"channels": {"mail": True}, "worker": {"default_runner": "claude"}}
    written = change("PATCH", "/settings", 200, wanted)
    assert {line["path"] for line in written["changes"]} == {"channels.mail", "worker.default_runner"}
    after = core.call("platform", "GET", "/settings", 200)
    assert (after["settings"], after["revision"]) == (wanted, written["revision"])
    change("PATCH", "/settings", 400, [])
    change("PATCH", "/settings", 422, {"day_start_hour": 24})
    change("PATCH", "/settings", 412, {"day_start_hour": 4}, old)
    assert core.etag not in ("", old)
    core.call("platform", "PATCH", "/settings", 428, {"day_start_hour": 4})

    change("POST", "/settings/rollback", 412, held=old)
    core.call("platform", "POST", "/settings/rollback", 428)
    back = change("POST", "/settings/rollback", 200)["revision"]["id"]
    assert core.call("platform", "GET", "/settings", 200)["settings"] == first["settings"]
    lines = core.call("platform", "GET", "/settings/history", 200, query="?limit=1")["revisions"]
    assert [line["rev"] for line in lines] == [back]
    core.call("platform", "GET", "/settings/history", 400, query="?limit=0")
    one = core.call("platform", "GET", "/settings/history/{rev}", 200, rev=written["revision"]["id"])
    assert one["settings"] == wanted
    core.call("platform", "GET", "/settings/history/{rev}", 404, rev="r999")


def test_the_acts_on_goals_and_to_dos_match_the_contract(core: Core) -> None:
    item = "/goals/items/{id}"

    def act(name: str, status: int, of: str, body: object = None) -> dict:
        return core.call("goals", "POST", f"{item}/{name}", status, body, id=of)

    # The demo cannot verify an empty report, so the goal waits for the person.
    core.talk("work on the marks")
    offer = core.worker.take()
    goal = core.items("?kind=goal")[0]["id"]
    act("done", 409, goal)
    core.worker.end(offer, " ")
    until = time.monotonic() + 20
    while core.call("goals", "GET", item, 200, id=goal)["state"] != "stuck":
        assert time.monotonic() < until, "the goal did not wait for the person"
        time.sleep(0.02)

    assert act("title", 200, goal, {"title": "Marks"})["title"] == "Marks"
    act("title", 400, goal, {"title": ""})
    assert act("area", 200, goal, {"area": "work"})["goal"]["area"] == "work"
    act("area", 400, goal, {"area": "a/b"})
    act("undo", 409, goal)
    assert act("done", 200, goal)["state"] == "done"
    act("area", 409, goal, {"area": "home"})
    act("seen", 200, goal)
    act("reopen", 409, goal)
    assert act("undo", 200, goal)["state"] == "stuck"

    def add(status: int, **fields: object) -> dict:
        return core.call("goals", "POST", "/goals/items", status, {"text": "buy milk", "due": "2027-01-02", **fields})

    plain = add(201)["id"]
    source = {"once_key": "forge/7", "external_ref": "forge#7", "milestone": "first", "labels": ["bug"]}
    imported = add(201, **source, external_revision=1, external_state="open")
    assert add(200, **source, external_revision=1, external_state="closed") == imported
    assert add(200, **source, external_revision=2, external_state="closed")["state"] == "done"
    add(400, due="tomorrow")
    add(404, agent="nobody")
    act("hold", 409, plain, {"hold": True})
    act("hold", 400, plain, {"hold": "yes"})
    act("reopen", 409, plain)
    core.call("goals", "POST", "/goals/items/check", 409, {"items": [plain]})
    core.call("goals", "POST", "/goals/items/check", 400, {"items": []})
    act("answer", 400, plain, {"rest": "as_recommended"})
    assert act("answer", 200, plain, {"text": ""})["items"][0]["state"] == "done"
    assert act("reopen", 200, plain)["state"] == "not_started"
    act("answer", 200, plain, {"text": "two of them"})
    assert core.call("goals", "POST", "/goals/search", 200, {"query": "buy milk"})["matches"][0]["kind"] == "todo"

    nowhere = str(uuid.uuid4())
    for name, body in (("title", {"title": "x"}), ("area", {"area": "x"}), ("hold", {"hold": True})):
        act(name, 404, nowhere, body)
    for name in ("done", "undo", "seen", "reopen"):
        act(name, 404, nowhere)


def test_changes_match_the_contract(core: Core) -> None:
    start = core.first_change()
    core.talk("news")
    assert core.first_change(f"&since={start['cursor']}")["events"]
    assert core.first_change("&since=unknown")["resync"] is True


def test_the_comparison_catches_a_renamed_missing_or_wrong_field(core: Core) -> None:
    goals = SPECS["goals"]
    schema = goals["components"]["schemas"]["Item"]
    core.talk("send check")
    item = core.items("?kind=goal")[0]
    assert mismatch(goals, schema, item) is None
    renamed = {("name" if key == "title" else key): value for key, value in item.items()}
    missing = {key: value for key, value in item.items() if key != "title"}
    for broken in (renamed, missing, {**item, "extra": 1}, {**item, "since": "now"}, {**item, "state": "new"}):
        assert mismatch(goals, schema, broken)

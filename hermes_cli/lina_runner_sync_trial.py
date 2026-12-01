"""The hub trial of a new runner version (lina#238): one real request through the new binary, answered ``OK``.

A pin's ``trial`` is either ``{"argv": [...]}`` (a one-shot call; ``{prompt}`` and ``{dir}``, an empty temporary
folder that is also its working directory, are filled in) or ``{"acp": [...]}`` (the runner started as an ACP agent
and asked once over stdio). An argv trial that names ``model`` also passes ``--model`` and reads that model back
from the stream-json ``init`` event. The runner's output is never kept beyond
the one line that says why a trial failed, and no environment value is printed.
"""

from __future__ import annotations

import json
import queue
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Callable

from hermes_cli import lina_runners

PROMPT = "Reply with exactly OK and nothing else."
TIMEOUT_S = 300.0


def said_ok(text: str) -> bool:
    return any(line.strip() == "OK" for line in (text or "").splitlines())


def _one_line(text: str) -> str:
    lines = [line.strip() for line in (text or "").splitlines() if line.strip()]
    return (lines[-1] if lines else "no output")[:160]


def _argv_trial(entry: list[str], spec: dict, env: dict, folder: Path, run) -> tuple[bool, str]:
    argv = [*entry, *(str(part).format(prompt=PROMPT, dir=folder) for part in spec["argv"])]
    model = spec.get("model")
    if model:
        argv += ["--model", model, "--output-format", "stream-json"]
    try:
        done = run(argv, env=env, cwd=str(folder), stdin=subprocess.DEVNULL, capture_output=True, text=True,
                   encoding="utf-8", errors="replace", timeout=float(spec.get("timeout", TIMEOUT_S)), check=False)
    except subprocess.TimeoutExpired as exc:
        waited = spec.get("timeout", TIMEOUT_S)
        if said_ok(exc.stdout.decode("utf-8", "replace") if isinstance(exc.stdout, bytes) else exc.stdout or ""):
            return False, f"answered OK but did not exit in {waited}s"  # the call worked; the process stayed up
        return False, f"no answer in {waited}s"
    except OSError as exc:
        return False, f"could not start: {exc}"
    if done.returncode != 0:
        return False, f"exit {done.returncode}: {_one_line(done.stderr or done.stdout)}"
    if not model:
        return (True, "answered OK") if said_ok(done.stdout) else \
            (False, f"did not answer OK: {_one_line(done.stdout)}")
    try:
        messages = [json.loads(line) for line in done.stdout.splitlines() if line.strip()]
    except ValueError:
        return False, f"invalid stream JSON: {_one_line(done.stdout)}"
    init = next((message for message in messages if message.get("event") == "init"), {})
    used = (init.get("init") or {}).get("model")
    if used != model:
        return False, f"used model {used or 'unknown'}, asked for {model}"
    result = next((message for message in messages if message.get("event") == "result"), {})
    response = (result.get("result") or {}).get("response") or ""
    return (True, "answered OK") if said_ok(response) else (False, f"did not answer OK: {_one_line(response)}")


def _acp_trial(entry: list[str], spec: dict, env: dict, folder: Path, popen) -> tuple[bool, str]:
    """initialize, session/new, one session/prompt; the agent's message chunks are the answer."""
    timeout = float(spec.get("timeout", TIMEOUT_S))
    try:
        proc = popen([*entry, *spec["acp"]], env=env, cwd=str(folder), stdin=subprocess.PIPE,
                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except OSError as exc:
        return False, f"could not start: {exc}"
    lines: queue.Queue = queue.Queue()
    def pump() -> None:
        for raw in proc.stdout:
            lines.put(raw)
        lines.put(None)

    from agent.memory_provider import spawn_context_thread
    spawn_context_thread(pump, name="lina-runner-trial-acp").start()
    deadline = time.monotonic() + timeout

    def send(message: dict) -> None:
        proc.stdin.write((json.dumps(message) + "\n").encode())
        proc.stdin.flush()

    def answer(request_id: int, chunks: list[str]) -> dict:
        while True:
            try:
                raw = lines.get(timeout=max(0.0, deadline - time.monotonic()))
            except queue.Empty as exc:
                raise TimeoutError from exc
            if raw is None:
                raise EOFError
            try:
                message = json.loads(raw)
            except ValueError:
                continue
            if message.get("id") == request_id and "method" not in message:
                if "error" in message:
                    raise RuntimeError(str(message["error"].get("message") or message["error"])[:160])
                return message.get("result") or {}
            if message.get("method") == "session/request_permission" and "id" in message:
                send({"jsonrpc": "2.0", "id": message["id"], "result": {"outcome": {"outcome": "cancelled"}}})
            update = (message.get("params") or {}).get("update") or {}
            if message.get("method") == "session/update" and update.get("sessionUpdate") == "agent_message_chunk":
                chunks.append(str((update.get("content") or {}).get("text") or ""))

    chunks: list[str] = []
    try:
        send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
              "params": {"protocolVersion": 1, "clientCapabilities": {}}})
        answer(1, chunks)
        send({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": str(folder), "mcpServers": []}})
        session = answer(2, chunks).get("sessionId")
        send({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
              "params": {"sessionId": session, "prompt": [{"type": "text", "text": PROMPT}]}})
        answer(3, chunks)
    except TimeoutError:
        return False, f"no ACP answer in {timeout:g}s"
    except (EOFError, BrokenPipeError):
        return False, "the ACP agent ended before it answered"
    except RuntimeError as exc:
        return False, f"ACP error: {exc}"
    finally:
        proc.kill()
        proc.wait()
    text = "".join(chunks)
    return (True, "answered OK") if said_ok(text) else (False, f"did not answer OK: {_one_line(text)}")


def trial(root: Path, runner: lina_runners.RunnerPin, version: str, *,
          run: Callable[..., subprocess.CompletedProcess] = subprocess.run, popen=subprocess.Popen,
          clock: Callable[[], float] = time.time) -> tuple[bool, str]:
    spec = runner.trial
    if not spec:
        return False, "no trial in the pin"
    entry = lina_runners.command(root, runner, version)
    env = lina_runners.run_env(root, runner)
    with tempfile.TemporaryDirectory(prefix=f"lina-trial-{runner.name}-") as folder:
        if "acp" in spec:
            ok, why = _acp_trial(entry, spec, env, Path(folder), popen)
        else:
            ok, why = _argv_trial(entry, spec, env, Path(folder), run)
    return ok, why

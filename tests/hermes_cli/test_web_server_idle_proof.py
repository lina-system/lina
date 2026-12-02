"""A Desktop-pooled ``hermes serve`` child must PROVE it is idle before the Desktop may retire it
for a foreground open (supersedes #104871, whose idle signal was renderer bookkeeping).

Occupied is not busy: the renderer keeps every pinned tile's backend keepalive-fresh forever, so
the Desktop needs the backend's own ledgers — running sessions, running cron jobs (the desktop
child runs the in-process ticker), and prompts waiting on a human. Anything unreadable is
``None`` and the caller treats it as busy.
"""

import threading


from hermes_cli.web_server_idle_proof import idle_proof, pending_human_input


def test_idle_proof_is_true_only_when_every_ledger_is_provably_empty():
    assert idle_proof(turn_probe=lambda: False, input_probe=lambda: 0) == {"idle": True, "reason": None}
    assert idle_proof(turn_probe=lambda: True, input_probe=lambda: 0) == {
        "idle": False, "reason": "turn_in_flight", "detail": None}
    assert idle_proof(turn_probe=lambda: "session:abc", input_probe=lambda: 0)["detail"] == "session:abc"
    assert idle_proof(turn_probe=lambda: False, input_probe=lambda: 1) == {
        "idle": False, "reason": "awaiting_human_input"}
    # Fail closed: an indeterminate probe is never reported as idle.
    assert idle_proof(turn_probe=lambda: None, input_probe=lambda: 0)["idle"] is None
    assert idle_proof(turn_probe=lambda: False, input_probe=lambda: None)["idle"] is None


def test_idle_proof_reads_the_real_cron_and_human_input_ledgers():
    """The probe must see a running cron job (invisible to the renderer) and a pending approval
    or open clarify request in the live process ledgers, not a renderer-published flag."""
    from cron import scheduler
    from tools import approval
    from tui_gateway import server_requests

    assert idle_proof()["idle"] is True

    with scheduler._running_lock:
        scheduler._running_job_ids.add(scheduler._inflight_key("idle-proof-live-job"))
    try:
        # The busy verdict names the ledger and the job, so a backend that will not retire is diagnosable.
        assert idle_proof() == {"idle": False, "reason": "turn_in_flight", "detail": "cron:idle-proof-live-job"}
    finally:
        with scheduler._running_lock:
            scheduler._running_job_ids.discard(scheduler._inflight_key("idle-proof-live-job"))

    from tools.approval_gateway_wait import _ApprovalEntry

    entry = _ApprovalEntry({"request_id": "idle-proof-approval"})
    with approval._lock:
        approval._gateway_queues.setdefault("idle-proof-session", []).append(entry)
    try:
        assert pending_human_input() == 1
        assert idle_proof() == {"idle": False, "reason": "awaiting_human_input"}
    finally:
        with approval._lock:
            approval._gateway_queues.pop("idle-proof-session", None)

    req = server_requests.ServerRequest("sid-idle-proof", "clarify", {})
    with server_requests._lock:
        server_requests._open[req.id] = req
    try:
        assert idle_proof()["idle"] is False
    finally:
        with server_requests._lock:
            server_requests._open.pop(req.id, None)

    assert idle_proof()["idle"] is True


def test_queued_prompts_and_unwinding_workers_are_not_idle(monkeypatch):
    from tui_gateway import server

    session = {"running": False, "history_lock": threading.RLock()}
    monkeypatch.setitem(server._sessions, "queued-retirement", session)
    server._enqueue_prompt(session, "accepted follow-up", None)
    assert idle_proof()["idle"] is False
    session.pop("queued_prompt")
    release = threading.Event()
    thread = threading.Thread(target=lambda: release.wait(10), daemon=True)
    session["_run_thread"] = thread
    thread.start()
    try:
        assert idle_proof()["idle"] is False
    finally:
        release.set()
        thread.join(10)
    assert idle_proof()["idle"] is True


# ---------------------------------------------------------------------------
# Live children: three real desktop-shaped ``serve`` processes, one held busy
# ---------------------------------------------------------------------------


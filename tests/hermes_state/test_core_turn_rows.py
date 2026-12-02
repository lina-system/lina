"""lina#1114: rows of a Rust core turn are placed by their turn, not by a state.db, so the state.db paths
(the text gc, a profile rename) leave them alone."""

import uuid

from hermes_state_store import MIN_COLLECT_DAYS, MessageStore, move_agent_rows

_AGED = "now() - interval '40 days'"


def _row(sql, agent, uid, turn=(None, None)):
    conversation, turn_id = turn
    sql("INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id, role, speaker,"
        " scope, content, content_sha256, ts, observed_at)"
        f" VALUES (%s, 'agent', %s, %s, %s, %s, 'user', 'owner', 'agent', %s,"
        f" encode(sha256(convert_to(%s, 'UTF8')), 'hex'), {_AGED}, {_AGED})",
        (uid, agent, conversation, conversation, turn_id, uid, uid))


def _core_turn(sql, agent):
    conversation, turn = str(uuid.uuid4()), str(uuid.uuid4())
    sql("INSERT INTO memory.agents (agent_id) VALUES (%s)", (agent,))
    sql("INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)"
        " VALUES (%s, %s, 'app', 'You are Alpha, a LINA agent.')", (conversation, agent))
    sql("INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)"
        " VALUES (%s, %s, %s, 'complete', 'test-model', 'medium')", (turn, agent, conversation))
    return conversation, turn


def test_collection_keeps_a_core_turn_row_no_state_db_points_at(memory_store_sql):
    _row(memory_store_sql, "alpha", "agent:alpha:core", _core_turn(memory_store_sql, "alpha"))
    _row(memory_store_sql, "alpha", "agent:alpha:unheld")
    store = MessageStore("alpha")
    try:
        assert store.collect_unreferenced(lambda _uids: set(), older_than_days=30) == 1
    finally:
        store.close()
    assert memory_store_sql("SELECT uid FROM memory.messages") == [("agent:alpha:core",)]


def test_a_rename_moves_the_state_db_rows_and_leaves_the_core_turn_rows(memory_store_sql):
    _row(memory_store_sql, "alpha", "agent:alpha:core", _core_turn(memory_store_sql, "alpha"))
    _row(memory_store_sql, "alpha", "agent:alpha:plain")

    assert move_agent_rows("alpha", "beta") == ["agent:beta:plain"]
    assert memory_store_sql("SELECT uid, agent_id FROM memory.messages ORDER BY uid") == [
        ("agent:alpha:core", "alpha"), ("agent:beta:plain", "beta")]


def test_a_pointing_message_of_the_core_is_neither_collected_nor_moved(memory_store_sql):
    """lina#1364: a pointing message has no turn and no state.db row, so its source keeps the state.db paths off it."""
    uid, conversation = f"core:alpha:{uuid.uuid4().hex}", str(uuid.uuid4())
    memory_store_sql(
        "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, role, scope, content,"
        " content_sha256, ts, observed_at, native)"
        " VALUES (%s, 'core', 'alpha', %s, %s, 'assistant', 'agent', 'Read the report.',"
        f" encode(sha256(convert_to('Read the report.', 'UTF8')), 'hex'), {_AGED}, {_AGED},"
        """ '{"ref": {"kind": "report", "id": "rep_0123456789ab"}}')""",
        (uid, conversation, conversation))
    store = MessageStore("alpha")
    try:
        assert store.collect_unreferenced(lambda _uids: set(), older_than_days=MIN_COLLECT_DAYS) == 0
    finally:
        store.close()

    move_agent_rows("alpha", "beta")
    assert memory_store_sql("SELECT uid, agent_id FROM memory.messages") == [(uid, "alpha")]

"""Characterize standalone store initialization before removing duplicate origin DDL."""

import hashlib
import json
import sqlite3

import pytest

from hermes_lcm import db_bootstrap
from hermes_lcm.store import MessageStore

SHAPES = ("no-origin", "no-source", "column", "nullable", "indexed")
# Hashes cover every sqlite_master SQL definition, including unrelated schema objects.
# Captured on the pre-refactor tree, with the same assertions and fixtures below.
# S0 DECLARE: regenerated for two nullable sender TEXT columns, schema_version still 5.
SCHEMA_HASHES = {
    "no-origin": "7c713ed3172754452fea7db661980ecf2ae50d7ed74f44ec7277ecc3dcf3fa36",
    "no-source": "b404228fe3f62e0041044f5f86a95a5755164859f28fa1760ccc5c6d0d77a038",
    "column": "3f636eca7f43e14dbf1f02448cc1235b8baf1ca02c45fcbdc2697ed120982501",
    "nullable": "201149f63107323c870dbb84e0e548b24a5c7b198896d2ebea7b25d1cce5de28",
    "indexed": "3f636eca7f43e14dbf1f02448cc1235b8baf1ca02c45fcbdc2697ed120982501",
    "fresh": "60f0c61283050a49c4e26b5729dc6618dcaa72e461337a20d73a75f74977d4da",
}


def _seed(path, shape, version):
    with sqlite3.connect(path) as conn:
        source = "" if shape == "no-source" else "source TEXT DEFAULT '',"
        origin = {
            "no-origin": "", "no-source": "",
            "nullable": "conversation_id TEXT,",
        }.get(shape, "conversation_id TEXT DEFAULT '',")
        conn.executescript(f"""
            CREATE TABLE messages (
                store_id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, {source} {origin}
                role TEXT NOT NULL, content TEXT, tool_call_id TEXT, tool_calls TEXT,
                tool_name TEXT, timestamp REAL NOT NULL,
                token_estimate INTEGER DEFAULT 0, pinned INTEGER DEFAULT 0
            );
            CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT);
            PRAGMA user_version = 37;
        """)
        conn.execute("INSERT INTO metadata VALUES ('schema_version', ?)", (str(version),))
        rows = [
            (7, "s1", "user", "Keep this context.", None, None, None, 10.0, 5, 1),
            (9, "s1", "assistant", "", None,
             '[{"id":"call","type":"function","function":{"name":"tool","arguments":"{}"}}]',
             None, 11.0, 4, 0),
            (12, "s1", "tool", "Synthetic result", "call", None, "tool", 12.0, 3, 0),
            (20, "s2", "user", "Separate conversation", None, None, None, 13.0, 2, 0),
        ]
        conn.executemany(
            "INSERT INTO messages (store_id, session_id, role, content, tool_call_id, "
            "tool_calls, tool_name, timestamp, token_estimate, pinned) VALUES (?,?,?,?,?,?,?,?,?,?)", rows)
        if source:
            conn.execute("UPDATE messages SET source = 'cli' WHERE store_id = 7")
        if origin:
            conn.execute("UPDATE messages SET conversation_id = 'conv-1' WHERE session_id = 's1'")
        if shape == "indexed":
            conn.execute("CREATE INDEX idx_msg_conversation_session ON messages(conversation_id, session_id, store_id)")


def _snapshot(conn):
    schema = conn.execute(
        "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name").fetchall()
    columns = [row[1] for row in conn.execute("PRAGMA table_info(messages)")]
    rows = ([dict(zip(columns, row)) for row in conn.execute("SELECT * FROM messages ORDER BY store_id")]
            if columns else [])
    version = conn.execute("PRAGMA user_version").fetchone()[0]
    return schema, rows, version


def _open_and_check(path, monkeypatch):
    with sqlite3.connect(path) as conn:
        before = _snapshot(conn)
    # Derived stem backfill is asynchronous and unrelated to origin migration.
    monkeypatch.setattr(db_bootstrap, "dispatch_background_stem_backfill", lambda *args: None)
    original = db_bootstrap.ensure_message_origin_columns
    calls = []

    def observed(conn):
        original(conn)
        assert "conversation_id" in {row[1] for row in conn.execute("PRAGMA table_info(messages)")}
        assert [row[2] for row in conn.execute("PRAGMA index_info(idx_msg_conversation_session)")] == [
            "conversation_id", "session_id", "store_id"]
        calls.append(conn.in_transaction)

    monkeypatch.setattr(db_bootstrap, "ensure_message_origin_columns", observed)
    first = None
    for _ in range(2):
        store = MessageStore(path)
        try:
            conn = store.connection
            after = _snapshot(conn)
            assert after[2] == before[2]
            assert len(after[1]) == len(before[1])
            for old, new in zip(before[1], after[1]):
                assert all(new[key] == value for key, value in old.items())
                assert new["conversation_id"] == old.get("conversation_id", "")
                assert new["source"] == old.get("source", "")
                assert new["ingested_at"] == old.get("ingested_at", old["timestamp"])
                assert new["observed_at"] == old.get("observed_at")
                assert new["observed_at_source"] == old.get("observed_at_source")
            assert conn.execute("SELECT value FROM metadata WHERE key='schema_version'").fetchone() == ("5",)
            assert conn.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert not conn.in_transaction
            if first is not None:
                assert after == first
            first = after
        finally:
            store.close()
    assert len(calls) == 2, "bootstrap must migrate origin on each standalone store open"
    return hashlib.sha256(json.dumps(first[0]).encode()).hexdigest()


@pytest.mark.parametrize("version", [0, 5])
@pytest.mark.parametrize("shape", SHAPES)
def test_legacy_origin_schema_and_rows(tmp_path, monkeypatch, shape, version):
    path = tmp_path / "lcm.db"
    _seed(path, shape, version)
    assert _open_and_check(path, monkeypatch) == SCHEMA_HASHES[shape]


def test_fresh_origin_schema(tmp_path, monkeypatch):
    assert _open_and_check(tmp_path / "fresh.db", monkeypatch) == SCHEMA_HASHES["fresh"]

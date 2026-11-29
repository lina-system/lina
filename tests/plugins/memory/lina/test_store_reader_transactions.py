"""PostgreSQL transaction boundaries of the persistent store reader (#944)."""

from __future__ import annotations

import json
import os
import subprocess
from collections.abc import Iterator

import psycopg
import pytest
from psycopg.conninfo import make_conninfo

from plugins.memory.lina.store_reader import resolve_binary
from tests._fixtures.memory_store import PROCESS_STORE


@pytest.fixture
def observer() -> Iterator[psycopg.Connection]:
    with psycopg.connect(PROCESS_STORE.superuser_dsn(), autocommit=True) as db:
        db.execute("CREATE SCHEMA reader_probe")
        try:
            db.execute("GRANT USAGE ON SCHEMA reader_probe TO lina_app")
            yield db
        finally:
            db.execute("DROP SCHEMA reader_probe CASCADE")


def _search(dsn: str, *agents: str) -> list[list[list]]:
    binary = resolve_binary()
    if binary is None:
        pytest.skip("requires the Rust store reader")
    requests = (
        {"agent_id": agent, "query": "needle", "sources": ["agent"], "limit": 1}
        for agent in agents
    )
    result = subprocess.run(
        [binary, "serve"], input="".join(json.dumps(request) + "\n" for request in requests),
        env={**os.environ, "LINA_STORE_DSN": dsn}, capture_output=True, text=True, timeout=15,
        check=True,
    )
    return [json.loads(line) for line in result.stdout.splitlines()]


def test_agent_setting_is_restored_before_next_request(observer: psycopg.Connection) -> None:
    # Observe the incoming setting before the reader overwrites it. Only the test
    # connection opts into the observer; PostgreSQL applies the original arguments.
    observer.execute("""
        CREATE FUNCTION reader_probe.set_config(text, text, boolean) RETURNS text
        LANGUAGE plpgsql AS $$
        DECLARE previous text := current_setting($1, true);
                applied text;
        BEGIN
            applied := pg_catalog.set_config($1, $2, $3);
            PERFORM pg_notify('reader_identity', json_build_array(
                pg_backend_pid(), txid_current(), previous, current_setting($1)
            )::text);
            RETURN applied;
        END $$;
        LISTEN reader_identity;
    """)
    dsn = make_conninfo(
        PROCESS_STORE.app_dsn(), options="-c search_path=reader_probe,pg_catalog -c lina.agent_id=idle",
    )
    assert _search(dsn, "first-agent", "second-agent") == [[], []]
    observations = [
        json.loads(event.payload) for event in observer.notifies(timeout=5, stop_after=2)
    ]
    assert len(observations) == 2
    first, second = observations
    assert first[0] == second[0], "expected the same PostgreSQL backend"
    assert first[1] != second[1], "expected distinct committed transactions"
    assert [first[2:], second[2:]] == [["idle", "first-agent"], ["idle", "second-agent"]]


def test_reader_transaction_rejects_a_write(observer: psycopg.Connection) -> None:
    # The restrictive policy exposes the fixture row only when its insert
    # actually raises SQLSTATE 25006. Other errors propagate out of the reader.
    observer.execute("""
        CREATE TABLE reader_probe.writes (agent_id text);
        GRANT INSERT ON reader_probe.writes TO lina_app;
        CREATE FUNCTION reader_probe.write_rejected() RETURNS boolean LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO reader_probe.writes VALUES (current_setting('lina.agent_id'));
            RETURN false;
        EXCEPTION WHEN read_only_sql_transaction THEN
            RETURN true;
        END $$;
        CREATE POLICY reader_write_probe ON memory.messages AS RESTRICTIVE FOR SELECT TO lina_app
            USING (reader_probe.write_rejected());
        INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256)
            VALUES ('agent:probe:receipt', 'agent', 'probe', 'user', 'needle', 'synthetic');
    """)
    result = _search(PROCESS_STORE.app_dsn(), "probe")
    assert observer.execute("SELECT agent_id FROM reader_probe.writes").fetchall() == []
    assert [[row[1] for row in rows] for rows in result] == [["agent:probe:receipt"]]

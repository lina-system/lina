"""Observe reader reuse in the OS and simultaneous reads at PostgreSQL."""

import threading
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from pathlib import Path

import psutil
import pytest
from psycopg.conninfo import make_conninfo

import hermes_state_store
from hermes_state_store import MessageStore
from plugins.memory.lina import store_reader
from tests._fixtures.memory_store import _connect
from tests.waiting import wait_until


@pytest.fixture
def readers():
    if store_reader.resolve_binary() is None:
        pytest.skip("requires the Rust store reader")
    with ExitStack() as stack:
        stores = [stack.enter_context(closing(MessageStore("reader", dsn=make_conninfo(
            hermes_state_store.resolve_dsn(), application_name=f"reader-pool-{index}",
        )))) for index in range(2)]
        stack.callback(store_reader.close)
        yield stores


def _read(store):
    return store_reader.search_memory(store, "sample", sources=["agent"], limit=1,
                                      authors=None, speakers=None, session_id="")


def test_alternating_stores_reuse_children_and_workers(readers, record_property):
    parent = psutil.Process()
    binary = Path(store_reader.resolve_binary()).resolve()

    def children():
        return {child.pid for child in parent.children() if Path(child.exe()).resolve() == binary}

    assert not children()
    _read(readers[0])
    first = children()
    assert len(first) == 1
    _read(readers[1])
    both = children()
    assert first < both and len(both) == 2
    threads = {thread.id for thread in parent.threads()}
    # Observe even a worker that starts and exits between live thread snapshots.
    spawned = []
    previous = threading.getprofile()

    def on_start(frame, event, arg):
        if event == "call" and frame.f_code is threading.Thread.run.__code__:
            spawned.append(threading.get_native_id())

    threading.setprofile(on_start)
    try:
        for index in range(100):
            assert _read(readers[index % 2]) == []
            assert children() == both
        assert {thread.id for thread in parent.threads()} == threads
        assert not spawned
    finally:
        threading.setprofile(previous)
    record_property("child_starts_per_dsn", f"{len(first)},{len(both - first)}")
    record_property("threads_started_after_warmup", len(spawned))
    record_property("stable_live_threads", len(threads))


def _reader_children():
    binary = Path(store_reader.resolve_binary()).resolve()
    return {child.pid for child in psutil.Process().children() if Path(child.exe()).resolve() == binary}


def _app_sessions(witness):
    witness.execute("SELECT pg_stat_clear_snapshot()")
    return Counter(row[0] for row in witness.execute(
        "SELECT application_name FROM pg_stat_activity "
        "WHERE datname = current_database() AND application_name LIKE 'reader-pool-%'"
    ))


def test_agents_sharing_a_store_read_concurrently_through_one_child(readers, memory_store_sql):
    agents = {f"reader-pool-{index}": pair for index, pair in enumerate((("a0", "a1"), ("b0", "b1")))}
    for agent in (agent for pair in agents.values() for agent in pair):
        memory_store_sql(
            "INSERT INTO memory.messages (uid, source, agent_id, role, speaker, content, content_sha256)"
            " VALUES (%s, 'agent', %s, 'user', 'owner', 'sample row', 'fixture')", (f"row-{agent}", agent))
    stores = {agent: MessageStore(agent, dsn=make_conninfo(hermes_state_store.resolve_dsn(), application_name=name))
              for name, pair in agents.items() for agent in pair}
    rounds = 50
    start = threading.Barrier(len(stores))

    def reads(store):
        seen = []
        for _ in range(rounds):
            start.wait(timeout=10)
            seen.append([row.uid for row in store_reader.search_memory(
                store, "sample", sources=["agent"], limit=5, authors=None, speakers=None, session_id="")])
        return seen

    with ThreadPoolExecutor(len(stores)) as executor:
        futures = {agent: executor.submit(reads, store) for agent, store in stores.items()}
        results = {agent: future.result(timeout=60) for agent, future in futures.items()}

    assert results == {agent: [[f"row-{agent}"]] * rounds for agent in stores}
    assert len(_reader_children()) == 2
    with _connect(hermes_state_store.resolve_owner_dsn()) as witness:
        assert _app_sessions(witness) == {"reader-pool-0": 1, "reader-pool-1": 1}


def test_closing_one_store_keeps_the_other_stores_child(readers):
    _read(readers[0])
    first = _reader_children()
    _read(readers[1])
    second = _reader_children() - first
    assert len(first) == len(second) == 1

    store_reader.close_store(readers[0])

    assert _reader_children() == second
    with _connect(hermes_state_store.resolve_owner_dsn()) as witness:
        wait_until(lambda: _app_sessions(witness) == {"reader-pool-1": 1},
                   what="only the other store's reader connection remains")


def test_distinct_store_requests_overlap_in_postgres(readers, record_property):
    with ThreadPoolExecutor(2) as executor, _connect(hermes_state_store.resolve_owner_dsn()) as witness:
        with witness.transaction():
            witness.execute("LOCK memory.messages IN ACCESS EXCLUSIVE MODE")
            futures = [executor.submit(_read, store) for store in readers]

            def overlap():
                return witness.execute("""
                    SELECT CASE WHEN count(*) = 2 THEN
                        extract(epoch FROM clock_timestamp() - max(query_start)) * 1000 END
                    FROM pg_stat_activity
                    WHERE datname = current_database() AND application_name IN ('reader-pool-0', 'reader-pool-1')
                        AND state = 'active' AND wait_event_type = 'Lock'
                """).fetchone()[0]

            # Refresh pg_stat_activity's transaction snapshot between observations.
            def observe():
                witness.execute("SELECT pg_stat_clear_snapshot()")
                return overlap()

            elapsed = wait_until(observe, timeout=5, what="both PostgreSQL requests blocked on the fixture lock")
            record_property("concurrent_overlap_ms", float(elapsed))
        assert [future.result() for future in futures] == [[], []]


def test_ninth_store_evicts_the_least_recently_used_connection(readers):
    with ExitStack() as stack, _connect(hermes_state_store.resolve_owner_dsn()) as witness:
        stores = list(readers)
        for index in range(2, 9):
            stores.append(stack.enter_context(closing(MessageStore("reader", dsn=make_conninfo(
                hermes_state_store.resolve_dsn(), application_name=f"reader-pool-{index}",
            )))))
        for store in stores[:8]:
            _read(store)
        _read(stores[0])
        _read(stores[8])

        def sessions():
            return {row[0] for row in witness.execute(
                "SELECT application_name FROM pg_stat_activity "
                "WHERE datname = current_database() AND application_name LIKE 'reader-pool-%'"
            )}

        wanted = {f"reader-pool-{index}" for index in range(9) if index != 1}
        wait_until(lambda: sessions() == wanted, what="only the eight most recently used stores remain")

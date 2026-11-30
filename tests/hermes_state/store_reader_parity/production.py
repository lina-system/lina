"""Production lexical search parity and live backend switchback."""

from __future__ import annotations

import json
from collections.abc import Callable, Sequence
from contextlib import ExitStack, closing
from datetime import UTC, datetime
from hashlib import sha256

import pytest

from hermes_cli.config import save_config
from hermes_state_store import MemoryRow, MessageStore
from plugins.memory.lina import links, search, store_reader
from plugins.memory.lina.identity import IdentityRegistry
from tests._fixtures.memory_store import _connect
from tests.waiting import wait_until

from .fixtures import CASES, ParityStore, SearchCase, check_scores

ROLES = ("bot_a", "bot_b", "bot_a", "missing_owner", "bot_b", "owner")


def _project(hits: Sequence[dict]) -> list[tuple[str, str]]:
    return [(hit["ref"].removeprefix("msg:"), sha256(hit["excerpt"].encode()).hexdigest()) for hit in hits]


def _oracle(store: MessageStore, case: SearchCase, authors: Sequence[str] | None) -> list[tuple[str, str]]:
    # The direct Python reads supply independent per-leg order and content.
    # Apply the public presentation semantics to those inputs, since fusion
    # ranks by provenance and age in addition to the within-leg lexical ranks.
    ranked = []
    for source in case.sources:
        for group in (("owner", "outside"), ("agent", "gateway", "unknown")):
            speakers = [speaker for speaker in group if case.speakers is None or speaker in case.speakers]
            if speakers:
                rows = store.search_memory(case.query, sources=[source], limit=case.limit,
                                           authors=authors, speakers=speakers)
                ranked.append([
                    search.Hit(
                        source=row.source, ref=f"msg:{row.uid}",
                        excerpt=search.excerpt(row.content or "", case.query.split()),
                        time=search.utc_iso(row.at), author=row.speaker_ref or row.author,
                        speaker=row.speaker, grade=row.grade,
                    )
                    for row in rows
                ])
    return _project(search.fuse(ranked, case.limit, datetime.now(UTC)))


def check_production_reader(
    dataset: ParityStore, monkeypatch: pytest.MonkeyPatch, record_property: Callable[[str, str | int], None],
) -> None:
    from psycopg.conninfo import make_conninfo

    client = store_reader._Client()
    tag = "store-reader-parity-production"
    dsn = make_conninfo(dataset.dsn, application_name=tag)
    sessions_sql = "SELECT pid, backend_start FROM pg_stat_activity WHERE application_name = %s"
    original = MessageStore.search_memory
    python_calls = 0
    expect_python = False

    def guarded(
        store: MessageStore, query: str, *, sources: Sequence[str], limit: int = 20,
        authors: Sequence[str] | None = None, speakers: Sequence[str] | None = None,
    ) -> list[MemoryRow]:
        nonlocal python_calls
        python_calls += 1
        if not expect_python:
            raise AssertionError("production Rust request reached the Python lexical reader")
        return original(store, query, sources=sources, limit=limit, authors=authors, speakers=speakers)

    with ExitStack() as stack:
        patch = stack.enter_context(monkeypatch.context())
        patch.setattr(store_reader, "_client", client)
        witness = stack.enter_context(_connect(dataset.dsn))
        stack.callback(client.close)
        registry = stack.enter_context(closing(IdentityRegistry()))
        stores = {role: stack.enter_context(closing(MessageStore(agent, dsn=dsn)))
                  for role, agent in dataset.agents.items()}

        def person_refs(person: str) -> list[str]:
            return links.row_refs(registry.handles(links.person_id(registry, person)))

        readers = {
            role: search.MemorySearch(search.Readers(store=lambda store=store: store, person_refs=person_refs))
            for role, store in stores.items()
        }
        person = dataset.people["owner"]
        expected = {
            (role, case.name): _oracle(store, case, person_refs(person) if case.name == "person-filter" else case.authors)
            for role, store in stores.items() for case in CASES
        }
        for role in stores:
            assert [uid for uid, _ in expected[role, "rank"]] == [
                dataset.documents[f"{role}:{name}"] for name in ("rank_short_new", "rank_digest", "rank_short_old")
            ], (role, "fused recency order")

        def sessions() -> set[tuple[int, datetime]]:
            return set(witness.execute(sessions_sql, (tag,)).fetchall())

        def check(role: str, case: SearchCase, phase: str) -> int:
            before = python_calls
            result = readers[role].search(
                case.query, sources=case.sources, limit=case.limit, speakers=case.speakers,
                senders=case.authors, person=person if case.name == "person-filter" else None,
            )
            label = (phase, role, case.name)
            if expect_python:
                assert python_calls > before, (*label, "Python switch did not reach the direct reader")
            else:
                assert python_calls == before, (*label, "Rust request reached the Python lexical reader")
            assert not result["skipped"], (*label, "lexical source skipped")
            assert _project(result["results"]) == expected[role, case.name], (*label, "ordered UID/excerpt mismatch")
            check_scores(case, result["results"], label)
            return len(result["results"])

        # The oracle has already opened all Python connections. Any new session
        # with this tag must serve production lexical requests.
        python_sessions = sessions()
        patch.setattr(MessageStore, "search_memory", guarded)
        rust_sessions = set()
        counts = {}
        for case in CASES:
            for role in ROLES:
                counts[role, case.name] = check(role, case, "default")
                live = sessions() - python_sessions
                assert len(live) == 1, (role, case.name, "expected one live Rust session")
                if not rust_sessions:
                    rust_sessions = live
                assert live == rust_sessions, (role, case.name, "Rust changed physical PostgreSQL connection")

        focused = next(case for case in CASES if case.name == "visibility")
        save_config({"memory": {"store_reader": "python"}}, strip_defaults=False, merge_existing=True)
        expect_python = True
        check("bot_a", focused, "rust-to-python")
        wait_until(lambda: not (sessions() - python_sessions), what="no Rust database sessions in Python mode")
        save_config({"memory": {"store_reader": "rust"}}, strip_defaults=False, merge_existing=True)
        expect_python = False
        check("bot_a", focused, "python-to-rust")
        restarted = sessions() - python_sessions
        assert len(restarted) == 1 and restarted.isdisjoint(rust_sessions), "expected a fresh Rust database session"
        record_property("production_matrix", json.dumps([
            {"role": role, "case": case, "count": count, "matched": True}
            for (role, case), count in counts.items()
        ]))
        record_property("production_matrix_checks", len(CASES) * len(ROLES))
        record_property("production_rust_sessions", len(rust_sessions))
        record_property("switchback_python_rust_sessions", 0)
        record_property("switchback_fresh_rust_sessions", len(restarted))
        record_property("production_switches", 2)

"""The message store: every message's text lives once in ``memory.messages`` (LINA's Postgres, lina#12).

This module is the only code that runs SQL against ``memory.messages``. A profile's ``state.db`` keeps
the text-free placement of each message (``transcript_rows``: which session holds it, its position,
whether it is live, compacted or rewound) and points at its text by ``text_uid``.

One message is one row. Hermes writes the same message (one ``message_uid``) several times as a
transcript is compacted or handed to a compression child; those copies share one row. A copy whose
text differs (a pruned tool result beside the archived original) is a new version:
``agent:<profile>:<message_uid>`` is the first, ``...#<digest>`` a later one. A row is never changed
after it is written, so a cached row is always current. It is deleted with its session's transcript,
unless a row of another session still points at it.

Connections log in as ``lina_app`` and set ``lina.agent_id`` to the profile, so row-level security
keeps every profile to its own rows.
"""

from __future__ import annotations

import base64
import hashlib
import json
import logging
import os
import threading
from collections import OrderedDict
from collections.abc import Callable, Iterable, Iterator, Sequence
from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Optional

from hermes_state_source_visibility import hidden_message, platform_sql, visible_chunk

logger = logging.getLogger(__name__)

CONTENT_JSON_PREFIX = "\x00json:"
# Text columns of a Hermes message; state.db holds none of them.
TEXT_FIELDS = ("content", "tool_calls", "reasoning", "reasoning_content", "reasoning_details",
               "codex_reasoning_items", "codex_message_items", "api_content")
_NATIVE_TEXT_FIELDS = TEXT_FIELDS[2:]
# Per-message Hermes columns copied into ``native`` when a row is first written (for the other engines;
# Hermes itself reads them from transcript_rows).
NATIVE_META_FIELDS = ("message_uid", "platform_message_id", "finish_reason", "token_count", "effect_disposition",
                      "observed", "_compressed_summary", "absorbed_message_uids", "tool_call_uids", "tool_call_uid")
SOURCE_AGENT = "agent"
# The user row's display-metadata key carrying the gateway's notes on its text (gateway/inbound_notes.py): written
# as the row's parts in memory.message_parts, never into state.db (lina#324).
GATEWAY_NOTES_KEY = "gateway_notes"
# The vec.chunks / vec.embeddings owner of an external message every agent reads (memory.messages NULL agent_id,
# scope 'agents'); not a profile name, so no agent can write it (migration 0009, lina#364).
SHARED_VECTOR_OWNER = "*"
# A filtered nearest-neighbour query on vec.embeddings (owner, kind, model, joins) under its HNSW index: pgvector's
# defaults (ef_search 40, no iterative scan) hand back the 40 nearest rows of the whole table and filter afterwards,
# so a query returned fewer than LIMIT rows, or none, and missed rows an exact scan finds (lina#387; on the #148
# store of 436k vectors, recall@5 against an exact scan 0.875). Iterative scan keeps reading the index until the
# filter lets LIMIT rows through (strict_order: still nearest first), and a wider candidate list brings recall@5 to
# 0.975 at ~20 ms against ~1.6 s for an exact scan. Both are SET LOCAL: they last for the query's transaction only.
HNSW_FILTERED_SEARCH = ("SET LOCAL hnsw.iterative_scan = strict_order", "SET LOCAL hnsw.ef_search = 400")
_CACHE_ROWS = 50_000


class StoreUnavailableError(RuntimeError):
    """The memory store cannot be reached or is not set up."""


@dataclass(frozen=True)
class TextRow:
    """One message's text, in the form Hermes wrote it (content still encoded, JSON columns as text)."""
    uid: str
    values: tuple  # in TEXT_FIELDS order

    def get(self, field: str) -> Any:
        return self.values[TEXT_FIELDS.index(field)]


def _sha256(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "surrogatepass")).hexdigest()


def content_digest(encoded_content: Any) -> Optional[str]:
    """Digest of a message's encoded content, kept in transcript_rows for equality lookups."""
    if encoded_content is None:
        return None
    return _sha256(_tagged(encoded_content)[1] if not isinstance(encoded_content, str) else encoded_content)


def _tagged(value: Any) -> tuple[str, str]:
    """A value Postgres can hold in a jsonb string: (kind, text). Text with NUL or lone surrogates goes base64."""
    if isinstance(value, bytes):
        return "b", base64.b64encode(value).decode("ascii")
    if isinstance(value, bool) or not isinstance(value, (str, int, float)):
        return "j", json.dumps(value)
    if isinstance(value, (int, float)):
        return ("i" if isinstance(value, int) else "f"), repr(value)
    try:
        value.encode("utf-8")
    except UnicodeEncodeError:
        return "u", base64.b64encode(value.encode("utf-8", "surrogatepass")).decode("ascii")
    if "\x00" in value:
        return "u", base64.b64encode(value.encode("utf-8")).decode("ascii")
    return "s", value


def _untagged(kind: str, text: str) -> Any:
    if kind == "s":
        return text
    if kind == "u":
        return base64.b64decode(text).decode("utf-8", "surrogatepass")
    if kind == "b":
        return base64.b64decode(text)
    if kind == "i":
        return int(text)
    if kind == "f":
        return float(text)
    return json.loads(text)


def _pg_text(text: str) -> str:
    """*text* as Postgres text: no NUL, lone surrogates replaced (the exact value stays in ``native``)."""
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        text = text.encode("utf-8", "replace").decode("utf-8")
    return text.replace("\x00", "")


def _plain_text(content: Any) -> Optional[str]:
    """The searchable text of an encoded content value (the text parts of multimodal content)."""
    if content is None or isinstance(content, bytes):
        return None
    if isinstance(content, str) and content.startswith(CONTENT_JSON_PREFIX):
        try:
            parts = json.loads(content[len(CONTENT_JSON_PREFIX):])
        except ValueError:
            return _pg_text(content)
        if isinstance(parts, str):
            return _pg_text(parts)
        texts = []
        for part in parts if isinstance(parts, list) else [parts]:
            if isinstance(part, dict) and isinstance(part.get("text"), str):
                texts.append(part["text"])
            elif isinstance(part, str):
                texts.append(part)
        return _pg_text("\n".join(texts))
    return _pg_text(content if isinstance(content, str) else str(content))


def _masked_numbers(value: Any) -> tuple[Any, int]:
    """*value* (one text column, or a row's columns in ``TEXT_FIELDS`` order) with its ID and account numbers masked,
    and the count. JSON-backed text (``CONTENT_JSON_PREFIX`` content, tool calls, reasoning items) is masked by its
    decoded strings and serialized again, so the stored JSON keeps its shape and still parses."""
    import hermes_state_personal_numbers as personal_numbers
    if isinstance(value, tuple):
        items = [_masked_numbers(item) for item in value]
        return tuple(item for item, _ in items), sum(count for _, count in items)
    if isinstance(value, str) and value.startswith(CONTENT_JSON_PREFIX):
        masked, count = personal_numbers.mask_json(value[len(CONTENT_JSON_PREFIX):])
        return CONTENT_JSON_PREFIX + masked, count
    return personal_numbers.mask_value(value)


def payload_digest(values: Sequence[Any]) -> str:
    """Identity of one text version: every text column, exactly as Hermes wrote it."""
    return _sha256(json.dumps([None if v is None else _tagged(v) for v in values], separators=(",", ":")))


def _row_payload_digest(row: dict[str, Any]) -> str:
    """The payload digest of an exported row, recomputed from its content and native columns."""
    return payload_digest(_values_from_row(row.get("content"), row.get("native") or {}))


def check_text_row(row: Any) -> Optional[str]:
    """Why an exported text row is damaged, or None: its content must match content_sha256 (the plain-content
    column) and its whole payload its payload_sha256 (the row's identity)."""
    if not isinstance(row, dict):
        return "not a row"
    if _sha256(row.get("content") or "") != row.get("content_sha256"):
        return "its content does not match its content_sha256"
    claimed = row.get("payload_sha256") or (row.get("native") or {}).get("payload_sha256")
    if claimed != _row_payload_digest(row):
        return "its payload does not match its payload_sha256"
    return None


def _native(values: Sequence[Any], meta: dict[str, Any], digest: str) -> dict[str, Any]:
    native: dict[str, Any] = {"payload_sha256": digest}
    content = values[0]
    if content is not None and not (isinstance(content, str) and _tagged(content)[0] == "s"
                                    and not content.startswith(CONTENT_JSON_PREFIX)):
        native["content_raw"] = list(_tagged(content))
    if values[1] is not None:
        native["tool_calls_raw"] = list(_tagged(values[1]))
    for field, value in zip(_NATIVE_TEXT_FIELDS, values[2:]):
        if value is not None:
            native[field] = list(_tagged(value))
    for field in NATIVE_META_FIELDS:
        if meta.get(field) not in (None, 0, False, ""):
            native[field] = meta[field]
    return native


def _values_from_row(content: Optional[str], native: dict[str, Any]) -> tuple:
    raw = native.get("content_raw")
    values = [_untagged(*raw) if raw else content]
    tool_calls = native.get("tool_calls_raw")
    values.append(_untagged(*tool_calls) if tool_calls else None)
    for field in _NATIVE_TEXT_FIELDS:
        stored = native.get(field)
        values.append(_untagged(*stored) if stored else None)
    return tuple(values)


def _jsonb_tool_calls(raw: Any) -> Optional[str]:
    if not isinstance(raw, str):
        return None
    try:
        parsed = json.loads(raw)
    except ValueError:
        return None
    text = json.dumps(parsed, ensure_ascii=False)
    try:
        text.encode("utf-8")  # a lone surrogate cannot go into jsonb; the exact text stays in native
    except UnicodeEncodeError:
        return None
    return None if "\x00" in text or "\\u0000" in text else text


def resolve_dsn() -> str:
    """``LINA_STORE_DSN`` (a secret: it carries the password) when set, else the store LINA installed."""
    explicit = os.environ.get("LINA_STORE_DSN", "").strip()
    if explicit:
        return explicit
    from hermes_cli.store import read_env, store_dir
    values = read_env(store_dir() / "store.env")
    password = values.get("LINA_APP_PASSWORD")
    if not password:
        raise StoreUnavailableError(
            "the memory store is not set up (no store.env with LINA_APP_PASSWORD); run `lina store install`")
    from psycopg.conninfo import make_conninfo
    return make_conninfo(host="127.0.0.1", port=values.get("LINA_STORE_PORT", "54320"), dbname="lina",
                         user="lina_app", password=password, connect_timeout="10")


def resolve_owner_dsn() -> str:
    """The store owner's DSN (role ``lina``, password ``LINA_STORE_PASSWORD`` in store.env): the one role row-level
    security lets move rows from one agent to another."""
    from hermes_cli.store import read_env, store_dir
    values = read_env(store_dir() / "store.env")
    password = values.get("LINA_STORE_PASSWORD")
    if not password:
        raise StoreUnavailableError(
            "the memory store is not set up (no store.env with LINA_STORE_PASSWORD); run `lina store install`")
    from psycopg.conninfo import make_conninfo
    return make_conninfo(host="127.0.0.1", port=values.get("LINA_STORE_PORT", "54320"), dbname="lina",
                         user="lina", password=password, connect_timeout="10")


def _owner_connection():
    import psycopg
    try:
        return psycopg.connect(resolve_owner_dsn())
    except psycopg.OperationalError as exc:
        raise StoreUnavailableError(f"cannot reach the memory store: {exc}".strip()) from exc


def agent_id_for(db_path: Path) -> str:
    """The profile a state.db belongs to, from its path alone: ``<name>`` for ``profiles/<name>/state.db``,
    else ``default``. Never from the process's active profile: one path must name one agent everywhere."""
    home = Path(db_path).resolve().parent
    return home.name if home.parent.name == "profiles" else "default"


class _TextCache:
    """Process-wide cache of text rows by (agent, uid). Rows never change, so entries never go stale."""

    def __init__(self, limit: int = _CACHE_ROWS) -> None:
        self._rows: OrderedDict[tuple[str, str], TextRow] = OrderedDict()
        self._lock = threading.Lock()
        self._limit = limit

    def get(self, agent: str, uid: str) -> Optional[TextRow]:
        with self._lock:
            row = self._rows.get((agent, uid))
            if row is not None:
                self._rows.move_to_end((agent, uid))
            return row

    def put(self, agent: str, row: TextRow) -> None:
        with self._lock:
            self._rows[(agent, row.uid)] = row
            self._rows.move_to_end((agent, row.uid))
            while len(self._rows) > self._limit:
                self._rows.popitem(last=False)

    def drop(self, agent: str, uids: Iterable[str]) -> None:
        with self._lock:
            for uid in uids:
                self._rows.pop((agent, uid), None)

    def clear(self) -> None:
        with self._lock:
            self._rows.clear()


TEXT_CACHE = _TextCache()

# A text row re-used after this long gets its observed_at refreshed; collection keeps rows younger than
# MIN_COLLECT_DAYS whatever it is asked, so a row a writer re-uses without touching is never a candidate.
_TOUCH_AFTER_HOURS = 24
MIN_COLLECT_DAYS = 2.0
DEFAULT_COLLECT_DAYS = 30.0
TEXT_EXPORT_NAME = "memory-messages.jsonl"
_EXPORT_COLUMNS = ("uid", "source", "session_id", "conversation_id", "seq_in_session", "role", "content", "tool_name",
                   "tool_call_id", "tool_calls", "scope", "native", "content_sha256", "speaker", "speaker_ref")


class MessageStore:
    """One profile's view of ``memory.messages``.

    Reads run on an autocommit connection. Writes run inside ``write()``, which the SessionDB opens
    around each state.db write transaction: the Postgres transaction commits right before state.db's,
    and a rollback or retry of the state.db write rolls it back too.
    """

    def __init__(self, agent_id: str, *, dsn: Optional[str] = None) -> None:
        self.agent_id = agent_id
        self._dsn = dsn
        self._read_conn = None
        self._read_lock = threading.RLock()
        self._write_conn = None
        self._write_owner: Optional[int] = None
        self._write_depth = 0
        # Text rows the open write transaction wrote or read: published to TEXT_CACHE once it commits,
        # dropped on rollback (a cached uid whose insert rolled back would make a retry skip the insert).
        self._staged: dict[str, TextRow] = {}
        self._closed = False

    # ── connections ──

    def _connect(self, *, autocommit: bool):
        import psycopg
        dsn = self._dsn or resolve_dsn()
        try:
            conn = psycopg.connect(dsn, autocommit=True)
        except psycopg.OperationalError as exc:
            raise StoreUnavailableError(f"cannot reach the memory store: {exc}".strip()) from exc
        conn.execute("SELECT set_config('lina.agent_id', %s, false)", (self.agent_id,))
        conn.autocommit = autocommit
        return conn

    def _reader(self):
        if self._read_conn is None or self._read_conn.closed:
            self._read_conn = self._connect(autocommit=True)
        return self._read_conn

    @contextmanager
    def _cursor(self) -> Iterator[Any]:
        """The write transaction's cursor on its own thread, else a read cursor."""
        if self._write_conn is not None and self._write_owner == threading.get_ident():
            with self._write_conn.cursor() as cur:
                yield cur
            return
        with self._read_lock:
            conn = self._reader()
            try:
                with conn.cursor() as cur:
                    yield cur
            except Exception:
                if conn.closed or conn.broken:
                    self._read_conn = None
                raise

    @contextmanager
    def write(self) -> Iterator[None]:
        """Bind a Postgres transaction to this thread for the length of one state.db write.

        Nested calls join the outer transaction. The transaction starts on the first statement, so a
        state.db write that touches no message text never talks to Postgres.
        """
        me = threading.get_ident()
        if self._write_owner == me:
            self._write_depth += 1
            try:
                yield
            finally:
                self._write_depth -= 1
            return
        self._write_owner, self._write_depth = me, 1
        self._staged = {}
        try:
            yield
            if self._write_conn is not None and not self._write_conn.closed:
                self._write_conn.commit()
            for row in self._staged.values():
                TEXT_CACHE.put(self.agent_id, row)
        except BaseException:
            if self._write_conn is not None and not self._write_conn.closed:
                try:
                    self._write_conn.rollback()
                except Exception:
                    logger.debug("memory store rollback failed", exc_info=True)
                    self._discard_writer()
            raise
        finally:
            self._staged = {}
            self._write_owner, self._write_depth = None, 0

    def _writer_cursor(self):
        if self._write_owner != threading.get_ident():
            raise RuntimeError("memory store writes run inside MessageStore.write()")
        if self._write_conn is None or self._write_conn.closed or self._write_conn.broken:
            self._write_conn = self._connect(autocommit=False)
        return self._write_conn.cursor()

    def _in_write(self) -> bool:
        return self._write_owner == threading.get_ident()

    def _cached(self, uid: str) -> Optional[TextRow]:
        """A text row this process knows is committed, or that this thread's open write transaction holds."""
        if self._in_write() and uid in self._staged:
            return self._staged[uid]
        return TEXT_CACHE.get(self.agent_id, uid)

    def _remember(self, row: TextRow) -> None:
        """Cache a row read or written now: at once outside a write, after the commit inside one."""
        if self._in_write():
            self._staged[row.uid] = row
        else:
            TEXT_CACHE.put(self.agent_id, row)

    def _discard_writer(self) -> None:
        conn, self._write_conn = self._write_conn, None
        if conn is not None:
            try:
                conn.close()
            except Exception:
                logger.debug("closing a broken memory store writer failed", exc_info=True)

    def close(self) -> None:
        self._closed = True
        for name in ("_read_conn", "_write_conn"):
            conn = getattr(self, name)
            setattr(self, name, None)
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    logger.debug("closing a memory store connection failed", exc_info=True)

    # ── text rows ──

    def base_uid(self, message_uid: str) -> str:
        return f"{SOURCE_AGENT}:{self.agent_id}:{message_uid}"

    def put_text(self, *, message_uid: str, values: Sequence[Any], role: Optional[str], tool_name: Optional[str],
                 tool_call_id: Optional[str], timestamp: Optional[float], session_id: Optional[str],
                 seq_in_session: Optional[int], meta: dict[str, Any]) -> str:
        """The uid of this message's text version, writing it when it is new (inside ``write()``). The text of a
        job marked personal is stored with its ID and account numbers masked (lina#308)."""
        values = self._personal_masked(tuple(values), session_id)
        digest = payload_digest(values)
        base = self.base_uid(message_uid)
        versioned = f"{base}#{digest[:16]}"
        known = next((uid for uid in (base, versioned)
                      if (cached := self._cached(uid)) is not None and cached.values == values), None)
        text = _plain_text(values[0])
        row = (SOURCE_AGENT, self.agent_id, session_id, seq_in_session, role, text, _plain_text(tool_name),
               _plain_text(tool_call_id), _jsonb_tool_calls(values[1]), timestamp,
               json.dumps(_native(values, meta, digest)), _sha256(text or ""))
        # The cache may skip the read, never the write: another process's collection may have removed a row
        # this process still caches. A conflicting row is locked until this transaction commits, and one not
        # re-used for a day gets its observed_at refreshed, so collect_unreferenced() cannot take it meanwhile.
        insert = ("INSERT INTO memory.messages (uid, source, agent_id, session_id, seq_in_session, role, content,"
                  " tool_name, tool_call_id, tool_calls, ts, native, content_sha256)"
                  " VALUES (%s, %s, %s, %s, %s, %s, %s, %s, %s, %s::jsonb, to_timestamp(%s), %s::jsonb, %s)"
                  " ON CONFLICT (uid) DO UPDATE SET observed_at = now()"
                  f" WHERE memory.messages.observed_at < now() - interval '{_TOUCH_AFTER_HOURS} hours'"
                  " RETURNING native->>'payload_sha256'")
        with self._writer_cursor() as cur:
            if known is not None:
                cur.execute(insert, (known, *row))
                cur.fetchall()
                uid = known
            else:
                cur.execute(insert, (base, *row))
                returned = cur.fetchone()
                if returned is None:  # a row written within the day: locked, not touched; read its version
                    cur.execute("SELECT native->>'payload_sha256' FROM memory.messages WHERE uid = %s", (base,))
                    returned = cur.fetchone()
                if returned is not None and returned[0] == digest:
                    uid = base
                else:
                    cur.execute(insert, (versioned, *row))
                    cur.fetchall()
                    uid = versioned
        self._remember(TextRow(uid, values))
        return uid

    def _personal_masked(self, value: Any, session_id: Optional[str]) -> Any:
        """*value* with its ID and account numbers masked when *session_id*'s job carries a personal-document mark.
        The job is looked up only for a text that has such a number, so other rows cost no query."""
        if not session_id:
            return value
        masked, count = _masked_numbers(value)
        if not count:
            return value
        from hermes_state_personal import session_is_marked
        with self._writer_cursor() as cur:
            return masked if session_is_marked(cur, session_id) else value

    def row_content_digest(self, session_id: Optional[str], encoded_content: Any) -> Optional[str]:
        """The ``content_digest`` a row of *session_id* holding *encoded_content* has (inside ``write()``): of the
        content as ``put_text`` writes it, masked when the job is marked personal. A lookup of a row by the content
        a caller holds compares with this, never with ``content_digest`` of the caller's own text."""
        return content_digest(self._personal_masked(encoded_content, session_id))

    def texts(self, uids: Iterable[Optional[str]]) -> dict[str, TextRow]:
        """Text rows by uid; a uid with no row is left out."""
        wanted = list(dict.fromkeys(u for u in uids if u))
        found: dict[str, TextRow] = {}
        missing = []
        for uid in wanted:
            # Transcript rows are immutable. A collector uid's visibility can change between calls.
            row = self._cached(uid) if uid.startswith("agent:") else None
            if row is None:
                missing.append(uid)
            else:
                found[uid] = row
        for start in range(0, len(missing), 1000):
            chunk = missing[start:start + 1000]
            with self._cursor() as cur:
                cur.execute("SELECT uid, content, native FROM memory.messages m WHERE uid = ANY(%s)"
                            f" AND NOT {hidden_message('m')}", (chunk,))
                for uid, content, native in cur.fetchall():
                    row = TextRow(uid, _values_from_row(content, native or {}))
                    if uid.startswith("agent:"):
                        self._remember(row)
                    found[uid] = row
        return found

    def text_value(self, uid: Optional[str], field: str) -> Any:
        if not uid:
            return None
        row = self.texts([uid]).get(uid)
        return None if row is None else row.get(field)

    def session_messages(self, session_id: str) -> list[dict[str, Any]]:
        """The rows first written by *session_id*, in write order: the shape the other engines (LCM,
        Honcho) read, without Hermes's placement state."""
        with self._cursor() as cur:
            cur.execute("SELECT uid, role, content, tool_name, tool_call_id, ts, seq_in_session FROM memory.messages m "
                        f"WHERE session_id = %s AND NOT {hidden_message('m')} AND forgotten_at IS NULL "
                        "ORDER BY seq_in_session, message_id",
                        (session_id,))
            names = [d.name for d in cur.description]
            return [dict(zip(names, row)) for row in cur.fetchall()]

    def put_parts(self, uid: str, parts: Sequence[dict[str, Any]], *, session_id: Optional[str] = None) -> None:
        """The gateway's notes on the message *uid* as its parts (``memory.message_parts``, lina#324), each once: inside
        ``write()``, with the message's own row, masked like it when *session_id*'s job is marked personal."""
        rows = [(ordinal, self.agent_id, part["kind"], part.get("quoted_speaker"), part.get("quoted_ref"),
                 _pg_text(self._personal_masked(str(part["text"]), session_id)), uid)
                for ordinal, part in enumerate(parts)]
        with self._writer_cursor() as cur:
            cur.executemany("INSERT INTO memory.message_parts (message_id, ordinal, agent_id, kind, quoted_speaker,"
                            " quoted_ref, content) SELECT message_id, %s, %s, %s, %s, %s, %s FROM memory.messages"
                            " WHERE uid = %s ON CONFLICT (message_id, ordinal) DO NOTHING", rows)

    def set_speakers(self, speakers: Iterable[tuple[str, str, Optional[str]]]) -> int:
        """Fill the speaker of these rows (``(base uid, kind, ref)``, every text version of each) where the stored
        fields left it ``unknown`` (migration 0013): lina-memory decides a turn's rows from its route when the turn
        finishes (lina#324). A kind once decided is never changed."""
        changed = 0
        with self._cursor() as cur:
            for base, kind, ref in speakers:
                # The versions 'base#...' are the byte range ['base#', 'base$'), served by messages_uid_c.
                cur.execute("UPDATE memory.messages SET speaker = %s, speaker_ref = %s WHERE (uid = %s OR"
                            " (uid COLLATE \"C\" >= %s AND uid COLLATE \"C\" < %s)) AND speaker = 'unknown'",
                            (kind, ref, base, base + "#", base + "$"))
                changed += cur.rowcount
        return changed

    def identify_owner_turn(self, uid: str, session_id: str, ref: str, conversation: str | None) -> bool:
        """Fill the pending speaker on one current user text version, preserving every decided speaker."""
        with self._cursor() as cur:
            cur.execute("UPDATE memory.messages SET speaker = 'owner', speaker_ref = %s,"
                        " conversation_id = coalesce(conversation_id, %s) WHERE uid = %s AND session_id = %s"
                        " AND agent_id = %s AND source = 'agent' AND role = 'user' AND speaker = 'unknown'"
                        " AND forgotten_at IS NULL", (ref, conversation, uid, session_id, self.agent_id))
            cur.execute("SELECT 1 FROM memory.messages WHERE uid = %s AND session_id = %s AND agent_id = %s"
                        " AND source = 'agent' AND role = 'user' AND speaker = 'owner' AND grade = 'owner'"
                        " AND forgotten_at IS NULL", (uid, session_id, self.agent_id))
            return cur.fetchone() is not None

    def speakers(self, uids: Iterable[str]) -> dict[str, str]:
        """The stored speaker kind of each of *uids* this agent may read."""
        wanted = list(dict.fromkeys(u for u in uids if u))
        with self._cursor() as cur:
            cur.execute("SELECT uid, speaker FROM memory.messages m WHERE uid = ANY(%s)"
                        f" AND NOT {hidden_message('m')}", (wanted,))
            return dict(cur.fetchall())

    def set_conversation(self, uids: Iterable[str], conversation_id: str) -> int:
        """Fill ``conversation_id`` (lina#20) on these rows (``base_uid`` uids), every text version of each, where it
        is still null. The one change a written row takes: the field is null until identity resolves it. The match
        is served by the partial index messages_unfilled_base (migration 0006), never a scan of memory.messages."""
        bases = [uid for uid in dict.fromkeys(uids) if uid]
        if not bases or not conversation_id:
            return 0
        with self._cursor() as cur:
            cur.execute("UPDATE memory.messages SET conversation_id = %s WHERE split_part(uid, '#', 1) = ANY(%s)"
                        " AND conversation_id IS NULL", (conversation_id, bases))
            return cur.rowcount

    def collect_unreferenced(self, still_held: Callable[[list[str]], set[str]], *,
                             older_than_days: float = DEFAULT_COLLECT_DAYS) -> int:
        """Delete this agent's text rows no transcript row points at any more (*still_held* names the uids its
        state.db still references), that Honcho does not hold, and that nobody wrote or re-used for *older_than_days* (at least
        MIN_COLLECT_DAYS): a snapshot or backup taken within that window restores with its text. Only agent turns
        (``source = 'agent'``, what ``put_text`` writes) are collected: state.db holds only the rows it wrote, and
        other sources (external messages, ...) have no transcript placement and keep their own lifecycle. A row of a
        core turn (``turn_id``) is placed by its turn, not by a state.db, and is never collected here.
        Explicitly forgotten rows (``forgotten_at``) are left to the forget path. Returns the rows deleted."""
        if self._in_write():
            raise RuntimeError("collect_unreferenced runs outside a write transaction")
        seconds = max(float(older_than_days), MIN_COLLECT_DAYS) * 86400.0
        deleted, after = 0, 0
        while True:
            with self._cursor() as cur:
                cur.execute("SELECT message_id, uid FROM memory.messages WHERE message_id > %s AND source = %s"
                            " AND turn_id IS NULL AND NOT memory.honcho_holds_message(message_id)"
                            " AND forgotten_at IS NULL AND observed_at < now() - make_interval(secs => %s)"
                            " ORDER BY message_id LIMIT 1000", (after, SOURCE_AGENT, seconds))
                page = cur.fetchall()
            if not page:
                return deleted
            after = page[-1][0]
            uids = [uid for _, uid in page]
            doomed = sorted(set(uids) - still_held(uids))
            if doomed:
                # observed_at is checked again here: a writer that re-used a row meanwhile refreshed it (and holds
                # its lock until it commits), so the row stays.
                with self._cursor() as cur:
                    cur.execute("DELETE FROM memory.messages WHERE uid = ANY(%s) AND source = %s AND forgotten_at IS NULL"
                                " AND turn_id IS NULL AND NOT memory.honcho_holds_message(message_id)"
                                " AND observed_at < now() - make_interval(secs => %s) RETURNING uid",
                                (doomed, SOURCE_AGENT, seconds))
                    gone = [row[0] for row in cur.fetchall()]
                TEXT_CACHE.drop(self.agent_id, gone)
                deleted += len(gone)

    def export_texts(self, uids: Iterable[Optional[str]]) -> Iterator[dict[str, Any]]:
        """The text rows of *uids* as JSON-ready dicts (``import_texts`` takes them back), each with its speaker and,
        under ``parts``, the gateway's notes on it in order (the ``put_parts`` shape)."""
        wanted = sorted({u for u in uids if u})
        columns = ", ".join(_EXPORT_COLUMNS)
        for start in range(0, len(wanted), 1000):
            with self._cursor() as cur:
                cur.execute(f"SELECT {columns}, extract(epoch FROM ts) FROM memory.messages WHERE uid = ANY(%s)",
                            (wanted[start:start + 1000],))
                records = cur.fetchall()
                cur.execute("SELECT m.uid, p.kind, p.content, p.quoted_speaker, p.quoted_ref FROM memory.message_parts p"
                            " JOIN memory.messages m USING (message_id) WHERE m.uid = ANY(%s) ORDER BY m.uid, p.ordinal",
                            (wanted[start:start + 1000],))
                parts: dict[str, list[dict[str, Any]]] = {}
                for uid, kind, text, quoted_speaker, quoted_ref in cur.fetchall():
                    parts.setdefault(uid, []).append({"kind": kind, "text": text, "quoted_speaker": quoted_speaker,
                                                      "quoted_ref": quoted_ref})
            for record in records:
                row = dict(zip(_EXPORT_COLUMNS, record))
                row["ts"] = None if record[-1] is None else float(record[-1])
                row["payload_sha256"] = (row.get("native") or {}).get("payload_sha256")
                if row["uid"] in parts:
                    row["parts"] = parts[row["uid"]]
                yield row

    def import_texts(self, rows: Iterable[dict[str, Any]]) -> int:
        """Write exported text rows back under this agent, keeping rows already there (``ON CONFLICT DO
        NOTHING``) in one transaction, with their gateway notes (``parts``). A row exported before speakers were
        stored gets the kind its fields decide (migration 0013). A damaged row (``check_text_row``) fails the import
        before anything is written. Returns the rows inserted."""
        rows = list(rows)
        for row in rows:
            if (damage := check_text_row(row)) is not None:
                raise ValueError(f"message text {row.get('uid')!r}: {damage}")
        inserted = 0
        names = [c for c in _EXPORT_COLUMNS if c != "uid"]
        sql = (f"INSERT INTO memory.messages (uid, agent_id, {', '.join(names)}, ts) VALUES (%s, %s, "
               + ", ".join("%s::jsonb" if c in ("tool_calls", "native") else "%s" for c in names)
               + ", to_timestamp(%s)) ON CONFLICT (uid) DO NOTHING RETURNING uid")
        with self.write():
            for row in rows:
                values = [json.dumps(row.get(c)) if c in ("tool_calls", "native") and row.get(c) is not None
                          else row.get(c) for c in names]
                with self._writer_cursor() as cur:
                    cur.execute(sql, (row["uid"], self.agent_id, *values, row.get("ts")))
                    inserted += len(cur.fetchall())
                if row.get("parts"):
                    self.put_parts(row["uid"], row["parts"])
        return inserted

    def text_uids_with_digest(self, message_uid: str, content_sha256: str) -> list[str]:
        """The uids of *message_uid*'s text versions (``agent:<p>:<uid>`` and its ``#`` versions) whose content has
        *content_sha256*, first written first: how LCM-X finds the row Hermes wrote for a message it stores."""
        base = self.base_uid(message_uid)
        with self._cursor() as cur:
            # The versions 'base#...' are the byte range ['base#', 'base$'): comparisons are leakproof, so under the
            # row-level security of memory.messages they can use messages_uid_c, where LIKE (not leakproof) cannot.
            cur.execute("SELECT uid FROM memory.messages WHERE (uid = %s OR (uid COLLATE \"C\" >= %s AND uid COLLATE \"C\" < %s))"
                        " AND content_sha256 = %s AND forgotten_at IS NULL ORDER BY message_id",
                        (base, base + "#", base + "$", content_sha256))
            return [row[0] for row in cur.fetchall()]

    def held_by_context(self, uids: Sequence[str]) -> set[str]:
        """The uids among *uids* an LCM-X message of this agent points at (``ctx.lcm_messages``, lina#16)."""
        with self._cursor() as cur:
            cur.execute("SELECT DISTINCT text_uid FROM ctx.lcm_messages WHERE text_uid = ANY(%s)", (list(uids),))
            return {row[0] for row in cur.fetchall()}

    def count(self) -> int:
        with self._cursor() as cur:
            cur.execute(f"SELECT count(*) FROM memory.messages m WHERE NOT {hidden_message('m')}")
            return int(cur.fetchone()[0])

    def all_uids(self) -> set[str]:
        with self._cursor() as cur:
            cur.execute(f"SELECT uid FROM memory.messages m WHERE NOT {hidden_message('m')}")
            return {row[0] for row in cur.fetchall()}

    # ── search ──

    def search_groups(self, groups: Sequence[Sequence[SearchTerm]], *, limit: int = 5000,
                      before_id: Optional[int] = None, source: Optional[str] = None) -> list[tuple[int, str]]:
        """``(message_id, uid)`` of the newest *limit* rows matching any group, below *before_id* when given (the
        next page starts below the last id of this one). A group matches when all its terms do (``NOT``
        terms must not match). A word term matches a word of the text (the ``simple`` tsvector; a prefix
        term any word starting with it); a substring term matches anywhere (``pg_trgm``), so a one- or
        two-character Korean, Chinese or Japanese term matches inside a longer word. Tool names and
        tool-call arguments match as substrings either way. *source* keeps only rows of that source, before the
        limit."""
        group_sql, params = [], []
        for group in groups:
            parts = []
            for term in group:
                clause, term_params = _term_sql(term)
                parts.append(f"NOT {clause}" if term.negated else clause)
                params += term_params
            if parts:
                group_sql.append("(" + " AND ".join(parts) + ")")
        if not group_sql:
            return []
        below = "" if before_id is None else "message_id < %s AND "
        of_source = "" if source is None else "source = %s AND "
        sql = (f"SELECT message_id, uid FROM memory.messages m WHERE NOT {hidden_message('m')} "
               f"AND {below}{of_source}forgotten_at IS NULL AND "
               f"({' OR '.join(group_sql)}) ORDER BY message_id DESC LIMIT %s")
        args = (([] if before_id is None else [int(before_id)]) + ([] if source is None else [source]) + params
                + [int(limit)])
        with self._cursor() as cur:
            cur.execute(sql, args)
            return [(int(row[0]), row[1]) for row in cur.fetchall()]

    # ── memory_search / memory_open (lina#22) ──

    def search_memory(self, query: str, *, sources: Sequence[str], limit: int = 20,
                      authors: Optional[Sequence[str]] = None,
                      speakers: Optional[Sequence[str]] = None) -> list[MemoryRow]:
        """The rows of *sources* (``agent``, ``messages``) this agent may read that match *query*, best first.

        A row matches when its words match (the ``simple`` tsvector) or when one of the query's terms is a
        substring of its text (``pg_trgm``), so a two-character Korean term hits inside a longer word. Rank: the
        length-normalized tsvector rank plus the share of terms found as substrings, damped by the row's length,
        times a recency weight (half-life ``MEMORY_RECENCY_HALF_LIFE_DAYS``, never below ``MEMORY_RECENCY_FLOOR``),
        so a huge digest that holds every term does not outrank the short, newer record of the same event
        (lina#726). Agent rows are its turns (user and assistant text, no tool output), without the blocks the
        host injected as user turns (``_INJECTED_TURN_RE``); an external message edited later counts once, as its
        newest version. Forgotten rows are left out. Row-level security decides which rows are this agent's to
        read. *authors* keeps the rows whose author or speaker ref is one of them (a person's linked handles),
        *speakers* the rows of those speaker kinds, both before the limit."""
        terms = list(dict.fromkeys(t for t in query.split() if t))[:_MEMORY_TERMS]
        if not terms or not sources or authors is not None and not authors:
            return []
        by_author = "" if authors is None else " AND (author = ANY(%s) OR speaker_ref = ANY(%s))"
        by_speaker = "" if speakers is None else " AND speaker = ANY(%s)"
        patterns = ["%" + _like_escape(term) + "%" for term in terms]
        hit_sum = " + ".join(["(content ILIKE %s)::int"] * len(patterns))
        any_hit = " OR ".join(["content ILIKE %s"] * len(patterns))
        sql = (
            f"SELECT {_MEMORY_FIELDS} FROM ("
            f" SELECT DISTINCT ON (split_part(uid, '#', 1)) {_MEMORY_COLUMNS},"
            f" (ts_rank(tsv, plainto_tsquery('simple', %s), 1)"
            f" + ({hit_sum})::float / %s / (1 + ln(1 + length(content) / %s::float)))"
            # PostgreSQL power() raises on float8 underflow/overflow, so clamp the exponent before the score floor.
            " * greatest(%s, power(0.5,"
            " greatest(0, least(1022, extract(epoch FROM now() - coalesce(ts, observed_at)) / %s))))"
            " AS score"
            " FROM searchable_messages"
            " WHERE forgotten_at IS NULL AND content IS NOT NULL AND source = ANY(%s)"
            " AND (source <> 'agent' OR (role IN ('user', 'assistant') AND content !~ %s))"
            f" AND (tsv @@ plainto_tsquery('simple', %s) OR {any_hit}){by_author}{by_speaker}"
            " ORDER BY split_part(uid, '#', 1), message_id DESC"
            ") hits ORDER BY score DESC, at DESC LIMIT %s")
        args = [query, *patterns, len(patterns), _MEMORY_LENGTH_SCALE, MEMORY_RECENCY_FLOOR,
                MEMORY_RECENCY_HALF_LIFE_DAYS * 86400.0, list(sources), _INJECTED_TURN_RE, query, *patterns,
                *([] if authors is None else [list(authors), list(authors)]),
                *([] if speakers is None else [list(speakers)]), int(limit)]
        with self._cursor() as cur:
            projection, parameters = _memory_search_projection(cur)
            cur.execute(projection + sql, [*parameters, *args])
            return [_memory_row(row) for row in cur.fetchall()]

    def has_memory_vectors(self, *, model: str, sources: Sequence[str]) -> bool:
        with self._cursor() as cur:
            cur.execute("SELECT 1 FROM vec.embeddings e JOIN vec.chunks c ON c.chunk_id = e.item_id"
                        " WHERE e.kind = 'chunk' AND e.model = %s AND c.source = ANY(%s)"
                        f" AND {visible_chunk()} LIMIT 1", (model, list(sources)))
            return cur.fetchone() is not None

    def search_memory_vectors(self, embedding: Sequence[float], *, model: str, sources: Sequence[str],
                              limit: int = 20, speakers: Optional[Sequence[str]] = None) -> list[MemoryRow]:
        """The rows of the embedded chunks (``vec.chunks``, kind ``chunk``) of *sources* nearest *embedding*, nearest
        first, each row once; empty when nothing of *sources* is embedded with *model*. Row-level security gives
        this agent's chunks and the shared external ones (owner ``SHARED_VECTOR_OWNER``, migration 0009).
        *speakers* keeps the chunks holding a row of those speaker kinds, before the limit, and those rows."""
        if limit <= 0 or not sources:
            return []
        vector = "[" + ",".join(repr(float(v)) for v in embedding) + "]"
        of_speaker = "" if speakers is None else " AND speaker = ANY(%s)"
        kinds = [] if speakers is None else [list(speakers)]
        found: dict[int, MemoryRow] = {}
        with self._cursor() as cur:
            projection, parameters = _memory_search_projection(cur)
            # Its own transaction (a savepoint inside a write) so the HNSW settings end with the query (lina#387).
            chunk_filter = visible_chunk()
            with cur.connection.transaction():
                for setting in HNSW_FILTERED_SEARCH:
                    cur.execute(setting)
                offset = 0
                while len(found) < limit:
                    cur.execute(
                        "SELECT c.message_ids FROM vec.embeddings e JOIN vec.chunks c ON c.chunk_id = e.item_id"
                        " WHERE e.kind = 'chunk' AND e.model = %s AND c.source = ANY(%s)"
                        f" AND {chunk_filter}"
                        + ("" if speakers is None else " AND EXISTS (SELECT 1 FROM memory.messages m"
                           " WHERE m.message_id = ANY(c.message_ids) AND m.speaker = ANY(%s))")
                        + " ORDER BY e.embedding <=> %s::vector LIMIT %s OFFSET %s",
                        (model, list(sources), *kinds, vector, int(limit), offset))
                    candidates = cur.fetchall()
                    ordered = list(dict.fromkeys(int(i) for row in candidates for i in row[0]))
                    cur.execute(projection + f"SELECT {_MEMORY_COLUMNS} FROM searchable_messages"
                                " WHERE message_id = ANY(%s) AND forgotten_at IS NULL AND content IS NOT NULL"
                                " AND (source <> 'agent' OR (role IN ('user', 'assistant') AND content !~ %s))"
                                + of_speaker, [*parameters, ordered, _INJECTED_TURN_RE, *kinds])
                    rows = {row.message_id: row for row in map(_memory_row, cur.fetchall())}
                    for item_id in ordered:
                        if item_id in rows:
                            found.setdefault(item_id, rows[item_id])
                    if len(candidates) < limit:
                        break
                    offset += len(candidates)
        return list(found.values())[:int(limit)]

    def open_memory(self, uid: str) -> Optional[MemoryRow]:
        """The row *uid*, when this agent may read it (forgotten rows too: ``forgotten`` says so and the text is
        withheld); None when there is no such row or it is another agent's."""
        with self._cursor() as cur:
            cur.execute(f"SELECT {_MEMORY_COLUMNS} FROM (SELECT m.*, {platform_sql('m')} AS platform "
                        f"FROM memory.messages m WHERE uid = %s AND NOT {hidden_message('m')}) item", (uid,))
            row = cur.fetchone()
        if row is None:
            return None
        result = _memory_row(row)
        if result.source == "agent" and result.role == "user" and not result.forgotten:
            from dataclasses import replace
            from agent.skill_commands import extract_user_instruction_from_skill_message

            result = replace(result, content=extract_user_instruction_from_skill_message(result.content))
        return result

    def search_parts(self, query: str, *, limit: int = 20) -> list[PartRow]:
        """The gateway's notes (``memory.message_parts``) this agent may read that match *query*, best first, the way
        ``search_memory`` matches and ranks; a note on a forgotten message is left out."""
        terms = list(dict.fromkeys(t for t in query.split() if t))[:_MEMORY_TERMS]
        if not terms:
            return []
        patterns = ["%" + _like_escape(term) + "%" for term in terms]
        hit_sum = " + ".join(["(p.content ILIKE %s)::int"] * len(patterns))
        any_hit = " OR ".join(["p.content ILIKE %s"] * len(patterns))
        sql = (f"SELECT {_PART_COLUMNS} FROM memory.message_parts AS p JOIN memory.messages AS m USING (message_id)"
               f" WHERE m.forgotten_at IS NULL AND NOT {hidden_message('m')}"
               f" AND (p.tsv @@ plainto_tsquery('simple', %s) OR {any_hit})"
               f" ORDER BY ts_rank(p.tsv, plainto_tsquery('simple', %s), 1) + ({hit_sum})::float / %s DESC,"
               " at DESC LIMIT %s")
        with self._cursor() as cur:
            cur.execute(sql, [query, *patterns, query, *patterns, len(patterns), int(limit)])
            return [PartRow(*row) for row in cur.fetchall()]

    def standing_rules(self, session_id: str, gateway_key: str, places: list[str]) -> list[tuple]:
        """Active rules visible to this profile, including the current conversation's registered places."""
        with self._cursor() as cur:
            cur.execute("""
                WITH conversation AS (
                    SELECT identity_id FROM memory.identity_keys
                    WHERE kind = 'conversation' AND (source, key) IN (
                        ('hermes_session', %s), ('gateway_chat', %s))
                    UNION
                    SELECT DISTINCT conversation_id FROM memory.messages
                    WHERE agent_id = %s AND source = 'agent' AND session_id = %s
                        AND conversation_id IS NOT NULL AND forgotten_at IS NULL
                ), places AS (
                    SELECT unnest(%s::text[]) AS ref
                    UNION SELECT 'channel:' || identity_id FROM conversation
                    UNION SELECT 'source:' || k.source || ':' || k.key FROM memory.identity_keys k
                        JOIN conversation USING (identity_id) WHERE k.kind = 'conversation'
                )
                SELECT scope, place_ref, (said_at AT TIME ZONE 'UTC')::date,
                       CASE WHEN kind = 'conduct' THEN statement END
                FROM memory.standing_rules
                WHERE status = 'active' AND (scope <> 'place' OR place_ref IN (SELECT ref FROM places))
                ORDER BY CASE scope WHEN 'all' THEN 0 WHEN 'agent' THEN 1 ELSE 2 END, said_at, rule_id
                """, (f"{self.agent_id}:{session_id}", f"{self.agent_id}:{gateway_key}" if gateway_key else None,
                      self.agent_id, session_id, places))
            return cur.fetchall()

    def summary_grades(self, nodes: Sequence[tuple[int, str]]) -> dict[tuple[int, str], str]:
        """The grade of each ``(node id, session id)`` LCM-X summary this agent's store holds (``ctx.summary_grades``,
        migration 0018); a summary it does not hold is left out."""
        with self._cursor() as cur:
            cur.execute("SELECT g.node_id, n.session_id, g.grade FROM ctx.summary_grades AS g"
                        " JOIN ctx.summary_nodes AS n USING (agent_id, node_id)"
                        " WHERE (g.node_id, n.session_id) IN (SELECT * FROM unnest(%s::bigint[], %s::text[]))",
                        ([int(node) for node, _ in nodes], [str(session) for _, session in nodes]))
            return {(int(node), session): found for node, session, found in cur.fetchall()}

    def open_part(self, part_id: int) -> Optional[PartRow]:
        with self._cursor() as cur:
            cur.execute(f"SELECT {_PART_COLUMNS} FROM memory.message_parts AS p JOIN memory.messages AS m"
                        " USING (message_id) WHERE p.part_id = %s AND m.forgotten_at IS NULL"
                        f" AND NOT {hidden_message('m')}", (int(part_id),))
            row = cur.fetchone()
        return None if row is None else PartRow(*row)

    def owner_messages(self, pieces: Sequence[str], *, sources: Sequence[str], limit: int) -> list[tuple[str, str]]:
        """The owner's own messages this agent may read (``speaker = 'owner'``, lina#324) whose text holds every one
        of *pieces* (case-insensitive substrings), newest first, as ``(uid, text)``: the newest version of each, never
        a forgotten one, and without the blocks the host injected as user turns (``_INJECTED_TURN_RE``)."""
        matches = "".join(" AND content ILIKE %s" for _ in pieces)
        sql = ("SELECT uid, content FROM ("
               " SELECT DISTINCT ON (split_part(uid, '#', 1)) message_id, uid, content, forgotten_at"
               " FROM searchable_messages WHERE speaker = 'owner' AND source = ANY(%s)"
               " ORDER BY split_part(uid, '#', 1), message_id DESC"
               ") newest WHERE forgotten_at IS NULL AND content IS NOT NULL AND content !~ %s"
               f"{matches} ORDER BY message_id DESC LIMIT %s")
        args = [list(sources), _INJECTED_TURN_RE, *("%" + _like_escape(piece) + "%" for piece in pieces), int(limit)]
        with self._cursor() as cur:
            projection, parameters = _memory_search_projection(cur)
            cur.execute(projection + sql, [*parameters, *args])
            return [(uid, content) for uid, content in cur.fetchall()]


_MEMORY_TERMS = 8
# A row's substring share is divided by 1 + ln(1 + length / scale): a few hundred characters keep almost all of
# it, a 200k-character digest keeps about a fifth.
_MEMORY_LENGTH_SCALE = 2000
# The recency weight of a memory_search hit, shared with plugins/memory/lina/search.py's fusion: 2^(-age/half-life),
# never below the floor, so age nudges toward newer records and never buries an old one (as lcm_recall's prior).
# Fourteen days, not lcm_recall's thirty: a question about last week's work must reach last week's records.
MEMORY_RECENCY_HALF_LIFE_DAYS = 14
MEMORY_RECENCY_FLOOR = 0.5
# Blocks the host injected as role=user turns, not words a person wrote: LCM-X's summary handover
# ("[Depth-3 Summary (d3, node 398)]", plugins/context_engine/lcm-x/engine.py), the objective it preserves from
# compacted history, an invoked skill's body (agent/skill_commands.py), and runtime/system notes. Matched on the
# exact opener, so a person's own message that merely starts with a bracket stays searchable; a steer
# ("[OUT-OF-BAND USER MESSAGE ...") carries the person's words and stays too.
_INJECTED_TURN_RE = (
    r"^\s*\[(?:(?:Recent|Session Arc|Durable|Depth-[0-9]+) Summary \(d[0-9]+, node [0-9]+\)\]"
    r"|Current user objective preserved from compacted history\]"
    r"|IMPORTANT: (?:The user has invoked |Background process|[0-9]+ background process|You are running as a )"
    r"|System: |System note:|Runtime note:|CONTEXT COMPACTION|CONTEXT SUMMARY\]|PRIOR CONTEXT"
    r"|ASYNC DELEGATION|Planning state preserved)")
_MEMORY_COLUMNS = ("message_id, uid, source, role, author, agent_id, conversation_id, session_id,"
                   " coalesce(ts, observed_at) AS at, content, forgotten_at IS NOT NULL AS forgotten, speaker,"
                   " speaker_ref, grade, source_id, platform, native->>'native_id' AS native_id,"
                   " native->>'display_url' AS display_url, native->>'permalink' AS permalink")
_MEMORY_FIELDS = ("message_id, uid, source, role, author, agent_id, conversation_id, session_id, at, content,"
                  " forgotten, speaker, speaker_ref, grade, source_id, platform, native_id, display_url, permalink")


def _memory_search_projection(cur) -> tuple[str, list]:
    """Project skill instructions for matching and ranking without rewriting stored turns."""
    from agent.skill_commands import (
        SKILL_SCAFFOLD_SQL_LIKE,
        extract_user_instruction_from_skill_message,
    )

    cur.execute("SELECT message_id, content FROM memory.messages"
                " WHERE source = 'agent' AND role = 'user' AND forgotten_at IS NULL AND content LIKE %s",
                (SKILL_SCAFFOLD_SQL_LIKE,))
    skills = cur.fetchall()
    visible = f"WHERE NOT {hidden_message('m')}"
    platform = platform_sql("m")
    if not skills:
        return f"WITH searchable_messages AS (SELECT m.*, {platform} AS platform FROM memory.messages m {visible}) ", []
    ids = [row[0] for row in skills]
    instructions = [extract_user_instruction_from_skill_message(row[1]) for row in skills]
    content = "CASE WHEN s.skill_message_id IS NULL THEN content ELSE s.instruction END"
    columns = ("m.message_id, uid, source, role, author, agent_id, conversation_id, session_id, "
               f"{content} AS content, speaker, speaker_ref, grade, source_id, native, {platform} AS platform")
    return (
        f"WITH searchable_messages AS (SELECT {columns}, scope, ts, observed_at, forgotten_at,"
        " CASE WHEN s.skill_message_id IS NULL THEN m.tsv ELSE to_tsvector('simple', s.instruction) END AS tsv"
        " FROM memory.messages m LEFT JOIN unnest(%s::bigint[], %s::text[])"
        f" AS s(skill_message_id, instruction) ON m.message_id = s.skill_message_id {visible}) ",
        [ids, instructions],
    )


_PART_COLUMNS = ("p.part_id, m.uid, p.kind, p.speaker, p.quoted_speaker, p.quoted_ref,"
                 " coalesce(m.ts, m.observed_at) AS at, p.content, p.grade")


@dataclass(frozen=True)
class MemoryRow:
    """One ``memory.messages`` row as memory_search and memory_open show it."""
    message_id: int
    uid: str
    source: str
    role: Optional[str]
    author: Optional[str]
    agent_id: Optional[str]
    conversation_id: Optional[str]
    session_id: Optional[str]
    at: Any  # datetime
    content: Optional[str]
    forgotten: bool
    speaker: str = "unknown"  # owner | agent | gateway | outside | unknown (migration 0013, lina#324)
    speaker_ref: Optional[str] = None
    grade: str = "external"  # owner | agent | external (migration 0018, lina#440)
    source_id: Optional[str] = None
    native_refs: Optional[dict[str, str]] = None


@dataclass(frozen=True)
class PartRow:
    """One gateway note (``memory.message_parts``) on the message ``uid``."""
    part_id: int
    uid: str
    kind: str
    speaker: str
    quoted_speaker: Optional[str]
    quoted_ref: Optional[str]
    at: Any  # the message's time
    content: str
    grade: str = "external"


def _memory_row(row: Sequence[Any]) -> MemoryRow:
    values = list(row[:15])
    if values[10]:
        values[9] = None
    if values[2] != "messages" or len(row) < 19 or row[15] not in ("mail", "slack"):
        return MemoryRow(*values)
    from agent.redact import redact_sensitive_text

    platform, native_id, display_url, permalink = row[15:19]
    url_key, url = ("display_url", display_url) if platform == "mail" else ("permalink", permalink)
    refs = {"platform": platform}
    for key, value in (("native_id", native_id), (url_key, url)):
        if value:
            refs[key] = redact_sensitive_text(value, force=True, redact_url_credentials=True)
    return MemoryRow(*values, native_refs=refs)


@dataclass(frozen=True)
class SearchTerm:
    text: str
    negated: bool = False
    prefix: bool = False
    substring: bool = False


_WORD_RE = None


def _term_sql(term: SearchTerm) -> tuple[str, list[Any]]:
    import re
    global _WORD_RE
    _WORD_RE = _WORD_RE or re.compile(r"^\w+$")
    pattern = "%" + _like_escape(term.text) + "%"
    side = "(coalesce(tool_name, '') ILIKE %s OR coalesce(tool_calls::text, '') ILIKE %s)"
    if term.substring:
        return f"(coalesce(content, '') ILIKE %s OR {side})", [pattern, pattern, pattern]
    if term.prefix and _WORD_RE.match(term.text):
        return f"(tsv @@ to_tsquery('simple', %s) OR {side})", [term.text.lower() + ":*", pattern, pattern]
    return f"(tsv @@ phraseto_tsquery('simple', %s) OR {side})", [term.text, pattern, pattern]


def _like_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


# ── state.db side: text-free placement rows and their text ──

PLACEMENT_TABLE = "transcript_rows"


def text_sql(field: str, prefix: str = "") -> str:
    """SQL expression reading one text column of a transcript_rows row (``prefix``: its alias + ``.``)."""
    if field not in TEXT_FIELDS:
        raise ValueError(f"{field!r} is not a message text column")
    return f"msg_text({prefix}text_uid, '{field}')"


def text_columns_sql(prefix: str = "", fields: Sequence[str] = TEXT_FIELDS) -> str:
    """``msg_text(...) AS content, ...``: the text columns of a transcript_rows SELECT, under their old names."""
    return ", ".join(f"{text_sql(field, prefix)} AS {field}" for field in fields)


def install_sqlite_functions(conn, store_of: Callable[[], MessageStore]) -> None:
    """Register ``msg_text(text_uid, field)`` on a state.db connection."""
    def msg_text(uid, field):
        return store_of().text_value(uid, field)
    conn.create_function("msg_text", 2, msg_text)


def tool_call_count(raw_tool_calls: Any) -> int:
    if not raw_tool_calls:
        return 0
    try:
        parsed = json.loads(raw_tool_calls) if isinstance(raw_tool_calls, str) else raw_tool_calls
    except ValueError:
        return 1
    return len(parsed) if isinstance(parsed, list) else 1


def _row_meta(row: dict[str, Any]) -> dict[str, Any]:
    return {field: row.get(field) for field in NATIVE_META_FIELDS}


def _split_gateway_notes(display_metadata: Any) -> tuple[Any, list[dict[str, Any]]]:
    """``(display metadata without the gateway's notes, the notes' parts)`` of an encoded ``display_metadata``."""
    if not isinstance(display_metadata, str) or GATEWAY_NOTES_KEY not in display_metadata:
        return display_metadata, []
    meta = json.loads(display_metadata)
    notes = meta.pop(GATEWAY_NOTES_KEY, None) if isinstance(meta, dict) else None
    if not isinstance(notes, dict):
        return display_metadata, []
    return (json.dumps(meta) if meta else None), [part for part in notes.get("parts") or () if isinstance(part, dict)]


def put_row_text(store: MessageStore, row: dict[str, Any], *, row_id: Optional[int]) -> dict[str, Any]:
    """Write *row*'s text (a message row in the old ``messages`` column shape) and return its placement
    columns: the row without its text, plus ``text_uid``, ``content_digest`` and ``tool_call_count``. The gateway's
    notes on a user row's text become the row's parts and leave its display metadata."""
    from agent.message_metadata import mint_uid
    message_uid = row.get("message_uid") or mint_uid()
    values = tuple(row.get(field) for field in TEXT_FIELDS)
    uid = store.put_text(
        message_uid=message_uid, values=values, role=row.get("role"), tool_name=row.get("tool_name"),
        tool_call_id=row.get("tool_call_id"), timestamp=row.get("timestamp"), session_id=row.get("session_id"),
        seq_in_session=row_id, meta={**_row_meta(row), "message_uid": message_uid})
    stored = store.texts([uid])[uid].values  # as written: masked when the row's job is marked personal
    placement = {k: v for k, v in row.items() if k not in TEXT_FIELDS}
    if "display_metadata" in placement:
        placement["display_metadata"], parts = _split_gateway_notes(placement["display_metadata"])
        if parts:
            store.put_parts(uid, parts, session_id=row.get("session_id"))
    placement.update(message_uid=message_uid, text_uid=uid, content_digest=content_digest(stored[0]),
                     tool_call_count=tool_call_count(stored[1]))
    return placement


def _next_row_id(conn) -> int:
    row = conn.execute("SELECT seq FROM sqlite_sequence WHERE name = ?", (PLACEMENT_TABLE,)).fetchone()
    high = conn.execute(f"SELECT COALESCE(MAX(id), 0) FROM {PLACEMENT_TABLE}").fetchone()[0]
    return max(int(row[0]) if row else 0, int(high)) + 1


def insert_rows(conn, store: MessageStore, rows: Sequence[dict[str, Any]]) -> list[int]:
    """Insert message rows (old ``messages`` column shape) inside the caller's state.db write; returns ids.

    The text goes to the store first, under the id the row is about to get (``seq_in_session``); the
    caller holds state.db's write lock, so that id cannot be taken in between.
    """
    ids = []
    for row in rows:
        row_id = _next_row_id(conn)
        placement = put_row_text(store, row, row_id=row_id)
        placement["id"] = row_id
        columns = list(placement)
        conn.execute(f"INSERT INTO {PLACEMENT_TABLE} ({', '.join(columns)}) VALUES ({', '.join('?' * len(columns))})",
                     [placement[c] for c in columns])
        ids.append(row_id)
    return ids


def rewrite_rows(conn, store: MessageStore, row_ids: Sequence[int], changes: dict[str, Any], *,
                 where_sql: str = "", where_params: Sequence[Any] = ()) -> int:
    """``UPDATE ... SET <changes> WHERE id = ? <where_sql>`` for rows whose changes may touch text.

    A text change writes the row's new text version and points the row at it; the old version stays until
    its session's transcript is deleted (a reader may still hold it). Returns the rows changed.
    """
    text_changes = {k: v for k, v in changes.items() if k in TEXT_FIELDS}
    plain = {k: v for k, v in changes.items() if k not in TEXT_FIELDS}
    changed = 0
    for row_id in row_ids:
        current = conn.execute(
            f"SELECT * FROM {PLACEMENT_TABLE} WHERE id = ?{where_sql}", (row_id, *where_params)).fetchone()
        if current is None:
            continue
        assignments = dict(plain)
        if text_changes:
            old = store.texts([current["text_uid"]]).get(current["text_uid"])
            row = dict(current)
            row.update({f: (old.get(f) if old else None) for f in TEXT_FIELDS})
            row.update(text_changes)
            row.update(plain)
            placement = put_row_text(store, row, row_id=row_id)
            if placement["text_uid"] != current["text_uid"]:
                assignments.update(text_uid=placement["text_uid"], content_digest=placement["content_digest"],
                                   tool_call_count=placement["tool_call_count"])
        if not assignments:
            changed += 1
            continue
        conn.execute(f"UPDATE {PLACEMENT_TABLE} SET {', '.join(f'{c} = ?' for c in assignments)} WHERE id = ?",
                     [*assignments.values(), row_id])
        changed += 1
    return changed


def delete_rows(conn, store: MessageStore, where_sql: str, params: Sequence[Any] = ()) -> int:
    """``DELETE FROM transcript_rows WHERE <where_sql>``. The text stays in the store: rows are immutable and
    shared (compaction copies, branches, snapshots), and ``MessageStore.collect_unreferenced`` reclaims the
    ones nothing references after a grace period."""
    del store  # kept in the signature: every placement write goes through the store
    return conn.execute(f"DELETE FROM {PLACEMENT_TABLE} WHERE {where_sql}", tuple(params)).rowcount


def held_text_uids(conn, uids: Sequence[str]) -> set[str]:
    """The uids among *uids* some transcript row of this state.db points at."""
    held: set[str] = set()
    for start in range(0, len(uids), 500):
        chunk = list(uids[start:start + 500])
        held.update(row[0] for row in conn.execute(
            f"SELECT text_uid FROM {PLACEMENT_TABLE} WHERE text_uid IN ({', '.join('?' * len(chunk))})", chunk))
    return held


def rows_with_text(store: MessageStore, rows: Iterable[Any]) -> list[dict[str, Any]]:
    """transcript_rows rows as dicts carrying their text columns, fetched from the store in one batch."""
    rows = [dict(row) for row in rows]
    texts = store.texts(row.get("text_uid") for row in rows)
    for row in rows:
        text = texts.get(row.get("text_uid"))
        for field in TEXT_FIELDS:
            row[field] = text.get(field) if text is not None else None
    return rows


def state_db_has_text(db_path: Path) -> bool:
    """Whether *db_path*'s transcript points at any message text: only then does moving or restoring it need
    the store."""
    return bool(Path(db_path).exists() and _state_db_text_uids(db_path))


def _state_db_text_uids(db_path: Path) -> list[str]:
    """The text uids *db_path*'s transcript references; none for a state.db without text_uid placements, or for a
    damaged image (the restore's own integrity check refuses that one)."""
    import sqlite3
    try:
        with closing(sqlite3.connect(f"{Path(db_path).resolve().as_uri()}?mode=ro", uri=True)) as conn:
            columns = {row[1] for row in conn.execute(f"PRAGMA table_info({PLACEMENT_TABLE})")}
            if "text_uid" not in columns:
                return []
            return [row[0] for row in conn.execute(
                f"SELECT DISTINCT text_uid FROM {PLACEMENT_TABLE} WHERE text_uid IS NOT NULL")]
    except sqlite3.DatabaseError:
        return []


def export_state_db_texts(db_path: Path, out_path: Path, *, dsn: Optional[str] = None) -> int:
    """Write the text rows *db_path*'s transcript points at to *out_path* (JSONL, one row per line, keyed by
    uid with its content_sha256): a backup or snapshot of state.db carries its message text. Returns the rows."""
    uids = _state_db_text_uids(db_path)
    store = MessageStore(agent_id_for(db_path), dsn=dsn)
    count = 0
    try:
        with open(out_path, "w", encoding="utf-8") as out:
            for row in store.export_texts(uids):
                out.write(json.dumps(row, ensure_ascii=False) + "\n")
                count += 1
    finally:
        store.close()
    return count


class MessageTextRestoreError(ValueError):
    """A restored state.db points at message text the store cannot give its agent."""


def _remapped_uid(uid: str, agent: str) -> str:
    """``agent:<other>:<rest>`` as ``agent:<agent>:<rest>``; uids of another shape are left alone."""
    source, _, rest = uid.partition(":")
    owner, sep, tail = rest.partition(":")
    if source != SOURCE_AGENT or not sep or owner == agent:
        return uid
    return f"{SOURCE_AGENT}:{agent}:{tail}"


def _remap_state_db_uids(db_path: Path, agent: str) -> list[str]:
    """Point *db_path*'s transcript rows at *agent*'s uids (an archive restored under another profile still
    names its old agent); returns the distinct text uids it then references."""
    import sqlite3
    conn = sqlite3.connect(Path(db_path), timeout=30)
    try:
        if conn.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (PLACEMENT_TABLE,)).fetchone() is None:
            return []
        uids = [row[0] for row in conn.execute(
            f"SELECT DISTINCT text_uid FROM {PLACEMENT_TABLE} WHERE text_uid IS NOT NULL")]
        moved = [(new, old) for old in uids if (new := _remapped_uid(old, agent)) != old]
        if moved:
            with conn:
                conn.executemany(f"UPDATE {PLACEMENT_TABLE} SET text_uid = ? WHERE text_uid = ?", moved)
        return sorted({_remapped_uid(uid, agent) for uid in uids})
    finally:
        conn.close()


def _sidecar_rows(sidecar: Optional[Path], agent: str) -> list[dict[str, Any]]:
    """A backup's text rows, each checked (``check_text_row``) and renamed to *agent*'s uid; a row its old agent
    said (``speaker_ref`` ``agent:<old>``) is said by *agent* now."""
    if sidecar is None:
        return []
    try:
        with open(sidecar, encoding="utf-8-sig") as src:
            rows = [json.loads(line) for line in src if line.strip()]
    except (OSError, ValueError) as exc:
        raise MessageTextRestoreError(f"cannot read the backup's message text {sidecar.name}: {exc}") from exc
    for row in rows:
        if (damage := check_text_row(row)) is not None:
            raise MessageTextRestoreError(
                f"message text {row.get('uid') if isinstance(row, dict) else row!r} in {sidecar.name}: {damage}; "
                "the backup is damaged")
        renamed = _remapped_uid(row["uid"], agent)
        if renamed != row["uid"] and row.get("speaker_ref") == _agent_ref(row["uid"].split(":", 2)[1]):
            row["speaker_ref"] = _agent_ref(agent)
        row["uid"] = renamed
    return rows


def _stage_with_uids(incoming_db: Path, uids: dict[str, str], workdir: Path) -> Path:
    """A copy of *incoming_db* in *workdir* whose text_uids are mapped through *uids*; the incoming file is never
    changed."""
    import sqlite3
    staged = Path(workdir) / "state.db"
    with closing(sqlite3.connect(f"{Path(incoming_db).resolve().as_uri()}?mode=ro", uri=True)) as src, \
            closing(sqlite3.connect(staged)) as dst:
        src.backup(dst)
        with dst:
            dst.executemany(f"UPDATE {PLACEMENT_TABLE} SET text_uid = ? WHERE text_uid = ?",
                            [(new, old) for old, new in uids.items() if new != old])
    return staged


def _stored_payloads(store: MessageStore, uids: Iterable[str]) -> dict[str, Optional[str]]:
    """``uid -> payload_sha256`` of the rows among *uids* the store holds for *store*'s agent."""
    wanted, found = sorted(set(uids)), {}
    for start in range(0, len(wanted), 1000):
        with store._cursor() as cur:
            cur.execute("SELECT uid, native->>'payload_sha256' FROM memory.messages WHERE uid = ANY(%s)",
                        (wanted[start:start + 1000],))
            found.update(cur.fetchall())
    return found


def _refuse_other_payloads(rows: list[dict[str, Any]], found: dict[str, Optional[str]]) -> None:
    """MessageTextRestoreError naming the first archived row whose uid the destination already holds with another
    payload. Rows are the same text only when their whole payload digest is: equal content with other tool calls
    or API content is a different message, and keeping either one silently would change a transcript."""
    for row in rows:
        if row["uid"] in found and found[row["uid"]] != _row_payload_digest(row):
            raise MessageTextRestoreError(
                f"message text {row['uid']} is already in the store with another payload than the backup's "
                "(same uid, different text, tool calls or API content). Nothing was restored.")


def stage_text_restore(incoming_db: Path, destination_db: Path, sidecar: Optional[Path], workdir: Path, *,
                       dsn: Optional[str] = None) -> Path:
    """Get the message text of a state.db that is about to replace *destination_db* into the store, before the
    caller replaces anything. Returns the file to publish: *incoming_db*, or a copy in *workdir* whose text_uids
    name the destination's agent (a backup restored under another profile).

    1. Validate, changing nothing: *sidecar* (the backup's JSONL, or None) is read and every row checked
       (``check_text_row``); every text_uid *incoming_db* references must be in it or already readable by the
       destination agent, and a uid the destination already holds must hold the same full payload (payload_sha256;
       content_sha256 alone never decides it).
    2. Write the rows (ON CONFLICT DO NOTHING, so a re-run changes nothing) and refresh observed_at of every
       referenced row in one transaction, so the collection cannot take one before the caller publishes.
    Any failure raises MessageTextRestoreError with nothing written. After this returns, a failure of the caller's
    swap leaves only extra immutable rows here, which ``collect_unreferenced`` reclaims after its grace period."""
    import psycopg
    agent = agent_id_for(destination_db)
    rows = _sidecar_rows(sidecar, agent)
    raw = _state_db_text_uids(incoming_db)
    if not raw:  # no text to bring back: the restore needs no store
        return incoming_db
    uid_map = {uid: _remapped_uid(uid, agent) for uid in raw}
    store = MessageStore(agent, dsn=dsn)
    try:
        found = _stored_payloads(store, [*uid_map.values(), *(row["uid"] for row in rows)])
        _refuse_other_payloads(rows, found)
        referenced = sorted(set(uid_map.values()))
        archived = {row["uid"] for row in rows}
        missing = [uid for uid in referenced if uid not in archived and uid not in found]
        if missing:
            raise MessageTextRestoreError(
                f"{destination_db}: {len(missing)} message text(s) its transcript references are in neither the "
                f"backup nor the store for agent {agent!r} (first: {missing[0]}). Nothing was restored.")
        staged = _stage_with_uids(incoming_db, uid_map, workdir) if any(
            new != uid for uid, new in uid_map.items()) else incoming_db
        with store.write():
            store.import_texts(rows)
            touched: set[str] = set()
            for start in range(0, len(referenced), 1000):
                with store._writer_cursor() as cur:
                    cur.execute("UPDATE memory.messages SET observed_at = now() WHERE uid = ANY(%s) RETURNING uid",
                                (referenced[start:start + 1000],))
                    touched.update(row[0] for row in cur.fetchall())
            if len(touched) != len(referenced):
                raise MessageTextRestoreError(
                    f"{destination_db}: {len(referenced) - len(touched)} message text(s) vanished while restoring. "
                    "Nothing was restored.")
    except (StoreUnavailableError, psycopg.Error) as exc:
        raise MessageTextRestoreError(f"{destination_db}: cannot restore its message text: {exc}. "
                                      "Nothing was restored.") from exc
    finally:
        store.close()
    return staged

# uid prefixes that carry an agent name: its own turns, its heart journal, and the messages the Honcho import copied
# (``migrate memory`` writes ``honcho:<agent>:<public id>``). A move that skipped the last left them on the old name.
AGENT_UID_PREFIXES = (SOURCE_AGENT, "heart", "honcho")


def _agent_prefixes(old_agent: str, new_agent: str, source: str = SOURCE_AGENT) -> tuple[str, str]:
    return f"{source}:{old_agent}:", f"{source}:{new_agent}:"


def _agent_ref(agent: str) -> str:
    """The ``speaker_ref`` of a row *agent* said (migration 0013)."""
    return f"{SOURCE_AGENT}:{agent}"


def check_agent_move(old_agent: str, new_agent: str) -> None:
    """Validate a move of *old_agent*'s text to *new_agent*, changing nothing: the owner role connects
    (StoreUnavailableError otherwise) and no new uid is held by different text (MessageTextRestoreError)."""
    import psycopg
    conn = _owner_connection()
    try:
        for source in AGENT_UID_PREFIXES:
            old_prefix, new_prefix = _agent_prefixes(old_agent, new_agent, source)
            clash = conn.execute(
                "SELECT count(*), min(n.uid) FROM memory.messages o JOIN memory.messages n ON n.uid = %s || substr(o.uid, %s)"
                " WHERE o.agent_id = %s AND starts_with(o.uid, %s)"
                " AND n.native->>'payload_sha256' IS DISTINCT FROM o.native->>'payload_sha256'",
                (new_prefix, len(old_prefix) + 1, old_agent, old_prefix)).fetchone()
            if clash[0]:
                raise MessageTextRestoreError(
                    f"{clash[0]} message text(s) of {old_agent!r} would take uids that other text of {new_agent!r} already "
                    f"holds (first: {clash[1]}); nothing was moved")
        with conn.cursor() as cur:
            held = _lcm_records_of(cur, old_agent) and _lcm_records_of(cur, new_agent)
    except psycopg.Error as exc:
        raise StoreUnavailableError(f"cannot check the memory store: {exc}".strip()) from exc
    finally:
        conn.close()
    if held:
        raise MessageTextRestoreError(f"agent {new_agent!r} already has LCM records ({held}); nothing was moved")


def _follow_text_owner(cur, from_agent: str, to_agent: str) -> None:
    """Give *to_agent* what of *from_agent* belongs to a memory.messages row *to_agent* now has: the row's gateway
    notes (memory.message_parts, migration 0013), and the vec.chunks rows embedding it with their kind ``chunk``
    vectors (migration 0003). A store from before one of those migrations has none of its rows to move."""
    cur.execute("SELECT to_regclass('memory.message_parts') IS NOT NULL")
    if cur.fetchone()[0]:
        cur.execute("UPDATE memory.message_parts p SET agent_id = %s FROM memory.messages m"
                    " WHERE m.message_id = p.message_id AND p.agent_id = %s AND m.agent_id = %s",
                    (to_agent, from_agent, to_agent))
    cur.execute("SELECT to_regclass('vec.chunks') IS NOT NULL")
    if not cur.fetchone()[0]:
        return
    cur.execute("UPDATE vec.chunks c SET agent_id = %s FROM memory.messages m"
                " WHERE m.message_id = c.message_ids[1] AND c.agent_id = %s AND m.agent_id = %s",
                (to_agent, from_agent, to_agent))
    cur.execute("UPDATE vec.embeddings e SET agent_id = %s FROM vec.chunks c"
                " WHERE e.kind = 'chunk' AND e.item_id = c.chunk_id AND e.agent_id = %s AND c.agent_id = %s",
                (to_agent, from_agent, to_agent))


class MovedRows(list):
    """The new uids ``move_agent_rows`` gave text rows, and whether it moved the agent's LCM records too (a repeated
    move finds them moved already), so ``return_agent_rows`` undoes exactly that move."""
    lcm_moved = False


_LCM_COMMIT_COUNTER = "ctx.lcm_data_version"


def _lcm_tables(cur) -> list[str]:
    """The ctx tables that key rows by agent (LCM-X's records, migration 0007); none on a store from before it."""
    cur.execute("SELECT format('%I.%I', n.nspname, c.relname) FROM pg_class c"
                " JOIN pg_namespace n ON n.oid = c.relnamespace"
                " JOIN pg_attribute a ON a.attrelid = c.oid AND a.attname = 'agent_id' AND NOT a.attisdropped"
                " WHERE n.nspname = 'ctx' AND c.relkind IN ('r', 'p') AND NOT c.relispartition ORDER BY 1")
    return [row[0] for row in cur.fetchall()]


def _lcm_records_of(cur, agent: str) -> Optional[str]:
    """The first ctx table (or ``vec.embeddings`` for summary vectors) holding rows of *agent*, or None. The commit
    counter behind PRAGMA data_version (ctx.lcm_data_version) records nothing of the agent's and is not counted."""
    for table in _lcm_tables(cur):
        if table == _LCM_COMMIT_COUNTER:
            continue
        cur.execute(f"SELECT 1 FROM {table} WHERE agent_id = %s LIMIT 1", (agent,))
        if cur.fetchone():
            return table
    cur.execute("SELECT to_regclass('vec.embeddings') IS NOT NULL")
    if cur.fetchone()[0]:
        cur.execute("SELECT 1 FROM vec.embeddings WHERE kind = 'summary' AND agent_id = %s LIMIT 1", (agent,))
        if cur.fetchone():
            return "vec.embeddings"
    return None


def _follow_lcm_owner(cur, from_agent: str, to_agent: str) -> None:
    """Give *to_agent* every LCM-X record of *from_agent*: the rows of each ctx table, its summary vectors
    (vec.embeddings kind ``summary``), and its placements' text uids (``agent:<from>:`` -> ``agent:<to>:``, the
    uids its text now has). *to_agent* must hold none (``_lcm_records_of``), so the move back is exactly this one.
    ctx's foreign keys lead with agent_id and do not cascade, and ctx.lcm_memory_events refuses any UPDATE, so the
    owner moves the rows with triggers and key checks off (session_replication_role, this transaction only): every
    table moves in the same transaction, the text each placement names is the text it named, and nothing for the
    triggers to record changes. A store from before migration 0007 has no ctx tables and nothing to move."""
    tables = _lcm_tables(cur)
    if not tables:
        return
    from_prefix, to_prefix = _agent_prefixes(from_agent, to_agent)
    cur.execute("SET LOCAL session_replication_role = replica")
    if _LCM_COMMIT_COUNTER in tables:  # the moved counter takes the place of any count *to_agent* had
        cur.execute(f"DELETE FROM {_LCM_COMMIT_COUNTER} WHERE agent_id = %s", (to_agent,))
    for table in tables:
        cur.execute(f"UPDATE {table} SET agent_id = %s WHERE agent_id = %s", (to_agent, from_agent))
    cur.execute("UPDATE ctx.lcm_messages SET text_uid = %s || substr(text_uid, %s)"
                " WHERE agent_id = %s AND starts_with(text_uid, %s)",
                (to_prefix, len(from_prefix) + 1, to_agent, from_prefix))
    cur.execute("SELECT to_regclass('vec.embeddings') IS NOT NULL")
    if cur.fetchone()[0]:
        cur.execute("UPDATE vec.embeddings SET agent_id = %s WHERE kind = 'summary' AND agent_id = %s",
                    (to_agent, from_agent))
    cur.execute("SET LOCAL session_replication_role = origin")


def _remap_heart_evidence(cur, uids: Sequence[str], from_agent: str, to_agent: str) -> None:
    """Move structured citations with their conversation rows; the originally written text stays immutable."""
    from_prefix, to_prefix = _agent_prefixes(from_agent, to_agent)
    cur.execute(
        "UPDATE memory.messages SET native = jsonb_set(native, '{evidence}',"
        " (SELECT coalesce(jsonb_agg(CASE WHEN starts_with(ref.uid, %s)"
        " THEN %s || substr(ref.uid, %s) ELSE ref.uid END ORDER BY ref.ordinal), '[]'::jsonb)"
        " FROM jsonb_array_elements_text(native->'evidence') WITH ORDINALITY AS ref(uid, ordinal)))"
        " WHERE source = 'heart' AND uid = ANY(%s)",
        (from_prefix, to_prefix, len(from_prefix) + 1, list(uids)))


def _remap_source_ids(cur, uids: Sequence[str], from_agent: str, to_agent: str) -> None:
    """Remap whole msg: reference prefixes, preserving list order and unrelated references."""
    for source in AGENT_UID_PREFIXES:
        from_prefix, to_prefix = _agent_prefixes(from_agent, to_agent, source)
        # Padding makes the first token follow the same space boundary as every later token.
        cur.execute(
            "UPDATE memory.messages SET source_id = substr(replace(' ' || source_id, %s, %s), 2)"
            " WHERE uid = ANY(%s) AND strpos(' ' || source_id, %s) > 0",
            (" msg:" + from_prefix, " msg:" + to_prefix, list(uids), " msg:" + from_prefix))


def move_agent_rows(old_agent: str, new_agent: str) -> MovedRows:
    """Hand *old_agent*'s text rows to *new_agent* in one transaction (as the owner role: row-level security keeps
    lina_app inside one agent): agent_id and the uid prefixes ``agent:<old>:`` and ``heart:<old>:`` follow the name.
    Heart evidence and source references follow the uids in the same transaction. A row whose new
    uid already holds the same text stays where it is (its copy is there); one held by other text fails the move.
    A moved row the old agent said (``speaker_ref`` ``agent:<old>``) is said by the new one. The gateway's notes, the
    embedded text and the vectors of the moved rows move with them (``_follow_text_owner``), and so do the agent's
    LCM-X records (``_follow_lcm_owner``) unless *new_agent* has its own. The rows of a core turn (``turn_id``) are
    not the profile's transcript but the turn's, and stay with the agent row the turn names. Returns the new uids, so
    ``return_agent_rows`` can undo exactly this move."""
    import psycopg
    conn = _owner_connection()
    try:
        with conn.transaction(), conn.cursor() as cur:
            moved = MovedRows()
            for source in AGENT_UID_PREFIXES:
                old_prefix, new_prefix = _agent_prefixes(old_agent, new_agent, source)
                cur.execute(
                    "UPDATE memory.messages o SET agent_id = %s, uid = %s || substr(o.uid, %s),"
                    " speaker_ref = CASE WHEN o.speaker_ref = %s THEN %s ELSE o.speaker_ref END"
                    " WHERE o.agent_id = %s AND starts_with(o.uid, %s) AND o.turn_id IS NULL AND NOT EXISTS (SELECT 1 FROM memory.messages n"
                    " WHERE n.uid = %s || substr(o.uid, %s) AND n.native->>'payload_sha256' = o.native->>'payload_sha256')"
                    " RETURNING o.uid",
                    (new_agent, new_prefix, len(old_prefix) + 1, _agent_ref(old_agent), _agent_ref(new_agent), old_agent,
                     old_prefix, new_prefix, len(old_prefix) + 1))
                moved.extend(row[0] for row in cur.fetchall())
            _remap_heart_evidence(cur, moved, old_agent, new_agent)
            _remap_source_ids(cur, moved, old_agent, new_agent)
            _follow_text_owner(cur, old_agent, new_agent)
            if _lcm_records_of(cur, old_agent):
                held = _lcm_records_of(cur, new_agent)
                if held:
                    raise MessageTextRestoreError(
                        f"agent {new_agent!r} already has LCM records ({held}); nothing was moved")
                _follow_lcm_owner(cur, old_agent, new_agent)
                moved.lcm_moved = True
            return moved
    except psycopg.Error as exc:
        raise StoreUnavailableError(
            f"could not move message text from agent {old_agent!r} to {new_agent!r}: {exc}".strip()) from exc
    finally:
        conn.close()


def return_agent_rows(uids: Sequence[str], old_agent: str, new_agent: str) -> None:
    """Undo ``move_agent_rows``: the rows it moved (*uids*) go back to *old_agent*."""
    conn = _owner_connection()
    try:
        with conn.transaction(), conn.cursor() as cur:
            restored = []
            for source in AGENT_UID_PREFIXES:
                old_prefix, new_prefix = _agent_prefixes(old_agent, new_agent, source)
                cur.execute("UPDATE memory.messages SET agent_id = %s, uid = %s || substr(uid, %s),"
                            " speaker_ref = CASE WHEN speaker_ref = %s THEN %s ELSE speaker_ref END"
                            " WHERE uid = ANY(%s) AND starts_with(uid, %s) RETURNING uid",
                            (old_agent, old_prefix, len(new_prefix) + 1, _agent_ref(new_agent), _agent_ref(old_agent),
                             list(uids), new_prefix))
                restored.extend(row[0] for row in cur.fetchall())
            # Citation updates fire the grade trigger, so their original targets must already exist.
            _remap_heart_evidence(cur, restored, new_agent, old_agent)
            _remap_source_ids(cur, restored, new_agent, old_agent)
            _follow_text_owner(cur, new_agent, old_agent)
            if getattr(uids, "lcm_moved", False):
                _follow_lcm_owner(cur, new_agent, old_agent)
    finally:
        conn.close()


def move_agent_texts(db_path: Path, old_agent: str, new_agent: str) -> int:
    """``move_agent_rows``, then point *db_path*'s transcript at the moved uids (one SQLite transaction). Both
    steps leave what is already on ``agent:<new>:`` alone, so running this again repairs an interrupted rename.
    Returns the rows moved."""
    moved = move_agent_rows(old_agent, new_agent)
    if Path(db_path).exists():
        _remap_state_db_uids(db_path, new_agent)
    return len(moved)

def collect_session_db_text(db: Any, *, older_than_days: float = DEFAULT_COLLECT_DAYS) -> int:
    """``collect_unreferenced`` for a SessionDB's agent, counting references in its state.db."""
    store = db.message_store
    return store.collect_unreferenced(
        lambda uids: db._read_retrying_ioerr(lambda conn: held_text_uids(conn, uids)) | store.held_by_context(uids),
        older_than_days=older_than_days)


@dataclass(frozen=True)
class ExternalMessage:
    """Sanitized collector payload; event identity is provenance, not version identity."""
    uid: str
    content: str
    author: str
    conversation_id: str
    timestamp: str
    native: str
    digest: str
    ingest_path: str


@dataclass(frozen=True)
class ExternalBatch:
    messages: tuple[ExternalMessage, ...]
    lines: int
    offset: int
    prefix_sha256: str


def _put_external_message(conn, message: ExternalMessage) -> int:
    """Preserve every distinct version and advance only the winning current-head projection."""
    base = conn.execute("SELECT native->>'payload_sha256' FROM memory.messages WHERE uid = %s",
                        (message.uid,)).fetchone()
    uid = message.uid if base is None or base[0] == message.digest else f"{message.uid}#{message.digest[:16]}"
    written = conn.execute(
        "INSERT INTO memory.messages (uid, source, agent_id, scope, role, content, author, conversation_id,"
        " ts, native, content_sha256) VALUES (%s, 'messages', NULL, 'agents', 'user', %s, %s, %s,"
        " %s::timestamptz, %s::jsonb, %s) ON CONFLICT (uid) DO NOTHING RETURNING uid",
        (uid, message.content, message.author, message.conversation_id, message.timestamp, message.native,
         _sha256(message.content))).fetchone()
    conn.execute(
        "INSERT INTO memory.external_message_heads (uid, current_uid, ingest_path) VALUES (%s, %s, %s)"
        " ON CONFLICT (uid) DO UPDATE SET current_uid = EXCLUDED.current_uid, ingest_path = EXCLUDED.ingest_path"
        " WHERE NOT (external_message_heads.ingest_path = 'archive' AND EXCLUDED.ingest_path = 'live')"
        " AND (external_message_heads.current_uid, external_message_heads.ingest_path)"
        " IS DISTINCT FROM (EXCLUDED.current_uid, EXCLUDED.ingest_path)",
        (message.uid, uid, message.ingest_path))
    return int(written is not None)


def external_messages_status() -> tuple[int, Optional[str]]:
    """Stored external row count and latest collection timestamp, without collector identifiers."""
    with _owner_connection() as conn:
        count, collected_at = conn.execute(
            "SELECT count(*), max(observed_at) FROM memory.messages m WHERE source = 'messages'"
            f" AND NOT {hidden_message('m')}"
        ).fetchone()
    return count, collected_at.isoformat() if collected_at is not None else None


def ingest_external_batch(spool: str, read_batch: Callable[[int, str], ExternalBatch]) -> tuple[ExternalBatch, int]:
    """Atomically consume complete lines, their immutable versions and the owner-only cursor.

    A transaction lock serializes all spools: collector uids are global, so distinct paths must not race
    for the unversioned uid or its current head. The reader verifies the prefix while this lock is held.
    """
    with _owner_connection() as conn:
        conn.execute("SELECT pg_advisory_xact_lock(4210018)")
        cursor = conn.execute(
            "SELECT byte_offset, prefix_sha256 FROM memory.external_message_cursors WHERE spool = %s",
            (spool,)).fetchone()
        offset, digest = cursor if cursor else (0, hashlib.sha256(b'').hexdigest())
        batch = read_batch(offset, digest)
        inserted = sum(_put_external_message(conn, message) for message in batch.messages)
        if batch.offset != offset:
            conn.execute(
                "INSERT INTO memory.external_message_cursors (spool, byte_offset, prefix_sha256) VALUES (%s, %s, %s)"
                " ON CONFLICT (spool) DO UPDATE SET byte_offset = EXCLUDED.byte_offset,"
                " prefix_sha256 = EXCLUDED.prefix_sha256", (spool, batch.offset, batch.prefix_sha256))
        return batch, inserted

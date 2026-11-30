"""Superuser snapshot of the store, to show that reading it changed nothing (lina#928)."""

from __future__ import annotations

from collections.abc import Mapping
from types import MappingProxyType
from typing import Final

from psycopg import sql

from tests._fixtures.memory_store import _connect

_USER_SCHEMA: Final = r"n.nspname NOT LIKE 'pg\_%' AND n.nspname <> 'information_schema'"
_CATALOG: Final = MappingProxyType({
    "schemas": "SELECT n.nspname, n.nspacl::text FROM pg_namespace n WHERE {schema}",
    "columns": "SELECT n.nspname, c.relname, c.relkind, c.relacl::text, c.relrowsecurity, c.relforcerowsecurity,"
               " a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull,"
               " pg_get_expr(d.adbin, d.adrelid)"
               " FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace"
               " LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped"
               " LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum WHERE {schema}",
    "indexes": "SELECT n.nspname, c.relname, pg_get_indexdef(c.oid) FROM pg_class c"
               " JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('i', 'I') AND {schema}",
    "constraints": "SELECT n.nspname, c.conname, pg_get_constraintdef(c.oid) FROM pg_constraint c"
                   " JOIN pg_namespace n ON n.oid = c.connamespace WHERE {schema}",
    "views": "SELECT n.nspname, c.relname, c.reloptions::text, pg_get_viewdef(c.oid) FROM pg_class c"
             " JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('v', 'm') AND {schema}",
    "policies":"SELECT p.* FROM pg_policies p",
    "triggers": "SELECT n.nspname, c.relname, pg_get_triggerdef(t.oid) FROM pg_trigger t"
                " JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace"
                " WHERE NOT t.tgisinternal AND {schema}",
    "functions": "SELECT n.nspname, p.proname, pg_get_function_identity_arguments(p.oid), p.prosrc, p.prosecdef,"
                 " p.proacl::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE {schema}",
})


def snapshot(admin_dsn: str) -> dict[str, object]:
    """Catalog definitions, sequence positions and a (count, checksum) per table, bypassing row-level security.

    The checksum covers each row's ``xmin``, so an update that writes the same values still shows.
    """
    state: dict[str, object] = {}
    with _connect(admin_dsn) as conn:
        for kind, query in _CATALOG.items():
            state[f"catalog:{kind}"] = sorted(map(repr, conn.execute(query.format(schema=_USER_SCHEMA)).fetchall()))
        for schema, name, last in conn.execute("SELECT schemaname, sequencename, last_value FROM pg_sequences"):
            state[f"sequence:{schema}.{name}"] = last
        tables = conn.execute(
            "SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace"
            f" WHERE c.relkind IN ('r', 'm') AND {_USER_SCHEMA}"
        ).fetchall()
        for schema, name in tables:
            state[f"table:{schema}.{name}"] = conn.execute(sql.SQL(
                "SELECT count(*), md5(coalesce(string_agg(h, '' ORDER BY h), ''))"
                " FROM (SELECT md5(t.xmin::text || t::text) AS h FROM {} t) hashed"
            ).format(sql.Identifier(schema, name))).fetchone()
    return state


def changed(before: Mapping[str, object], after: Mapping[str, object]) -> list[str]:
    """Names of what differs; never row contents."""
    return sorted(key for key in before.keys() | after.keys() if before.get(key) != after.get(key))

"""Replay object identities and search paths in migration order."""

from __future__ import annotations

from collections.abc import Iterator
from typing import NamedTuple

from domain_sql_tokens import migration_statements, sql_tokens, unquote

SearchPath = tuple[str, ...]
Tokens = list[tuple[str, str]]
Key = tuple[str, str, str, tuple[str, ...]]
DEFAULT_PATH = ("public",)


class Definition(NamedTuple):
    path: str
    body: Tokens
    declared: SearchPath
    override: SearchPath | None
    row_types: tuple[str, ...]

    @property
    def search(self) -> SearchPath:
        return self.declared if self.override is None else self.override


def path_names(tokens: Tokens) -> SearchPath:
    names = []
    for kind, value in tokens:
        if kind == "value":
            names.extend(word for tag, word in sql_tokens(unquote(value)) if tag in {"name", "quoted"})
        elif kind in {"name", "quoted"}:
            names.append(value)
    # No login-specific schema is available during a static migration replay.
    return tuple(name for name in names if name != "$user")


def setting(tokens: Tokens, current: SearchPath) -> SearchPath | None:
    """Read a SET or RESET clause without consuming subsequent function options."""
    words = [v for _, v in tokens]
    if words[:2] in (["reset", "all"], ["reset", "search_path"]):
        return DEFAULT_PATH
    i = 2 if words[1:2] in (["local"], ["session"]) else 1
    if words[:1] != ["set"] or words[i:i + 1] != ["search_path"]:
        return None
    if words[i + 1:i + 3] == ["from", "current"]:
        return current
    if words[i + 2:i + 3] == ["default"]:
        return DEFAULT_PATH
    end = i + 3
    while words[end:end + 1] == [","]:
        end += 2
    return path_names(tokens[i + 2:end])


def scoped_statements(sql: str) -> Iterator[tuple[SearchPath, Tokens]]:
    """Each migration starts with reset session settings. Local changes expire at transaction end."""
    session = active = DEFAULT_PATH
    for tokens in migration_statements(sql_tokens(sql)):
        words = [v for _, v in tokens]
        if words[0] in {"commit", "end", "rollback"}:
            active = session
            continue
        changed = setting(tokens, active)
        local = words[1:2] == ["local"]
        if words[0] in {"select", "perform"} and "set_config" in words:
            i = words.index("set_config")
            if (i + 6 < len(words) and tokens[i + 2][0] == tokens[i + 4][0] == "value"
                    and unquote(words[i + 2]).lower() == "search_path"):
                changed = path_names(tokens[i + 4:i + 5])
                local = words[i + 6] in {"true", "on", "1"}
        if changed is None:
            yield active, tokens
        else:
            active = changed
            if not local:
                session = active


def input_type(argument: list[str]) -> str:
    """Keep the full type whether the declaration includes a parameter name or just a type."""
    if "(" in argument:
        argument = argument[:argument.index("(")] + argument[argument.index(")") + 1:]
    if argument[0] in {"in", "inout", "variadic"}:
        argument = argument[1:]
    compound = {("double", "precision"), ("character", "varying"), ("char", "varying"), ("bit", "varying"),
                ("national", "char"), ("national", "character"), ("timestamp", "with"), ("timestamp", "without"),
                ("time", "with"), ("time", "without")}
    if len(argument) > 1 and argument[1] not in {".", "[", "(", "%", "array"} and tuple(argument[:2]) not in compound:
        argument = argument[1:]
    name = " ".join(argument).removesuffix(" array").replace(" [ ]", "")
    normalized = {
        "int": "integer",
        "int4": "integer",
        "int8": "bigint",
        "int2": "smallint",
        "bool": "boolean",
        "varchar": "character varying",
        "decimal": "numeric",
        "float8": "double precision",
        "float4": "real",
        "timestamptz": "timestamp with time zone",
        "timestamp": "timestamp without time zone",
        "timetz": "time with time zone",
        "time": "time without time zone",
    }.get(name, name)
    return normalized + ("[]" if argument[-1] in {"]", "array"} else "")


def signature(words: list[str], start: int) -> tuple[tuple[str, ...], tuple[str, ...], int]:
    """OUT types are dependencies, but only input types identify an overload."""
    inputs, outputs = [], []
    argument: list[str] = []
    depth = 0
    for i in range(start + 1, len(words)):
        word = words[i]
        if not depth and word in {",", ")"}:
            if argument:
                types = outputs if argument[0] == "out" else inputs
                if argument[0] == "out":
                    argument = argument[1:]
                for marker in ("default", "="):
                    if marker in argument:
                        argument = argument[:argument.index(marker)]
                types.append(input_type(argument))
            if word == ")":
                return tuple(inputs), tuple(outputs), i + 1
            argument = []
        else:
            depth += word in {"(", "["}
            depth -= word in {")", "]"}
            argument.append(word)
    return tuple(inputs), tuple(outputs), len(words)


def result_types(words: list[str], i: int) -> tuple[str, ...]:
    if words[i:i + 1] != ["returns"]:
        return ()
    i += 1
    if words[i:i + 1] == ["setof"]:
        i += 1
    if words[i:i + 2] == ["table", "("]:
        return signature(words, i + 1)[0]
    end = i + 3 if words[i + 1:i + 2] == ["."] else i + 1
    return (" ".join(words[i:end]),)


def definition_body(tokens: list[tuple[str, str]]) -> list[tuple[str, str]]:
    """Find the body before any AS aliases inside a query."""
    for i, token in enumerate(tokens):
        if token == ("name", "as"):
            if i + 1 < len(tokens) and tokens[i + 1][0] == "value":
                return sql_tokens(unquote(tokens[i + 1][1]))
            return tokens[i + 1:]
        if token == ("name", "return") or tokens[i:i + 2] == [("name", "begin"), ("name", "atomic")]:
            return tokens[i:]
    return []


def routine_path(options: Tokens, search: SearchPath) -> SearchPath | None:
    for i, (kind, word) in enumerate(options):
        if kind == "name" and word in {"begin", "return"}:
            break
        if kind == "name" and word in {"set", "reset"}:
            changed = setting(options[i:], search)
            if changed is not None:
                return changed
    return None


class Catalog:
    """Retain historical names for Rust strings and live definitions for SQL lookup."""

    def __init__(self) -> None:
        self.names: set[tuple[str, str]] = set()
        self.definitions: dict[Key, Definition] = {}

    def lookup(self, kind: str, search: SearchPath, name: str, args: tuple[str, ...] | None) -> Key | None:
        kinds = {"routine": {"function", "procedure"}, "relation": {"table", "view"}}.get(kind, {kind})
        for schema in search:
            matches = [key for key in self.definitions if key[0] in kinds and key[1:3] == (schema, name)
                       and (args is None or key[3] == args)]
            if matches:
                return matches[0] if len(matches) == 1 else None
        return None

    def replay(self, path: str, sql: str) -> None:
        for search, tokens in scoped_statements(sql):
            words = [word for _, word in tokens]
            action = words[0]
            if action not in {"create", "alter", "drop"}:
                continue
            replace = words[1:3] == ["or", "replace"]
            i = 3 if replace else 1
            if words[i:i + 1] in (["materialized"], ["unlogged"], ["recursive"]):
                i += 1
            if i >= len(words) or words[i] not in {"function", "procedure", "routine", "view", "table"}:
                continue
            kind = words[i]
            i += 1
            if words[i:i + 3] == ["if", "not", "exists"]:
                i += 3
            elif words[i:i + 2] == ["if", "exists"]:
                i += 2
            if tokens[i:i + 1] == [("name", "only")]:
                i += 1
            while i < len(words):
                homes = search
                if words[i + 1:i + 2] == ["."]:
                    homes = (words[i],)
                    i += 2
                name = words[i]
                i += 1
                types: tuple[str, ...] = ()
                args: tuple[str, ...] | None = ()
                if kind in {"function", "procedure", "routine"}:
                    if words[i:i + 1] == ["("]:
                        args, outputs, i = signature(words, i)
                        types = args + outputs + result_types(words, i)
                    else:
                        args = None
                if action == "create":
                    owner = next((s for s in homes if s not in {"public", "pg_catalog", "pg_temp"}), "public")
                    key = kind, owner, name, args or ()
                    # Tables and views share a namespace. Only OR REPLACE can change a live definition.
                    namespace = "relation" if kind in {"table", "view"} else "routine"
                    existing = self.lookup(namespace, (owner,), name, args)
                    if existing is not None and not (replace and existing == key):
                        break
                    self.names.add((owner, name))
                    body = [] if kind == "table" else definition_body(tokens[i:])
                    override = routine_path(tokens[i:], search) if kind in {"function", "procedure"} else None
                    self.definitions[key] = Definition(path, body, search, override, types)
                    break
                lookup_kind = "relation" if action == "alter" and kind == "table" else kind
                key = self.lookup(lookup_kind, homes, name, args)
                if action == "alter":
                    if key is not None:
                        self.alter(key, tokens[i:], search)
                    break
                if key is not None:
                    del self.definitions[key]
                if words[i:i + 1] != [","]:
                    break
                i += 1

    def alter(self, key: Key, options: Tokens, search: SearchPath) -> None:
        kind, owner, name, args = key
        words = [word for _, word in options]
        if words[:2] == ["set", "schema"]:
            owner = words[2]
        elif words[:2] == ["rename", "to"]:
            name = words[2]
        elif kind in {"function", "procedure"}:
            override = routine_path(options, search)
            if override is not None:
                if words[0] == "reset" or words[-1] == "default":
                    override = None
                self.definitions[key] = self.definitions[key]._replace(override=override)
            return
        else:
            return
        self.names.add((owner, name))
        self.definitions[kind, owner, name, args] = self.definitions.pop(key)

"""Relation positions in migration queries. Parentheses delimit query and join scopes."""

from __future__ import annotations

from domain_sql_catalog import Definition, SearchPath, Tokens

QUERY = {"select", "table", "with", "values", "insert", "update", "delete", "merge"}
SET_OPS = {"union", "intersect", "except"}
FROM_END = {"where", "group", "having", "window", "order", "limit", "offset", "fetch", "for",
            "returning", "loop", ";"} | SET_OPS


class Level:
    """One sequence of peer tokens. A child occupies one position, including all its commas."""

    def __init__(self) -> None:
        self.words: list[str] = []
        self.quoted: dict[int, str] = {}
        self.children: dict[int, Level] = {}

    @classmethod
    def parse(cls, tokens: Tokens) -> Level:
        stack = [cls()]
        for kind, word in tokens:
            level = stack[-1]
            if kind == "quoted":
                # Only identifier positions may see the spelling of a quoted name.
                level.quoted[len(level.words)] = word
                word = '""'
            elif word in {"(", "["}:
                child = cls()
                level.children[len(level.words)] = child
                stack.append(child)
            elif word in {")", "]"} and len(stack) > 1:
                stack.pop()
                continue
            level.words.append(word)
        return stack[0]

    def at(self, i: int) -> str:
        return self.words[i] if 0 <= i < len(self.words) else ""

    def is_query(self) -> bool:
        return self.at(0) in QUERY or (self.at(0) == "(" and self.at(1) in SET_OPS)

    def identifier(self, i: int) -> str:
        return self.quoted.get(i, self.at(i))

    def name(self, i: int) -> tuple[str, str, int]:
        if self.at(i + 1) == ".":
            return self.identifier(i), self.identifier(i + 2), i + 3
        return "", self.identifier(i), i + 1


class Relations:
    def __init__(self, tables: set[tuple[str, str]], definition: Definition) -> None:
        self.tables = tables
        self.search = definition.search
        self.found: set[tuple[str, str, str]] = set()
        for row_type in definition.row_types:
            parts = row_type.removesuffix("[]").split(" . ")
            if len(parts) == 1:
                self.record("", parts[0], search=definition.declared)
            elif len(parts) == 2:
                self.record(parts[0], parts[1])
        self.query(Level.parse(definition.body), frozenset())

    def record(self, schema: str, name: str, rule: str = "read", *, search: SearchPath | None = None) -> None:
        homes = (schema,) if schema else self.search if search is None else search
        for home in homes:
            if (home, name) in self.tables:
                self.found.add((rule, home, name))
                return

    def with_clause(self, level: Level, i: int, visible: frozenset[str]) -> tuple[int, frozenset[str]]:
        """Ordinary CTEs see earlier siblings. Recursive CTEs see the entire WITH list."""
        recursive = level.at(i) == "recursive"
        i += recursive
        bindings = []
        while i < len(level.words):
            name = level.identifier(i)
            j = i + 1
            if level.at(j) == "(":
                j += 1
            if level.at(j) != "as":
                break
            j += 1
            if level.at(j) == "not":
                j += 1
            if level.at(j) == "materialized":
                j += 1
            if j not in level.children:
                break
            bindings.append((name, level.children[j]))
            i = j + 1
            if level.at(i) != ",":
                break
            i += 1
        if recursive:
            visible = visible.union(name for name, _ in bindings)
        for name, child in bindings:
            self.query(child, visible)
            visible = visible | {name}
        return i, visible

    def nested(self, level: Level, visible: frozenset[str]) -> None:
        """Only subqueries introduce FROM inside expressions such as extract(... FROM ...)."""
        if level.is_query():
            self.query(level, visible)
        else:
            for child in level.children.values():
                self.nested(child, visible)

    def source(self, level: Level, i: int, visible: frozenset[str]) -> int:
        while level.at(i) in {"lateral", "only"}:
            i += 1
        if i in level.children:
            child = level.children[i]
            if child.is_query():
                self.query(child, visible)
            else:
                self.from_list(child, 0, visible)
            return i + 1
        schema, name, end = level.name(i)
        if level.at(end) != "(" and (schema or name not in visible):
            self.record(schema, name)
        return end

    def from_list(self, level: Level, i: int, visible: frozenset[str]) -> int:
        """A FROM item starts the list or follows JOIN or a comma. ON and USING belong to the join."""
        i = self.source(level, i, visible)
        while i < len(level.words):
            word = level.at(i)
            if word in FROM_END or (word == "on" and level.at(i + 1) == "conflict"):
                break
            if word == "when" and (level.at(i + 1) == "matched" or level.words[i + 1:i + 3] == ["not", "matched"]):
                break
            if word in {",", "join"}:
                i = self.source(level, i + 1, visible)
                continue
            if i in level.children:
                self.nested(level.children[i], visible)
            i += 1
        return i

    def target(self, level: Level, i: int) -> int:
        if level.at(i) == "only":
            i += 1
        if i in level.children:
            self.target(level.children[i], 0)
            return i + 1
        schema, name, end = level.name(i)
        self.record(schema, name, "write")
        return end

    def query(self, level: Level, inherited: frozenset[str]) -> None:
        visible = inherited
        i = 0
        while i < len(level.words):
            word, following = level.at(i), level.at(i + 1)
            if word == ";":
                visible = inherited
            elif word == "with" and following not in {"time", "ordinality"}:
                i, visible = self.with_clause(level, i + 1, visible)
                continue
            elif (word, following) in {("insert", "into"), ("merge", "into"), ("delete", "from")}:
                i = self.target(level, i + 2)
                continue
            elif word == "update" and following not in {"set", "of", ";", ""} and level.at(i - 1) != "for":
                i = self.target(level, i + 1)
                continue
            elif word == "truncate":
                i = self.target(level, i + 1 + (following == "table"))
                while level.at(i) == ",":
                    i = self.target(level, i + 1)
                continue
            elif word == "copy" and following != "(":
                schema, name, i = level.name(i + 1)
                if level.at(i) == "(":
                    i += 1
                self.record(schema, name, "write" if level.at(i) == "from" else "read")
            elif (word == "from" and level.at(i - 1) != "distinct") or word == "using":
                i = self.from_list(level, i + 1, visible)
                continue
            elif word == "table":
                i = self.source(level, i + 1, visible)
                continue
            elif word == "%" and following == "rowtype":
                schema = level.identifier(i - 3) if level.at(i - 2) == "." else ""
                self.record(schema, level.identifier(i - 1))
            elif i in level.children:
                self.nested(level.children[i], visible)
            i += 1

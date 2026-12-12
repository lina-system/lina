"""scripts/ci/check_domain_boundaries.py on small temporary trees: which crossings it reports and when it fails."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "check_domain_boundaries.py"
MIGRATION = """
CREATE SCHEMA talk; CREATE SCHEMA goals;
CREATE TABLE talk.messages (id bigint);
CREATE TABLE goals.todos (id bigint);
CREATE FUNCTION talk.lowest(x int) RETURNS int LANGUAGE sql AS $$ SELECT x $$;
-- Rollback: DROP TABLE goals.todos;
"""


def tree(tmp_path: Path, files: dict[str, str], allowlist: str = "", migrations: dict[str, str] | None = None) -> Path:
    for rel, text in {**{f"services/store/migrations/{k}": v for k, v in (migrations or {"0001_a.sql": MIGRATION}).items()},
                      **files, ".github/domain-boundary-allowlist.txt": allowlist}.items():
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / rel).write_text(text, encoding="utf-8")
    return tmp_path


def run(repo: Path, *args: str) -> tuple[int, str]:
    proc = subprocess.run([sys.executable, str(SCRIPT), "--repo", str(repo), *args],
                          capture_output=True, text=True, timeout=60, check=False)
    return proc.returncode, proc.stdout + proc.stderr


GOALS = "crates/lina-core/src/goals.rs"
TALK = "crates/lina-core/src/talk/run.rs"


def test_arrows_own_schema_tests_and_prose_pass(tmp_path: Path) -> None:
    repo = tree(tmp_path, {
        TALK: 'use crate::goals::{self, Todo};\nconst Q: &str = "SELECT id FROM talk.messages";\n',
        GOALS: (
            "// crate::talk::run is named only in this comment\n"
            'const DOC: &str = "see talk.messages in docs";\n'
            'const Q: &str = "SELECT id FROM goals.todos JOIN events USING (id)";\n'
            "#[cfg(test)]\nmod tests {\n    use crate::talk::run;\n"
            '    const Q: &str = "INSERT INTO talk.messages VALUES (1)";\n}\n'
        ),
        "crates/lina-core/src/goals/tests.rs": "use crate::talk;\n",
        "crates/lina-core/src/tools/open.rs": 'const Q: &str = "SELECT id FROM talk.messages";\n',
    })
    assert run(repo) == (0, "check_domain_boundaries: 0 known crossing(s), 0 new, 0 gone\n")


def test_reports_each_crossing_by_identity(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: (
        "use crate::talk::{self, run::{Engine, Turn as T}};\n"
        "fn f() { crate::talk::admit(); }\n"
        'const A: &str = "INSERT INTO talk.messages (id) SELECT talk.lowest(1)";\n'
        'const B: &str = r#"SELECT id FROM talk.messages"#;\n'
        'const C: &str = "UPDATE ONLY talk.messages SET id = 2";\n'
        'const D: &str = "TRUNCATE TABLE talk.messages";\n'
        'const E: &str = r#"SELECT 1 FROM "talk"."messages" JOIN "talk".lowest (1) ON true"#;\n'
        'const F: &str = "select 1 from TALK . Messages";\n'
    )})
    code, out = run(repo)
    assert code == 1
    assert [line for line in out.splitlines() if line.startswith("new")] == [f"new crossing: {GOALS} {rule}" for rule in (
        "call talk.lowest 2", "read talk.messages 3", "use crate::talk", "use crate::talk::admit",
        "use crate::talk::run::Engine", "use crate::talk::run::Turn", "write talk.messages 3")]


def test_a_new_crossing_fails_even_when_an_old_one_goes_and_the_count_stays(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: "use crate::talk::Said;\n"}, allowlist=f"{GOALS} use crate::talk::Turn\n")
    code, out = run(repo)
    assert code == 1
    assert f"new crossing: {GOALS} use crate::talk::Said" in out
    assert f"remove from .github/domain-boundary-allowlist.txt: {GOALS} use crate::talk::Turn" in out


def test_more_statements_on_a_listed_table_fail(tmp_path: Path) -> None:
    query = '"SELECT id FROM talk.messages"'
    repo = tree(tmp_path, {GOALS: f"const A: &str = {query};\nconst B: &str = {query};\n"},
                allowlist=f"{GOALS} read talk.messages\n")
    code, out = run(repo)
    assert code == 1 and "(allowlist has 1, code has 2)" in out


def test_a_removed_crossing_cannot_come_back(tmp_path: Path) -> None:
    listed = f"# debt\n{GOALS} use crate::talk::Turn\n{GOALS} write talk.messages 2\n"
    repo = tree(tmp_path, {GOALS: 'use crate::talk::Turn;\nconst A: &str = "DELETE FROM talk.messages";\n'},
                allowlist=listed)
    code, out = run(repo)
    assert code == 1 and f"{GOALS} write talk.messages" in out

    assert run(repo, "--shrink")[0] == 0
    assert (repo / ".github/domain-boundary-allowlist.txt").read_text() == (
        f"# debt\n{GOALS} use crate::talk::Turn\n{GOALS} write talk.messages\n")

    (repo / GOALS).write_text("const A: &str = \"DELETE FROM talk.messages\";\n")
    run(repo, "--shrink")
    (repo / GOALS).write_text('use crate::talk::Turn;\nconst A: &str = "DELETE FROM talk.messages";\n')
    code, out = run(repo)
    assert code == 1 and f"new crossing: {GOALS} use crate::talk::Turn" in out


@pytest.mark.parametrize(("later", "expected"), [
    ("", ["services/store/migrations table goals.routines"]),
    ("ALTER TABLE goals.routines SET SCHEMA public;", []),
    ("ALTER TABLE goals.routines RENAME TO plans;", []),
    ("DROP TABLE IF EXISTS goals.routines CASCADE;", []),
])
def test_shared_platform_tables_end_in_public(tmp_path: Path, later: str, expected: list[str]) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": "CREATE SCHEMA early; CREATE TABLE IF NOT EXISTS early.routines (id bigint);",
        "0002_b.sql": "CREATE SCHEMA goals; ALTER TABLE early.routines SET SCHEMA goals; DROP SCHEMA early;\n"
                      "-- Rollback: DROP TABLE goals.routines;",
        "0003_c.sql": later,
    })
    out = run(repo)[1]
    assert [line.removeprefix("new crossing: ") for line in out.splitlines() if line.startswith("new")] == expected


def test_sql_follows_a_renamed_table(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: 'const Q: &str = "SELECT 1 FROM talk.lines";\n'}, migrations={
        "0001_a.sql": MIGRATION, "0002_b.sql": "ALTER TABLE talk.messages RENAME TO lines;"})
    assert f"new crossing: {GOALS} read talk.lines" in run(repo)[1]


def test_unqualified_tables_follow_the_migrations_search_path(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": (
            "CREATE SCHEMA goals; SET search_path TO goals, public;\n"
            "CREATE FUNCTION goals.f() RETURNS int LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT 1 $$;\n"
            "CREATE TABLE fires (id bigint);"
        ),
        "0002_b.sql": "CREATE TABLE nodes (id bigint); SET LOCAL search_path TO goals, public; CREATE TABLE routines (id bigint);",
    })
    out = run(repo)[1]
    assert [line.removeprefix("new crossing: ") for line in out.splitlines() if line.startswith("new")] == [
        "services/store/migrations table goals.fires", "services/store/migrations table goals.routines"]


def test_ddl_inside_a_function_body_is_not_replayed_but_a_do_block_is(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": (
        "CREATE SCHEMA goals; CREATE TABLE goals.fires (id bigint); CREATE TABLE goals.nodes (id bigint);\n"
        "CREATE FUNCTION goals.later() RETURNS void LANGUAGE plpgsql AS $body$\n"
        "BEGIN ALTER TABLE goals.fires SET SCHEMA public; END $body$;\n"
        "DO $$ BEGIN ALTER TABLE goals.nodes SET SCHEMA public; END $$;"
    )})
    out = run(repo)[1]
    assert [line.removeprefix("new crossing: ") for line in out.splitlines() if line.startswith("new")] == [
        "services/store/migrations table goals.fires"]

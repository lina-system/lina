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
    if migrations is None:
        migrations = {"0001_a.sql": MIGRATION}
    for rel, text in {**{f"storage/postgres/migrations/{k}": v for k, v in migrations.items()},
                      **files, ".github/domain-boundary-allowlist.txt": allowlist}.items():
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / rel).write_text(text, encoding="utf-8")
    return tmp_path


def run(repo: Path, *args: str) -> tuple[int, str]:
    proc = subprocess.run([sys.executable, str(SCRIPT), "--repo", str(repo), *args],
                          capture_output=True, text=True, timeout=60, check=False)
    return proc.returncode, proc.stdout + proc.stderr


GOALS = "core/src/goals.rs"
TALK = "core/src/talk/run.rs"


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
        "core/src/goals/tests.rs": "use crate::talk;\n",
    })
    assert run(repo) == (0, "check_domain_boundaries: 0 known crossing(s), 0 new, 0 gone\n")


def test_channels_arrows_allow_calls_but_keep_tables_private(tmp_path: Path) -> None:
    channels = "core/src/channels/mod.rs"
    repo = tree(tmp_path, {
        TALK: 'use crate::channels;\nconst Q: &str = "SELECT id FROM channels.messages";\n',
        "core/src/memory.rs": "use crate::channels;\n",
        channels: "use crate::{talk::forget, memory::forget, permissions, world};\n",
        GOALS: "use crate::channels;\n",
    }, migrations={"0001_a.sql": "CREATE SCHEMA channels; CREATE TABLE channels.messages (id bigint);"})
    code, out = run(repo)
    assert code == 1
    assert crossings(out) == [
        f"{channels} use crate::world",
        f"{GOALS} use crate::channels",
        f"{TALK} read channels.messages",
    ]


def test_capture_meets_only_memory_and_permissions_and_keeps_tables_private(tmp_path: Path) -> None:
    capture, memory = "core/src/capture/mod.rs", "core/src/memory.rs"
    migrations = {"0001_a.sql": "CREATE SCHEMA capture; CREATE TABLE capture.records (id bigint);"}
    allowed = {
        capture: 'use crate::{memory, permissions};\nconst Q: &str = "SELECT id FROM capture.records";\n',
        memory: "use crate::capture;\n",
    }
    assert run(tree(tmp_path / "allowed", allowed, migrations=migrations))[0] == 0

    others = ("channels", "goals", "permissions", "talk", "world")
    code, out = run(tree(tmp_path / "forbidden", {
        capture: "use crate::{channels, goals, talk, world};\n",
        memory: 'const Q: &str = "SELECT id FROM capture.records";\n',
        **{f"core/src/{domain}.rs": "use crate::capture;\n" for domain in others},
    }, migrations=migrations))
    assert code == 1
    assert crossings(out) == sorted([
        *(f"{capture} use crate::{domain}" for domain in ("channels", "goals", "talk", "world")),
        *(f"core/src/{domain}.rs use crate::capture" for domain in others),
        f"{memory} read capture.records",
    ])


def test_memory_reaches_only_talk_records_and_never_the_table(tmp_path: Path) -> None:
    memory = "core/src/memory/refine.rs"
    repo = tree(tmp_path, {memory: (
        "use crate::talk::{self, records::{self, Turn}, records_old, run};\n"
        "fn f() { crate::talk::records::forget(); }\n"
        'const Q: &str = "SELECT id FROM talk.messages";\n'
    )})
    assert crossings(run(repo)[1]) == [
        f"{memory} read talk.messages",
        f"{memory} use crate::talk",
        f"{memory} use crate::talk::records_old",
        f"{memory} use crate::talk::run",
    ]


def test_goals_reaches_only_talk_goals_and_never_the_table(tmp_path: Path) -> None:
    goals = "core/src/goals/session.rs"
    repo = tree(tmp_path, {goals: (
        "use crate::talk::{self, goals::{self, Turn}, goals_old, run};\n"
        "fn f() { crate::talk::goals::turn_exists(); }\n"
        'const Q: &str = "SELECT id FROM talk.messages";\n'
    )})
    assert crossings(run(repo)[1]) == [
        f"{goals} read talk.messages",
        f"{goals} use crate::talk",
        f"{goals} use crate::talk::goals_old",
        f"{goals} use crate::talk::run",
    ]


def test_reports_each_crossing_by_identity(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: (
        "use crate::talk::{self, run::{Engine, Turn as T}};\n"
        "fn f() { crate::talk::admit(); }\n"
        "use crate /* owning module */ ::talk :: Said;\n"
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
        "call talk.lowest 2", "read talk.messages 3", "use crate::talk", "use crate::talk::Said",
        "use crate::talk::admit", "use crate::talk::run::Engine", "use crate::talk::run::Turn", "write talk.messages 3")]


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
    listed = f"# debt\n{GOALS} use crate::talk::Turn\n{GOALS} write talk.messages 2  # since lina#1\n"
    repo = tree(tmp_path, {GOALS: 'use crate::talk::Turn;\nconst A: &str = "DELETE FROM talk.messages";\n'},
                allowlist=listed)
    code, out = run(repo)
    assert code == 1 and f"{GOALS} write talk.messages" in out

    assert run(repo, "--shrink")[0] == 0
    assert (repo / ".github/domain-boundary-allowlist.txt").read_text() == (
        f"# debt\n{GOALS} use crate::talk::Turn\n{GOALS} write talk.messages  # since lina#1\n")

    (repo / GOALS).write_text("const A: &str = \"DELETE FROM talk.messages\";\n")
    run(repo, "--shrink")
    (repo / GOALS).write_text('use crate::talk::Turn;\nconst A: &str = "DELETE FROM talk.messages";\n')
    code, out = run(repo)
    assert code == 1 and f"new crossing: {GOALS} use crate::talk::Turn" in out



def test_a_commented_write_replacing_a_listed_read_fails(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: 'const Q: &str = "UPDATE /* done */ talk.messages -- note\\n SET id = 1";\n'},
                allowlist=f"{GOALS} read talk.messages\n")
    code, out = run(repo)
    assert code == 1
    assert f"new crossing: {GOALS} write talk.messages" in out
    assert f"remove from .github/domain-boundary-allowlist.txt: {GOALS} read talk.messages" in out


@pytest.mark.parametrize(("literal", "expected"), [
    ('"SELECT \'--\' FROM talk.messages"', ["read talk.messages"]),
    ('"SELECT \'/*\' FROM talk.messages, \'*/\'"', ["read talk.messages"]),
    ('"-- source rows\\nSELECT * FROM talk.messages"', ["read talk.messages"]),
    ('"-- source rows\\\n    SELECT 1"', []),
    ('"SELECT \'talk.messages\' FROM goals.todos"', []),
    ('"SELECT E\'it\\\\\'s\' FROM talk.messages"', ["read talk.messages"]),
    ('"TRUNCATE goals.todos, ONLY talk.messages"', ["write talk.messages"]),
    ('"DELETE FROM ONLY talk.messages"', ["write talk.messages"]),
    ('"COPY talk.messages (id) FROM STDIN"', ["write talk.messages"]),
    ('"COPY talk.messages TO STDOUT"', ["read talk.messages"]),
    ('"SELECT $$--$$ FROM talk.messages"', ["read talk.messages"]),
    ('"SELECT /* outer /* inner */ -- still inside outer */ * FROM talk.messages"', ["read talk.messages"]),
    ('"SELECT 1 /* outer /* inner */ FROM talk.messages */"', []),
    ('"SELECT $x$ talk.messages -- $x$ FROM goals.todos"', []),
])
def test_sql_values_comments_and_escapes_do_not_hide_or_invent_a_crossing(tmp_path: Path, literal: str,
                                                                          expected: list[str]) -> None:
    repo = tree(tmp_path, {GOALS: f"const Q: &str = {literal};\n"})
    assert crossings(run(repo)[1]) == [f"{GOALS} {line}" for line in expected]



def crossings(out: str) -> list[str]:
    return [line.removeprefix("new crossing: ") for line in out.splitlines() if line.startswith("new")]


def test_rust_sql_without_migrations_keeps_counts_and_detects_new_objects(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: (
        'const A: &str = "SELECT * FROM talk.messages";\n'
        'const B: &str = "SELECT * FROM talk.messages";\n'
        'const C: &str = "DELETE FROM capture.originals";\n'
        'const D: &str = "SELECT world.is_enabled()";\n'
    )}, allowlist=f"{GOALS} read talk.messages\n", migrations={})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        f"{GOALS} call world.is_enabled",
        f"{GOALS} read talk.messages (allowlist has 1, code has 2)",
        f"{GOALS} write capture.originals",
    ], out


def test_live_migrations_extend_rust_sql_coverage(tmp_path: Path) -> None:
    repo = tree(tmp_path, {GOALS: 'const Q: &str = "SELECT * FROM talk.messages JOIN talk.notes USING (id)";\n'},
                migrations={"0001_a.sql": "CREATE TABLE talk.notes (id bigint);"})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [f"{GOALS} read talk.messages", f"{GOALS} read talk.notes"], out


@pytest.mark.parametrize(("file", "source", "finding"), [
    ("core/src/adapters/serve/talk.rs", '"SELECT 1 FROM goals.goals"', "read goals.goals"),
    ("core/src/adapters/tools/open.rs", '"SELECT id FROM talk.messages"', "read talk.messages"),
    ("core/src/other/new.rs", '"SELECT id FROM channels.rooms"', "read channels.rooms"),
    ("services/node/src/main.rs", "lina_core::goals::drive()", "use lina_core::goals::drive"),
    ("services/node/src/job.rs", "use lina_core::goals::{contract, drive as d}", "use lina_core::goals::drive"),
])
def test_crossings_outside_domain_folders_fail(tmp_path: Path, file: str, source: str, finding: str) -> None:
    sql = MIGRATION + "CREATE TABLE goals.goals (id int); CREATE TABLE channels.rooms (id int);"
    code, out = run(tree(tmp_path, {file: f"fn f() {{ {source}; }}"}, migrations={"0001_a.sql": sql}))
    assert code == 1 and crossings(out) == [f"{file} {finding}"], out


NODE_MAIN = "services/node/src/main.rs"


@pytest.mark.parametrize(("source", "targets"), [
    ("use lina_core as core; fn f() { core::goals::drive(); }", ["goals::drive"]),
    ("use lina_core::goals as g; fn f() { g::drive(); }", ["goals", "goals::drive"]),
    ("use lina_core::{self as core, goals::{self as g}}; fn f() { g::drive(); core::wire::send(); }",
     ["goals", "goals::drive"]),
    ("use core::goals as g; use lina_core as core; fn f() { g::drive(); }", ["goals", "goals::drive"]),
    ("extern crate lina_core as y; fn f() { y::goals::drive(); }", ["goals::drive"]),
    ("extern crate lina_core; fn f() { lina_core::goals::drive(); }", ["goals::drive"]),
    ("use lina_core; fn f() { lina_core::goals::drive(); }", ["goals::drive"]),
    ("use {lina_core::{goals::{drive as d, contract::Job}, wire}, std::fmt};", ["goals::drive"]),
    ("use lina_core as a; use a::{goals::{drive as d}}; fn f() { d(); }", ["goals::drive"]),
    ("use lina_core::goals::*; fn f() { drive(); }", ["goals::*"]),
    ("pub use lina_core::goals::drive as run;", ["goals::drive"]),
    ("pub use lina_core as api; pub use api::goals::drive;", ["goals::drive"]),
    ("fn f() { ::lina_core::goals::drive(); }", ["goals::drive"]),
    ("use other as lina_core; fn f() { return ::lina_core::goals::drive(); }", ["goals::drive"]),
    ("use ::lina_core as api; fn f() { self::api::goals::drive(); }", ["goals::drive"]),
    ("use lina_core as api; mod child { fn f() { super::api::goals::drive(); } }", ["goals::drive"]),
    ("use lina_core as api; type Jobs = Vec<api::goals::Job>;", ["goals::Job"]),
    ("use lina_core as api; impl api::goals::Driver for Local {}", ["goals::Driver"]),
    ("use lina_core as api; fn f<T: api::goals::Driver>() {}", ["goals::Driver"]),
])
def test_node_aliases_resolve_to_original_paths(tmp_path: Path, source: str, targets: list[str]) -> None:
    code, out = run(tree(tmp_path, {NODE_MAIN: source}))
    assert code == 1 and crossings(out) == [f"{NODE_MAIN} use lina_core::{target}" for target in targets], out


def test_node_macro_arguments_check_paths_and_sql_but_ignore_rust_in_strings(tmp_path: Path) -> None:
    repo = tree(tmp_path, {NODE_MAIN: """
        use lina_core as api;
        fn f() {
            format!("api::memory::ignored {:?}", api::goals::drive());
            matches!(state, api::goals::State::Done);
            sqlx::query!(r#"SELECT id FROM talk.messages"#);
        }
    """})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        f"{NODE_MAIN} read talk.messages", f"{NODE_MAIN} use lina_core::goals::State::Done",
        f"{NODE_MAIN} use lina_core::goals::drive",
    ], out


def test_node_relative_paths_follow_reexports_across_files(tmp_path: Path) -> None:
    worker = "services/node/src/worker.rs"
    repo = tree(tmp_path, {
        NODE_MAIN: "pub use lina_core as api; mod worker;",
        worker: "use super::api as root; fn f() { root::goals::drive(); crate::api::memory::read(); }",
    })
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        f"{worker} use lina_core::goals::drive", f"{worker} use lina_core::memory::read",
    ], out


def test_rust_paths_stop_at_the_other_domains_public_name(tmp_path: Path) -> None:
    repo = tree(tmp_path, {
        GOALS: "use crate as root; use root::talk as chat; fn f() { chat::notice(); }",
        "core/src/talk.rs": "pub use internal::notice;",
    })
    assert crossings(run(repo)[1]) == [f"{GOALS} use crate::talk", f"{GOALS} use crate::talk::notice"]


def test_cognition_and_world_reach_neither_the_code_nor_the_tables_of_each_other(tmp_path: Path) -> None:
    feels, met = "core/src/memory/friendships.rs", "core/src/world/encounters.rs"
    tables = {"0001_a.sql": "CREATE SCHEMA memory; CREATE SCHEMA world; CREATE TABLE memory.friendships (id bigint); "
                            "CREATE TABLE world.observations (id bigint);"}
    core = {"core/src/application/friendships.rs": "use crate::{memory::friendships, world::encounters};"}
    assert run(tree(tmp_path / "joined", core, migrations=tables))[0] == 0
    code, out = run(tree(tmp_path / "planted", {
        **core,
        feels: 'use crate::world::encounters;\nconst Q: &str = "SELECT id FROM world.observations";\n',
        met: 'use crate::memory::friendships;\nconst Q: &str = "SELECT id FROM memory.friendships";\n',
    }, migrations=tables))
    assert code == 1
    assert crossings(out) == [
        f"{feels} read world.observations",
        f"{feels} use crate::world::encounters",
        f"{met} read memory.friendships",
        f"{met} use crate::memory::friendships",
    ]


def test_node_can_use_worker_contract_platform_and_retention_types(tmp_path: Path) -> None:
    repo = tree(tmp_path, {"services/node/src/main.rs": """
        use lina_core::{goals::contract::Job, nodes, wire, large_files, permissions::keep::remote::{Inventory, Retention}};
        use lina_core as api;
        use api::goals::contract as jobs;
        fn allowed() { jobs::run(); api::wire::send(); }
        fn local() { use other as api; api::goals::drive(); }
        #[cfg(test)] use lina_core as testing;
        fn unrelated() { testing::goals::drive(); }
        #[cfg(test)] mod tests { use lina_core::goals::drive; }
    """})
    assert run(repo)[0] == 0


def test_conditional_creation_preserves_live_relations_and_their_source(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": MIGRATION + """
            CREATE MATERIALIZED VIEW memory.v AS SELECT * FROM talk.messages;
            CREATE TABLE memory.t (id int);
            CREATE MATERIALIZED VIEW memory.clean AS SELECT 1 AS id;
        """,
        "0002_b.sql": """
            SET search_path TO memory, public;
            CREATE MATERIALIZED VIEW IF NOT EXISTS v AS SELECT 1 AS id;
            CREATE MATERIALIZED VIEW IF NOT EXISTS t AS SELECT * FROM talk.messages;
            CREATE MATERIALIZED VIEW IF NOT EXISTS clean AS SELECT * FROM talk.messages;
            CREATE MATERIALIZED VIEW IF NOT EXISTS fresh AS SELECT * FROM talk.messages;
        """,
    })
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.v read talk.messages",
        "storage/postgres/migrations/0002_b.sql:memory.fresh read talk.messages",
    ], out


def test_only_explicit_replacement_changes_an_existing_definition(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": MIGRATION + """
        CREATE VIEW memory.v AS SELECT * FROM talk.messages;
        CREATE VIEW memory.v AS SELECT 1 AS id;
        CREATE VIEW memory.w AS SELECT * FROM talk.messages;
        CREATE OR REPLACE VIEW memory.w AS SELECT 1 AS id;
        DROP VIEW IF EXISTS memory.absent;
        ALTER VIEW IF EXISTS memory.absent RENAME TO v;
        CREATE VIEW memory.recreated AS SELECT 1 AS id;
        DROP VIEW IF EXISTS memory.recreated;
        CREATE VIEW memory.recreated AS SELECT * FROM goals.todos;
    """})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.recreated read goals.todos",
        "storage/postgres/migrations/0001_a.sql:memory.v read talk.messages",
    ], out


def test_only_live_domain_definitions_crossing_tables_fail(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": MIGRATION + """
            CREATE TABLE talk.turns (id int);
            CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS $$ SELECT 1 FROM talk.turns $$;
            CREATE FUNCTION memory.f(x int) RETURNS int LANGUAGE sql AS $$ SELECT x FROM talk.messages $$;
            CREATE FUNCTION memory.f(x text) RETURNS text LANGUAGE sql AS $$ SELECT x FROM talk.turns $$;
            CREATE VIEW memory.old AS SELECT * FROM talk.turns;
            CREATE VIEW memory.gone AS SELECT * FROM talk.turns;
        """,
        "0002_b.sql": """
            CREATE OR REPLACE VIEW memory.old AS SELECT talk.lowest(1) FROM public.events;
            DROP VIEW memory.gone;
            DROP FUNCTION memory.f(text);
            CREATE VIEW memory.v AS SELECT * FROM talk.messages;
            CREATE OR REPLACE FUNCTION memory.f() RETURNS int LANGUAGE sql AS $q$
                SELECT talk.lowest(1) FROM talk.turns
            $q$;
            -- CREATE OR REPLACE FUNCTION memory.f() RETURNS int AS $$ SELECT 1 $$ LANGUAGE sql;
        """,
    })
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.f read talk.messages",
        "storage/postgres/migrations/0002_b.sql:memory.f read talk.turns",
        "storage/postgres/migrations/0002_b.sql:memory.v read talk.messages",
    ], out


@pytest.mark.parametrize("declaration", [
    "CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT id FROM talk.turns; END;",
    """CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql BEGIN ATOMIC
           SELECT CASE WHEN true THEN 1 ELSE 0 END;
           SELECT id FROM talk.turns;
       END;""",
    "CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql RETURN (SELECT id FROM talk.turns);",
    "CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS $fn$ SELECT id FROM talk.turns $fn$;",
    r"CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS E'SELECT id\nFROM talk.turns';",
    "CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS E'SELECT id'\n'\\tFROM talk.turns';",
    r"CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS e'SELECT id\011\x46ROM \u0074alk.\U00000074urns';",
    r"CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS E'SELECT id -- 한글\nFROM talk.turns WHERE \'FROM talk.messages\' <> ''''';",
    "CREATE OR REPLACE PROCEDURE memory.f() LANGUAGE sql AS $$ SELECT id FROM talk.turns $$;",
    """DO $block$ BEGIN
           CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS $$ SELECT id FROM talk.turns $$;
       END $block$;""",
    """DO $$ BEGIN
           EXECUTE $ddl$CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql AS $fn$ SELECT id FROM talk.turns $fn$;$ddl$;
       END $$;""",
    """DO $$ BEGIN
           EXECUTE format('CREATE FUNCTION memory.f(x %s) RETURNS int LANGUAGE sql '
                          'AS $fn$ SELECT id FROM talk.turns $fn$', 'int');
       END $$;""",
])
def test_routine_bodies_report_crossings(tmp_path: Path, declaration: str) -> None:
    sql = MIGRATION + "CREATE TABLE talk.turns (id int);" + declaration
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": sql})
    code, out = run(repo)
    assert code == 1 and crossings(out) == ["storage/postgres/migrations/0001_a.sql:memory.f read talk.turns"], out


def test_atomic_body_stops_before_replacement_and_ignores_quoted_ddl(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": MIGRATION + """
        CREATE FUNCTION memory.f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT id FROM talk.messages; END;
        CREATE OR REPLACE FUNCTION memory.f() RETURNS int LANGUAGE sql RETURN 1;
        DO $$ BEGIN RAISE NOTICE 'CREATE VIEW memory.v AS SELECT * FROM talk.messages'; END $$;
    """})
    assert run(repo)[0] == 0


@pytest.mark.parametrize("schema", ["", "talk."])
@pytest.mark.parametrize(("query", "rule"), [
    ("SELECT a.id FROM local_rows a JOIN local_rows b ON a.id=b.id, {s}messages c", "read"),
    ("SELECT * FROM local_rows a JOIN local_rows b ON CASE WHEN a.id=b.id THEN true END, {s}messages", "read"),
    ("SELECT * FROM local_rows a JOIN local_rows b USING (id), {s}messages c", "read"),
    ("SELECT * FROM local_rows a NATURAL JOIN local_rows b, {s}messages c", "read"),
    ("SELECT * FROM local_rows a, local_rows b CROSS JOIN {s}messages c", "read"),
    ('SELECT t.id FROM local_rows AS "where", {s}"messages" AS t', "read"),
    ('SELECT t.id FROM local_rows AS "join", {s}messages AS t', "read"),
    ('SELECT t.id FROM local_rows AS "(", {s}messages AS t', "read"),
    ('SELECT "update".id FROM local_rows AS "update", {s}messages AS t', "read"),
    ("SELECT * FROM (local_rows a JOIN ({s}messages b JOIN local_rows c USING (id)) ON a.id=b.id)", "read"),
    ("SELECT * FROM local_rows a, LATERAL (SELECT * FROM {s}messages b WHERE b.id=a.id) q", "read"),
    ("SELECT * FROM (SELECT * FROM (SELECT * FROM {s}messages) t) u", "read"),
    ("SELECT * FROM local_rows WHERE EXISTS (SELECT 1 FROM {s}messages)", "read"),
    ("SELECT (SELECT max(id) FROM {s}messages), id FROM local_rows", "read"),
    ("WITH messages AS (SELECT * FROM {s}messages) SELECT * FROM messages", "read"),
    ("WITH x AS (TABLE {s}messages), y AS (TABLE x) TABLE y", "read"),
    ("WITH RECURSIVE x AS (TABLE {s}messages UNION SELECT id FROM x) TABLE x", "read"),
    ("SELECT * FROM (WITH messages AS (SELECT 1) TABLE messages) q, {s}messages m", "read"),
    ("SELECT id FROM local_rows UNION ALL SELECT id FROM {s}messages", "read"),
    ("SELECT id FROM local_rows INTERSECT TABLE {s}messages", "read"),
    ("SELECT id FROM local_rows EXCEPT (SELECT id FROM {s}messages)", "read"),
    ("SELECT * FROM ((SELECT 1) UNION SELECT id FROM {s}messages) u", "read"),
    ("UPDATE local_rows SET id=b.id FROM {s}messages b", "read"),
    ("UPDATE {s}messages SET id=b.id FROM local_rows b", "write"),
    ("DELETE FROM local_rows a USING {s}messages b WHERE a.id=b.id", "read"),
    ("DELETE FROM {s}messages a USING local_rows b WHERE a.id=b.id", "write"),
    ("INSERT INTO local_rows SELECT id FROM {s}messages ON CONFLICT DO NOTHING", "read"),
    ("INSERT INTO {s}messages(id) SELECT id FROM local_rows ON CONFLICT (id) DO UPDATE SET id=excluded.id", "write"),
    ("INSERT INTO local_rows VALUES(1) ON CONFLICT (id) DO UPDATE SET id=(SELECT max(id) FROM {s}messages)", "read"),
    ("MERGE INTO local_rows a USING {s}messages b ON a.id=b.id WHEN MATCHED THEN DELETE", "read"),
    ("MERGE INTO {s}messages a USING local_rows b ON a.id=b.id WHEN MATCHED THEN UPDATE SET id=b.id", "write"),
    ("DELETE FROM local_rows RETURNING (SELECT max(id) FROM {s}messages)", "read"),
    ("TABLE {s}messages", "read"),
    ("COPY {s}messages TO STDOUT", "read"),
    ("COPY {s}messages(id) FROM STDIN", "write"),
    ("TRUNCATE TABLE local_rows, ONLY {s}messages", "write"),
    ("SELECT {s}f() FROM {s}f()", ""),
    ("SELECT * FROM {s}messages()", ""),
])
def test_relation_grammar(tmp_path: Path, schema: str, query: str, rule: str) -> None:
    sql = MIGRATION + f"""
        CREATE TABLE memory.local_rows (id int);
        CREATE FUNCTION talk.f() RETURNS int LANGUAGE sql RETURN 1;
        CREATE FUNCTION talk.messages() RETURNS int LANGUAGE sql RETURN 1;
        SET search_path TO memory, talk;
        CREATE PROCEDURE memory.p() LANGUAGE sql AS $$ {query.format(s=schema)} $$;
    """
    code, out = run(tree(tmp_path, {}, migrations={"0001_a.sql": sql}))
    expected = [f"storage/postgres/migrations/0001_a.sql:memory.p {rule} talk.messages"] if rule else []
    assert code == int(bool(expected)) and crossings(out) == expected, out


def test_relation_aliases_and_expression_commas_are_not_table_sources(tmp_path: Path) -> None:
    sql = MIGRATION + """
        SET search_path TO memory, talk;
        CREATE VIEW memory.v AS SELECT talk.messages FROM (VALUES (1,2)) AS talk(id, messages)
            JOIN (VALUES (2)) AS b(id) ON true WHERE talk.id IN (1,2) ORDER BY talk.id, messages;
    """
    assert run(tree(tmp_path, {}, migrations={"0001_a.sql": sql}))[0] == 0


@pytest.mark.parametrize("recursive", ["", "RECURSIVE"])
@pytest.mark.parametrize("schema", ["", "talk."])
def test_relation_cte_shadows_only_unqualified_names(tmp_path: Path, recursive: str, schema: str) -> None:
    sql = MIGRATION + f"""
        SET search_path TO memory, talk;
        CREATE VIEW memory.v AS WITH {recursive} messages(id) AS (SELECT 1),
            second AS (SELECT * FROM messages) SELECT * FROM {schema}messages;
    """
    code, out = run(tree(tmp_path, {}, migrations={"0001_a.sql": sql}))
    expected = ["storage/postgres/migrations/0001_a.sql:memory.v read talk.messages"] if schema else []
    assert code == int(bool(schema)) and crossings(out) == expected, out


@pytest.mark.parametrize("schema", ["", "talk."])
@pytest.mark.parametrize("definition", [
    "FUNCTION f(x {s}messages) RETURNS int LANGUAGE sql RETURN x.id",
    "FUNCTION f({s}messages) RETURNS int LANGUAGE sql RETURN $1.id",
    "FUNCTION f(OUT result {s}messages) LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$",
    "FUNCTION f() RETURNS TABLE (result {s}messages) LANGUAGE plpgsql AS $$ BEGIN RETURN; END $$",
    "FUNCTION f() RETURNS SETOF {s}messages LANGUAGE sql AS $$ SELECT 1 $$",
    "FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$ DECLARE r {s}messages%ROWTYPE; BEGIN NULL; END $$",
    "FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$ BEGIN PERFORM id FROM {s}messages; END $$",
    "FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$ DECLARE n int; BEGIN SELECT id INTO n FROM {s}messages; END $$",
    """FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$ DECLARE r record;
       BEGIN FOR r IN SELECT * FROM {s}messages LOOP NULL; END LOOP; END $$""",
    "FUNCTION f() RETURNS SETOF int LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY SELECT id FROM {s}messages; END $$",
])
def test_relation_types_and_plpgsql(tmp_path: Path, schema: str, definition: str) -> None:
    sql = MIGRATION + "SET search_path TO memory, talk; CREATE " + definition.format(s=schema) + ";"
    code, out = run(tree(tmp_path, {}, migrations={"0001_a.sql": sql}))
    assert code == 1 and crossings(out) == ["storage/postgres/migrations/0001_a.sql:memory.f read talk.messages"], out


def test_search_path_tracks_unqualified_definitions_in_statement_order(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": MIGRATION + """
            CREATE TABLE talk.turns (id int);
            SET LOCAL search_path TO memory, public;
            CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT id FROM talk.turns $$;
            CREATE VIEW v AS SELECT * FROM talk.messages;
            CREATE VIEW obsolete AS SELECT * FROM talk.messages;
            CREATE PROCEDURE p() LANGUAGE sql AS $$ DELETE FROM talk.messages $$;
            SET search_path = world, memory, public;
            ALTER VIEW v RENAME TO history;
            ALTER PROCEDURE p() SET SCHEMA goals;
            DROP VIEW obsolete;
            SELECT pg_catalog.set_config('search_path', 'public, memory', false);
            CREATE OR REPLACE VIEW history AS SELECT * FROM goals.todos;
            RESET search_path;
            CREATE VIEW outside AS SELECT * FROM talk.messages;
            SET search_path TO talk;
        """,
        "0002_b.sql": "CREATE VIEW separate AS SELECT * FROM goals.todos;",
    })
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:goals.p write talk.messages",
        "storage/postgres/migrations/0001_a.sql:memory.f read talk.turns",
        "storage/postgres/migrations/0001_a.sql:memory.history read goals.todos",
    ], out


def test_search_path_resolves_body_relations_and_routine_overrides(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": MIGRATION + """
        SELECT set_config('search_path', 'talk, public', true);
        CREATE TABLE turns (id int);
        SET SESSION search_path TO "$user", memory, talk, goals;
        CREATE TABLE messages (id int);
        CREATE VIEW v AS SELECT * FROM messages JOIN turns USING (id);
        CREATE FUNCTION f() RETURNS int SET search_path = 'talk', 'memory' LANGUAGE sql
            AS $$ SELECT id FROM messages $$;
        CREATE FUNCTION g() RETURNS int LANGUAGE sql AS $$ SELECT id FROM messages $$;
        ALTER FUNCTION g() SET search_path TO talk, public;
        CREATE PROCEDURE p() LANGUAGE sql SET search_path TO goals, public
            BEGIN ATOMIC INSERT INTO todos(id) VALUES (1); END;
        CREATE VIEW clean AS WITH turns(id) AS (SELECT 1) SELECT * FROM turns;
        CREATE VIEW clean2 AS WITH turns AS (SELECT 1 AS id) SELECT * FROM turns;
        RESET ALL;
    """})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.f read talk.messages",
        "storage/postgres/migrations/0001_a.sql:memory.g read talk.messages",
        "storage/postgres/migrations/0001_a.sql:memory.p write goals.todos",
        "storage/postgres/migrations/0001_a.sql:memory.v read talk.turns",
    ], out


def test_local_paths_and_routine_reset_preserve_the_original_lookup(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": MIGRATION + """
        SET search_path TO memory, talk;
        CREATE FUNCTION f() RETURNS int LANGUAGE sql SET search_path TO public AS $$ SELECT id FROM messages $$;
        CREATE FUNCTION obsolete(x integer) RETURNS int LANGUAGE sql RETURN (SELECT id FROM messages);
        DROP ROUTINE obsolete(int);
        BEGIN;
        DO $$ BEGIN
            PERFORM set_config('search_path', 'world, talk', true);
            IF NOT EXISTS (SELECT 1 FROM public.events) THEN
                CREATE VIEW old_name AS TABLE messages;
            END IF;
        END $$;
        ALTER TABLE old_name RENAME TO history;
        COMMIT;
        ALTER ROUTINE f() RESET search_path;
    """})
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.f read talk.messages",
        "storage/postgres/migrations/0001_a.sql:world.history read talk.messages",
    ], out


def test_multiword_overloads_keep_independent_bodies(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={"0001_a.sql": MIGRATION + """
        CREATE TABLE talk.turns (id int);
        CREATE FUNCTION memory.f(x timestamp with time zone) RETURNS int AS
            $$ SELECT 1 FROM talk.turns $$ LANGUAGE sql;
        CREATE FUNCTION memory.f(x timestamp without time zone) RETURNS int AS
            $$ SELECT 1 $$ LANGUAGE sql;
    """})
    code, out = run(repo)
    assert code == 1 and crossings(out) == ["storage/postgres/migrations/0001_a.sql:memory.f read talk.turns"], out


def test_moved_and_renamed_definitions_use_the_live_owner_and_name(tmp_path: Path) -> None:
    repo = tree(tmp_path, {}, migrations={
        "0001_a.sql": MIGRATION + """
            CREATE VIEW world.v AS SELECT 1 FROM talk.messages;
            CREATE VIEW talk.local_rows AS SELECT * FROM talk.messages;
            CREATE FUNCTION legacy.f(x timestamptz) RETURNS int LANGUAGE sql AS $$ SELECT 1 FROM talk.messages $$;
        """,
        "0002_b.sql": """
            ALTER VIEW world.v SET SCHEMA talk;
            ALTER VIEW talk.local_rows RENAME TO history;
            ALTER VIEW talk.history SET SCHEMA world;
            ALTER FUNCTION legacy.f(timestamp with time zone) SET SCHEMA memory;
            ALTER FUNCTION memory.f(x timestamp with time zone) RENAME TO lookup;
        """,
    })
    code, out = run(repo)
    assert code == 1 and crossings(out) == [
        "storage/postgres/migrations/0001_a.sql:memory.lookup read talk.messages",
        "storage/postgres/migrations/0001_a.sql:world.history read talk.messages",
    ], out


def test_shrink_preserves_unused_permanent_allowances(tmp_path: Path) -> None:
    permanent = "core/src/store.rs call talk.recover_turns  # permanent: startup recovery\n"
    repo = tree(tmp_path, {}, allowlist=permanent + f"{GOALS} read talk.messages\n")
    assert run(repo, "--shrink")[0] == 0
    assert (repo / ".github/domain-boundary-allowlist.txt").read_text() == permanent
    assert run(repo)[0] == 0


@pytest.mark.parametrize(("migration", "query", "expected"), [
    ("ALTER TABLE talk.messages RENAME TO lines;", "SELECT 1 FROM talk.lines", ["read talk.lines"]),
    ('CREATE SCHEMA early; CREATE TABLE early.notes (id bigint); ALTER TABLE early.notes SET SCHEMA "talk";',
     "SELECT 1 FROM talk.notes", ["read talk.notes"]),
    ("SET LOCAL search_path TO talk, public; CREATE TABLE notes (id bigint);", "SELECT 1 FROM talk.notes",
     ["read talk.notes"]),
    ("CREATE FUNCTION goals.f() RETURNS void LANGUAGE plpgsql AS $b$ BEGIN CREATE TABLE talk.notes (id bigint); END $b$;",
     "INSERT INTO talk.notes VALUES (1)", ["write talk.notes"]),
    ("", "SELECT 1 FROM talk.notes", []),
])
def test_sql_names_any_object_a_migration_gave_a_domain_schema(tmp_path: Path, migration: str, query: str,
                                                                expected: list[str]) -> None:
    memory = "core/src/memory.rs"
    repo = tree(tmp_path, {memory: f'const Q: &str = "{query}";\n'},
                migrations={"0001_a.sql": MIGRATION, "0002_b.sql": migration})
    assert crossings(run(repo)[1]) == [f"{memory} {line}" for line in expected]


SCHEDULER = "core/src/platform/scheduler/tick.rs"


def test_the_scheduler_calls_any_domain_and_owns_its_tables(tmp_path: Path) -> None:
    repo = tree(tmp_path, {
        SCHEDULER: (
            "use crate::talk::{self, Turn};\nuse crate::goals;\n"
            'const A: &str = "INSERT INTO public.fires (id) VALUES (1)";\n'
            'const B: &str = "UPDATE public.routines SET id = 2 FROM public.events";\n'
        ),
        "core/src/platform/scheduler.rs": 'const C: &str = "SELECT id FROM public.routines";\n',
    })
    assert run(repo) == (0, "check_domain_boundaries: 0 known crossing(s), 0 new, 0 gone\n")


@pytest.mark.parametrize(("path", "code", "found"), [
    (SCHEDULER, 'const Q: &str = "SELECT id FROM talk.messages";', "read talk.messages"),
    ("core/src/platform/scheduler.rs", 'const Q: &str = "DELETE FROM goals.todos";', "write goals.todos"),
    (GOALS, 'const Q: &str = "UPDATE public.routines SET id = 1";', "write public.routines"),
    (TALK, 'const Q: &str = "SELECT id FROM public.fires";', "read public.fires"),
    (GOALS, "use crate::talk::Turn;", "use crate::talk::Turn"),
])
def test_direct_access_across_the_scheduler_fails(tmp_path: Path, path: str, code: str, found: str) -> None:
    code_, out = run(tree(tmp_path, {path: code + "\n"}))
    assert code_ == 1 and f"new crossing: {path} {found}" in out, out


NODES = "core/src/platform/nodes.rs"


def test_the_node_registry_calls_any_domain_and_alone_writes_its_tables(tmp_path: Path) -> None:
    repo = tree(tmp_path, {NODES: (
        "use crate::talk::{Notice, notice_add};\nuse crate::goals;\n"
        'const A: &str = "UPDATE public.nodes SET seen_at = now()";\n'
        'const B: &str = "INSERT INTO public.node_asks (id) VALUES (1)";\n'
    )})
    assert run(repo) == (0, "check_domain_boundaries: 0 known crossing(s), 0 new, 0 gone\n")


@pytest.mark.parametrize(("path", "code", "found"), [
    (NODES, 'const Q: &str = "SELECT 1 FROM goals.todos WHERE id = 1";', "read goals.todos"),
    (GOALS, 'const Q: &str = "UPDATE public.nodes SET id = 1";', "write public.nodes"),
    (TALK, 'const Q: &str = "SELECT id FROM public.node_asks";', "read public.node_asks"),
])
def test_direct_access_across_the_node_registry_fails(tmp_path: Path, path: str, code: str, found: str) -> None:
    code_, out = run(tree(tmp_path, {path: code + "\n"}))
    assert code_ == 1 and f"new crossing: {path} {found}" in out, out


def test_a_listed_read_of_the_registry_does_not_admit_a_write(tmp_path: Path) -> None:
    listed = f"{GOALS} read public.nodes\n"
    repo = tree(tmp_path, {GOALS: 'const Q: &str = "UPDATE public.nodes SET id = 1";\n'}, listed)
    code, out = run(repo)
    assert code == 1 and f"new crossing: {GOALS} write public.nodes" in out, out


def test_workspace_checks_foreign_schemas_and_relations(tmp_path: Path) -> None:
    repo = tree(tmp_path, {
        "crates/lina-talk/src/query.rs": '''
            const SQL: &str = r#"INSERT INTO "lina_goals" . "fresh_table" SELECT * FROM tasks"#;
            const OTHER: &str = "lina_identity";
            const OLD: &str = "permissions.grants";
            const PATH: &str = "SET search_path TO lina_vault";
        ''',
        "crates/lina-vault/sql/users.sql": "SET search_path TO 'lina_identity'",
        "crates/lina-api/src/nested/load.sql": "SELECT * FROM lina_capture.recordings",
        "crates/lina-psyche-bridge/src/other.rs": 'const N: &str = "lina_talk";',
        "crates/lina-psyche-bridge/src/schema.rs": 'const Q: &str = "DELETE FROM lina_talk.turns";',
        "crates/lina-goals/src/lib.rs": 'const SQL: &str = "UPDATE talk.messages SET id=1";',
    })
    status, out = run(repo)
    assert status == 1, out
    for crossing in (
        "query.rs write lina_goals.fresh_table", "query.rs read goals.tasks",
        "query.rs read lina_identity", "query.rs read permissions.grants", "query.rs read lina_vault",
        "users.sql read lina_identity", "load.sql read lina_capture.recordings", "other.rs read lina_talk", "schema.rs write lina_talk.turns",
        "lib.rs write talk.messages",
    ):
        assert crossing in out


def test_workspace_allows_owner_ctes_and_only_bridge_schema_declarations(tmp_path: Path) -> None:
    repo = tree(tmp_path, {
        "crates/lina-psyche-bridge/src/schema.rs": 'const N: &str = "lina_talk";',
        "crates/lina-goals/src/lib.rs": '''
            use lina_talk::sdk;
            // "SELECT * FROM lina_talk.messages"
            const Q: &str = "WITH messages AS (SELECT * FROM lina_goals.tasks) SELECT * FROM messages";
            const B: &str = "SELECT * FROM tasks /* JOIN lina_vault.items */";
            const OWN: &str = "lina_goals";
            #[cfg(test)] mod cases { const OTHER: &str = "lina_channels"; }
        ''',
        "crates/lina-talk/src/read.sql": "SELECT * FROM messages JOIN lina_talk.turns USING (id)",
        "crates/lina-talk/tests/query.rs": 'const N: &str = "lina_goals";',
    })
    assert run(repo) == (0, "check_domain_boundaries: 0 known crossing(s), 0 new, 0 gone\n")

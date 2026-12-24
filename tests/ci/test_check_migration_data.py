from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_migration_data.py"
DIR = "storage/postgres/migrations"
ADDED = f"{DIR}/0119_next.sql"


def _env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return env


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        stdin=subprocess.DEVNULL,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, (args, proc.stderr)
    return proc.stdout.strip()


def _commit(repo: Path, files: dict[str, str]) -> str:
    for rel, data in files.items():
        path = repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data, encoding="utf-8")
        _git(repo, "add", "--", rel)
    _git(repo, "commit", "-q", "--allow-empty", "-m", "step")
    return _git(repo, "rev-parse", "HEAD")


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _git(root, "config", "user.email", "t@example.com")
    _git(root, "config", "user.name", "t")
    _commit(root, {f"{DIR}/0118_old.sql": "DROP TABLE memory.old;\n"})
    return root


def _run(repo: Path, base: str, head: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "--repo",
            str(repo),
            "--base",
            base,
            "--head",
            head,
        ],
        cwd=repo,
        env=_env(),
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=60,
        check=False,
    )


def _add(repo: Path, sql: str) -> subprocess.CompletedProcess[str]:
    base = _git(repo, "rev-parse", "HEAD")
    head = _commit(repo, {ADDED: sql})
    return _run(repo, base, head)


REMOVES_DATA = [
    (
        "column named as an object kind",
        "ALTER TABLE memory.notes DROP policy;\n",
        1,
        "DROP policy",
    ),
    (
        "column named as a column rule",
        "ALTER TABLE memory.notes DROP identity;\n",
        1,
        "DROP identity",
    ),
    (
        "do block as a string",
        "DO 'BEGIN DELETE FROM memory.notes; END';\n",
        1,
        "DELETE",
    ),
    (
        "merge that deletes",
        "MERGE INTO memory.notes n USING memory.old o ON n.id = o.id\n    WHEN MATCHED THEN DELETE;\n",
        2,
        "DELETE",
    ),
    ("drop table", "SELECT 1;\n\nDROP TABLE memory.notes;\n", 3, "DROP TABLE"),
    (
        "drop column",
        "ALTER TABLE memory.notes\n    DROP\n    COLUMN body;\n",
        2,
        "DROP COLUMN",
    ),
    ("bare drop", "alter table memory.notes drop body;\n", 1, "DROP body"),
    ("drop quoted column", 'ALTER TABLE t DROP "Body";\n', 1, "DROP _"),
    ("drop schema", "DROP SCHEMA memory;\n", 1, "DROP SCHEMA"),
    ("drop type", "DROP TYPE memory.kind;\n", 1, "DROP TYPE"),
    ("drop index cascade", "DROP INDEX memory.i CASCADE;\n", 1, "CASCADE"),
    (
        "second action of an alter",
        "ALTER TABLE t DROP CONSTRAINT c,\n  DROP COLUMN x;\n",
        2,
        "DROP COLUMN",
    ),
    ("delete", "SELECT 1;\nDELETE FROM memory.notes WHERE true;\n", 2, "DELETE"),
    (
        "delete in a with",
        "WITH gone AS (\n  delete   from memory.notes RETURNING 1\n) SELECT 1;\n",
        2,
        "DELETE",
    ),
    ("truncate", "TRUNCATE memory.notes;\n", 1, "TRUNCATE"),
    (
        "do block",
        "DO $$\nBEGIN\n    DELETE FROM memory.notes;\nEND $$;\n",
        3,
        "DELETE",
    ),
    (
        "tagged do block",
        "DO LANGUAGE plpgsql $body$ BEGIN\n  TRUNCATE memory.notes;\nEND $body$;\n",
        2,
        "TRUNCATE",
    ),
    (
        "truncate after a trigger on truncate",
        "CREATE TRIGGER stay BEFORE TRUNCATE ON memory.notes EXECUTE FUNCTION memory.stay();\n"
        "TRUNCATE memory.notes;\n",
        2,
        "TRUNCATE",
    ),
    (
        "truncate in a do block that makes a trigger on truncate",
        "DO $$\nBEGIN\n"
        "    CREATE TRIGGER stay BEFORE TRUNCATE ON memory.notes EXECUTE FUNCTION memory.stay();\n"
        "    TRUNCATE memory.notes;\nEND $$;\n",
        4,
        "TRUNCATE",
    ),
    (
        "truncate past the events of a trigger",
        "CREATE TRIGGER stay BEFORE DELETE ON memory.notes EXECUTE FUNCTION memory.stay()\n"
        "TRUNCATE memory.notes;\n",
        2,
        "TRUNCATE",
    ),
]


@pytest.mark.parametrize(
    ("sql", "line", "what"),
    [case[1:] for case in REMOVES_DATA],
    ids=[case[0] for case in REMOVES_DATA],
)
def test_an_added_migration_that_removes_data_fails_at_its_line(
    repo: Path, sql: str, line: int, what: str
):
    proc = _add(repo, sql)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={ADDED},line={line}::" in proc.stdout
    assert what in proc.stdout


KEEPS_DATA = [
    (
        "rules dropped from a column and a domain",
        "ALTER TABLE memory.notes ALTER COLUMN body DROP EXPRESSION, ALTER seq DROP IDENTITY;\n"
        "ALTER DOMAIN memory.grade DROP CONSTRAINT grade_check;\n",
    ),
    ("line comment", "-- DROP TABLE memory.notes;\nSELECT 1;\n"),
    ("block comment", "/* outer /* DELETE FROM t; */ TRUNCATE t; */ SELECT 1;\n"),
    ("string", "SELECT 'it''s; DROP TABLE t', E'\\'; DELETE FROM t';\n"),
    ("quoted identifier", 'CREATE TABLE "drop table"(x int);\n'),
    (
        "function body",
        "CREATE FUNCTION memory.prune() RETURNS void LANGUAGE sql AS $$\n"
        "    DELETE FROM memory.notes; TRUNCATE memory.notes;\n$$;\n",
    ),
    (
        "tagged function body",
        "CREATE PROCEDURE p() LANGUAGE plpgsql AS $fn$ BEGIN DROP TABLE t; END $fn$;\n",
    ),
    (
        "revoke truncate",
        "REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON t FROM lina_app;\n",
    ),
    (
        "trigger on truncate",
        "CREATE TRIGGER stay BEFORE TRUNCATE ON memory.notes\n"
        "    FOR EACH STATEMENT EXECUTE FUNCTION memory.stay();\n"
        "CREATE OR REPLACE TRIGGER told AFTER INSERT OR TRUNCATE OR UPDATE OF body, grade ON memory.notes\n"
        "    FOR EACH STATEMENT EXECUTE FUNCTION memory.told();\n",
    ),
    (
        "default privileges",
        "ALTER DEFAULT PRIVILEGES IN SCHEMA memory GRANT TRUNCATE ON TABLES TO r;\n",
    ),
    (
        "drops that hold no rows",
        "DROP INDEX IF EXISTS memory.i;\n"
        "ALTER TABLE t DROP CONSTRAINT c, ADD CONSTRAINT c CHECK (x > 0);\n"
        "DROP POLICY p ON t;\n"
        "DROP MATERIALIZED VIEW v;\n"
        "ALTER TABLE t ALTER COLUMN x DROP NOT NULL, ALTER COLUMN y DROP DEFAULT;\n",
    ),
    (
        "on delete cascade",
        "ALTER TABLE t DROP CONSTRAINT f,\n"
        "  ADD CONSTRAINT f FOREIGN KEY (x) REFERENCES u ON DELETE CASCADE;\n",
    ),
]


@pytest.mark.parametrize(
    "sql", [case[1] for case in KEEPS_DATA], ids=[case[0] for case in KEEPS_DATA]
)
def test_an_added_migration_that_keeps_data_passes(repo: Path, sql: str):
    proc = _add(repo, sql)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "1 added migration(s) remove no data" in proc.stdout


def test_a_migration_already_on_the_base_is_not_judged_again(repo: Path):
    proc = _add(repo, "SELECT 1;\n")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert "0118_old.sql" not in proc.stdout


REVIEWED = f"{DIR}/0204_unread_tables.sql"


def _add_at(repo: Path, files: dict[str, str]) -> subprocess.CompletedProcess[str]:
    base = _git(repo, "rev-parse", "HEAD")
    return _run(repo, base, _commit(repo, files))


def test_the_reviewed_migration_may_drop_and_no_other_file_may(repo: Path):
    drops = (
        "DROP TABLE memory.notes;\nDROP SCHEMA ctx;\nDO $$ BEGIN DROP ROLE r; END $$;\n"
    )
    proc = _add_at(repo, {REVIEWED: drops})
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert f"{REVIEWED} drops stored data, as its reviewed mark allows" in proc.stdout
    proc = _add_at(repo, {ADDED: drops})
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={ADDED},line=1::" in proc.stdout


@pytest.mark.parametrize(
    ("sql", "what"),
    [
        ("DROP TABLE memory.notes CASCADE;\n", "CASCADE"),
        ("DELETE FROM memory.notes;\n", "DELETE"),
        ("TRUNCATE memory.notes;\n", "TRUNCATE"),
    ],
)
def test_the_reviewed_migration_may_not_cascade_delete_or_truncate(
    repo: Path, sql: str, what: str
):
    proc = _add_at(repo, {REVIEWED: sql})
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={REVIEWED},line=1::" in proc.stdout
    assert what in proc.stdout


def test_a_forge_candidate_is_judged_on_every_commit_it_brings(repo: Path, tmp_path: Path):
    """A candidate's first parent is the target's tip, so CI's two-deep checkout sees past the last commit."""
    _git(repo, "checkout", "-q", "-b", "work")
    _commit(repo, {ADDED: "DELETE FROM memory.notes;\n"})
    head = _commit(repo, {"notes.txt": "harmless"})
    _git(repo, "checkout", "-q", "main")
    tip = _commit(repo, {"target.txt": "moved on"})
    tree = _git(repo, "merge-tree", "--write-tree", tip, head)
    candidate = _git(repo, "commit-tree", tree, "-p", tip, "-p", head, "-m", "candidate")
    _git(repo, "branch", "lina-checks-1", candidate)
    checkout = tmp_path / "checkout"
    _git(tmp_path, "clone", "-q", "--depth=2", "-b", "lina-checks-1", repo.as_uri(), str(checkout))
    proc = _run(checkout, "HEAD^1", "HEAD")
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"::error file={ADDED},line=1::" in proc.stdout


def test_a_bad_revision_is_a_usage_error(repo: Path):
    proc = _run(repo, "no-such-rev", "HEAD")
    assert proc.returncode == 2, proc.stdout + proc.stderr
    assert "check_migration_data:" in proc.stderr

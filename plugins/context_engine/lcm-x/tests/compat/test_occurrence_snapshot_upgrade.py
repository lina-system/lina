"""SQLite backup of an uncheckpointed WAL."""

from contextlib import closing
import sqlite3


def _save_database(source, saved):
    with closing(sqlite3.connect(source)) as src, closing(sqlite3.connect(saved)) as dst:
        src.backup(dst)


def test_save_database_includes_uncheckpointed_wal(tmp_path):
    source, saved = tmp_path / "lcm.db", tmp_path / "saved.db"
    with closing(sqlite3.connect(source)) as writer:
        assert writer.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal"
        writer.execute("CREATE TABLE sample (value TEXT)")
        writer.execute("INSERT INTO sample VALUES ('committed in WAL')")
        writer.commit()
        assert source.with_name("lcm.db-wal").stat().st_size > 32
        _save_database(source, saved)
        with closing(sqlite3.connect(saved)) as snapshot:
            assert snapshot.execute("SELECT value FROM sample").fetchall() == [("committed in WAL",)]

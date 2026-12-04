"""A real Postgres with pgvector for the tests that read and write ``memory.messages`` (lina#12).

The cluster comes from, in order:

1. ``LINA_TEST_PG_DSN``: a superuser DSN of a throwaway cluster (``scripts/run_tests_parallel.py``
   starts one for the whole run and passes it to every test process);
2. ``initdb``/``pg_ctl`` on this machine, when their Postgres has the ``vector`` extension;
3. ``docker run pgvector/pgvector:0.8.7-pg15-bookworm``.

The cluster is bootstrapped once with ``services/store/initdb`` and LINA's migrations into the database
``lina``, which is the template: each test process gets its own copy (``CREATE DATABASE ... TEMPLATE``)
and every test starts with its tables empty. Store-backed tests skip with one reason when no cluster can
be had, except under ``CI=true``, where that is a failure.
"""

from __future__ import annotations

import errno
import os
import re
import shutil
import subprocess
import tempfile
import threading
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Optional

import pytest

REPO = Path(__file__).resolve().parents[2]
INITDB_SCRIPT = REPO / "services" / "store" / "initdb" / "10-lina-store.sh"
IMAGE = "pgvector/pgvector:0.8.7-pg15-bookworm"
TEMPLATE_DB = "lina"
APP_PASSWORD = "lina-test-app"
HONCHO_PASSWORD = "lina-test-honcho"
_FAST = ("-c", "fsync=off", "-c", "full_page_writes=off", "-c", "synchronous_commit=off",
         "-c", "max_connections=1000")
UNAVAILABLE_ENV = "LINA_TEST_PG_UNAVAILABLE"
# The reason run_tests_parallel.py --no-store gives: a test that uses the store then fails, never skips.
NO_STORE_REASON = "this run was started with --no-store"
CLUSTER_ENV = "LINA_TEST_PG_DSN"
# A folder is ``lina-test-pg-<pid>-<token>``. The pid is the test process that started it.
_LOCAL_PREFIX = "lina-test-pg-"
# pg_ctl on macOS refuses an empty locale. The watchdog sets this when the parent has neither LANG nor LC_ALL.
_POSTGRES_LOCALE = "en_US.UTF-8"
# The runner kills any leftover whose environment contains the attempt's temp root. The watchdog
# must not carry that path, or the kill lands before it can stop the server.
_WATCHDOG_ENV = ("PATH", "LANG", "LC_ALL", "LC_CTYPE", "LD_LIBRARY_PATH",
                 "DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH")
# Held so the cleanup pipe stays open until this process dies. A kill closes it, and the child stops the server.
_local_watchdogs: list[subprocess.Popen] = []
# Folders this process started and has not stopped. A later start must not reap them.
_live_local_roots: set[str] = set()


class ClusterUnavailable(RuntimeError):
    pass


@dataclass
class Cluster:
    dsn: str
    how: str
    stop: Callable[[], None] = field(default=lambda: None)


def _connect(dsn: str, **kw):
    import psycopg
    return psycopg.connect(dsn, autocommit=True, connect_timeout=5, **kw)


def _with_db(dsn: str, dbname: str) -> str:
    from psycopg.conninfo import conninfo_to_dict, make_conninfo
    return make_conninfo(**{**conninfo_to_dict(dsn), "dbname": dbname})


def _as_app(dsn: str, dbname: str) -> str:
    from psycopg.conninfo import conninfo_to_dict, make_conninfo
    return make_conninfo(**{**conninfo_to_dict(dsn), "dbname": dbname, "user": "lina_app",
                            "password": APP_PASSWORD})


def _wait_ready(dsn: str, timeout: float = 60.0) -> None:
    import psycopg
    from tests.waiting import wait_until

    def ready() -> bool:
        try:
            with _connect(_with_db(dsn, "postgres")):
                return True
        except psycopg.OperationalError:
            return False
    wait_until(ready, timeout=timeout, interval=0.2, what="the test Postgres to accept connections")


def _initdb_sql() -> str:
    """The SQL of services/store/initdb, with its psql variables bound and its roles created only once."""
    script = INITDB_SCRIPT.read_text(encoding="utf-8")
    sql = script.split("<<'SQL'\n", 1)[1].rsplit("\nSQL", 1)[0]
    for role, var, password in (("lina_app", "app_password", APP_PASSWORD),
                                ("honcho", "honcho_password", HONCHO_PASSWORD)):
        sql = re.sub(
            rf"CREATE ROLE {role} LOGIN PASSWORD :'{var}';",
            f"DO $r$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN "
            f"CREATE ROLE {role} LOGIN; END IF; END $r$; ALTER ROLE {role} PASSWORD '{password}';",
            sql)
    return sql


def bootstrap(dsn: str) -> None:
    """Create the template database ``lina`` (initdb script + migrations) unless it is there already."""
    from hermes_cli.store_migrations import apply
    with _connect(_with_db(dsn, "postgres")) as admin:
        admin.execute("SELECT pg_advisory_lock(4210012)")
        try:
            if admin.execute("SELECT 1 FROM pg_database WHERE datname = %s", (TEMPLATE_DB,)).fetchone():
                return
            admin.execute(f"CREATE DATABASE {TEMPLATE_DB}")
            try:
                with _connect(_with_db(dsn, TEMPLATE_DB)) as conn:
                    conn.execute(_initdb_sql())

                    def run(sql: str) -> str:
                        cur = conn.execute(sql)
                        rows = cur.fetchall() if cur.description else []
                        return "\n".join("|".join(str(v) for v in row) for row in rows)
                    apply(run, out=lambda _line: None)
            except BaseException:
                admin.execute(f"DROP DATABASE IF EXISTS {TEMPLATE_DB} WITH (FORCE)")
                raise
        finally:
            admin.execute("SELECT pg_advisory_unlock(4210012)")


def _which(name: str) -> Optional[str]:
    from hermes_platform.resolver import locate_command
    command = locate_command(name).command
    return command[0] if command else None


def _free_port() -> int:
    import socket
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _run_or_explain(argv: list[str], root: Path) -> None:
    """Run an initdb/pg_ctl step; on failure, raise with its output (and the server log) instead of a bare exit code."""
    done = subprocess.run(argv, capture_output=True, text=True, timeout=120, check=False)
    if done.returncode != 0:
        log = root / "log"
        detail = (done.stdout + done.stderr + (log.read_text(errors="replace") if log.exists() else "")).strip()
        shutil.rmtree(root, ignore_errors=True)
        raise ClusterUnavailable(f"{Path(argv[0]).name} failed ({done.returncode}): {detail[-600:]}")


def _owner_pid(name: str) -> Optional[int]:
    """The test-process pid in a ``lina-test-pg-<pid>-<token>`` folder name, or None when it has none."""
    rest = name.removeprefix(_LOCAL_PREFIX)
    if rest == name or "-" not in rest:
        return None
    pid_text, token = rest.split("-", 1)
    if not pid_text.isdigit() or not token:
        return None
    return int(pid_text)


def _owner_is_dead(pid: int) -> bool:
    """True only when the pid is gone. A permission error means it still exists."""
    if pid <= 0 or pid > 2**31 - 1:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        return False
    except OSError as exc:
        return exc.errno == errno.ESRCH
    return False


def _reap_dead_locals(pg_ctl: str) -> None:
    """Stop servers and remove folders a dead test process left. A live pid is left alone.

    A folder named with this process's pid is a pid reused from a dead run, unless this process
    still holds that server.
    """
    me = os.getpid()
    for path in Path(tempfile.gettempdir()).glob(f"{_LOCAL_PREFIX}*"):
        if not path.is_dir():
            continue
        pid = _owner_pid(path.name)
        if pid is None or str(path) in _live_local_roots or (pid != me and not _owner_is_dead(pid)):
            continue
        subprocess.run([pg_ctl, "-D", str(path / "data"), "-m", "immediate", "stop"],
                       capture_output=True, timeout=60, check=False)
        shutil.rmtree(path, ignore_errors=True)


def _watchdog_env() -> dict[str, str]:
    env = {key: os.environ[key] for key in _WATCHDOG_ENV if os.environ.get(key)}
    env.setdefault("PATH", "/usr/bin:/bin")
    if "LC_ALL" not in env and "LANG" not in env:
        env["LC_ALL"] = env["LANG"] = _POSTGRES_LOCALE
    return env


def _arm_watchdog(pg_ctl: str, root: Path) -> Optional[subprocess.Popen]:
    """A child outside this process's group. The pipe closes when we die, and it then stops the server.

    A kill of the test's process group does not reach it, so the server still goes away.
    """
    if os.name != "posix":
        return None
    script = 'cat >/dev/null; "$1" -D "$2/data" -m immediate stop; rm -rf "$2"'
    return subprocess.Popen(
        ["/bin/sh", "-c", script, "sh", pg_ctl, str(root)],
        stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        start_new_session=True, env=_watchdog_env(),
    )


def _release_watchdog(watchdog: Optional[subprocess.Popen]) -> None:
    if watchdog is not None and watchdog.stdin is not None:
        watchdog.stdin.close()


def _start_local(reasons: list[str]) -> Optional[Cluster]:
    initdb, pg_ctl, pg_config = _which("initdb"), _which("pg_ctl"), _which("pg_config")
    if not (initdb and pg_ctl and pg_config):
        return None
    sharedir = subprocess.run([pg_config, "--sharedir"], capture_output=True, text=True, timeout=30, check=False).stdout.strip()
    control = Path(sharedir) / "extension" / "vector.control"
    if not control.is_file():
        reasons.append(f"Postgres at {initdb} is missing pgvector: {pg_config} --sharedir "
                       f"reported {sharedir!r}, but {control} was not found")
        return None
    _reap_dead_locals(pg_ctl)
    root = Path(tempfile.mkdtemp(prefix=f"{_LOCAL_PREFIX}{os.getpid()}-"))
    data = root / "data"
    watchdog = _arm_watchdog(pg_ctl, root)
    try:
        _run_or_explain([initdb, "-D", str(data), "-U", "lina", "--auth=trust", "-E", "UTF8", "--no-instructions"], root)
        port = _free_port()
        options = " ".join([f"-p {port}", "-c listen_addresses=127.0.0.1", f"-k {root}", *(" ".join(_FAST[i:i + 2])
                                                                                          for i in range(0, len(_FAST), 2))])
        _run_or_explain([pg_ctl, "-D", str(data), "-o", options, "-l", str(root / "log"), "-w", "start"], root)
    except BaseException:
        _release_watchdog(watchdog)
        raise
    if watchdog is not None:
        _local_watchdogs.append(watchdog)
    _live_local_roots.add(str(root))

    def stop() -> None:
        subprocess.run([pg_ctl, "-D", str(data), "-m", "immediate", "stop"], capture_output=True, timeout=60, check=False)
        shutil.rmtree(root, ignore_errors=True)
        _live_local_roots.discard(str(root))
    return Cluster(f"host=127.0.0.1 port={port} user=lina dbname=postgres", f"initdb ({initdb})", stop)


def _start_docker() -> Optional[Cluster]:
    docker = _which("docker")
    if not docker:
        return None
    if subprocess.run([docker, "info"], capture_output=True, timeout=60, check=False).returncode != 0:
        return None
    password = uuid.uuid4().hex
    name = f"lina-test-pg-{uuid.uuid4().hex[:12]}"
    port = _free_port()
    # Host networking: hundreds of test processes connecting at once overran docker's userland port proxy
    # ("server closed the connection unexpectedly" with nothing in the server log).
    started = subprocess.run(
        [docker, "run", "-d", "--rm", "--name", name, "--network", "host", "--tmpfs", "/var/lib/postgresql/data",
         "-e", "POSTGRES_USER=lina", "-e", f"POSTGRES_PASSWORD={password}", "-e", "POSTGRES_DB=postgres", IMAGE,
         "postgres", "-c", f"port={port}", "-c", "listen_addresses=127.0.0.1", *_FAST],
        capture_output=True, text=True, timeout=600, check=False)
    if started.returncode != 0:
        raise ClusterUnavailable(f"docker run {IMAGE} failed: {started.stderr.strip()[-300:]}")

    def stop() -> None:
        subprocess.run([docker, "rm", "-f", name], capture_output=True, timeout=60, check=False)
    try:
        dsn = f"host=127.0.0.1 port={port} user=lina password={password} dbname=postgres"
        _wait_ready(dsn)
    except BaseException:
        stop()
        raise
    return Cluster(dsn, f"docker ({name})", stop)


def start_cluster() -> Cluster:
    """A bootstrapped cluster, from the first source that has one (see the module docstring)."""
    given = os.environ.get(CLUSTER_ENV, "").strip()
    if given:
        cluster = Cluster(given, CLUSTER_ENV)
    else:
        reasons: list[str] = []
        cluster = _start_local(reasons) or _start_docker()
        if cluster is None:
            message = ("no Postgres for the memory store tests: set LINA_TEST_PG_DSN, install "
                       "Postgres with pgvector (initdb on PATH), or start Docker")
            raise ClusterUnavailable(". ".join([message, *reasons]))
    try:
        bootstrap(cluster.dsn)
    except BaseException:
        cluster.stop()
        raise
    return cluster


class ProcessStore:
    """This test process's database: created on first use, emptied after each test, dropped at exit."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cluster: Optional[Cluster] = None
        self._dbname: Optional[str] = None
        self.unavailable: Optional[str] = os.environ.get(UNAVAILABLE_ENV) or None
        self._tables: Optional[list[str]] = None
        self.refused_this_test = False
        self.kept_for_module: Optional[str] = None

    def app_dsn(self) -> str:
        from hermes_state_store import StoreUnavailableError
        with self._lock:
            if self._dbname is None:
                if self.unavailable:
                    self.refused_this_test = True
                    raise StoreUnavailableError(self.unavailable)
                try:
                    self._cluster = start_cluster()
                    dbname = f"lina_t_{os.getpid()}_{uuid.uuid4().hex[:8]}"
                    with _connect(_with_db(self._cluster.dsn, "postgres")) as admin:
                        admin.execute(f"CREATE DATABASE {dbname} TEMPLATE {TEMPLATE_DB}")
                    self._dbname = dbname
                except Exception as exc:
                    self.unavailable = str(exc) if isinstance(exc, ClusterUnavailable) else (
                        f"the test Postgres could not be set up: {type(exc).__name__}: {exc}")
                    if self._cluster is not None:
                        self._cluster.stop()
                        self._cluster = None
                    self.refused_this_test = True
                    raise StoreUnavailableError(self.unavailable) from exc
                os.environ["LINA_STORE_DSN"] = _as_app(self._cluster.dsn, self._dbname)
            return _as_app(self._cluster.dsn, self._dbname)

    @property
    def started(self) -> bool:
        return self._dbname is not None

    def superuser_dsn(self) -> str:
        self.app_dsn()
        return _with_db(self._cluster.dsn, self._dbname)

    def reset(self) -> None:
        if self._dbname is None:
            return
        with _connect(self.superuser_dsn()) as conn:
            if self._tables is None:
                self._tables = [row[0] for row in conn.execute(
                    "SELECT format('%I.%I', schemaname, tablename) FROM pg_tables "
                    "WHERE schemaname IN ('memory', 'ctx', 'vec', 'brain', 'reports') "
                    "AND tablename <> 'schema_migrations'")]
            if self._tables:
                # CASCADE: the core's work record (work.goals, work.machines, ...) references memory.agents and
                # memory.conversations, and no Python test writes it.
                conn.execute(f"TRUNCATE {', '.join(self._tables)} RESTART IDENTITY CASCADE")

    def close(self) -> None:
        if self._dbname is None or self._cluster is None:
            return
        dbname, self._dbname = self._dbname, None
        try:
            with _connect(_with_db(self._cluster.dsn, "postgres")) as admin:
                admin.execute(f"DROP DATABASE IF EXISTS {dbname} WITH (FORCE)")
        finally:
            if self._cluster.how != CLUSTER_ENV:
                self._cluster.stop()


PROCESS_STORE = ProcessStore()


def _carry_store_dsn_into_children() -> None:
    """Many tests start a gateway, worker or probe with an environment built from an allowlist (PATH, LANG,
    HERMES_HOME...). A real install's child finds the store through ``store/store.env`` under its LINA root; a
    test's child has no such file, so the test store's DSN rides along in every child environment instead."""
    original = subprocess.Popen.__init__

    def __init__(self, *args, **kwargs):
        env = kwargs.get("env")
        dsn = os.environ.get("LINA_STORE_DSN")
        if env is not None and dsn and "LINA_STORE_DSN" not in env:
            kwargs["env"] = {**env, "LINA_STORE_DSN": dsn}
        original(self, *args, **kwargs)

    subprocess.Popen.__init__ = __init__


_carry_store_dsn_into_children()


def in_ci() -> bool:
    return os.environ.get("CI", "").strip().lower() in {"1", "true", "yes"}


PER_MODULE_MARK = "memory_store_per_module"


@pytest.fixture(autouse=True)
def _memory_store(_hermetic_environment, monkeypatch, request):
    """Point the message store at this process's test database, empty after the test (after the module,
    for a module marked ``memory_store_per_module`` whose module-scoped fixtures keep state across tests)."""
    import hermes_state_store
    module = request.node.module.__name__ if request.node.module else ""
    if PROCESS_STORE.kept_for_module and PROCESS_STORE.kept_for_module != module:
        PROCESS_STORE.kept_for_module = None
        hermes_state_store.TEXT_CACHE.clear()
        PROCESS_STORE.reset()
    PROCESS_STORE.refused_this_test = False
    monkeypatch.setattr(hermes_state_store, "resolve_dsn", PROCESS_STORE.app_dsn)
    monkeypatch.setattr(hermes_state_store, "resolve_owner_dsn", PROCESS_STORE.superuser_dsn)
    if not PROCESS_STORE.started and os.environ.get(CLUSTER_ENV) and not PROCESS_STORE.unavailable:
        # A run's cluster is already up: make the database now, so a child process the test starts before
        # its own first store use (a gateway daemon, a worker) inherits LINA_STORE_DSN.
        try:
            PROCESS_STORE.app_dsn()
        except hermes_state_store.StoreUnavailableError:
            pass  # recorded in PROCESS_STORE.unavailable; the test's own store use reports it
    if PROCESS_STORE.started:
        monkeypatch.setenv("LINA_STORE_DSN", PROCESS_STORE.app_dsn())
    else:
        monkeypatch.delenv("LINA_STORE_DSN", raising=False)
    yield PROCESS_STORE
    if request.node.get_closest_marker(PER_MODULE_MARK) is not None:
        PROCESS_STORE.kept_for_module = module
        return
    hermes_state_store.TEXT_CACHE.clear()
    PROCESS_STORE.reset()


@pytest.fixture
def memory_store_sql():
    """Run SQL against this test's ``memory`` schema as the superuser (row-level security does not apply)."""
    def run(sql: str, params=()):
        with _connect(PROCESS_STORE.superuser_dsn()) as conn:
            cur = conn.execute(sql, params)
            return cur.fetchall() if cur.description else []
    return run


def skip_if_store_unavailable(item, report) -> None:
    """Turn a failure caused by a missing test Postgres into a skip with one reason (never under CI,
    never in a run started with --no-store)."""
    if report.when == "teardown" or not report.failed or in_ci() or not PROCESS_STORE.refused_this_test:
        return
    if PROCESS_STORE.unavailable == NO_STORE_REASON:
        return
    report.outcome = "skipped"
    report.longrepr = (str(item.path), item.location[1] or 0,
                       f"Skipped: memory store tests need Postgres: {PROCESS_STORE.unavailable}")


if __name__ == "__main__":
    import sys

    # Standalone suites (LCM-X) do not run through run_tests_parallel.py. Give their
    # command the same cluster and keep its lifetime scoped to that command.
    if len(sys.argv) < 2:
        raise SystemExit("usage: memory_store.py COMMAND [ARG ...]")
    cluster = start_cluster()
    try:
        completed = subprocess.run(
            sys.argv[1:], env={**os.environ, CLUSTER_ENV: cluster.dsn}, check=False,
        )
    finally:
        cluster.stop()
    raise SystemExit(completed.returncode)

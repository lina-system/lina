import os
import shutil
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

from tests._fixtures.memory_store import CLUSTER_ENV, REPO, ClusterUnavailable, start_cluster
from tests.waiting import wait_until

# Holds the cluster object so the cleanup pipe stays open, then waits to be killed.
_HOLD_LOCAL = """
import os, signal, sys
from pathlib import Path
from tests._fixtures.memory_store import _start_local

root = Path(os.environ["TMPDIR"])
before = {path for path in root.iterdir()}
try:
    cluster = _start_local([])
except Exception as exc:
    print(f"ERROR {type(exc).__name__}: {exc}", flush=True)
    sys.exit(1)
if cluster is None:
    print("UNAVAILABLE", flush=True)
    sys.exit(0)
created = [path for path in root.iterdir() if path not in before]
if len(created) != 1:
    print("ERROR folders %s" % [str(path) for path in created], flush=True)
    sys.exit(1)
folder = created[0]
pid = int((folder / "data" / "postmaster.pid").read_text().splitlines()[0])
print("READY %s %s" % (folder, pid), flush=True)
assert cluster.dsn  # the cluster, and the pipe that cleans it up, stay alive until the kill
signal.pause()
"""


@pytest.fixture
def postgres_without_vector(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    sharedir = tmp_path / "share" / "postgresql"
    (sharedir / "extension").mkdir(parents=True)
    for name in ("initdb", "pg_ctl", "pg_config"):
        binary = tmp_path / name
        binary.write_text(
            '#!/bin/sh\n[ "$1" = "--sharedir" ] && printf "%s\\n" "$TEST_SHAREDIR"\n'
            if name == "pg_config" else "#!/bin/sh\nexit 1\n"
        )
        binary.chmod(0o755)
    monkeypatch.setenv("PATH", str(tmp_path))
    monkeypatch.setenv("TEST_SHAREDIR", str(sharedir))
    monkeypatch.delenv(CLUSTER_ENV, raising=False)
    return sharedir


@pytest.mark.platforms("posix")
def test_missing_vector_reports_selected_postgres_and_sharedir(tmp_path: Path, postgres_without_vector: Path) -> None:
    with pytest.raises(ClusterUnavailable, match="no Postgres for the memory store tests") as error:
        start_cluster()

    assert str(tmp_path / "initdb") in str(error.value)
    assert str(tmp_path / "pg_config") in str(error.value)
    assert str(postgres_without_vector / "extension" / "vector.control") in str(error.value)


@pytest.mark.platforms("posix")
@pytest.mark.usefixtures("postgres_without_vector")
def test_missing_vector_falls_back_to_docker_run(tmp_path: Path) -> None:
    docker = tmp_path / "docker"
    docker.write_text(
        '#!/bin/sh\n'
        'case "$1" in\n'
        '  info) exit 0 ;;\n'
        '  run) echo "test image unavailable" >&2; exit 1 ;;\n'
        '  *) exit 2 ;;\n'
        'esac\n'
    )
    docker.chmod(0o755)

    with pytest.raises(ClusterUnavailable, match="test image unavailable"):
        start_cluster()


def _server_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def _hold_local(directory: Path) -> tuple[subprocess.Popen, Path, int]:
    """Start one local server whose socket path fits Postgres's 107-byte limit."""
    env = os.environ.copy()
    env["TMPDIR"] = str(directory)
    env["PYTHONPATH"] = str(REPO)
    env.pop(CLUSTER_ENV, None)
    proc = subprocess.Popen(
        [sys.executable, "-c", _HOLD_LOCAL],
        env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    assert proc.stdout is not None
    line = proc.stdout.readline().strip()
    if line == "UNAVAILABLE":
        proc.kill()
        proc.wait(timeout=10)
        # A GitHub-hosted Linux runner has Docker and no local pgvector. The project's runners
        # already fail the job when their Postgres has no vector extension.
        pytest.skip("no local Postgres with pgvector")
    if not line.startswith("READY "):
        err = proc.stderr.read() if proc.stderr is not None else ""
        proc.kill()
        proc.wait(timeout=10)
        pytest.fail(f"local Postgres did not start: {line} {err}")
    _ready, folder, pid = line.split(" ", 2)
    return proc, Path(folder), int(pid)


def _stop_folder(folder: Path) -> None:
    pg_ctl = shutil.which("pg_ctl")
    data = folder / "data"
    if pg_ctl and data.is_dir():
        subprocess.run([pg_ctl, "-D", str(data), "-m", "immediate", "stop"],
                       capture_output=True, timeout=60, check=False)
    shutil.rmtree(folder, ignore_errors=True)


@pytest.mark.platforms("posix")
@pytest.mark.live_system_guard_bypass  # SIGKILL of the child we spawned; a red run must stop the server it left
def test_killed_process_stops_the_local_server_and_removes_its_folder() -> None:
    """A killed test process takes its local server and folder with it, and leaves a live run's alone."""
    # pytest's temp root is too deep for a Postgres socket path. A real run uses a short temp directory.
    directory = Path(tempfile.mkdtemp(prefix="lina-pgkill-", dir="/tmp"))
    dead = live = None
    dead_folder = live_folder = None
    dead_pid = live_pid = 0
    try:
        live, live_folder, live_pid = _hold_local(directory)
        dead, dead_folder, dead_pid = _hold_local(directory)
        assert _server_alive(live_pid) and _server_alive(dead_pid)

        dead.kill()  # SIGKILL: no atexit, no finally, nothing of the child runs
        dead.wait(timeout=10)

        wait_until(lambda: not dead_folder.exists() and not _server_alive(dead_pid), timeout=30,
                   what="the killed run's server and folder to go")
        assert live_folder.exists() and _server_alive(live_pid)
    finally:
        for proc in (dead, live):
            if proc is not None and proc.poll() is None:
                proc.send_signal(signal.SIGKILL)
                proc.wait(timeout=10)
        for folder in (dead_folder, live_folder):
            if folder is not None and folder.exists():
                _stop_folder(folder)
        shutil.rmtree(directory, ignore_errors=True)

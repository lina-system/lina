"""The server installer ends when GitHub does not answer or a download stands still, and says what to do next."""

from __future__ import annotations

import hashlib
import os
import shutil
import socket
import subprocess
import tarfile
import threading
import time
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "deploy/server/install.sh"
RELEASES = b'[\n  {\n    "tag_name": "v2.0.0"\n  }\n]\n'
# Real curl with every address on the test's server. The limits the script gives run thirty times as fast; one that it
# does not give stays away.
CURL = """#!/bin/bash
args=() limit=
for arg; do
    [[ -z $limit ]] || arg=$(((arg + 29) / 30))
    limit=
    case $arg in --max-time|--connect-timeout|--speed-time) limit=1 ;; https://*) arg=http://127.0.0.1:PORT/${arg#https://} ;; esac
    args+=("$arg")
done
exec REAL "${args[@]}"
"""


def _program(path: Path, body: str):
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)


@pytest.fixture
def home(tmp_path):
    tools = tmp_path / "bin"
    tools.mkdir()
    _program(tools / "docker", 'case "$*" in info|"compose version") exit 0 ;; *) exit 1 ;; esac')
    _program(tools / "systemctl", '[ "$2" = show-environment ]')
    _program(tools / "git", "exit 1")
    _program(tools / "gh", "exit 0")
    _program(tools / "uname", 'case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac')
    release = tmp_path / "lina-server-2.0.0-linux-x86_64"
    release.mkdir()
    _program(release / "lina-core", "echo lina-core 2.0.0")
    _program(release / "install.sh", "echo set up")
    with tarfile.open(tmp_path / f"{release.name}.tar.gz", "w:gz") as tar:
        tar.add(release, arcname=release.name)
    return tmp_path


def _install(home: Path, answer) -> tuple[subprocess.CompletedProcess[str], bool]:
    """Run the installer against a server on which `answer` handles each request. Also: is something installed?"""
    with socket.create_server(("127.0.0.1", 0)) as server:
        def serve():
            while True:
                try:
                    connection, _ = server.accept()
                except OSError:
                    return
                threading.Thread(target=handle, args=(connection,), daemon=True).start()

        def handle(connection):
            with connection:
                path = connection.recv(65536).split(b" ")[1].decode()
                try:
                    answer(connection, path)
                    connection.shutdown(socket.SHUT_WR)
                    connection.recv(1)
                except OSError:
                    pass  # curl went away, as it should when it gives up

        threading.Thread(target=serve, daemon=True).start()
        curl = home / "bin" / "curl"
        curl.write_text(CURL.replace("PORT", str(server.getsockname()[1])).replace("REAL", str(shutil.which("curl"))))
        curl.chmod(0o755)
        env = {"HOME": str(home), "TMPDIR": str(home), "PATH": f"{home}/bin:{os.defpath}", "MAGPIE_API_KEY": "key"}
        done = subprocess.run(["bash", str(SCRIPT), "--gateway", "http://127.0.0.1/v1", "--model", "a/b", "--name", "Kim"],
                              env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=20)
    return done, (home / "lina-server").exists()


def _send(connection, body: bytes, length: int | None = None):
    connection.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n" % (length or len(body)) + body)


def _silent(connection, path):
    connection.recv(1)  # Returns when curl gives up.


def _refused(connection, path):
    connection.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")


def _stalled(connection, path):
    if path.startswith("/api."):
        return _send(connection, RELEASES)
    _send(connection, b"begun", 1000)
    connection.recv(1)


@pytest.mark.parametrize(("answer", "what"), [(_silent, "the list of releases"), (_refused, "the list of releases"),
                                              (_stalled, "lina-server-2.0.0-linux-x86_64.tar.gz")])
def test_a_failed_download_ends_in_time_and_names_the_next_step(home, answer, what):
    done, installed = _install(home, answer)
    assert done.returncode == 1
    assert f"could not download {what}, so nothing was installed" in done.stderr
    assert "Try again" in done.stderr and "--from" in done.stderr
    assert not installed


@pytest.mark.parametrize("body", [b"[]", b" \r\n[\n \t\r\n]\t\n"])
def test_an_empty_release_list_reports_no_release(home, body):
    done, installed = _install(home, lambda connection, path: _send(connection, body))
    assert done.returncode == 1
    assert "no release is published yet" in done.stderr
    assert not installed


@pytest.mark.parametrize("body", [b"", b"[", b"[]\ntrailing", b"[\f]", b"[\0]", b'{"releases":[]}', b"[{}]"])
def test_an_unreadable_release_list_does_not_mean_no_release(home, body):
    done, installed = _install(home, lambda connection, path: _send(connection, body))
    assert done.returncode == 1
    assert "could not read the newest release" in done.stderr
    assert "no release is published yet" not in done.stderr
    assert not installed


def test_a_slow_download_that_still_moves_goes_on(home):
    archive = (home / "lina-server-2.0.0-linux-x86_64.tar.gz").read_bytes()

    def slow(connection, path):
        if path.startswith("/api."):
            return _send(connection, RELEASES)
        if path.endswith("SHA256SUMS"):
            return _send(connection, f"{hashlib.sha256(archive).hexdigest()}  lina-server-2.0.0-linux-x86_64.tar.gz\n".encode())
        connection.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n" % len(archive))
        # Forty parts take longer than each of the limits, and no pause comes near one.
        size = len(archive) // 40 + 1
        for start in range(0, len(archive), size):
            connection.sendall(archive[start:start + size])
            time.sleep(0.1)

    done, installed = _install(home, slow)
    assert done.returncode == 0, done.stderr
    assert installed and "set up" in done.stdout

import json

import pytest

from hermes_cli import web_server

pytest.importorskip("starlette.testclient")
from starlette.testclient import TestClient


@pytest.fixture
def client(monkeypatch):
    previous_auth_required = getattr(web_server.app.state, "auth_required", None)
    web_server.app.state.auth_required = False
    test_client = TestClient(web_server.app)
    test_client.headers[web_server._SESSION_HEADER_NAME] = web_server._SESSION_TOKEN
    try:
        yield test_client
    finally:
        if previous_auth_required is None:
            try:
                delattr(web_server.app.state, "auth_required")
            except AttributeError:
                pass
        else:
            web_server.app.state.auth_required = previous_auth_required


@pytest.fixture
def docker_volumes(monkeypatch, tmp_path):
    """Docker backend env whose ``/workspace`` is bind-mounted to a fresh host dir.

    Returns the host dir; writes there are what the agent's ``/workspace/...``
    paths must resolve to."""
    host = tmp_path / "host-workspace"
    host.mkdir()
    monkeypatch.setenv("TERMINAL_ENV", "docker")
    monkeypatch.setenv("TERMINAL_DOCKER_VOLUMES", json.dumps([f"{host}:/workspace"]))
    monkeypatch.delenv("TERMINAL_DOCKER_MOUNT_CWD_TO_WORKSPACE", raising=False)
    monkeypatch.delenv("TERMINAL_CONTAINER_PERSISTENT", raising=False)
    return host


def test_fs_endpoints_require_auth(tmp_path):
    client = TestClient(web_server.app)
    target = tmp_path / "secret.txt"
    target.write_text("secret")

    list_response = client.get("/api/fs/list", params={"path": str(tmp_path)})
    read_response = client.get("/api/fs/read-text", params={"path": str(target)})
    default_response = client.get("/api/fs/default-cwd")

    assert list_response.status_code == 401
    assert read_response.status_code == 401
    assert default_response.status_code == 401


@pytest.mark.parametrize("name", ["..%252fsecret.md", "%252e%252e%252fsecret.md", "..%255csecret.md"])
def test_fs_read_text_decodes_a_file_url_once(client, tmp_path, name):
    """A ``file:`` URL is percent-decoded once. ``..%252f`` is then the name ``..%2f`` inside the
    folder the URL names, which does not exist; a second decode would turn it into ``../`` and read
    a file outside that folder."""
    folder = tmp_path / "docs"
    folder.mkdir()
    (tmp_path / "secret.md").write_text("outside the named folder")

    response = client.get("/api/fs/read-text", params={"path": f"{folder.as_uri()}/{name}"})

    assert response.status_code == 404
    assert "outside the named folder" not in response.text


@pytest.mark.parametrize("name", ["..%2fsecret.md", "..%2Fsecret.md", "..%5csecret.md"])
@pytest.mark.parametrize("endpoint", ["read-text", "read-data-url", "download"])
def test_a_file_url_that_encodes_a_separator_is_refused(client, tmp_path, endpoint, name):
    """A ``file:`` URL that percent-encodes a separator (``%2f``; ``%5c`` where it decodes to one)
    is refused, as the shared parser in ``apps/shared/src/file-url.ts`` refuses it in the renderer
    and Electron: decoding it would add a segment, and ``..%2fsecret.md`` would read a file outside
    the folder the URL names."""
    folder = tmp_path / "docs"
    folder.mkdir()
    (tmp_path / "secret.md").write_text("outside the named folder")

    response = client.get(f"/api/fs/{endpoint}", params={"path": f"{folder.as_uri()}/{name}"})

    assert response.status_code in {400, 404}, (endpoint, name, response.status_code)
    assert "outside the named folder" not in response.text


@pytest.mark.parametrize("name", ["..%2fsecret.md", "%2e%2e/secret.md", "%2E%2E%2Fsecret.md"])
def test_fs_read_text_decode_fallback_stays_in_the_named_folder(client, tmp_path, name):
    """The one-decode rescue for a doubly encoded path (issue #103425) never leaves the folder the
    path names: when decoding would add a ``..`` segment, the path is read as written."""
    folder = tmp_path / "docs"
    folder.mkdir()
    (tmp_path / "secret.md").write_text("outside the named folder")

    response = client.get("/api/fs/read-text", params={"path": f"{folder}/{name}"})

    assert response.status_code == 404
    assert "outside the named folder" not in response.text


def test_fs_read_plain_host_path_logs_no_docker_media_warning(client, docker_volumes, tmp_path, caplog):
    """fs routes see ordinary host paths constantly; misses are not MEDIA warnings."""
    plain = tmp_path / "plain.txt"
    plain.write_text("x", encoding="utf-8")
    with caplog.at_level("WARNING", logger="gateway.platforms.base"):
        client.get("/api/fs/read-text", params={"path": str(plain)})
        client.get("/api/fs/read-text", params={"path": str(tmp_path / "missing.txt")})
        client.get("/api/fs/list", params={"path": str(tmp_path)})
    assert not [r for r in caplog.records if "Docker MEDIA path" in r.getMessage()]

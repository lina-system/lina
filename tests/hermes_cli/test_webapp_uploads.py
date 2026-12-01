from __future__ import annotations

from pathlib import Path
import re

import pytest

from fastapi.testclient import TestClient

from hermes_cli import staged_uploads, web_server


_SESSION_HEADER = "X-Hermes-Session-Token"


def _client(tmp_path: Path, monkeypatch) -> TestClient:
    home = tmp_path / "hermes-home"
    home.mkdir(parents=True, exist_ok=True)
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.setattr(web_server, "_SESSION_TOKEN", "webapp-test-token")
    monkeypatch.setattr(web_server.app.state, "auth_required", False, raising=False)
    monkeypatch.setattr(web_server.app.state, "bound_host", "127.0.0.1", raising=False)
    # The loopback Webapp: the only surface that serves the browser's file routes.
    monkeypatch.setattr(web_server.app.state, "ui_surface", "webapp", raising=False)
    return TestClient(web_server.app, base_url="http://127.0.0.1")


@pytest.mark.parametrize(
    ("filename", "suffix"),
    [
        ("отчёт.docx", ".docx"),
        ("../../таблица.xlsx", ".xlsx"),
        (r"..\..\таблица.xlsx", ".xlsx"),
        ("!!!.PDF", ".PDF"),
        ("long-" * 100 + ".docx", ".docx"),
        ("report.tar.gz", ".gz"),
        ("x." + "a" * 200, None),
        ("../../..", ""),
        (None, ""),
    ],
    ids=["cyrillic", "traversal", "backslashes", "punctuation", "long-stem",
         "compound", "long-suffix", "dots", "missing"],
)
def test_safe_upload_filename_is_bounded_basename_with_document_suffix(filename, suffix):
    cleaned = staged_uploads._safe_filename(filename)
    assert 1 <= len(cleaned) <= 120
    assert re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9._-]*", cleaned)
    assert Path(cleaned).name == cleaned
    assert Path(cleaned).stem.strip(".-")
    if suffix is not None:
        assert Path(cleaned).suffix == suffix


def test_browser_upload_requires_the_server_session(tmp_path: Path, monkeypatch):
    with _client(tmp_path, monkeypatch) as client:
        response = client.post(
            "/api/chat/file-upload",
            files={"file": ("notes.txt", b"nope", "text/plain")},
            headers={_SESSION_HEADER: "wrong-token"},
        )

    assert response.status_code == 401


def test_browser_image_upload_never_creates_a_missing_profile_home(
    tmp_path: Path, monkeypatch
):
    profile_home = tmp_path / "hermes-home" / "profiles" / "worker"

    monkeypatch.setattr(staged_uploads, "_resolve_profile_dir", lambda _name: profile_home)
    with _client(tmp_path, monkeypatch) as client:
        response = client.post(
            "/api/chat/image-upload?profile=worker",
            json={
                "data_url": "data:image/png;base64,iVBORw0KGgo=",
                "filename": "image.png",
            },
            headers={_SESSION_HEADER: "webapp-test-token"},
        )

    assert response.status_code == 404
    assert not profile_home.exists()

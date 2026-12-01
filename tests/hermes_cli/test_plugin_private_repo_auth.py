"""Git runs against a private repo attach the user's stored HTTPS credential without persisting it.

A git run must attempt the remote *anonymously* first and only fall back to the stored credential
when the server actually demands one — regression for #114526 where
injecting ``Authorization: basic`` against a public GitHub URL breaks the anonymous clone path
(GitHub rejects the Basic header on a public clone URL and git falls back to a Username prompt
that ``GIT_TERMINAL_PROMPT=0`` blocks with "could not read Username ... terminal prompts disabled").
"""

import base64
import subprocess
import sys

import pytest

from hermes_cli import git_credentials
from hermes_cli._subprocess_compat import noninteractive_git_env


def _auth_headers_for(env: dict, origin: str) -> list[str]:
    """``Authorization:`` extraheaders bound to *origin* in a git env block, in declared order."""
    count = int(env.get("GIT_CONFIG_COUNT", "0") or 0)
    out = []
    for i in range(count):
        if env.get(f"GIT_CONFIG_KEY_{i}") == f"http.{origin}/.extraheader":
            out.append(env[f"GIT_CONFIG_VALUE_{i}"])
    return out


@pytest.mark.platforms("posix")  # POSIX shell askpass stub + local HTTP server
def test_anonymous_attempt_fails_fast_under_inherited_askpass(tmp_path, monkeypatch):
    """With an inherited ``GIT_ASKPASS`` (VS Code terminal, ksshaskpass) the anonymous attempt
    against a remote answering 401 must still fail fast with the classifiable "could not read
    Username" refusal so the credential fallback fires, instead of handing the prompt to an
    askpass helper nobody answers and dying on the timeout with no second attempt."""
    import threading
    from http.server import BaseHTTPRequestHandler, HTTPServer

    class Unauthorized(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(401)
            self.send_header("WWW-Authenticate", 'Basic realm="probe"')
            self.end_headers()

        do_POST = do_GET

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Unauthorized)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        url = f"http://127.0.0.1:{server.server_port}/acme/private.git"
        askpass = tmp_path / "askpass.sh"
        askpass.write_text("#!/bin/sh\nsleep 30\n", encoding="utf-8")
        askpass.chmod(0o755)
        monkeypatch.setenv("GIT_ASKPASS", str(askpass))
        # Plain-http local remote: stand in for the https credential lookup so the fallback's
        # second attempt is observable without a TLS fixture.
        monkeypatch.setattr(git_credentials, "with_git_auth",
                            lambda env, u: {**env, "HERMES_TEST_AUTH_ATTACHED": "1"})
        attempts: list[dict] = []
        real_run = subprocess.run
        monkeypatch.setattr(git_credentials.subprocess, "run",
                            lambda argv, **kw: attempts.append(kw["env"]) or real_run(argv, **kw))

        result = git_credentials.run_git_with_credential_fallback(
            ["git", "clone", url, str(tmp_path / "dest")], url, env=noninteractive_git_env(),
            capture_output=True, text=True, timeout=10)
    finally:
        server.shutdown()

    assert result.returncode != 0 and "could not read Username" in result.stderr
    assert len(attempts) == 2, "anonymous refusal must be classified and the credential fallback must fire"
    assert all("GIT_ASKPASS" not in env for env in attempts)


@pytest.mark.platforms("posix")  # POSIX shell stub credential helper
def test_credential_fill_uses_stored_helper_and_never_prompts(tmp_path, monkeypatch):
    helper = tmp_path / "helper.sh"
    helper.write_text("#!/bin/sh\n[ \"$1\" = get ] && printf 'username=bob\\npassword=pw-from-helper\\n'\n", encoding="utf-8")
    helper.chmod(0o755)
    gitconfig = tmp_path / "gitconfig"
    gitconfig.write_text(f'[credential "https://git.example.test"]\n\thelper = !{helper}\n', encoding="utf-8")
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(gitconfig))
    monkeypatch.setenv("GIT_ASKPASS", "/nonexistent/askpass-must-not-run")

    assert git_credentials.resolve_git_basic_auth("https://git.example.test/acme/x.git") == ("bob", "pw-from-helper")
    # Unknown host: no helper answers → None quickly, no prompt attempt escaped.
    assert git_credentials.resolve_git_basic_auth("https://nothing.example.test/x.git") is None


def _refused(argv):
    return subprocess.CompletedProcess(
        argv, 128, stdout="",
        stderr="fatal: could not read Username for 'https://github.com': terminal prompts disabled\n")


def test_rejected_env_token_falls_back_to_the_next_owned_credential(monkeypatch):
    """An expired GITHUB_TOKEN in .env must not shadow a live ``gh auth login`` (#115257): after
    the remote refuses the first credential, the run retries with the next one and stops there."""
    monkeypatch.setattr(git_credentials, "iter_git_basic_auth", lambda url: iter([
        ("GITHUB_TOKEN/GH_TOKEN", ("x-access-token", "ghp_dead")),
        ("gh auth token", ("x-access-token", "gho_live")),
        ("git credential helper", ("bob", "never-needed")),
    ]))
    attempts: list[list[str]] = []

    def fake_run(argv, **kw):
        headers = _auth_headers_for(kw["env"], "https://github.com")
        attempts.append(headers)
        live = base64.b64encode(b"x-access-token:gho_live").decode()
        if headers == [f"Authorization: basic {live}"]:
            return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")
        return _refused(argv)

    monkeypatch.setattr(git_credentials.subprocess, "run", fake_run)
    url = "https://github.com/acme/private.git"
    result = git_credentials.run_git_with_credential_fallback(
        ["git", "clone", url, "dest"], url, env=noninteractive_git_env(), capture_output=True, text=True)

    dead = base64.b64encode(b"x-access-token:ghp_dead").decode()
    live = base64.b64encode(b"x-access-token:gho_live").decode()
    assert result.returncode == 0
    assert attempts == [[], [f"Authorization: basic {dead}"], [f"Authorization: basic {live}"]]
    # Non-HTTPS URLs get no header; the hardened base env is otherwise untouched.
    base = noninteractive_git_env()
    assert git_credentials.with_git_auth(base, "git@github.com:acme/probe.git") == dict(base)


def test_every_credential_rejected_names_the_dead_env_token(monkeypatch):
    """When GitHub refuses every owned credential the git error gains a hint naming the .env token,
    and a failure that stops being about credentials ends the retries without one."""
    monkeypatch.setattr(git_credentials, "iter_git_basic_auth", lambda url: iter([
        ("GITHUB_TOKEN/GH_TOKEN", ("x-access-token", "ghp_dead")),
        ("gh auth token", ("x-access-token", "gho_dead_too")),
    ]))
    monkeypatch.setattr(git_credentials.subprocess, "run", lambda argv, **kw: _refused(argv))
    url = "https://github.com/acme/private.git"
    result = git_credentials.run_git_with_credential_fallback(
        ["git", "clone", url, "dest"], url, env=noninteractive_git_env(), capture_output=True, text=True)
    assert result.returncode != 0 and "GITHUB_TOKEN/GH_TOKEN in your .env was rejected" in result.stderr

    calls = []

    def not_found_once_authed(argv, **kw):
        calls.append(kw["env"])
        if _auth_headers_for(kw["env"], "https://github.com"):
            return subprocess.CompletedProcess(argv, 128, stdout="", stderr=f"fatal: repository '{url}/' not found\n")
        return _refused(argv)

    monkeypatch.setattr(git_credentials.subprocess, "run", not_found_once_authed)
    result = git_credentials.run_git_with_credential_fallback(
        ["git", "clone", url, "dest"], url, env=noninteractive_git_env(), capture_output=True, text=True)
    assert len(calls) == 2 and "not found" in result.stderr and "hint:" not in result.stderr

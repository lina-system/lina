"""Nous free tier: the browser challenge in front of a token exchange (``hermes_cli.anon_challenge``).

Driven through the fake NAS with Hermes' real client code: the exchange hits a 428, the challenge is
presented and polled OUTSIDE the auth locks, and the exchange runs once more.
"""

from __future__ import annotations

import httpx
import pytest

from hermes_cli import anon_auth, anon_challenge

from tests.hermes_cli.anon_portal import PORTAL, install_portal


@pytest.fixture
def nas(monkeypatch, tmp_path):
    return install_portal(monkeypatch, tmp_path)


@pytest.fixture
def presented(monkeypatch):
    seen: list[anon_challenge.BrowserChallenge] = []
    monkeypatch.setattr(anon_challenge, "present", seen.append)
    return seen


def _desktop_backend(monkeypatch):
    """The backend Desktop spawned: the inherited flag plus the per-spawn credential."""
    monkeypatch.setenv("HERMES_DESKTOP", "1")
    monkeypatch.setenv("HERMES_DASHBOARD_SESSION_TOKEN", "spawn-token")


def _connectors_token():
    """A connectors / managed-tool token read: the one exchange a terminal guest makes."""
    from hermes_cli.auth import resolve_nous_access_token
    assert anon_auth.is_guest_state(anon_auth.ensure_portal_identity(explicit=True))
    return resolve_nous_access_token()


class TestWhatTheClientSends:
    def test_the_exchange_reports_surface_version_and_the_browser_capability(self, nas):
        _connectors_token()
        sent = nas.token_requests[-1]
        assert sent["body"]["client"]["capabilities"] == ["browser-v1"]
        assert sent["body"]["client"]["surface"] == "cli"
        assert sent["body"]["client"]["name"] == "hermes-agent"
        assert sent["user_agent"].startswith("hermes-agent/") and "(cli;" in sent["user_agent"]

class TestRequiredChallenge:
    def test_the_managed_tool_token_path_works_a_challenge_too(self, nas, presented):
        """Against a NAS from before the connectors purpose, which still challenges that mint."""
        from hermes_cli.auth import resolve_nous_access_token
        assert anon_auth.is_guest_state(anon_auth.ensure_portal_identity(explicit=True))
        nas.honours_purpose = False
        nas.challenge_required = True
        nas.challenge_statuses = ["pending"]
        assert resolve_nous_access_token()
        assert len(presented) == 1


class TestWhoWaits:
    def test_the_messaging_gateway_never_waits_on_a_challenge(self, nas, presented, monkeypatch):
        """Nobody sits at a gateway's console, and its token reads can run on the event loop. (A
        gateway never carries the free model, so its only challenged exchange is a managed-tool
        token against a NAS from before the connectors purpose.)"""
        from gateway import status
        monkeypatch.setattr(status, "owns_gateway_runtime_lock", lambda: True)
        monkeypatch.setattr(anon_challenge, "CHALLENGE_WAIT_SECONDS", 0.05)
        nas.honours_purpose = False
        nas.challenge_required = True
        nas.challenge_never_clears = True
        with pytest.raises(anon_auth.AuthError) as exc:
            _connectors_token()
        assert exc.value.code == anon_auth.ANON_CHALLENGE_REQUIRED and exc.value.retryable is True
        assert "/api/anonymous/challenge/status" not in [p for _, p in nas.calls]

    def test_a_background_caller_never_prints_or_opens_a_browser(self, monkeypatch, capsys):
        import webbrowser
        monkeypatch.setattr(webbrowser, "open", lambda _url: pytest.fail("opened a browser in the background"))
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "A quick check.")
        with anon_challenge.background_caller():
            anon_challenge.present(challenge)
        assert capsys.readouterr().err == ""

    def test_an_inherited_desktop_flag_is_not_the_desktop_surface(self, nas, monkeypatch, capsys):
        """A ``hermes`` run in the desktop's terminal pane inherits HERMES_DESKTOP but not the spawn
        credential: it reports ``cli`` to the service and prints the link where its user is."""
        import webbrowser
        monkeypatch.setenv("HERMES_DESKTOP", "1")
        monkeypatch.delenv("HERMES_DASHBOARD_SESSION_TOKEN", raising=False)
        monkeypatch.setenv("SSH_TTY", "/dev/pts/0")
        monkeypatch.setattr(webbrowser, "open", lambda _url: False)
        _connectors_token()
        assert nas.token_requests[-1]["body"]["client"]["surface"] == "cli"
        anon_challenge.present(anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "m"))
        assert f"{PORTAL}/challenge?code=t" in capsys.readouterr().err


class TestOtherEndpointsAreUnchanged:
    def test_a_428_on_sign_up_is_still_the_proof_of_work_verdict(self, nas):
        nas.create_response = httpx.Response(428, json={"error": "challenge_required", "challenges": []})
        with pytest.raises(anon_auth.AuthError) as exc:
            anon_auth.ensure_portal_identity(explicit=True)
        assert exc.value.code == anon_auth.ANON_POW_REQUIRED

    def test_a_proof_of_work_verdict_off_428_stays_the_proof_of_work_verdict(self, nas):
        nas.create_response = httpx.Response(400, json={"error": "pow_invalid"})
        with pytest.raises(anon_auth.AuthError) as exc:
            anon_auth.ensure_portal_identity(explicit=True)
        assert exc.value.code == anon_auth.ANON_POW_REQUIRED and exc.value.retryable is False

    def test_a_403_on_sign_up_stays_retryable(self, nas):
        nas.create_response = httpx.Response(403, json={"error": "access_denied"})
        with pytest.raises(anon_auth.AuthError) as exc:
            anon_auth.ensure_portal_identity(explicit=True)
        assert exc.value.code == anon_auth.ANON_SERVER_ERROR and exc.value.retryable is True


class TestWhatIsNeverOpened:
    @pytest.mark.parametrize("url", [
        "javascript:alert(1)", "file:///etc/passwd", f"{PORTAL}.evil.example/challenge",
        PORTAL.replace("https://", "http://") + "/challenge", "", None])
    def test_same_origin_means_scheme_and_host(self, url):
        payload = {"challenges": [{"type": "browser", "url": url}]}
        assert anon_challenge.parse_browser_challenge(payload, PORTAL) is None

    def test_network_numbers_are_kept_finite_and_sane(self):
        def parsed(expires_in):
            return anon_challenge.parse_browser_challenge(
                {"challenges": [{"type": "browser", "url": f"{PORTAL}/challenge?code=t",
                                 "expires_in": expires_in}]}, PORTAL)
        assert parsed(float("inf")).expires_in == 600
        assert parsed(10 ** 12).expires_in == 900
        assert parsed(0).expires_in == 30
        assert parsed(True).expires_in == 600
        assert parsed(float("inf")).as_payload()["expires_in"] == 600

    def test_control_characters_never_reach_the_terminal(self):
        assert anon_challenge.server_message("Check\x1b[2J this") == "Check [2J this"
        payload = {"challenges": [{"type": "browser", "url": f"{PORTAL}/challenge?code=\x1b]0;x"}]}
        assert anon_challenge.parse_browser_challenge(payload, PORTAL) is None

class TestOptionalChallenge:
    def test_a_terminal_never_opens_anything_for_an_optional_challenge(self, nas, presented, monkeypatch):
        announced = []
        monkeypatch.setattr(anon_challenge, "_announce", announced.append)
        nas.honours_purpose = False       # an inference-scoped grant: the one that carries the offer
        nas.optional_challenge = True
        assert _connectors_token()
        assert presented == [] and announced == []

    def test_replayed_offers_keep_the_original_expiry_and_old_results_cannot_end_a_retry(self, nas, monkeypatch):
        clock = [100.0]
        monkeypatch.setattr(anon_challenge.time, "monotonic", lambda: clock[0])
        challenge = anon_challenge.BrowserChallenge(nas.challenge_url, False, 60, 2, "check")
        anon_challenge._record(challenge, new_attempt=False)
        clock[0] += 20
        anon_challenge._record(challenge, new_attempt=False)
        assert anon_challenge.pending_challenge()["expires_in"] == 40
        retry = anon_challenge._record(challenge, new_attempt=True)
        assert not anon_challenge.record_host_outcome(challenge.url, 0, "done")
        assert anon_challenge.pending_challenge()["attempt"] == retry.attempt
        clock[0] += 41
        assert anon_challenge.pending_challenge() is None


class TestPresenting:
    def test_the_desktop_backend_announces_and_never_opens_a_browser(self, monkeypatch):
        announced, opened = [], []
        _desktop_backend(monkeypatch)
        monkeypatch.setattr(anon_challenge, "_announce", lambda c: announced.append(c) or True)
        monkeypatch.setattr(anon_challenge, "_present_in_terminal", opened.append)
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "m")
        anon_challenge.present(challenge)
        assert announced == [challenge] and opened == []

    def test_the_stdio_tui_gateway_hands_the_link_to_its_client(self, monkeypatch, capsys):
        """The TUI keeps its gateway's stderr as a log the user never sees: the challenge goes to the
        client over the JSON-RPC channel instead of being printed there."""
        sent = []
        from tui_gateway import server
        monkeypatch.setattr(server, "_stdio_is_rpc_channel", True)
        monkeypatch.setattr(server, "_broadcast_global_event", lambda event, payload: sent.append((event, payload)))
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "m")
        with anon_challenge.background_caller():
            anon_challenge.present(challenge)
        assert sent == []                                  # a keepalive tick never pops a browser
        anon_challenge.present(challenge)
        assert sent == [(anon_challenge.CHALLENGE_EVENT, challenge.as_payload())]
        assert capsys.readouterr().err == ""

    def test_a_stdio_write_failure_falls_back_to_the_terminal(self, monkeypatch):
        """The stdio channel re-raises host I/O errors; the link must still reach the user."""
        from tui_gateway import server
        opened = []
        monkeypatch.setattr(server, "_stdio_is_rpc_channel", True)
        monkeypatch.setattr(server, "_broadcast_global_event", lambda *_: (_ for _ in ()).throw(OSError(28, "ENOSPC")))
        monkeypatch.setattr(anon_challenge, "_present_in_terminal", opened.append)
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "m")
        anon_challenge.present(challenge)
        assert opened == [challenge]

    def test_a_terminal_opens_one_tab_per_ticket_however_many_attempts_resume_it(self, monkeypatch, capsys):
        import webbrowser
        from hermes_cli import auth_device_flow
        opened = []
        monkeypatch.setattr(auth_device_flow, "_is_remote_session", lambda: False)
        monkeypatch.setattr(auth_device_flow, "_can_open_graphical_browser", lambda: True)
        monkeypatch.setattr(webbrowser, "open", lambda url: opened.append(url) or True)
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=once", True, 600, 2, "m")
        anon_challenge.present(challenge)
        anon_challenge.present(challenge)
        assert opened == [challenge.url]
        assert capsys.readouterr().err.count(challenge.url) == 2     # the link is always shown

    def test_a_terminal_prints_the_link_and_skips_the_browser_over_ssh(self, monkeypatch, capsys):
        import webbrowser
        monkeypatch.setenv("SSH_TTY", "/dev/pts/0")
        monkeypatch.setattr(webbrowser, "open", lambda _url: pytest.fail("opened a browser over SSH"))
        challenge = anon_challenge.BrowserChallenge(f"{PORTAL}/challenge?code=t", True, 600, 2, "A quick check.")
        anon_challenge.present(challenge)
        err = capsys.readouterr().err
        assert "A quick check." in err and f"{PORTAL}/challenge?code=t" in err

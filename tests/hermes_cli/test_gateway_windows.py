"""Tests for hermes_cli.gateway_windows."""

from hermes_cli import gateway_windows


class TestStableWindowsGatewayWorkingDir:
    def test_stable_gateway_working_dir_uses_hermes_home(self, tmp_path, monkeypatch):
        home = tmp_path / ".hermes"
        home.mkdir()
        monkeypatch.setattr("hermes_cli.config.get_hermes_home", lambda: home)
        assert gateway_windows._stable_gateway_working_dir(tmp_path / "checkout") == str(home.resolve())

    def test_stable_gateway_working_dir_falls_back_to_project_root(self, tmp_path, monkeypatch):
        missing = tmp_path / "missing" / ".hermes"
        project = tmp_path / "checkout"
        monkeypatch.setattr("hermes_cli.config.get_hermes_home", lambda: missing)
        assert gateway_windows._stable_gateway_working_dir(project) == str(project)


def test_hermes_owns_windows_service_requires_name_or_binary_under_a_hermes_root():
    """Task Scheduler (``Schedule`` in svchost) above a task-launched gateway is never its supervisor;
    a service is LINA-owned only by a ``lina*`` name or a binary under the install (#97208). Hermes Agent's
    ``Hermes*`` services on the same account are never LINA's by name (#94)."""
    roots = (
        r"C:\Users\kaize\AppData\Local\hermes\hermes-agent",
        r"C:\Users\kaize\AppData\Local\hermes\hermes-agent\venv\Scripts",
        r"C:\Users\kaize\AppData\Local\hermes\gateway-service",
    )
    owns = gateway_windows.hermes_owns_windows_service

    assert not owns("Schedule", r"C:\Windows\system32\svchost.exe -k netsvcs -p -s Schedule", roots)
    assert not owns("BITS", r"C:\Windows\System32\svchost.exe -k netsvcs -p -s BITS", roots)
    assert not owns("Other", r"C:\Users\kaize\AppData\Local\hermes\hermes-agent-fork\run.exe", roots)

    assert not owns("HermesGateway", r"C:\nssm\nssm.exe", roots)
    assert not owns("Hermes_Gateway_derek", "", roots)
    assert owns("LinaGateway", r"C:\nssm\nssm.exe", roots)
    assert owns("LINA_Gateway_derek", "", roots)
    assert owns("gw", r'"C:\Users\KAIZE\AppData\Local\hermes\hermes-agent\venv\Scripts\hermes.exe" gateway run', roots)
    assert owns("gw", r"C:\Users\kaize\AppData\Local\hermes\gateway-service\Hermes_Gateway.cmd", roots)

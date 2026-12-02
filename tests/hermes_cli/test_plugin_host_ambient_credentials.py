"""plugins.isolation: host — a hosted provider gets the ambient token it declares from its own
profile home, never the launch shell's."""


def test_a_routed_home_host_never_inherits_the_launch_shell_token(tmp_path, monkeypatch):
    import providers
    from hermes_cli.plugin_host import _hosted_ambient_credentials
    from hermes_cli.plugin_host_profiles import _profile_proxy
    from hermes_constants import reset_hermes_home_override, set_hermes_home_override
    from providers.base import ProviderProfile

    launch, coder, writer = tmp_path / "launch", tmp_path / "coder", tmp_path / "writer"
    for home in (launch, coder, writer):
        home.mkdir()
    (writer / ".env").write_text("GH_TOKEN=writer-own\n", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(launch))
    monkeypatch.setenv("GH_TOKEN", "launch-shell")
    hosted = _profile_proxy(ProviderProfile, str(tmp_path), "m", {
        "name": "amb", "fields": {"env_vars": ["GH_TOKEN"], "ambient_credentials": True}})
    monkeypatch.setattr(providers, "list_providers", lambda: [hosted, ProviderProfile(
        name="inproc", env_vars=("GITHUB_TOKEN",), ambient_credentials=True)])
    monkeypatch.setenv("GITHUB_TOKEN", "never-for-an-in-process-profile")

    def env_for(home):
        token = set_hermes_home_override(home)
        try:
            return _hosted_ambient_credentials(home)
        finally:
            reset_hermes_home_override(token)

    assert env_for(launch) == {"GH_TOKEN": "launch-shell"}
    assert env_for(coder) == {}
    assert env_for(writer) == {"GH_TOKEN": "writer-own"}

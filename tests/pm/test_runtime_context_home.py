"""Context-only homes use the same dependency state as their own process."""

from pm import environments as runtime_paths
from hermes_constants import reset_hermes_home_override, set_hermes_home_override


def test_named_context_profile_shares_its_install_root(tmp_path, monkeypatch):
    home = tmp_path / "home"
    profile = home / "profiles" / "worker"
    profile.mkdir(parents=True)
    monkeypatch.setenv("HERMES_HOME", str(home))
    project = tmp_path / "repo"
    state = runtime_paths.install_state_dir(project)
    token = set_hermes_home_override(profile)
    try:
        assert runtime_paths.install_state_dir(project) == state
    finally:
        reset_hermes_home_override(token)

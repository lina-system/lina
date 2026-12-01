"""Plugin dependency inputs reach PM's independent worker as paths, not application callbacks."""
from __future__ import annotations

from pm.plugin_inputs import Candidates

from tests.pm.test_worker import (
    _current_environment,
    client as client,  # noqa: PLC0414 -- the self-alias is load-bearing: it suppresses F811 for the pytest fixture parameter shadowing this import
    isolated_python as isolated_python,  # noqa: PLC0414 -- the self-alias is load-bearing: client's fixture needs it in scope
)


def test_additional_candidates_are_discovered_by_sync_and_passive_probe(client, tmp_path, monkeypatch):
    candidate = tmp_path / "candidate"
    candidate.mkdir()
    (candidate / "plugin.yaml").write_text("name: candidate\npython_dependencies: [fixture-dep==1]\n")
    _current_environment(tmp_path, monkeypatch, [candidate])
    assert client.venv_is_current(plugins=Candidates([candidate]))
    assert not client.venv_is_current()
    client.sync_venv(explicit=True, plugins=Candidates([candidate]))
    assert client.venv_is_current(plugins=Candidates([candidate]))


def test_memory_setup_sends_candidate_paths_instead_of_discovery_callbacks(tmp_path, monkeypatch):
    from hermes_cli.memory_setup import memory_provider_dependency_inputs
    candidate = tmp_path / "provider"
    candidate.mkdir()
    (candidate / "plugin.yaml").write_text("name: provider\npython_dependencies: [fixture-dep==1]\n")
    monkeypatch.setattr("plugins.memory.find_provider_dir", lambda name: candidate)
    _, inputs = memory_provider_dependency_inputs("provider")
    assert inputs == {"extras": [], "plugins": Candidates([candidate])}

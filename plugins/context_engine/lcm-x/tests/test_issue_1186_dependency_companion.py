"""Keep core activation independent of the host-owned dependency consent."""

NAME = "hermes-lcm-x-local-embeddings"
SOURCE = f"electricsheephq/lcm-x/companions/{NAME}"


def test_missing_dependency_remediation_names_host_companion(monkeypatch):
    from hermes_lcm.config import LCMConfig
    from hermes_lcm import embedding_provider as provider

    monkeypatch.setattr(provider.importlib.util, "find_spec", lambda name: None)
    probe = provider.probe_provider_availability(LCMConfig(
        embeddings_enabled=True, embedding_provider="fastembed",
        embedding_model="BAAI/bge-small-en-v1.5"))
    assert not probe["available"]
    assert f"hermes plugins install {SOURCE}" in probe["detail"]
    assert f"hermes -p default plugins enable {NAME}" in probe["detail"]


def test_doctor_action_uses_host_companion():
    from hermes_lcm.diagnostics import doctor_guidance_for_check

    guidance = doctor_guidance_for_check({"check": "embedding_provider_health", "status": "warn"})
    assert f"hermes plugins install {SOURCE}" in guidance["operator_action"]
    assert f"hermes -p default plugins enable {NAME}" in guidance["operator_action"]

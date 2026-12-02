"""The live profile catalog contract, exercised through MAGPIE."""

from hermes_cli.models import provider_model_ids

def test_nebius_model_catalog_prefers_live_profile_fetch(monkeypatch):
    from providers import get_provider_profile

    profile = get_provider_profile("magpie")
    assert profile is not None
    monkeypatch.setattr(
        "hermes_cli.auth.resolve_api_key_provider_credentials",
        lambda provider_id: {
            "provider": provider_id,
            "api_key": "nebius-live-key",
            "base_url": "http://127.0.0.1:3425/v1",
            "source": "NEBIUS_API_KEY",
        },
    )
    monkeypatch.setattr(
        profile,
        "fetch_models",
        lambda *, api_key=None, base_url=None, timeout=8.0: [
            "deepseek-ai/DeepSeek-V4-Pro",
            "NousResearch/Hermes-4-70B",
            "some-brand-new/Live-Only-Model",
        ],
    )

    # The picker lists exactly what the endpoint's /v1/models serves.
    assert provider_model_ids("magpie") == [
        "deepseek-ai/DeepSeek-V4-Pro",
        "NousResearch/Hermes-4-70B",
        "some-brand-new/Live-Only-Model",
    ]

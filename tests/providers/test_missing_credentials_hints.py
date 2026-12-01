"""Missing-credential guidance seam: ``ProviderProfile.missing_credentials_hint`` on every "No usable
credentials found" surface."""

import pytest

from providers.base import ProviderProfile

_HINT = "Run `fake-cli login` to sign in."


class _HintedProfile(ProviderProfile):
    def missing_credentials_hint(self):
        return _HINT


@pytest.fixture
def hinted_provider(tmp_path, monkeypatch):
    """A registry api-key provider (a plugin profile) whose key is unset, with or without a hint."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.delenv("FAKE_HINTED_KEY", raising=False)
    import providers
    from hermes_cli.auth import PROVIDER_REGISTRY, ProviderConfig

    def install(profile_cls):
        profile = profile_cls(name="fake-hinted", auth_type="api_key", env_vars=("FAKE_HINTED_KEY",),
                              base_url="https://api.fake-hinted.test/v1")
        monkeypatch.setattr(providers, "get_provider_profile",
                            lambda name: profile if name == "fake-hinted" else None)
        monkeypatch.setitem(PROVIDER_REGISTRY, "fake-hinted", ProviderConfig(
            id="fake-hinted", name="Fake", auth_type="api_key", inference_base_url=profile.base_url,
            api_key_env_vars=("FAKE_HINTED_KEY",)))
        return profile
    return install


@pytest.mark.parametrize("profile_cls, suffix", [(_HintedProfile, f" {_HINT}"), (ProviderProfile, "")])
def test_runtime_resolution_appends_the_profile_hint(hinted_provider, profile_cls, suffix):
    hinted_provider(profile_cls)
    from hermes_cli.auth import AuthError
    from hermes_cli.runtime_provider import resolve_runtime_provider

    with pytest.raises(AuthError) as excinfo:
        resolve_runtime_provider(requested="fake-hinted")
    assert str(excinfo.value) == f"No usable credentials found for provider 'fake-hinted'. Set FAKE_HINTED_KEY.{suffix}"


@pytest.mark.parametrize("profile_cls, suffix", [(_HintedProfile, f" {_HINT}"), (ProviderProfile, "")])
def test_readiness_check_appends_the_profile_hint(hinted_provider, profile_cls, suffix):
    hinted_provider(profile_cls)
    from hermes_cli.runtime_readiness import check_runtime_readiness

    verdict = check_runtime_readiness(
        "fake-hinted", resolve=lambda: ("m", {"provider": "fake-hinted", "api_key": "", "source": "none"}))
    assert verdict["ok"] is False
    assert verdict["error"] == f"No usable credentials found for fake-hinted.{suffix}"


class _RaisingHintProfile(ProviderProfile):
    def missing_credentials_hint(self):
        raise RuntimeError("plugin host is down")


class _ListHintProfile(ProviderProfile):
    def missing_credentials_hint(self):
        return ["not", "a", "string"]


@pytest.mark.parametrize("profile_cls", [_RaisingHintProfile, _ListHintProfile])
def test_a_broken_hint_keeps_the_auth_error_and_the_fallback_chain(hinted_provider, monkeypatch, caplog, profile_cls):
    hinted_provider(profile_cls)
    monkeypatch.setenv("OPENROUTER_API_KEY", "sk-or-fake")
    from hermes_cli import runtime_readiness
    from hermes_cli.auth import AuthError
    from hermes_cli.runtime_provider import resolve_runtime_provider, resolve_runtime_with_fallback

    monkeypatch.setattr(runtime_readiness, "_HINT_FAILURES_LOGGED", set(), raising=False)
    for _ in range(2):
        with pytest.raises(AuthError) as excinfo:
            resolve_runtime_provider(requested="fake-hinted")
        assert str(excinfo.value) == "No usable credentials found for provider 'fake-hinted'. Set FAKE_HINTED_KEY."
    runtime, entry = resolve_runtime_with_fallback(
        {"fallback_providers": [{"provider": "openrouter", "model": "acme/model"}]}, requested="fake-hinted")
    assert (runtime["provider"], entry["provider"]) == ("openrouter", "openrouter")
    warned = [r for r in caplog.records if "missing_credentials_hint failed" in r.getMessage()]
    assert len(warned) == (1 if profile_cls is _RaisingHintProfile else 0)  # once per provider, not per call

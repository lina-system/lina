"""Provider-profile setup/sign-in seams (``providers.base`` L6 block) through the real routes.

A bundled model-provider plugin declares an in-app device-code login, an Accounts card and a
``hermes model`` step; core drives them with no provider-specific code:
  * ``/api/providers/oauth`` lists the card as ``device_code``;
  * ``/start`` + ``/poll`` run the profile's start/poll hooks and save inside that profile's scope;
  * a cancel before approval never saves;
  * ``hermes model`` dispatch and the effort picker consult the profile.
"""

from __future__ import annotations

import json
import sys

import pytest


NAME = "acme-device"

_PLUGIN_SOURCE = '''
import json, os
from providers import register_provider
from providers.base import ProviderProfile

def _log(event, **kw):
    with open(os.environ["ACME_DEVICE_LOG"], "a", encoding="utf-8") as fh:
        fh.write(json.dumps({"event": event, **kw}) + "\\n")

def start():
    _log("start")
    return {"user_code": "ACME-1234", "verification_url": "https://acme.example/device",
            "expires_in": 60, "interval": 1, "state": {"polls": 0}}

def poll(state):
    from hermes_constants import get_hermes_home
    polls = state["polls"] + 1
    _log("poll", polls=polls, home=str(get_hermes_home()))
    if polls < int(os.environ.get("ACME_APPROVE_AT", "2")):
        return {"status": "pending", "state": {"polls": polls}}
    if os.environ.get("ACME_DENY"):
        return {"status": "denied", "message": "nope"}
    return {"status": "approved", "credential": "acme-secret"}

def save(credential):
    from hermes_constants import get_hermes_home
    _log("save", home=str(get_hermes_home()), credential=credential)

def flow(config, current_model, args):
    _log("flow", current_model=current_model)

register_provider(ProviderProfile(
    name="acme-device", display_name="Acme Device", base_url="https://acme.example/v1",
    env_vars=("ACME_DEVICE_KEY",), account_card={"name": "Acme Account", "docs_url": "https://acme.example/docs"},
    start_device_login=start, poll_device_login=poll, save_device_login=save,
    model_setup_flow=flow, setup_reasoning_efforts=lambda model: () if model == "plain" else ("low", "high"),
))
'''


def _rediscover() -> None:
    import providers as _pkg
    _pkg._discovered = False
    sys.modules.pop(f"plugins.model_providers.{NAME.replace('-', '_')}", None)


@pytest.fixture
def acme(tmp_path, monkeypatch):
    """Bundle the fixture plugin and create profile ``coder``; return (coder home, log reader)."""
    import providers as _pkg

    root = tmp_path / "hermes"
    coder = root / "profiles" / "coder"
    coder.mkdir(parents=True)
    plugin_dir = tmp_path / "bundled" / NAME
    plugin_dir.mkdir(parents=True)
    monkeypatch.setattr(_pkg, "_BUNDLED_PLUGINS_DIR", plugin_dir.parent)
    (coder / "config.yaml").write_text("{}\n")  # identity marker: a bare dir is not a profile
    (plugin_dir / "plugin.yaml").write_text(
        f"name: {NAME}\nkind: model-provider\nversion: 0.0.1\ndescription: device login seam fixture\n")
    (plugin_dir / "__init__.py").write_text(_PLUGIN_SOURCE)
    log = tmp_path / "acme.jsonl"
    monkeypatch.setenv("HERMES_HOME", str(root))
    monkeypatch.setenv("ACME_DEVICE_LOG", str(log))
    _rediscover()

    def events() -> list[dict]:
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    yield coder, events
    # The provider registry is process-global: never leak the fixture profile.
    _pkg._REGISTRY.pop(NAME, None)
    for alias, canonical in list(_pkg._ALIASES.items()):
        if canonical == NAME:
            _pkg._ALIASES.pop(alias, None)
    _pkg._PROVIDER_LIST_CACHE = None
    _rediscover()


def test_hermes_model_dispatch_and_effort_picker_consult_the_profile(acme, monkeypatch):
    coder, events = acme
    monkeypatch.setenv("HERMES_HOME", str(coder))
    _rediscover()
    from hermes_cli.main_provider_setup import _main_model_reasoning_efforts
    from hermes_cli.model_setup_flows import _profile_model_setup_flow

    flow = _profile_model_setup_flow(NAME)
    assert flow is not None
    flow({}, "acme-1", None)
    assert [e for e in events() if e["event"] == "flow"] == [{"event": "flow", "current_model": "acme-1"}]
    assert _main_model_reasoning_efforts("acme-1", NAME) == ["low", "high"]
    assert _main_model_reasoning_efforts("plain", NAME) is None
    assert _profile_model_setup_flow("openrouter") is None  # no bespoke step: the generic dispatch

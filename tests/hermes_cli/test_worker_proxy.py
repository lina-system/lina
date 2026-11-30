"""A model keeps the name it was written with, and a node reads its magpie settings (lina#585)."""

from __future__ import annotations

import pytest

from hermes_cli.worker import models, proxy
from hermes_cli.worker.runners.base import RunnerError

pytestmark = pytest.mark.platforms("posix")

WORKER = {"models": {"aliases": {
    "opus": {"provider": "claude", "id": "m-opus", "thinking": "high"},
    "astra": {"provider": "codex", "id": "m-astra", "thinking": "xhigh"},
}}}
NAMES = {"opus": "claude/m-opus", "astra": "codex/m-astra",
         "vendor/a/b": "vendor/a/b", "codex/m-fast": "codex/m-fast"}


@pytest.mark.parametrize("written", NAMES)
def test_every_alias_keeps_its_written_identity(written):
    profile = models.parse(written, WORKER)
    assert models.name(profile).split(":")[0] == NAMES[written]


def test_absent_config_defaults_to_magpie_and_unused_keys_are_ignored():
    assert proxy.of({}) == proxy.of({"proxy": {}}) == proxy.Proxy()
    assert proxy.of({"proxy": {"kind": "unused", "read": ["unused"]}}) == proxy.Proxy()
    assert proxy.of({"proxy": {"remote_id": "node-a", "health": "http://127.0.0.1:1/v1/models"}}) == \
        proxy.Proxy("node-a", "http://127.0.0.1:1/v1/models")


def test_an_absent_remote_id_is_hub_and_an_empty_one_is_kept():
    assert proxy.of({"proxy": {"kind": "magpie"}}).remote_id == "hub"
    assert proxy.of({"proxy": {"kind": "magpie", "remote_id": ""}}).remote_id == ""


@pytest.mark.parametrize("remote_id", ["a/b", "/", 1, ["hub"]])
def test_a_remote_id_with_a_slash_or_not_a_text_is_refused(remote_id):
    with pytest.raises(RunnerError, match="worker.proxy.remote_id"):
        proxy.of({"proxy": {"kind": "magpie", "remote_id": remote_id}})

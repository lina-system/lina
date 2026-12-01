"""The worker receives the same plugin input the caller built."""
from __future__ import annotations

import json

import pytest

from pm.plugin_inputs import Candidates, Members, decode, encode


@pytest.mark.parametrize("build", [
    lambda root: None,
    lambda root: Members([]),
    lambda root: Members([root / "plugins/a", root / "plugins/b"]),
    lambda root: Members({root / "home/plugins/a": root / "staged/a"}),
    lambda root: Candidates([root / "plugins/candidate"]),
])
def test_plugin_input_survives_the_worker_wire(build, tmp_path):
    plugins = build(tmp_path)
    assert decode(json.loads(json.dumps(encode(plugins)))) == plugins

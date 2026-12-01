import os

import pytest

from tests.compat import codec_adapter


@pytest.fixture(autouse=True)
def deterministic_runtime(monkeypatch):
    for key in os.environ:
        if key.startswith("LCM_"):
            monkeypatch.delenv(key)
    codec_adapter.deterministic_runtime(monkeypatch)
    yield
    codec_adapter.clear_token_cache()

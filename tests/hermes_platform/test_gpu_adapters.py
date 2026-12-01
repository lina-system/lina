"""DXGI's adapter list off Windows."""

from __future__ import annotations

import pytest

from hermes_platform.host.gpu_adapters import windows_gpu_adapters


@pytest.mark.platforms("not windows")
def test_dxgi_answers_empty_off_windows() -> None:
    assert windows_gpu_adapters() == ()

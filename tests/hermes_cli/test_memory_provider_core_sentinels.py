"""``memory.provider`` set to a core sentinel (``builtin``/``default``/``none``) names the built-in
store, not a plugin: doctor must not report it as missing (#75647, #115113)."""

from pathlib import Path

import pytest

from hermes_cli import doctor, doctor_state


@pytest.mark.parametrize("sentinel", ["builtin", "Default", "none"])
def test_doctor_treats_core_sentinel_as_builtin_memory(tmp_path: Path, monkeypatch, capsys, sentinel):
    (tmp_path / "config.yaml").write_text(f"memory:\n  provider: {sentinel}\n")
    monkeypatch.setattr(doctor, "HERMES_HOME", tmp_path)

    finding = doctor_state._check_memory_provider(False)
    out = capsys.readouterr().out

    assert "Built-in memory active" in out
    assert "plugin not found" not in out
    assert finding.issues == []


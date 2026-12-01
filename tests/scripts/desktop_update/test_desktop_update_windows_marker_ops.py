"""Protocol-2 helper ops (``windows.ps1 -MarkerOp reclaim|withdraw``): the checkout-lock probe."""
from __future__ import annotations

from pathlib import Path

MARKER_PS1 = Path(__file__).resolve().parents[3] / 'scripts/desktop-update/marker.ps1'


def test_checkout_lock_probe_covers_the_owner_byte_and_every_lease_byte() -> None:
    """Test-CheckoutLockHeld must lock and unlock the same range
    hermes_cli/update_lock.py::_try_lock judges -- the owner byte at 1 MiB plus the 16 R5b
    lease bytes after it -- or a leased survivor reads as a free checkout."""
    import re

    text = MARKER_PS1.read_text(encoding='utf-8-sig')
    body = text[text.index('function Test-CheckoutLockHeld'):]
    ranges = re.findall(r'\$fs\.(Lock|Unlock)\((\d+), (\d+)\)', body)
    assert ranges and {(int(o), int(n)) for _, o, n in ranges} == {(1 << 20, 1 + 16)}, ranges
    assert {kind for kind, _, _ in ranges} == {'Lock', 'Unlock'}

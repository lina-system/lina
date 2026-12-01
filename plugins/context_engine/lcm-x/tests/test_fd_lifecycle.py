"""Descriptor ownership guards; cyclic GC must not rescue a missed close."""

import gc
import os
from pathlib import Path

import pytest

import hermes_lcm.engine as engine_module
from hermes_lcm.config import LCMConfig
from hermes_lcm.engine import LCMEngine
from tests.conftest import _MAINTENANCE_SCHEDULERS, _wait_scheduler_idle


@pytest.fixture
def fd_count():
    fd_dir = next((p for p in (Path('/proc/self/fd'), Path('/dev/fd')) if p.is_dir()), None)
    if fd_dir is None:
        pytest.skip('no descriptor directory on this platform')
    return lambda: len(os.listdir(fd_dir))


def test_ingest_compress_shutdown_releases_file_descriptors(tmp_path, monkeypatch, fd_count):
    monkeypatch.setattr(engine_module, 'summarize_with_escalation',
                        lambda **kwargs: ('A deterministic lifecycle summary.', 1))
    config = LCMConfig(
        database_path=str(tmp_path / 'lifecycle.db'),
        fresh_tail_count=2,
        leaf_chunk_tokens=100,
    )
    messages = [
        {'role': role, 'content': f'turn {turn} {role}: ' + 'alpha beta gamma delta ' * 40}
        for turn in range(8) for role in ('user', 'assistant')
    ]
    gc.collect()
    was_enabled = gc.isenabled()
    gc.disable()
    try:
        before = fd_count()
        engine = LCMEngine(config=config, hermes_home=str(tmp_path))
        try:
            assert fd_count() > before  # The observer sees this engine's open files.
            engine.on_session_start('fd-lifecycle', platform='cli', context_length=200_000)
            engine.ingest(messages)
            engine.compress(messages, current_tokens=100_000, force=True)
            assert engine._last_compression_status == 'compacted'
            # Default-on maintenance owns separate connections until its jobs finish.
            for name in _MAINTENANCE_SCHEDULERS:
                scheduler = getattr(engine_module, name, None)
                if scheduler is not None:
                    assert _wait_scheduler_idle(scheduler, timeout=30.0), name
        finally:
            engine.shutdown()
        # Retain the engine so neither refcounting nor cyclic GC can hide a missed close.
        after = fd_count()
        assert after <= before, f'engine lifecycle left {after - before} descriptors open'
    finally:
        if was_enabled:
            gc.enable()

"""Opt-in latency measurements for equivalent full-row lexical requests."""

from __future__ import annotations

import json
import math
import os
import subprocess
import time
from contextlib import ExitStack, closing
from pathlib import Path
from typing import Final

import pytest

from hermes_cli.external_messages import disabled_sources
from hermes_state_store import MemoryRow, MessageStore
from plugins.memory.lina.store_reader import Request, _Client, _decode

from .fixtures import CASES, ParityStore, SearchCase

_WARMUP: Final = 8
_SAMPLES: Final = 48
_WORKLOAD: Final = ("visibility", "rank", "projection", "korean")


def _once(binary: Path, dsn: str, request: Request) -> list[MemoryRow]:
    env = {"PATH": os.environ.get("PATH", os.defpath), "LINA_STORE_DSN": dsn}
    if system_root := os.environ.get("SystemRoot"):
        env["SystemRoot"] = system_root
    try:
        process = subprocess.run(
            [binary, "serve"], input=(json.dumps(request) + "\n").encode(), env=env,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30, check=False,
        )
    except subprocess.TimeoutExpired:
        pytest.fail("per-call Rust serve timed out", pytrace=False)
    assert process.returncode == 0, f"per-call Rust serve exited {process.returncode}"
    return _decode(process.stdout)


def benchmark_full_rows(dataset: ParityStore, binary: Path) -> str:
    cases = {case.name: case for case in CASES}
    workload = [cases[name] for name in _WORKLOAD]
    agent = dataset.agents["bot_a"]
    disabled = disabled_sources()
    client = _Client()
    with ExitStack() as stack:
        stack.callback(client.close)
        python = stack.enter_context(closing(MessageStore(agent, dsn=dataset.dsn)))

        def python_rows(case: SearchCase) -> list[MemoryRow]:
            return python.search_memory(case.query, sources=case.sources, limit=case.limit,
                                        authors=case.authors, speakers=case.speakers)

        requests = {
            case.name: Request(
                agent_id=agent, query=case.query, sources=case.sources, limit=case.limit, authors=case.authors,
                speakers=case.speakers, disabled_sources=disabled, session_id=None,
            )
            for case in workload
        }
        methods = {
            "rust_service": lambda case: client.request(requests[case.name], dataset.dsn, binary=str(binary)),
            "rust_per_call": lambda case: _once(binary, dataset.dsn, requests[case.name]),
            "python": python_rows,
        }
        names = tuple(methods)
        timings: dict[str, list[float]] = {name: [] for name in names}
        for index in range(_WARMUP + _SAMPLES):
            case = workload[index % len(workload)]
            offset = index % len(names)
            results = {}
            for name in names[offset:] + names[:offset]:
                start = time.perf_counter_ns()
                rows = methods[name](case)
                elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000
                results[name] = rows
                if index >= _WARMUP:
                    timings[name].append(elapsed_ms)
            for name in ("rust_service", "rust_per_call"):
                agree = results[name] == results["python"]
                assert agree, (case.name, name, "full-row benchmark responses differ")

    aggregate = {}
    for name, samples in timings.items():
        ordered = sorted(samples)
        aggregate[name] = {
            "n": len(samples),
            "p50_ms": round(ordered[math.ceil(0.50 * len(samples)) - 1], 3),
            "p95_ms": round(ordered[math.ceil(0.95 * len(samples)) - 1], 3),
        }
    return json.dumps({"warmup": _WARMUP, "paths": aggregate})

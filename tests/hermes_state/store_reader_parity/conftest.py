import pytest

from .fixtures import parity_store

__all__ = ["parity_store"]


def pytest_addoption(parser: pytest.Parser) -> None:
    parser.addoption("--reader-benchmark", action="store_true", help="record full-row reader latency")

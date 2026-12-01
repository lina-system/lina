"""Which changes start .github/workflows/lcm-x.yml (lina#1262).

A pull request starts the jobs only for paths that can reach the engine or the
job setup. A push to dev starts them with no path filter, so a change the pull
request list missed still runs there.
"""

from __future__ import annotations

from pathlib import Path

from ruamel.yaml import YAML

REPO = Path(__file__).resolve().parents[2]
WORKFLOW = REPO / ".github" / "workflows" / "lcm-x.yml"

# These trees made nearly every pull request start the jobs. The list must not name them again.
BROAD_TREES = frozenset({"hermes_cli/**", "agent/**", "tools/**", "pm/**"})

# Paths that can reach the engine or the job setup, plus the files the suite imports outside those trees.
PULL_REQUEST_PATHS = frozenset({
    "plugins/context_engine/**",
    "plugins/memory/**",
    "services/store/**",
    "hermes_state*.py",
    "tests/_fixtures/memory_store.py",
    "tests/waiting.py",
    "pyproject.toml",
    "uv.lock",
    ".github/workflows/lcm-x.yml",
    ".github/lcm-x-*.txt",
    ".github/actions/setup-pm/**",
    "scripts/ci/check_lcm_x_subtree.py",
    "scripts/ci/subtree_check.py",
    "scripts/ci/setup_toolchain.py",
    "plugins/plugin_loader.py",
    "agent/context_engine.py",
    "agent/context_compressor.py",
    "agent/model_metadata.py",
})


def _triggers() -> dict:
    document = YAML(typ="base").load(WORKFLOW.read_text(encoding="utf-8"))
    return document["on"]


def test_a_pull_request_names_only_paths_that_reach_the_engine():
    paths = _triggers()["pull_request"]["paths"]
    assert sorted(BROAD_TREES.intersection(paths)) == []
    assert set(paths) == PULL_REQUEST_PATHS


def test_a_push_to_dev_has_no_path_list():
    push = _triggers()["push"]
    assert push["branches"] == ["dev"]
    assert "paths" not in push
    assert "paths-ignore" not in push

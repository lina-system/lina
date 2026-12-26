"""Every merge gets a result even when another push arrives before its jobs start."""

from pathlib import Path

from ruamel.yaml import YAML

_WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
_QUICK = YAML(typ="safe").load(_WORKFLOWS / "quick.yml")
_MIGRATIONS = "python3 scripts/ci/check_migration_numbers.py --base HEAD^1"


def test_each_main_push_and_manual_proof_runs_independently():
    assert _QUICK["name"] == "Quick"
    assert set(_QUICK["on"]) == {"push", "workflow_dispatch", "workflow_call"}
    assert _QUICK["on"]["push"] == {"branches": ["main"]}
    assert "concurrency" not in _QUICK
    for job in _QUICK["jobs"].values():
        assert not {"concurrency", "needs", "if", "continue-on-error"} & job.keys()


def test_quick_checks_the_merge_including_test_targets_and_both_typescript_projects():
    commands = set()
    for job in _QUICK["jobs"].values():
        depth = 1
        directory = job.get("defaults", {}).get("run", {}).get("working-directory", ".")
        for step in job["steps"]:
            if "if" in step or step.get("continue-on-error"):
                continue
            if step.get("uses", "").startswith("actions/checkout@"):
                depth = step.get("with", {}).get("fetch-depth", 1)
            for command in step.get("run", "").splitlines():
                if command == _MIGRATIONS:
                    assert depth == 0 or depth >= 2
                commands.add((step.get("working-directory", directory), command))

    assert {
        (".", _MIGRATIONS),
        (".", "python3 scripts/ci/check_rust_fmt.py"),
        (".", "cargo clippy --locked --workspace --all-targets --all-features -- -D warnings"),
        ("apps", "npm run generate"),
        ("apps", "git diff --exit-code -- client/src/api"),
        ("apps", "npm run typecheck"),
        ("agent-runtime", "bun run check:ts"),
    } <= commands

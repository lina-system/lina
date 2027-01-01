"""Every merge gets a result even when another push arrives before its jobs start."""

from pathlib import Path

from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"
_QUICK = YAML(typ="safe").load(_WORKFLOWS / "quick.yml")


def test_each_main_push_and_manual_proof_runs_independently():
    assert _QUICK["name"] == "Quick"
    assert set(_QUICK["on"]) == {"push", "workflow_dispatch", "workflow_call"}
    assert _QUICK["on"]["push"] == {"branches": ["main"]}
    assert _QUICK["on"]["workflow_call"] == {
        "inputs": {name: {"type": "string", "required": False} for name in ("target", "probe_job")},
        "secrets": {"PERSONAL_DATA_NAMES": {"required": False}},
    }
    assert _QUICK["on"]["workflow_dispatch"] is None
    assert "concurrency" not in _QUICK
    for job in _QUICK["jobs"].values():
        assert not {"concurrency", "needs", "continue-on-error"} & job.keys()
        for event in ("push", "workflow_dispatch", "workflow_call"):
            for inputs in ({}, {"target": "", "probe_job": ""}):
                ctx = {"github": {"event_name": event}, "inputs": inputs}
                assert gha.condition(job.get("if"), ctx)
                [checkout] = [step for step in job["steps"] if step.get("uses", "").startswith("actions/checkout@")]
                assert not gha.render(checkout["with"]["ref"], ctx)


def test_quick_checks_the_merge_and_app_types():
    assert set(_QUICK["jobs"]) == {"lint", "app"}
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
                if "HEAD^1" in command:
                    assert depth == 0 or depth >= 2
                commands.add((step.get("working-directory", directory), command))

    assert {
        (".", "python3 scripts/ci/check_blob_size.py --base HEAD^1"),
        (".", "node apps/scripts/design-tokens.mjs --check"),
        (".", "node docs/design/prototype/check-canon.mjs"),
        (".", "bun test scripts/docs-viewer"),
        (".", "bun scripts/docs-viewer/build.mjs --check"),
        (".", "bash scripts/ci/check_agent_text.sh"),
        (".", "python3 scripts/ci/check_domain_boundaries.py"),
        (".", "python3 scripts/ci/check_module_graph.py"),
        (".", "python3 scripts/ci/check_role_baselines.py"),
        (".", "bash scripts/ci/check_core_loop_stays_deleted.sh"),
        (".", "python3 scripts/ci/check_core_calls.py"),
        (".", "python3 scripts/ci/check_arch_doc_links.py"),
        (".", "python3 scripts/ci/check_adr_refs.py"),
        (".", "python3 scripts/ci/check_old_names.py"),
        (".", "python3 scripts/ci/check_anti_slop.py"),
        (".", "bash scripts/ci/check_action_pins.sh"),
        (".", "python3 scripts/ci/check_changelog.py"),
        (".", "python3 scripts/ci/check_ported_notices.py"),
        (".", "bash scripts/ci/check_rust_toolchain_pin.sh"),
        (".", "bash scripts/ci/check_supply_chain.sh"),
        (".", "ruff_dir=$(bash scripts/ci/install_ruff.sh)"),
        (".", '"$ruff_dir/ruff" check .'),
        ("apps", "bun scripts/check-personal-data.ts"),
        ("apps", "npm ci"),
        ("apps", "npm run generate"),
        ("apps", "git diff --exit-code -- client/src/api"),
        ("apps", "npm run typecheck"),
    } <= commands

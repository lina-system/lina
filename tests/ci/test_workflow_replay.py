"""The workflow replay harness (tests/ci/_gha_expr.py, tests/ci/workflow_steps.py)."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
import pytest

from tests.ci import _gha_expr as gha
from tests.ci import workflow_steps

_REPO = Path(__file__).resolve().parents[2]


def test_replay_evaluator_follows_actions_semantics():
    ctx = {"needs": {"detect": {"outputs": {"python": "false", "e2e": "true"}}}, "inputs": {"flag": True}}
    assert gha.condition("needs.detect.outputs.python == 'true' || needs.detect.outputs.e2e == 'true'", ctx)
    assert not gha.condition("needs.detect.outputs.python == 'true'", ctx)
    assert not gha.evaluate("'true' == true", ctx)  # a string output is not the boolean
    assert gha.render('x "${{ inputs.flag }}" y', ctx) == 'x "true" y'
    assert gha.render("${{ inputs.flag && '1' || '' }}", ctx) == "1"
    assert gha.render("${{ inputs.missing && '1' || '' }}", ctx) == ""
    with pytest.raises(gha.Unsupported):
        gha.condition("hashFiles('x') != ''", ctx)  # unmodelled: fail, never guess


_PROBE_STEP = {"run": r'''python3 -c 'import sys; print("py3=" + sys.executable)' >> "$GITHUB_OUTPUT"
python -c 'import sys; print("py=" + sys.prefix)' >> "$GITHUB_OUTPUT"
echo "tools=$(printf 'b\na\n' | sort | tr -d '\r' | paste -sd , -)$(find . -maxdepth 0)" >> "$GITHUB_OUTPUT"
'''}


@pytest.mark.platforms("linux")
def test_replay_starts_the_python_and_tools_hosted_steps_call():
    """The host runs python3/python and the coreutils selection steps use."""
    out = workflow_steps.outputs(_PROBE_STEP, {})
    assert (out["py"], out["tools"]) == (sys.prefix, "a,b.")
    assert subprocess.run([out["py3"], "-c", "import sys; print(sys.prefix)"], capture_output=True,
                          text=True, check=True, timeout=60).stdout.strip() == sys.prefix


@pytest.mark.platforms("posix")
def test_replay_python3_is_the_replay_interpreter_when_its_dir_has_only_python(tmp_path):
    """A Windows venv dir holds only ``python``: python3 must not fall through to a host interpreter."""
    interpreter = tmp_path / "Scripts" / "python"
    interpreter.parent.mkdir()
    interpreter.symlink_to(os.path.realpath(sys.executable))
    probe = ("import json, sys; from tests.ci import workflow_steps; "
             "print(json.dumps([sys.executable, workflow_steps.outputs(json.loads(sys.argv[1]), {})]))")
    env = {**os.environ, "PYTHONPATH": str(_REPO)}
    result = subprocess.run([str(interpreter), "-c", probe, json.dumps(_PROBE_STEP)], cwd=_REPO, env=env,
                            capture_output=True, text=True, timeout=60, check=False)
    assert result.returncode == 0, result.stderr
    replay_python, out = json.loads(result.stdout)
    assert out["py3"] == replay_python

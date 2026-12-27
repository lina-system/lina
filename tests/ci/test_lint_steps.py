"""Exercise the lint steps by the names used to diagnose failed merges."""

import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

_ROOT = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize("workflow", ["ci", "quick"])
def test_supply_chain_audit_checks_only_new_lines_and_requires_the_parent(tmp_path, workflow):
    jobs = YAML(typ="safe").load(_ROOT / f".github/workflows/{workflow}.yml")["jobs"]
    [audit] = [s for s in jobs["lint"]["steps"] if s.get("name") == "Supply chain audit"]
    assert "if" not in audit and not audit.get("continue-on-error")
    (tmp_path / "scripts").symlink_to(_ROOT / "scripts", target_is_directory=True)

    def git(*args):
        subprocess.run(["git", "-c", "user.name=test", "-c", "user.email=test@example.org", *args],
                       cwd=tmp_path, check=True)

    def check():
        return subprocess.run(["bash", "-ec", audit["run"]], cwd=tmp_path, text=True, capture_output=True)

    # Assemble the examples at run time so the audit can also scan this test.
    decode, argument = "base64.b64decode", "chr("
    decoded = f"eval({decode}"
    encoded = f"subprocess.run({argument}"
    git("init", "-q")
    source = tmp_path / "example"
    source.write_text(decoded)
    git("add", "example")
    git("commit", "-qm", "initial")
    assert check().returncode != 0

    source.write_text("ordinary change")
    (tmp_path / "example.lock").write_text(encoded)
    git("add", "example", "example.lock")
    git("commit", "-qm", "removed line and lockfile")
    assert check().returncode == 0

    source.write_text(f"{decoded}\n{encoded}\n")
    git("commit", "-qam", "both diagnostics")
    result = check()
    assert result.returncode == 1
    assert "::error::base64 decode" in result.stdout
    assert "::error::subprocess" in result.stdout

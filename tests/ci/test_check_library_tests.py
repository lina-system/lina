"""scripts/ci/check_library_tests.py on a temp skills folder: which scripts count as tested."""

from __future__ import annotations

import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "ci"))

import check_library_tests as clt


def _skill(root: Path, files: dict[str, str]) -> Path:
    for name, text in files.items():
        path = root / "s" / "scripts" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return root


def test_a_script_no_test_reaches_fails_until_it_is_listed_with_a_reason(tmp_path):
    skills = _skill(tmp_path, {
        "find.mjs": 'import { walk } from "./walk.mjs";\n',
        "walk.mjs": "export const walk = 1;\n",
        "find.test.mjs": 'import { find } from "./find.mjs";\n',
        "run": "#!/usr/bin/env node\n",
        "test/cli.test.ts": 'spawn(path.join(here, "..", "run"));\n',
        "audit.sh": "#!/usr/bin/env bash\n",
    })
    assert clt.untested(skills) == ["s/scripts/audit.sh"]
    assert clt.problems(skills, {}) != []
    assert clt.problems(skills, {"s/scripts/audit.sh": "reads the live machine"}) == []


def test_a_helper_without_a_test_reaches_nothing(tmp_path):
    skills = _skill(tmp_path, {"run.mjs": "", "fakes.test-helper.ts": 'import "./run.mjs";\n',
                               "test/drawn.ts": 'import "../run.mjs";\n'})
    assert clt.untested(skills) == ["s/scripts/run.mjs"]


def test_a_listed_script_that_has_a_test_or_is_gone_fails(tmp_path):
    skills = _skill(tmp_path, {"find.mjs": "", "find.test.mjs": 'import "./find.mjs";\n'})
    assert len(clt.problems(skills, {"s/scripts/find.mjs": "x", "s/scripts/gone.sh": "x"})) == 2

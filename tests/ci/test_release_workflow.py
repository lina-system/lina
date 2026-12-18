"""Which Release jobs run on each event, by GitHub's rules for `needs` and `if` (lina#2055).

A job without `if` runs only when every job it depends on, directly or not, succeeded; a skipped job anywhere up the
chain skips it. A pull request skips the macOS engine, so the jobs a pull request still needs must say so in `if`.
"""

import re
from pathlib import Path

from ruamel.yaml import YAML

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/release.yml"


def _jobs():
    return YAML(typ="safe").load(WORKFLOW.read_text())["jobs"]


def _needs(job):
    needs = job.get("needs", [])
    return [needs] if isinstance(needs, str) else needs


def _ancestors(jobs, name):
    seen, todo = set(), list(_needs(jobs[name]))
    while todo:
        n = todo.pop()
        if n not in seen:
            seen.add(n)
            todo.extend(_needs(jobs[n]))
    return seen


def _evaluate(expr, event, ref_type, results):
    expr = expr.strip()
    if expr.startswith("${{") and expr.endswith("}}"):
        expr = expr[3:-2]
    expr = re.sub(r"needs\.([\w-]+)\.result", lambda m: repr(results[m.group(1)]), expr)
    expr = expr.replace("github.event_name", repr(event)).replace("github.ref_type", repr(ref_type))
    expr = expr.replace("!cancelled()", "True").replace("&&", " and ").replace("||", " or ")
    expr = re.sub(r"!(?!=)", " not ", expr).replace("'", '"')
    return eval(expr, {"__builtins__": {}}, {"True": True})  # noqa: S307 - the expression is the repository's own


def _results(event, ref_type):
    jobs, results = _jobs(), {}
    for _ in jobs:
        for name, job in jobs.items():
            if name in results or any(n not in results for n in _needs(job)):
                continue
            if "if" in job:
                runs = _evaluate(str(job["if"]), event, ref_type, results)
            else:
                runs = all(results[a] == "success" for a in _ancestors(jobs, name))
            results[name] = "success" if runs else "skipped"
    return results


def test_a_pull_request_skips_the_macos_engine_but_still_packages_and_installs_the_archives():
    results = _results("pull_request", "branch")
    assert results["engine-macos"] == "skipped"
    assert results["package"] == "success"
    assert results["install"] == "success"


def test_a_tag_builds_the_macos_engine_and_reaches_the_release_page():
    results = _results("push", "tag")
    assert results["engine-macos"] == "success"
    assert results["install"] == "success"
    assert results["release"] == "success"

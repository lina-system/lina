"""Check exact CI lane selection and fail-open behavior for unavailable diffs."""

from __future__ import annotations

import io
import json
import subprocess
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import classify_changes as classifier

_REPO = Path(__file__).resolve().parents[2]
LANES = {"helper", "ci_scripts", "app", "glasses", "browser", "browser_service"}
APP = {"app", "glasses"}
BROWSER = {"browser", "browser_service"}


def _flags(selected):
    return {lane: lane in selected for lane in LANES}


@pytest.mark.parametrize("files,selected", [
    (["README.md", "docs/guide.md", "AGENTS.md", ".agents/skills/delivery/SKILL.md", "changelog.d/1.md"], set()),
    (["apps/README.md", "apps/native/README.md", "services/helper/macos/README.md",
      "services/helper/macos/unlock/README.md"], set()),
    (["Cargo.toml"], APP),
    (["apps/glasses/src/lens.ts"], APP),
    (["apps/glasses/vitest.glasses.config.ts"], APP),
    (["scripts/ci/browser-apt.sh"], {"ci_scripts"} | BROWSER | APP),
    (["services/helper/macos/app/Sources/HelperApp/main.swift"], {"helper"}),
    (["contracts/masking/inputs.json"], {"helper"}),
    (["scripts/ci/classify_changes.py"], {"ci_scripts"}),
    (["scripts/ci/check_arch_doc_links.py"], {"ci_scripts"}),
    (["scripts/dev/verify_plan.py"], {"ci_scripts"}),
    (["scripts/trunk.py"], {"ci_scripts"}),
    (["agents/product/product.yaml"], {"ci_scripts"}),
    (["agents/prompts/base/how-lina-works.md"], {"ci_scripts"}),
    (["agents/README.md", "agents/prompts/workers/lead.md"], set()),
    (["deploy/server/install.sh"], {"ci_scripts"}),
    (["tests/ci/test_macos_lane.py"], {"ci_scripts"}),
    (["tests/design-eval/correction/judge.mjs", "tests/design-eval/README.md"], {"ci_scripts"}),
    (["scripts/ci/codex_review_gate.py"], {"ci_scripts"}),
    ([".github/workflows/ci.yml"], LANES),
    ([".github/actions/retry/action.yml"], LANES),
    ([".github/workflows/codex-review-gate.yml"], {"ci_scripts"}),
    ([".github/blob-size-allowlist.txt"], {"ci_scripts"}),
    (["apps/web/src/app.tsx", "apps/native/app/src/macos.rs"], {"app"}),
    (["contracts/openapi/goals.yaml"], APP),
    (["contracts/openapi/other.json"], set()),
    (["contracts/models/efforts.json"], APP),
    (["docs/design/tokens.json"], APP),
    (["tests/browser/src/tasks/tabs.ts", "tests/browser/package-lock.json"], BROWSER),
    (["services/browser/package.json"], BROWSER),
    (["apps/web/src/app.tsx", "contracts/masking/inputs.json", "services/browser/test/gate.ts"], BROWSER | {"app", "helper"}),
    ([], LANES),
    (["", "  "], LANES),
])
def test_classify(files, selected):
    assert classifier.classify(files) == _flags(selected)


GUIDES = ["apps/AGENTS.md", "apps/glasses/AGENTS.md", "apps/web/AGENTS.md",
          "services/helper/macos/AGENTS.md", "services/browser/AGENTS.md", "tests/browser/AGENTS.md"]


@pytest.mark.parametrize("guides", [[path] for path in GUIDES] + [GUIDES])
def test_module_guides_alone_start_no_product_jobs(monkeypatch, capsys, guides):
    assert classifier.classify(guides) == _flags(set())
    assert _main_output(monkeypatch, capsys, guides) == _expected(set())


@pytest.mark.parametrize("source", ["apps/web/src/app.tsx", "services/browser/src/main.ts",
                                    "services/helper/macos/tools/sign.py", "tests/ci/test_pr_ok.py"])
def test_guides_do_not_change_source_selection(monkeypatch, capsys, source):
    assert classifier.classify([*GUIDES, source]) == classifier.classify([source])
    assert _main_output(monkeypatch, capsys, [*GUIDES, source]) == _main_output(monkeypatch, capsys, [source])


def test_lint_always_checks_guides():
    lint = YAML(typ="safe").load(_REPO / ".github/workflows/ci.yml")["jobs"]["lint"]
    from tests.ci import _gha_expr as gha
    assert not {"needs", "continue-on-error"} & lint.keys()
    assert gha.condition(lint.get("if"), {"github": {"event_name": "pull_request"}})
    step, = [s for s in lint["steps"] if s.get("run") == "bash scripts/ci/check_agent_text.sh"]
    assert not {"if", "continue-on-error"} & step.keys()


def _main_output(monkeypatch, capsys, paths, event="pull_request", labels=()):
    monkeypatch.setattr(classifier, "pull_request_labels", lambda: labels)
    monkeypatch.setattr(sys, "stdin", io.StringIO("".join(f"{p}\n" for p in paths)))
    monkeypatch.setenv("EVENT_NAME", event)
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.delenv("GITHUB_EVENT_PATH", raising=False)
    assert classifier.main() == 0
    return set(capsys.readouterr().out.splitlines())


def _expected(selected, *, full=False, red_fix=False):
    flags = _flags(selected) | {"full": full, "dev_red_fix": red_fix}
    return {f"{key}={str(on).lower()}" for key, on in flags.items()}


@pytest.mark.parametrize("repo,full", [("o/r", True), ("fork/r", False)])
def test_unlabelled_repair_selects_checks_without_a_gate_exception(monkeypatch, capsys, repo, full):
    monkeypatch.setenv("REPO", "o/r")
    head = {"ref": "revert/main-abc", "repo": {"full_name": repo}}
    monkeypatch.setattr(classifier, "_event_payload", lambda: {"pull_request": {"head": head}})
    assert _main_output(monkeypatch, capsys, ["README.md"]) == _expected(LANES if full else set(), full=full)


@pytest.mark.parametrize("path", [
    ".github/ci-stages.yml", ".github/workflows/ci.yml", ".github/actions/detect-changes/action.yml",
    "rust-toolchain.toml", ".config/nextest.toml", "apps/native/.cargo/config.toml",
    "scripts/ci/check_old_names.py", "scripts/ci/codex_review_gate.py", "scripts/ci/revert_run.py",
    "scripts/ci/flaky_checks.py", "scripts/ci/classify_changes.py",
    "scripts/ci/browser-apt.sh", "scripts/ci/new_runner.py", "deploy/server/install.sh",
    "services/helper/macos/app/Sources/HelperCore/excluded-apps.txt",
    ".github/workflows/release.yml", ".github/release-milestones.json",
    "scripts/release/about.toml", "LICENSES/release-notices.txt",
])
def test_sensitive_changes_run_every_area(monkeypatch, capsys, path):
    assert _main_output(monkeypatch, capsys, ["README.md", path]) == _expected(LANES, full=True)


@pytest.mark.parametrize("path", [
    "services/helper/macos/Makefile", "apps/native/app/macos/bundle.sh",
    "apps/native/app/ios/Info.plist", "apps/native/app/src/Helper.swift",
    "apps/native/app/src/windows-branding.ts", "services/browser/src/linux.ts",
    "apps/native/app/src/darwin_path.rs", "apps/native/app/src/launchd_agent.rs",
    "apps/scripts/keychain.py", "apps/native/app/src/landlock.rs",
])
def test_os_specific_pr_runs_every_area_beside_a_guide_and_a_check(monkeypatch, capsys, path):
    paths = ["scripts/ci/check_anti_slop.py", "services/helper/macos/AGENTS.md", path]
    assert _main_output(monkeypatch, capsys, paths) == _expected(LANES, full=True)


@pytest.mark.parametrize("path,selected", [
    ("services/helper/macos/AGENTS.md", set()),
    ("services/helper/macos/README.md", set()),
    ("services/helper/macos/docs/capture.md", set()),
    (".github/actions/test-image/README.md", {"ci_scripts"}),
    ("scripts/ci/AGENTS.md", {"ci_scripts"}),
    ("deploy/server/README.md", set()),
    ("scripts/release/notes.txt", {"ci_scripts"}),
])
def test_guides_in_sensitive_folders_do_not_expand_a_pr(monkeypatch, capsys, path, selected):
    assert _main_output(monkeypatch, capsys, [path]) == _expected(selected)


def test_masking_inputs_select_the_helper(monkeypatch, capsys):
    assert _main_output(monkeypatch, capsys, ["contracts/masking/inputs.json"]) == _expected({"helper"})


@pytest.mark.parametrize("path,selected", [
    ("scripts/ci/check_anti_slop.py", {"ci_scripts"}),
    ("tests/ci/test_classify_changes.py", {"ci_scripts"}),
    ("README.md", set()),
    ("apps/web/src/screens/talk.tsx", APP),
    ("apps/package-lock.json", APP),
    ("apps/client/src/api/goals.generated.ts", APP),
    ("apps/web/src/app.tsx", {"app"}),
    ("contracts/openapi/goals.yaml", APP),
    ("contracts/openapi/other.json", set()),
    ("tests/browser/src/desktop/macos.ts", BROWSER),
    ("services/browser/src/gate.ts", BROWSER),
])
def test_ordinary_changes_remain_selective(monkeypatch, capsys, path, selected):
    assert _main_output(monkeypatch, capsys, [path]) == _expected(selected)


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch", "unknown", ""])
def test_full_events_ignore_a_narrow_diff(monkeypatch, capsys, event):
    assert _main_output(monkeypatch, capsys, ["README.md"], event) == _expected(LANES, full=True)


def test_every_lane_reaches_the_composite_action():
    action = YAML(typ="safe").load((_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    assert set(action["outputs"]) == LANES | {"dev_red_fix", "full"}
    for lane, output in action["outputs"].items():
        assert output["value"] == "${{ steps.classify.outputs." + lane + " }}"
    assert set(classifier.classify(["README.md"])) == LANES


def _event(tmp_path, monkeypatch, payload, name="pull_request"):
    path = tmp_path / "event.json"
    path.write_text(json.dumps(payload), encoding="utf-8")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(path))
    monkeypatch.setenv("EVENT_NAME", name)
    monkeypatch.setenv("REPO", "lina-system/lina-next")


@pytest.mark.parametrize("event", ["push", "pull_request"])
def test_pull_request_changed_files_skips_without_pr_context(tmp_path, monkeypatch, event):
    _event(tmp_path, monkeypatch, {} if event == "pull_request" else {"pull_request": {"number": 7}}, event)
    monkeypatch.setattr(classifier, "_gh_lines", lambda *args: pytest.fail("unexpected PR files request"))
    assert classifier.pull_request_changed_files() == []


@pytest.mark.parametrize("code", [0, 1])
def test_pull_request_changed_files_parses_gh_output_only_on_success(tmp_path, monkeypatch, code):
    _event(tmp_path, monkeypatch, {"pull_request": {"number": 7}})

    def fake_run(args, **kwargs):
        assert args == ["gh", "api", "--paginate", "repos/lina-system/lina-next/pulls/7/files", "--jq",
                        ".[] | .filename, (.previous_filename // empty)"]
        return subprocess.CompletedProcess(args, code, stdout="apps/web/src/app.tsx\nREADME.md\n")

    monkeypatch.setattr(classifier.subprocess, "run", fake_run)
    expected = ["apps/web/src/app.tsx", "README.md"] if code == 0 else []
    assert classifier.pull_request_changed_files() == expected


def test_main_recovers_pr_files_instead_of_fail_open(monkeypatch, capsys):
    """A fork compare 404 must not turn every lane on for a narrow change."""
    monkeypatch.setattr(classifier, "pull_request_changed_files", lambda: ["apps/web/src/app.tsx", "README.md"])
    assert _main_output(monkeypatch, capsys, []) == _expected({"app"})


def test_main_still_fail_opens_when_recovery_is_empty(monkeypatch, capsys):
    monkeypatch.setattr(classifier, "pull_request_changed_files", list)
    assert _main_output(monkeypatch, capsys, []) == _expected(LANES, full=True)


def test_a_capped_compare_list_classifies_the_pull_request_files(monkeypatch, capsys):
    """A path beyond the compare API's 300-file cap must still start its jobs."""
    docs = [f"docs/f{i}.md" for i in range(300)]
    monkeypatch.setattr(classifier, "pull_request_changed_files", lambda: [*docs, "services/browser/test/gate.ts"])
    assert _main_output(monkeypatch, capsys, docs) == _expected(BROWSER)


@pytest.mark.parametrize("count", [0, 299, 3000])
def test_a_capped_list_fails_open_when_recovery_is_incomplete(monkeypatch, capsys, count):
    docs = [f"docs/f{i}.md" for i in range(3000)]
    monkeypatch.setattr(classifier, "pull_request_changed_files", lambda: docs[:count])
    assert _main_output(monkeypatch, capsys, docs[:300]) == _expected(LANES, full=True)


@pytest.mark.parametrize("label,fix", [
    ("dev-red-fix", True), ("main-red-fix", True),
    ("dev-red-approved", False), ("main-red-approved", False),
])
def test_only_fix_labels_force_the_red_fix_lanes(monkeypatch, capsys, label, fix):
    out = _main_output(monkeypatch, capsys, ["README.md"], labels=[label])
    assert out == _expected(LANES if fix else set(), full=fix, red_fix=fix)


def test_pull_request_labels_prefers_the_live_labels_over_the_replayed_event(tmp_path, monkeypatch):
    """A rerun replays the push's payload. A label added since must still count."""
    _event(tmp_path, monkeypatch, {"pull_request": {"number": 7, "labels": []}})
    live = subprocess.CompletedProcess([], 0, stdout="dev-red-fix\n", stderr="")
    monkeypatch.setattr(classifier.subprocess, "run", lambda *a, **k: live)
    assert classifier.pull_request_labels() == ["dev-red-fix"]

    failed = subprocess.CompletedProcess([], 1, stdout="", stderr="gh: Not Found")
    monkeypatch.setattr(classifier.subprocess, "run", lambda *a, **k: failed)
    _event(tmp_path, monkeypatch, {"pull_request": {"number": 7, "labels": [{"name": "dev-red-fix"}]}})
    assert classifier.pull_request_labels() == ["dev-red-fix"]

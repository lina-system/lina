from __future__ import annotations

import concurrent.futures
import importlib.util
import json
import socket
import subprocess
import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_VERIFY_SCRIPT = _REPO / "scripts" / "dev" / "verify_plan.py"
_REGISTRY_SCRIPT = _REPO / "scripts" / "dev" / "worktree_registry.py"


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise ImportError(f"Failed to load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


verify_plan = _load_module("verify_plan", _VERIFY_SCRIPT)
worktree_registry = _load_module("worktree_registry", _REGISTRY_SCRIPT)


def _run_verify_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(_VERIFY_SCRIPT), *args],
        cwd=_REPO,
        check=False,
        capture_output=True,
        text=True,
    )


def _run_registry_cli(registry_dir: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(_REGISTRY_SCRIPT), "--registry-dir", str(registry_dir), *args],
        cwd=_REPO,
        check=False,
        capture_output=True,
        text=True,
    )


def _find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


@pytest.mark.parametrize(
    ("files", "expected_surfaces", "expected_ids", "forbidden_ids"),
    [
        (
            ["app/src/app.tsx"],
            ["app", "talk"],
            {"lint-ruff", "lint-agent-text", "lint-skill-homes", "app-test"},
            {"core-fmt", "core-clippy", "ci-scripts-pytest"},
        ),
        (
            ["scripts/ci/classify_changes.py"],
            ["ci_scripts", "contract", "core"],
            {"lint-ruff", "ci-scripts-pytest", "core-fmt", "core-clippy"},
            {"app-test", "helper-test", "engine-check-ts"},
        ),
        (
            ["docs/development/ci.md"],
            [],
            {"lint-ruff", "lint-agent-text", "lint-skill-homes"},
            {"ci-scripts-pytest", "app-test", "core-fmt", "core-clippy", "helper-test", "library-tests-check", "engine-check-ts"},
        ),
        (
            ["crates/lina-core/src/lib.rs"],
            ["contract", "core"],
            {"lint-ruff", "core-fmt", "core-clippy"},
            {"app-test", "ci-scripts-pytest", "helper-test"},
        ),
        (
            ["crates/lina-core/src/goals/check.rs"],
            ["arm64", "contract", "core", "macos"],
            {"core-fmt", "core-clippy"},
            {"app-test", "helper-test"},
        ),
    ],
    ids=["app", "ci-scripts", "plain-doc", "crates", "platforms"],
)
def test_verify_plan_classifies_surfaces_and_checks(
    files: list[str],
    expected_surfaces: list[str],
    expected_ids: set[str],
    forbidden_ids: set[str],
):
    proc = _run_verify_cli("--files", *files)
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)

    assert data["affected_surfaces"] == expected_surfaces
    assert data["changed_files"] == sorted(files)

    command_ids = {item["id"] for item in data["runnable_commands"]}
    assert expected_ids <= command_ids
    assert command_ids.isdisjoint(forbidden_ids)
    assert all(item["safe"] is True for item in data["runnable_commands"])


def test_verify_plan_json_output_is_order_independent():
    first = _run_verify_cli("--files", "crates/lina-core/src/lib.rs", "app/src/app.tsx")
    second = _run_verify_cli("--files", "app/src/app.tsx", "crates/lina-core/src/lib.rs")
    assert first.returncode == 0
    assert second.returncode == 0
    assert first.stdout == second.stdout


def _git(repo: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-c", "user.name=test", "-c", "user.email=test@example.com", *args],
        cwd=repo,
        check=True,
        capture_output=True,
    )


@pytest.mark.parametrize("branch", ["dev", "main"])
def test_default_comparison_follows_checkout_then_event(tmp_path, monkeypatch, branch):
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "commit", "--allow-empty", "-qm", "base")
    _git(tmp_path, "update-ref", f"refs/remotes/origin/{branch}", "HEAD")
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"repository": {"default_branch": branch}}))
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))
    assert verify_plan.default_ref(tmp_path) == f"origin/{branch}"

    _git(tmp_path, "symbolic-ref", "refs/remotes/origin/HEAD", f"refs/remotes/origin/{branch}")
    event.write_text(json.dumps({"repository": {"default_branch": "other"}}))
    assert verify_plan.default_ref(tmp_path) == "origin/HEAD"


@pytest.mark.parametrize("committed", [False, True], ids=["staged", "committed"])
def test_verify_plan_counts_both_paths_of_a_rename_across_surfaces(tmp_path: Path, committed: bool):
    repo = tmp_path / "repo"
    (repo / "app" / "src").mkdir(parents=True)
    (repo / "crates" / "lina-core" / "src").mkdir(parents=True)
    (repo / "app" / "src" / "moved.tsx").write_text("export const moved = 1;\n" * 20)
    _git(repo, "init", "-q")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "base")
    _git(repo, "mv", "app/src/moved.tsx", "crates/lina-core/src/moved.rs")
    if committed:
        _git(repo, "commit", "-q", "-m", "move across surfaces")
        base = "HEAD~1"
    else:
        base = "HEAD"

    changed = verify_plan.collect_git_changed_files(base, repo_root=repo)
    plan = verify_plan.build_plan(list(changed), base=base)

    assert set(plan.changed_files) == {"app/src/moved.tsx", "crates/lina-core/src/moved.rs"}
    assert {"app", "core"} <= set(plan.affected_surfaces)
    command_ids = {item["id"] for item in plan.runnable_commands}
    assert {"app-test", "core-clippy"} <= command_ids


def test_verify_plan_run_propagates_pass_and_fail(tmp_path: Path, monkeypatch, capsys):
    ok_plan = verify_plan.VerifyPlan(
        base="origin/HEAD",
        changed_files=("docs/development/ci.md",),
        affected_surfaces=(),
        runnable_commands=(
            verify_plan.CheckSpec("ok-1", "lint", (sys.executable, "-c", "pass"), cwd=".").to_dict(),
            verify_plan.CheckSpec("ok-2", "lint", (sys.executable, "-c", "pass"), cwd=".").to_dict(),
        ),
    )
    monkeypatch.setattr(verify_plan, "build_plan", lambda files, base="origin/HEAD": ok_plan)
    assert verify_plan.main(["--files", "docs/development/ci.md", "--run"]) == 0
    out = capsys.readouterr().out
    assert "[PASS] ok-1" in out
    assert "Summary: 2/2 checks passed" in out

    fail_plan = verify_plan.VerifyPlan(
        base="origin/HEAD",
        changed_files=("docs/development/ci.md",),
        affected_surfaces=(),
        runnable_commands=(
            verify_plan.CheckSpec("ok-step", "lint", (sys.executable, "-c", "pass"), cwd=".").to_dict(),
            verify_plan.CheckSpec("fail-step", "lint", (sys.executable, "-c", "raise SystemExit(3)"), cwd=".").to_dict(),
        ),
    )
    monkeypatch.setattr(verify_plan, "build_plan", lambda files, base="origin/HEAD": fail_plan)
    rc = verify_plan.main(["--files", "docs/development/ci.md", "--run"])
    captured = capsys.readouterr()
    assert rc == 3
    assert "[PASS] ok-step" in captured.out
    assert "[FAIL] fail-step (exit 3)" in captured.err
    assert "Summary: 1/2 checks passed" in captured.out


def test_worktree_registry_concurrent_thread_allocations_are_disjoint(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    worktrees = [tmp_path / f"wt-{i}" for i in range(8)]
    for wt in worktrees:
        wt.mkdir()

    def _alloc(wt: Path):
        return worktree_registry.allocate(wt, ["core", "app"], registry_dir=reg_dir)

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        leases = list(pool.map(_alloc, worktrees))

    all_ports = [port for lease in leases for port in lease.ports.values()]
    state_dirs = [lease.state_dir for lease in leases]

    assert len(all_ports) == 16
    assert len(set(all_ports)) == 16
    assert len(set(state_dirs)) == 8
    assert all(Path(d).is_dir() for d in state_dirs)


def test_worktree_registry_concurrent_process_allocations_are_disjoint(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    worktrees = [tmp_path / f"proc-wt-{i}" for i in range(6)]
    for wt in worktrees:
        wt.mkdir()

    procs = [
        subprocess.Popen(
            [
                sys.executable,
                str(_REGISTRY_SCRIPT),
                "--registry-dir",
                str(reg_dir),
                "allocate",
                "--worktree",
                str(wt),
                "--service",
                "core",
                "--service",
                "web",
            ],
            cwd=_REPO,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        for wt in worktrees
    ]

    leases = []
    for proc in procs:
        stdout, stderr = proc.communicate(timeout=20)
        assert proc.returncode == 0, stderr
        leases.append(json.loads(stdout))

    all_ports = [port for lease in leases for port in lease["ports"].values()]
    state_dirs = [lease["state_dir"] for lease in leases]
    lease_files = list((reg_dir / "leases").glob("*.json"))

    assert len(all_ports) == 12
    assert len(set(all_ports)) == 12
    assert len(set(state_dirs)) == 6
    assert len(lease_files) == 6


def test_stale_dead_pid_lease_does_not_block_port_reallocation(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    wt_a = tmp_path / "wt-a"
    wt_b = tmp_path / "wt-b"
    wt_a.mkdir()
    wt_b.mkdir()

    port = _find_free_port()
    port_range = f"{port}:{port}"

    alloc_a = _run_registry_cli(
        reg_dir, "allocate", "--worktree", str(wt_a), "--service", "api", "--port-range", port_range
    )
    assert alloc_a.returncode == 0, alloc_a.stderr
    assert json.loads(alloc_a.stdout)["ports"]["api"] == port

    short_proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(0.4)"])
    try:
        reg_a = _run_registry_cli(
            reg_dir, "register-pid", "--worktree", str(wt_a), "--name", "api", "--pid", str(short_proc.pid)
        )
        assert reg_a.returncode == 0, reg_a.stderr
    finally:
        short_proc.wait(timeout=5)

    status_a = _run_registry_cli(reg_dir, "status", "--worktree", str(wt_a))
    assert status_a.returncode == 0, status_a.stderr
    status_data = json.loads(status_a.stdout)
    assert status_data["stale"] is True
    assert status_data["processes"][0]["state"] == "gone"

    alloc_b = _run_registry_cli(
        reg_dir, "allocate", "--worktree", str(wt_b), "--service", "api", "--port-range", port_range
    )
    assert alloc_b.returncode == 0, alloc_b.stderr
    assert json.loads(alloc_b.stdout)["ports"]["api"] == port


def test_renewing_stale_lease_keeps_its_ports_reserved(tmp_path: Path, monkeypatch):
    monkeypatch.setattr(worktree_registry, "_port_is_bindable", lambda port: True)
    reg_dir = tmp_path / "registry"
    wt_a = tmp_path / "wt-a"
    wt_b = tmp_path / "wt-b"
    wt_a.mkdir()
    wt_b.mkdir()
    port_range = (45000, 45001)

    first_a = worktree_registry.allocate(wt_a, ["api"], registry_dir=reg_dir, port_range=port_range)
    exited = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(0.4)"])
    try:
        worktree_registry.register_pid(wt_a, "api", exited.pid, registry_dir=reg_dir)
    finally:
        exited.wait(timeout=5)
    assert worktree_registry.get_status(registry_dir=reg_dir, worktree=wt_a)["stale"] is True

    renewed_a = worktree_registry.allocate(wt_a, ["api"], registry_dir=reg_dir, port_range=port_range)
    assert renewed_a.ports == first_a.ports

    lease_b = worktree_registry.allocate(wt_b, ["api"], registry_dir=reg_dir, port_range=port_range)
    assert set(lease_b.ports.values()).isdisjoint(renewed_a.ports.values())
    assert worktree_registry.get_status(registry_dir=reg_dir, worktree=wt_a)["stale"] is False


def test_renewing_lease_hands_out_another_port_when_another_program_took_it(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    wt = tmp_path / "wt"
    wt.mkdir()
    start = _find_free_port()
    port_range = (start, start + 50)

    first = worktree_registry.allocate(wt, ["api"], registry_dir=reg_dir, port_range=port_range)
    assert first.ports["api"] == start
    exited = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(0.4)"])
    try:
        worktree_registry.register_pid(wt, "api", exited.pid, registry_dir=reg_dir)
    finally:
        exited.wait(timeout=5)

    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as other_program:
        other_program.bind(("127.0.0.1", start))
        other_program.listen()
        renewed = worktree_registry.allocate(wt, ["api"], registry_dir=reg_dir, port_range=port_range)

    assert renewed.ports["api"] != start
    assert port_range[0] < renewed.ports["api"] <= port_range[1]


def test_renewing_lease_keeps_the_port_its_running_service_holds(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    wt = tmp_path / "wt"
    wt.mkdir()
    start = _find_free_port()
    port_range = (start, start + 50)

    first = worktree_registry.allocate(wt, ["api"], registry_dir=reg_dir, port_range=port_range)
    service = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import socket, sys, time\n"
            "s = socket.socket(); s.bind(('127.0.0.1', int(sys.argv[1]))); s.listen()\n"
            "print('ready', flush=True); time.sleep(30)",
            str(first.ports["api"]),
        ],
        stdout=subprocess.PIPE,
        text=True,
    )
    try:
        assert service.stdout is not None and service.stdout.readline().strip() == "ready"
        worktree_registry.register_pid(wt, "api", service.pid, registry_dir=reg_dir)
        renewed = worktree_registry.allocate(wt, ["api"], registry_dir=reg_dir, port_range=port_range)
    finally:
        service.kill()
        service.wait(timeout=5)

    assert renewed.ports == first.ports


def test_stop_terminates_live_process_and_refuses_recycled_pid(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    wt = tmp_path / "wt-safe-stop"
    wt.mkdir()

    alloc = _run_registry_cli(reg_dir, "allocate", "--worktree", str(wt), "--service", "live", "--service", "victim")
    assert alloc.returncode == 0, alloc.stderr
    wt_id = json.loads(alloc.stdout)["worktree_id"]

    live_proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    victim_proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
    try:
        reg_live = _run_registry_cli(
            reg_dir, "register-pid", "--worktree", str(wt), "--name", "live", "--pid", str(live_proc.pid)
        )
        reg_victim = _run_registry_cli(
            reg_dir, "register-pid", "--worktree", str(wt), "--name", "victim", "--pid", str(victim_proc.pid)
        )
        assert reg_live.returncode == 0, reg_live.stderr
        assert reg_victim.returncode == 0, reg_victim.stderr

        lease_file = reg_dir / "leases" / f"{wt_id}.json"
        lease_data = json.loads(lease_file.read_text(encoding="utf-8"))
        for proc_entry in lease_data["processes"]:
            if proc_entry["name"] == "victim":
                proc_entry["start_time"] = "Mon Jan 01 00:00:00 1990"
        lease_file.write_text(json.dumps(lease_data, indent=2), encoding="utf-8")

        status = _run_registry_cli(reg_dir, "status", "--worktree", str(wt))
        assert status.returncode == 0, status.stderr
        states = {p["name"]: p["state"] for p in json.loads(status.stdout)["processes"]}
        assert states == {"live": "live", "victim": "recycled"}

        stop = _run_registry_cli(reg_dir, "stop", "--worktree", str(wt))
        assert stop.returncode == 1
        stop_data = json.loads(stop.stdout)
        assert [p["name"] for p in stop_data["stopped"]] == ["live"]
        assert [p["name"] for p in stop_data["refused_recycled"]] == ["victim"]

        live_rc = live_proc.wait(timeout=5)
        assert live_rc != 0
        assert victim_proc.poll() is None

        forget = _run_registry_cli(reg_dir, "forget", "--worktree", str(wt))
        assert forget.returncode == 0
        assert json.loads(forget.stdout)["removed"] is True
        assert not lease_file.exists()
    finally:
        for proc in (live_proc, victim_proc):
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)


def test_stop_keeps_record_when_process_ignores_sigterm(tmp_path: Path):
    reg_dir = tmp_path / "registry"
    wt = tmp_path / "wt-stubborn"
    wt.mkdir()

    worktree_registry.allocate(wt, ["stubborn"], registry_dir=reg_dir)
    stubborn = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import signal, sys, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('ready', flush=True); time.sleep(60)",
        ],
        stdout=subprocess.PIPE,
        text=True,
    )
    try:
        assert stubborn.stdout is not None
        assert stubborn.stdout.readline().strip() == "ready"
        worktree_registry.register_pid(wt, "stubborn", stubborn.pid, registry_dir=reg_dir)

        report, rc = worktree_registry.stop_worktree(wt, registry_dir=reg_dir, wait_seconds=0.15)
        assert rc == 1
        assert report["stopped"] == []
        assert [p["name"] for p in report["still_alive"]] == ["stubborn"]

        status = worktree_registry.get_status(registry_dir=reg_dir, worktree=wt)
        assert [p["name"] for p in status["processes"]] == ["stubborn"]
    finally:
        stubborn.kill()
        stubborn.wait(timeout=5)

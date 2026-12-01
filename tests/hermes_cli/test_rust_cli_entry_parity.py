"""The Rust ``lina`` entry and the Python entry answer alike (lina#1156; design #1155, section 8.2).

Each case lays out an install as publication does: ``<root>/.hermes/bin/lina`` is the entry built from
this checkout, and ``hermes`` beside it runs this checkout's Python entry. Every case runs real
processes with its own HOME and compares exit code, stdout and stderr, or reads the decision record
of ``lina --print-entry``. CI builds the entry before the Python tests, so a missing binary fails here
instead of skipping.
"""

from __future__ import annotations

import fcntl
import os
import shlex
import shutil
import subprocess
import sys
import time
from contextlib import ExitStack
from dataclasses import dataclass, field
from pathlib import Path

import pytest

from hermes_cli.cli_entry_record import EntryRecord

pytestmark = pytest.mark.platforms("posix")

ROOT = Path(__file__).resolve().parents[2]
# Never looked up on PATH: a Python launcher named lina may be there.
ENTRY = ROOT / "target" / "debug" / "lina"
# Everything else, a home or profile variable above all, is left to the case that tests it.
PASSED_ENV = ("PATH", "LANG", "LC_ALL", "TZ")


@dataclass(frozen=True)
class Install:
    root: Path
    home: Path
    build_sha: str

    @property
    def lina(self) -> Path:
        return self.root / ".hermes" / "bin" / "lina"

    @property
    def hermes(self) -> Path:
        return self.root / ".hermes" / "bin" / "hermes"

    @property
    def lina_home(self) -> Path:
        return self.home / ".lina"


def _run(program: Path, args: list[str], home: Path, env: dict[str, str] | None = None) -> tuple[int, str, str]:
    passed = {name: os.environ[name] for name in PASSED_ENV if name in os.environ}
    proc = subprocess.run(
        [str(program), *args], cwd=home, env={**passed, "HOME": str(home), **(env or {})},
        capture_output=True, text=True, encoding="utf-8", timeout=120, check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def _print_entry(lina: Path, args: list[str], home: Path, env: dict[str, str] | None = None) -> dict:
    code, out, err = _run(lina, ["--print-entry", *args], home, env)
    assert (code, err, out.count("\n")) == (0, "", 1), (code, out, err)
    return EntryRecord.model_validate_json(out).model_dump()


def _write_head(git_dir: Path, sha: str) -> None:
    git_dir.mkdir(parents=True, exist_ok=True)
    (git_dir / "HEAD").write_text(f"{sha}\n", encoding="utf-8")


@pytest.fixture(scope="module")
def entry() -> Path:
    if not ENTRY.is_file():
        pytest.fail(f"Rust entry binary does not exist: {ENTRY}. Build it with: cargo build --locked --package lina-cli")
    return ENTRY


@pytest.fixture
def install(entry: Path, tmp_path: Path) -> Install:
    root, home = tmp_path / "install", tmp_path / "home"
    bin_dir = root / ".hermes" / "bin"
    bin_dir.mkdir(parents=True)
    (home / ".lina").mkdir(parents=True)
    shutil.copy2(entry, bin_dir / "lina")
    python_entry = bin_dir / "hermes"
    python_entry.write_text(
        f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(ROOT / "hermes"))} "$@"\n', encoding="utf-8",
    )
    python_entry.chmod(0o755)
    build_sha = _print_entry(bin_dir / "lina", [], home)["build_sha"]
    if build_sha == "unknown":
        pytest.fail(f"{ENTRY} reports build_sha 'unknown': build it inside a Git checkout, "
                    "so the install-state check can compare it with the install's HEAD")
    # The entry reads its install's HEAD from the .git files and never runs git.
    _write_head(root / ".git", build_sha)
    return Install(root, home, build_sha)


# 1. The entry names itself.
def test_entry_names_itself(install: Install) -> None:
    record = _print_entry(install.lina, [], install.home)
    assert (record["entry"], record["python_entry"]) == ("rust", str(install.hermes))
    assert (record["impl"], record["family"], record["cause"]) == ("python", None, "default")


# 2. Both entries answer alike.
@pytest.mark.parametrize("args, code", [
    pytest.param(["--version"], 0, id="version"),
    pytest.param(["--help"], 0, id="help"),
    pytest.param(["no-such-command"], 2, id="unknown-command"),
    pytest.param(["--profile", "no-such-profile", "status"], 1, id="failing-command"),
])
def test_both_entries_answer_alike(install: Install, args: list[str], code: int) -> None:
    lina = _run(install.lina, args, install.home)
    assert lina == _run(install.hermes, args, install.home)
    assert lina[0] == code, lina


# A stream the caller closed stays closed: Python then writes to the other one.
@pytest.mark.parametrize("args, closed", [
    pytest.param(["--help"], 1, id="help-stdout-closed"),
    pytest.param(["--profile", "no-such-profile", "status"], 2, id="failing-command-stderr-closed"),
])
def test_a_closed_stream_reaches_python_closed(install: Install, args: list[str], closed: int) -> None:
    def run(program: Path) -> tuple[int, str, str]:
        return _run(Path("/bin/sh"), ["-c", f'exec "$0" "$@" {closed}>&-', str(program), *args], install.home)

    lina = run(install.lina)
    assert lina == run(install.hermes)
    assert lina[3 - closed], lina


# 3. The environment switch LINA_CLI_IMPL waits for a decision on #1155.


# 4. A missing Python entry.
def test_missing_python_entry_fails_in_one_line(entry: Path, tmp_path: Path) -> None:
    bin_dir = tmp_path / ".hermes" / "bin"
    bin_dir.mkdir(parents=True)
    shutil.copy2(entry, bin_dir / "lina")
    code, out, err = _run(bin_dir / "lina", ["--version"], tmp_path)
    assert (code, out) == (2, "")
    assert len(err.splitlines()) == 1 and str(bin_dir / "hermes") in err, err
    assert "Traceback" not in err and "panicked" not in err


# 5. The home matrix (section 4.4).
@dataclass(frozen=True)
class HomeRow:
    argv: tuple[str, ...] = ()
    # "{tmp}" is the case directory and "{lina}" the default root under its HOME.
    env: dict[str, str] = field(default_factory=dict)
    sticky: str | None = None
    # Files to write, by path, with the same placeholders.
    files: dict[str, str] = field(default_factory=dict)
    # Python runs only for a decided row, which is `config path`: another command could start a gateway.
    command: tuple[str, ...] = ("config", "path")
    decided: bool = True


HOME_ROWS = {
    "default-root": HomeRow(),
    "lina-home": HomeRow(env={"LINA_HOME": "{tmp}/custom-root"}),
    "kept-profile-hermes-home": HomeRow(env={"HERMES_HOME": "{lina}/profiles/work"}),
    "kept-hermes-home-not-a-profile": HomeRow(env={"HERMES_HOME": "{lina}/sub"}),
    "flag-under-kept-hermes-home": HomeRow(
        argv=("-p", "work"), env={"HERMES_HOME": "{lina}/sub"}, files={"{lina}/sub/profiles/work/SOUL.md": "work\n"},
    ),
    "data-dir-suffix": HomeRow(env={"HERMES_DATA_DIR_SUFFIX": "-dev"}),
    "invocation-id-outside-gateway": HomeRow(env={"INVOCATION_ID": "1"}),
    "flag-live-profile": HomeRow(argv=("-p", "work")),
    "flag-equals-form": HomeRow(argv=("--profile=Work",)),
    "flag-default-over-sticky": HomeRow(argv=("-p", "default"), sticky="work"),
    "sticky-live-profile": HomeRow(sticky="work"),
    "sticky-default": HomeRow(sticky="default"),
    # Python prints an error for these, or answers from state the entry does not read.
    "flag-missing-profile": HomeRow(argv=("-p", "missing"), decided=False),
    "flag-invalid-name": HomeRow(argv=("-p", "Bad!Name"), decided=False),
    "flag-reserved-name": HomeRow(argv=("-p", "tmp"), decided=False),
    "sudo-user": HomeRow(env={"SUDO_USER": "nobody"}, decided=False),
    "supervised-child": HomeRow(env={"HERMES_SUPERVISED_CHILD": "1"}, sticky="work", decided=False),
    "external-supervisor": HomeRow(env={"HERMES_GATEWAY_EXTERNAL_SUPERVISOR": "1"}, decided=False),
    "foreign-hermes-home": HomeRow(
        env={"LINA_HOME": "{tmp}/custom-root", "HERMES_HOME": "{tmp}/elsewhere"}, decided=False,
    ),
    "hermes-home-in-home-dotenv": HomeRow(files={"{lina}/.env": "HERMES_HOME={tmp}/elsewhere\n"}, decided=False),
    "unreadable-sticky-file": HomeRow(files={"{lina}/active_profile/x": ""}, decided=False),
    "invocation-id-gateway": HomeRow(env={"INVOCATION_ID": "1"}, command=("gateway", "status"), decided=False),
    "gateway-run": HomeRow(command=("gateway", "run"), decided=False),
    "desktop-ssh-backend": HomeRow(command=("serve", "--ssh-session-token-file", "token"), decided=False),
}


def _lay_out_homes(install: Install, row: HomeRow) -> dict[str, str]:
    work = install.lina_home / "profiles" / "work"
    work.mkdir(parents=True)
    (work / "SOUL.md").write_text("work\n", encoding="utf-8")  # an identity marker makes the profile live
    if row.sticky is not None:
        (install.lina_home / "active_profile").write_text(f"{row.sticky}\n", encoding="utf-8")
    fill = {"tmp": install.root.parent, "lina": install.lina_home}
    for path, text in row.files.items():
        file = Path(path.format(**fill))
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text.format(**fill), encoding="utf-8")
    env = {name: value.format(**fill) for name, value in row.env.items()}
    for value in env.values():
        if value.startswith("/"):
            Path(value).mkdir(parents=True, exist_ok=True)
    return env


def _home_param(name: str, row: HomeRow):
    # `--print-entry` starts no gateway, but the live-system guard refuses any argv naming one.
    marks = [pytest.mark.spawns_gateway_lookalike] if row.command[:1] == ("gateway",) else []
    return pytest.param(row, id=name, marks=marks)


@pytest.mark.parametrize("row", [_home_param(name, row) for name, row in HOME_ROWS.items()])
def test_home_is_the_python_home_or_handed_off(install: Install, row: HomeRow) -> None:
    env = _lay_out_homes(install, row)
    args = [*row.argv, *row.command]
    # The entry decides before Python runs, and Python may create files in the home.
    record = _print_entry(install.lina, args, install.home, env)
    assert (record["cause"] != "home_undecided") is row.decided, record
    if row.decided:
        code, out, err = _run(install.hermes, args, install.home, env)
        assert code == 0, (record, err)
        assert record["home"] == str(Path(out.splitlines()[-1]).parent), (record, out)


# 6. The install state (section 5.3).
def _container_mode(install: Install, held: ExitStack) -> None:
    (install.lina_home / ".container-mode").write_text("backend=docker\ncontainer_name=hermes-agent\n", encoding="utf-8")


def _update_running(install: Install, held: ExitStack) -> None:
    marker = install.lina_home / ".hermes-update-in-progress"
    marker.write_text(f"{os.getpid()}\n{int(time.time())}\n", encoding="utf-8")


def _checkout_lock_held(install: Install, held: ExitStack) -> None:
    lock = held.enter_context((install.root / ".git" / "hermes-update.lock").open("w", encoding="utf-8"))
    fcntl.flock(lock, fcntl.LOCK_EX)


def _torn_checkout(install: Install, held: ExitStack) -> None:
    # A linked worktree: .git is a file naming the git dir, where `hermes update` leaves its marker.
    git_dir = install.root.parent / "repository.git" / "worktrees" / "install"
    git_dir.parent.mkdir(parents=True)
    shutil.move(install.root / ".git", git_dir)
    (install.root / ".git").write_text(f"gitdir: {git_dir}\n", encoding="utf-8")
    (git_dir / "hermes-update-pull").write_text(f"pid={os.getpid()}\n", encoding="utf-8")


def _interrupted_zip_swap(install: Install, held: ExitStack) -> None:
    (install.root / ".hermes-update-zip-swap").write_text("{}\n", encoding="utf-8")


def _owed_dependency_install(install: Install, held: ExitStack) -> None:
    (install.root / ".update-incomplete").write_text("", encoding="utf-8")


def _other_build(install: Install, held: ExitStack) -> None:
    _write_head(install.root / ".git", "1" * 40)


INSTALL_STATES = {
    "container-mode": (_container_mode, "install_busy"),
    "update-running": (_update_running, "install_busy"),
    "checkout-lock-held": (_checkout_lock_held, "install_busy"),
    "torn-checkout": (_torn_checkout, "install_busy"),
    "zip-swap-journal": (_interrupted_zip_swap, "install_busy"),
    "owed-dependency-install": (_owed_dependency_install, "install_busy"),
    "other-build": (_other_build, "build_mismatch"),
}


@pytest.mark.parametrize("state", list(INSTALL_STATES))
def test_install_state_hands_off(install: Install, state: str) -> None:
    arrange, cause = INSTALL_STATES[state]
    with ExitStack() as held:
        arrange(install, held)
        record = _print_entry(install.lina, ["status"], install.home)
    assert (record["impl"], record["cause"]) == ("python", cause), record


# 7. Launcher switches.
@pytest.mark.parametrize("args", [
    pytest.param(["--run-module", "hermes_cli.main", "--version"], id="run-module"),
    pytest.param(["--print-runtime-command"], id="print-runtime-command"),
])
def test_launcher_switches_reach_python_unchanged(install: Install, args: list[str]) -> None:
    record = _print_entry(install.lina, args, install.home)
    assert (record["impl"], record["cause"], record["home"]) == ("python", "launcher_switch", None)
    assert _run(install.lina, args, install.home) == _run(install.hermes, args, install.home)


# 8. The config selector.
@dataclass(frozen=True)
class SelectorRow:
    cause: str
    config: str
    # The managed scope's config.yaml, named through HERMES_MANAGED_DIR.
    managed: str | None = None
    env: dict[str, str] = field(default_factory=dict)
    dotenv: str | None = None


SELECTOR_ROWS = {
    "rust-with-no-native-family": SelectorRow("unported", "cli:\n  impl: rust\n"),
    "python": SelectorRow("selector", "cli:\n  impl: python\n"),
    "managed-rust-over-user-python": SelectorRow("unported", "cli:\n  impl: python\n", managed="cli:\n  impl: rust\n"),
    "managed-python-over-user-rust": SelectorRow("selector", "cli:\n  impl: rust\n", managed="cli:\n  impl: python\n"),
    "duplicate-key": SelectorRow("config_unreadable", "cli:\n  impl: rust\ncli:\n  impl: python\n"),
    "env-reference": SelectorRow("config_unreadable", "cli:\n  impl: ${LINA_IMPL}\n", env={"LINA_IMPL": "rust"}),
    "backend-in-environment": SelectorRow(
        "config_unreadable", "cli:\n  impl: rust\n", env={"HERMES_CONFIG_BACKEND": "file"},
    ),
    "backend-in-home-dotenv": SelectorRow(
        "config_unreadable", "cli:\n  impl: rust\n", dotenv="HERMES_CONFIG_BACKEND=file\n",
    ),
}

# The `cli.impl` Python reads for each cause the entry decides from the selector.
IMPL_OF_CAUSE = {"unported": "rust", "selector": "python"}


@pytest.mark.parametrize("row", [pytest.param(row, id=name) for name, row in SELECTOR_ROWS.items()])
def test_config_selector_hands_off(install: Install, row: SelectorRow) -> None:
    (install.lina_home / "config.yaml").write_text(row.config, encoding="utf-8")
    env = dict(row.env)
    if row.managed is not None:
        managed = install.root.parent / "managed"
        managed.mkdir()
        (managed / "config.yaml").write_text(row.managed, encoding="utf-8")
        env["HERMES_MANAGED_DIR"] = str(managed)
    if row.dotenv is not None:
        (install.lina_home / ".env").write_text(row.dotenv, encoding="utf-8")
    record = _print_entry(install.lina, ["status"], install.home, env)
    assert (record["impl"], record["family"], record["cause"]) == ("python", None, row.cause), record
    if row.cause in IMPL_OF_CAUSE:
        code, out, err = _run(install.hermes, ["config", "get", "cli.impl"], install.home, env)
        assert (code, out.splitlines()[-1:]) == (0, [IMPL_OF_CAUSE[row.cause]]), (out, err)


def test_switch_back_to_python_runs_the_python_entry(install: Install) -> None:
    (install.lina_home / "config.yaml").write_text("cli:\n  impl: python\n", encoding="utf-8")
    args = ["config", "get", "cli.impl"]
    assert _print_entry(install.lina, args, install.home)["cause"] == "selector"
    assert _run(install.lina, args, install.home) == _run(install.hermes, args, install.home)

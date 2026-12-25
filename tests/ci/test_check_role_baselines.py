"""scripts/ci/check_role_baselines.py: each rule catches its fault and lets the nearest correct list through."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "ci" / "check_role_baselines.py"


def _item(name: str = "clock", **fields: object) -> dict:
    check = {"needs_join": False, "probe": {"kind": "clock_synced"}}
    item = {"id": name, "why": "Leases need the time.", "state": "required", "check": check, **fields}
    return {key: value for key, value in item.items() if value is not None}


def _role(*items: dict, **fields: object) -> dict:
    return {"roles/box.json": {"items": list(items), **fields}}


FORBIDDEN = {"state": "forbidden"}
# rule: (what the error says, lists it must catch, the nearest lists it must allow)
RULES: dict[str, tuple[str, list[dict], list[dict]]] = {
    "why": (
        "clock has no why",
        [_role(_item(why=None)), _role(_item(why="  "))],
        [_role(_item(why="Short."))],
    ),
    "check": (
        "clock has no check",
        [_role(_item(check=None)), _role(_item(check={"needs_join": False})),
         _role(_item(check={"needs_join": False, "probe": {}}))],
        [_role(_item(check={"needs_join": True, "probe": {"kind": "node_polling"}}))],
    ),
    "needs-join": (
        "clock does not say whether its check needs a joined node",
        [_role(_item(check={"probe": {"kind": "clock_synced"}}))],
        [_role(_item(check={"needs_join": False, "probe": {"kind": "clock_synced"}}))],
    ),
    "state": (
        "clock has the state",
        [_role(_item(state=None)), _role(_item(state="wanted"))],
        [_role(_item(state="optional"))],
    ),
    "holds-data": (
        "clock is forbidden and does not say whether it can hold data",
        [_role(_item(**FORBIDDEN)), _role(_item(**FORBIDDEN, holds_data="no"))],
        [_role(_item(**FORBIDDEN, holds_data=False)), _role(_item(**FORBIDDEN, holds_data=True)), _role(_item())],
    ),
    "holds-data-elsewhere": (
        "clock says holds_data, which only a forbidden item does",
        [_role(_item(holds_data=False))],
        [_role(_item(**FORBIDDEN, holds_data=False))],
    ),
    "os": (
        "clock has the os",
        [_role(_item(os=[])), _role(_item(os=["windows"])), _role(_item(os="linux"))],
        [_role(_item(os=["linux"])), _role(_item(os=["linux", "macos"]))],
    ),
    "unknown-after": (
        "clock starts after disk, which this list does not have",
        [
            _role(_item(after=["disk"])),
            # A machine can hold one of these roles without the other.
            {**_role(_item(after=["disk"])), "roles/other.json": {"items": [_item("disk")]}},
        ],
        [
            _role(_item(after=["disk"]), _item("disk")),
            _role(_item(after=["base"])),
            {**_role(_item(after=["disk"]), includes=["other"]), "roles/other.json": {"items": [_item("disk")]}},
        ],
    ),
    "cycle": (
        "after goes in a circle",
        [
            _role(_item(after=["clock"])),
            _role(_item(after=["disk"]), _item("disk", after=["clock"])),
            # Neither role has the circle, but a machine that holds both does.
            {
                **_role(_item(after=["disk"]), _item("disk")),
                "roles/other.json": {"items": [_item(), _item("disk", after=["clock"])]},
            },
        ],
        [_role(_item(after=["disk", "net"]), _item("disk", after=["net"]), _item("net"))],
    ),
    "twice": (
        "clock is listed twice",
        [_role(_item(), _item())],
        [{**_role(_item()), "roles/other.json": {"items": [_item()]}}],
    ),
    "id": ("items[0] has no id", [_role(_item(id=None))], [_role(_item())]),
    "includes": (
        "includes the unknown role other",
        [_role(_item(), includes=["other"])],
        [{**_role(_item(), includes=["other"]), "roles/other.json": {"items": []}}],
    ),
    "includes-outside-roles": (
        "has includes, which only a role does",
        [
            {**_role(_item()), "add_ons/window.json": {"items": [_item("session")], "includes": ["box"]}},
            {**_role(_item()), "common.json": {"items": [_item("base")], "includes": ["box"]}},
        ],
        [{**_role(_item(), includes=["other"]), "roles/other.json": {"items": [_item("disk")]}}],
    ),
    "nested-includes": (
        "includes the role other, which has includes of its own",
        [
            {
                **_role(_item(), includes=["other"]),
                "roles/other.json": {"items": [_item("disk")], "includes": ["third"]},
                "roles/third.json": {"items": [_item("net")]},
            },
        ],
        [
            {
                **_role(_item(), includes=["other", "third"]),
                "roles/other.json": {"items": [_item("disk")]},
                "roles/third.json": {"items": [_item("net")]},
            },
        ],
    ),
    "add-on-twice": (
        "session is also an item of add_ons/link.json",
        [{"add_ons/link.json": {"items": [_item("session")]}, "add_ons/window.json": {"items": [_item("session")]}}],
        [{"add_ons/link.json": {"items": [_item("marks")]}, "add_ons/window.json": {"items": [_item("session")]}}],
    ),
    "add-on": (
        "clock is also an item of a role or of common.json",
        [{**_role(_item()), "add_ons/window.json": {"items": [_item()]}}],
        [{**_role(_item()), "add_ons/window.json": {"items": [_item("session", after=["base"])]}}],
    ),
}


def _run(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args], capture_output=True, text=True, encoding="utf-8", timeout=60, check=False
    )


def _lint(folder: Path, lists: dict) -> subprocess.CompletedProcess[str]:
    for name, listed in {"common.json": {"items": [_item("base")]}, **lists}.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(listed), encoding="utf-8")
    return _run("--dir", str(folder))


@pytest.mark.parametrize(
    ("message", "lists"), [(m, bad) for m, catch, _ in RULES.values() for bad in catch],
    ids=[f"{rule}-{i}" for rule, (_, catch, _) in RULES.items() for i in range(len(catch))],
)
def test_must_catch(tmp_path: Path, message: str, lists: dict) -> None:
    proc = _lint(tmp_path, lists)
    assert proc.returncode == 1, proc.stderr
    assert [message in line for line in proc.stderr.splitlines()] == [True], proc.stderr


@pytest.mark.parametrize(
    "lists", [good for _, _, allow in RULES.values() for good in allow],
    ids=[f"{rule}-{i}" for rule, (_, _, allow) in RULES.items() for i in range(len(allow))],
)
def test_must_allow(tmp_path: Path, lists: dict) -> None:
    proc = _lint(tmp_path, lists)
    assert proc.returncode == 0, proc.stderr


def test_a_folder_without_the_common_list_fails(tmp_path: Path) -> None:
    proc = _run("--dir", str(tmp_path))
    assert proc.returncode == 1
    assert "common.json is missing" in proc.stderr


def test_the_shipped_baselines_pass() -> None:
    proc = _run()
    assert proc.returncode == 0, proc.stderr

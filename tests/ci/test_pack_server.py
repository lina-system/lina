"""scripts/release/pack_server.sh: the one lina-server archive has the layout the installer unpacks, and never ships short."""

from __future__ import annotations

import os
import subprocess
import tarfile
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "release" / "pack_server.sh"
NAME = "lina-server-1.2.3-linux-x86_64"
BINARIES = ("lina-core", "lina-node", "lina-telegram")


def _write(path: Path, text: str = "x\n", mode: int = 0o644) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(mode)
    return path


def _parts(root: Path) -> dict[str, Path]:
    """The parts a release build hands over, and a stand-in for the tree holding the installer and the store files."""
    source = root / "source"
    _write(source / "deploy/server/install.sh", "#!/usr/bin/env bash\n", 0o644)
    _write(source / "deploy/server/lina-server.service", "[Unit]\n")
    _write(source / "deploy/server/install-node.sh", "#!/usr/bin/env bash\n")
    _write(source / "deploy/server/lina-node.apparmor", "profile lina-node {}\n")
    _write(source / "storage/postgres/compose.yaml", "services: {}\n")
    _write(source / "storage/postgres/initdb/01-roles.sh", "echo roles\n")
    _write(source / "toolbox/skills/recall/SKILL.md", "# recall\n")
    built = root / "built"
    for name in BINARIES:
        _write(built / "core" / name, "binary\n", 0o644)
    _write(built / "lina-agent-runtime", "engine\n", 0o644)
    _write(built / "app/index.html", "<html></html>\n")
    _write(built / "app/assets/index.js", "js\n")
    _write(built / "CRATE-NOTICES.txt")
    _write(built / "NPM-NOTICES.txt")
    return {
        "source": source,
        "binaries": built / "core",
        "engine": built / "lina-agent-runtime",
        "app": built / "app",
        "crate": built / "CRATE-NOTICES.txt",
        "npm": built / "NPM-NOTICES.txt",
        "out": root / "out",
    }


def _pack(parts: dict[str, Path]) -> subprocess.CompletedProcess[str]:
    args = ["bash", str(SCRIPT), "1.2.3", "linux-x86_64", parts["binaries"], parts["engine"], parts["app"],
            parts["crate"], parts["npm"], parts["out"]]
    env = {**os.environ, "PACK_SERVER_SOURCE": str(parts["source"])}
    return subprocess.run(args, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=120, check=False)


def test_the_archive_holds_one_folder_with_the_layout_the_installer_unpacks(tmp_path):
    parts = _parts(tmp_path)
    done = _pack(parts)
    assert done.returncode == 0, done.stderr

    with tarfile.open(parts["out"] / f"{NAME}.tar.gz") as tar:
        members = {m.name: m for m in tar.getmembers()}
    assert {n.split("/")[0] for n in members} == {NAME}

    def entry(path: str) -> tarfile.TarInfo:
        return members[f"{NAME}/{path}"]

    for path in (
        "lina-core", "lina-node", "lina-telegram", "lina-agent-runtime", "install.sh", "lina-server.service",
        "app/index.html", "app/assets/index.js", "skills/recall/SKILL.md", "store/compose.yaml",
        "store/initdb/01-roles.sh", "licenses/CRATE-NOTICES.txt", "licenses/NPM-NOTICES.txt", "licenses/LICENSE",
        "licenses/LICENSES/Apache-2.0.txt", "licenses/LICENSES/prompt-kit-MIT.txt", "licenses/LICENSES/Hermes-MIT.txt",
        "licenses/LICENSES/LINA-Module-1.1.txt", "licenses/LICENSES/module-files.txt", "licenses/LICENSES/LCM-X-MIT.txt",
    ):
        assert f"{NAME}/{path}" in members, path
    for path in ("lina-core", "lina-node", "lina-telegram", "lina-agent-runtime", "install.sh"):
        assert entry(path).mode == 0o755, path
    assert entry("lina-server.service").mode == 0o644
    assert entry("install-node.sh").mode == 0o755
    assert entry("lina-node.apparmor").mode == 0o644
    assert all(m.uid == 0 and m.gid == 0 for m in members.values())
    assert done.stdout.strip() == str(parts["out"] / f"{NAME}.tar.gz")


@pytest.mark.parametrize(
    "part",
    ["lina-core", "lina-agent-runtime", "app/index.html", "CRATE-NOTICES.txt", "NPM-NOTICES.txt", "install.sh",
     "install-node.sh", "lina-node.apparmor", "initdb", "skills"],
)
def test_a_missing_part_stops_the_pack_and_leaves_no_archive(tmp_path, part):
    parts = _parts(tmp_path)
    victim = {
        "lina-core": parts["binaries"] / "lina-core",
        "lina-agent-runtime": parts["engine"],
        "app/index.html": parts["app"] / "index.html",
        "CRATE-NOTICES.txt": parts["crate"],
        "NPM-NOTICES.txt": parts["npm"],
        "install.sh": parts["source"] / "deploy/server/install.sh",
        "install-node.sh": parts["source"] / "deploy/server/install-node.sh",
        "lina-node.apparmor": parts["source"] / "deploy/server/lina-node.apparmor",
        "initdb": parts["source"] / "storage/postgres/initdb",
        "skills": parts["source"] / "toolbox/skills",
    }[part]
    if victim.is_dir():
        subprocess.run(["rm", "-rf", str(victim)], check=True)
    else:
        victim.unlink()

    done = _pack(parts)
    assert done.returncode != 0
    assert str(victim) in done.stderr
    assert not list(parts["out"].glob("*.tar.gz"))

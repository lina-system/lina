"""Exercise the installer check with local release pages and a simulated clean machine."""

import os
import subprocess
import tarfile
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/release/check_install.sh"
LATER = '[{"draft":false,"tag_name":"v0.3.0"}]'
EARLIER = '[{"draft":false,"tag_name":"v0.1.0"}]'
SKIP = "no earlier published release"
UPGRADE = "bash /check/check_upgrade.sh /previous /check http://gateway"

GH = r"""
echo "gh $*" >> "$LOG"
if [[ $1 == api ]]; then
    [[ " $* " == *" --paginate "* && $* == *repos/o/r/releases* ]] || exit 2
    printf %s "$PAGES"
    exit "$API_STATUS"
fi
[[ $1 == release && $2 == download && " $* " == *" v0.1.0 "* ]] || exit 2
[[ " $* " == *" --pattern lina-server-0.1.0-linux-x86_64.tar.gz "* && " $* " == *" --pattern SHA256SUMS "* ]] || exit 2
if [[ $DOWNLOAD_STATUS != 0 ]]; then exit "$DOWNLOAD_STATUS"; fi
while [[ $1 != --dir ]]; do shift; done
mkdir -p "$2"
cp "$FIXTURES/previous/"* "$2/"
"""

DOCKER = r"""
echo "docker $*" >> "$LOG"
case "$*" in
    "cp "*":/previous") test -f "$2/lina-server-0.1.0-linux-x86_64.tar.gz" ;;
    *" id -u lina") echo 1000 ;;
    *"sed -n "*"/tmp/mock.out") echo http://gateway ;;
    *" bash -s -- --from /check "*)
        if [[ -e $FIXTURES/installed ]]; then
            echo "Nothing changed"
        else
            touch "$FIXTURES/installed"
            echo "Hello from the install check's mock gateway."
            echo "Register your device: set LINA_SERVE_FLAGS=--owner-login owner"
        fi ;;
    *" is-active lina-server") echo active ;;
    *" curl "*"/app/") echo "200 text/html" ;;
    *"/cmdline"*) echo "--goal-driver off" ;;
    *" bash /check/check_upgrade.sh "*) exit "$UPGRADE_STATUS" ;;
esac
"""


def _check(tmp_path, pages="", *, api_status=0, download_status=0, upgrade_status=0, explicit=False):
    for name, body in (("gh", GH), ("docker", DOCKER), ("uname", "echo x86_64")):
        stub = tmp_path / name
        stub.write_text("#!/bin/bash\nset -eu\n" + body)
        stub.chmod(0o755)
    installer = tmp_path / "install.sh"
    installer.touch()
    for folder, version in (("archives", "0.2.0"), ("previous", "0.1.0")):
        directory = tmp_path / folder
        directory.mkdir()
        (directory / "SHA256SUMS").touch()
        with tarfile.open(directory / f"lina-server-{version}-linux-x86_64.tar.gz", "w:gz") as archive:
            archive.add(installer, arcname="lina-server/install.sh")
    (tmp_path / "mock").touch()
    log = tmp_path / "calls"
    log.touch()
    result = subprocess.run(
        ["bash", SCRIPT, "archives", "mock", *(["previous"] if explicit else [])],
        cwd=tmp_path,
        env={
            "PATH": f"{tmp_path}:{os.environ['PATH']}",
            "GITHUB_REPOSITORY": "o/r",
            "TMPDIR": str(tmp_path),
            "FIXTURES": str(tmp_path),
            "LOG": str(log),
            "PAGES": pages,
            "API_STATUS": str(api_status),
            "DOWNLOAD_STATUS": str(download_status),
            "UPGRADE_STATUS": str(upgrade_status),
        },
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=10,
    )
    return result, log.read_text()


@pytest.mark.parametrize("pages", ["[]", LATER])
def test_no_earlier_release_only_skips_upgrade(tmp_path, pages):
    result, calls = _check(tmp_path, pages)
    assert result.returncode == 0, result.stdout
    assert "gh api " in calls
    assert SKIP in result.stdout.lower()
    assert calls.count(" bash -s -- --from /check ") == 3
    assert "a clean install takes no backup" in result.stdout
    assert "env hash, store container, unit start time and turns are the same" in result.stdout
    assert "a serve flag in the env file reaches the core and survives another run" in result.stdout
    assert "gh release download" not in calls
    assert "check_upgrade.sh" not in calls


@pytest.mark.parametrize(
    ("pages", "status"),
    [("[]", 1), ("", 0), ("[", 0), ("{}", 0), ('[{"draft":false}]', 0), (LATER + "\n[", 0)],
)
def test_unreliable_history_cannot_authorize_a_skip(tmp_path, pages, status):
    result, calls = _check(tmp_path, pages, api_status=status)
    assert "gh api " in calls
    assert result.returncode != 0, result.stdout
    assert SKIP not in result.stdout.lower()
    assert "gh release download" not in calls
    assert "check_upgrade.sh" not in calls


@pytest.mark.parametrize("upgrade_status", [0, 7])
def test_earlier_release_on_next_page_requires_successful_upgrade(tmp_path, upgrade_status):
    pages = LATER + '\n[{"draft":true,"tag_name":"v0.1.1"}]\n' + EARLIER
    result, calls = _check(tmp_path, pages, upgrade_status=upgrade_status)
    assert "gh release download " in calls
    assert ":/previous\n" in calls
    assert calls.count(UPGRADE + "\n") == 1, result.stdout
    assert SKIP not in result.stdout.lower()
    assert (result.returncode == 0) == (upgrade_status == 0), result.stdout


def test_explicit_previous_folder_bypasses_github(tmp_path):
    result, calls = _check(tmp_path, explicit=True)
    assert result.returncode == 0, result.stdout
    assert "gh " not in calls
    assert f"docker cp {tmp_path}/previous " in calls
    assert UPGRADE in calls


def test_failed_download_is_not_a_first_release(tmp_path):
    result, calls = _check(tmp_path, EARLIER, download_status=1)
    assert result.returncode != 0
    assert "gh release download" in calls
    assert "docker " not in calls
    assert SKIP not in result.stdout.lower()


@pytest.mark.parametrize("files", [
    ["SHA256SUMS"],
    ["lina-server-0.1.0-linux-x86_64.tar.gz"],
    ["SHA256SUMS", "lina-server-a.tar.gz", "lina-server-b.tar.gz"],
])
def test_upgrade_script_refuses_incomplete_or_ambiguous_inputs(tmp_path, files):
    for name in files:
        (tmp_path / name).touch()
    result = subprocess.run(
        ["bash", SCRIPT.with_name("check_upgrade.sh"), tmp_path, tmp_path, "http://gateway"],
        env={"HOME": str(tmp_path), "PATH": os.defpath}, capture_output=True, text=True, timeout=5,
    )
    assert result.returncode == 1
    assert "expected one previous release archive and SHA256SUMS" in result.stderr

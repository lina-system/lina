"""The core tests' Postgres image comes from the cache or a retried pull, and is the pinned digest either way
(scripts/ci/test_image.py, .github/actions/test-image, lina#708).
"""

from __future__ import annotations

import stat
import subprocess
from pathlib import Path

import pytest

from scripts.ci import test_image

PINNED = test_image.pinned()
DIGEST = test_image.digest(PINNED)
LOCAL = test_image.local_name(PINNED)

# A docker that logs each call and answers from files in $FAKE: `fails` (pulls left to fail), `digests` (what a
# pulled image carries), `id` (its id), `loaded` (made by a load, holding the id the archive gives).
FAKE_DOCKER = r"""#!/bin/sh
echo "$*" >> "$FAKE/calls"
case "$1 $2" in
  "pull --quiet")
    n=$(cat "$FAKE/fails" 2>/dev/null || echo 0)
    if [ "$n" -gt 0 ]; then echo $((n - 1)) > "$FAKE/fails"; echo "Error response from daemon: context deadline exceeded" >&2; exit 1; fi
    touch "$FAKE/pulled"; exit 0 ;;
  "image inspect")
    if [ "$4" = "{{.Id}}" ]; then
      if [ -f "$FAKE/loaded" ]; then cat "$FAKE/loaded"; else cat "$FAKE/id"; fi
    else cat "$FAKE/digests"; fi
    exit 0 ;;
  "load --quiet") cp "$4" "$FAKE/loaded"; exit 0 ;;
  "save --output") cat "$FAKE/id" > "$3"; exit 0 ;;
  "run --rm") tar -cf - -C "$FAKE/image" . ; exit 0 ;;
esac
[ "$1" = tag ] && { rm -f "$FAKE/loaded"; exit 0; }
exit 2
"""


@pytest.fixture
def fake(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    state, bin_dir = tmp_path / "state", tmp_path / "bin"
    state.mkdir()
    bin_dir.mkdir()
    docker = bin_dir / "docker"
    docker.write_text(FAKE_DOCKER, encoding="utf-8")
    docker.chmod(docker.stat().st_mode | stat.S_IXUSR)
    (state / "digests").write_text(f"pgvector/pgvector@{DIGEST}\n", encoding="utf-8")
    (state / "id").write_text("sha256:pulled-id\n", encoding="utf-8")
    (state / "image").mkdir()
    # The loader gets `--library-path <folder> <program> <arguments>`.
    (state / "image/ld-linux-any.so").write_text('#!/bin/sh\nshift 2\nexec sh "$@"\n', encoding="utf-8")
    (state / "image/ld-linux-any.so").chmod(0o755)
    for tool in test_image.TOOLS.split():
        (state / "image" / tool).write_text(f'echo "{tool} of the image, $*"\n', encoding="utf-8")
    monkeypatch.setenv("FAKE", str(state))
    monkeypatch.setenv("GITHUB_PATH", str(tmp_path / "github_path"))
    monkeypatch.setenv("PATH", f"{bin_dir}:/usr/bin:/bin")
    monkeypatch.setenv("GITHUB_ENV", str(tmp_path / "github_env"))
    monkeypatch.setattr(test_image.time, "sleep", lambda seconds: (state / "waits").open("a").write(f"{seconds}\n"))
    return state


def calls(fake: Path) -> list[str]:
    return (fake / "calls").read_text(encoding="utf-8").splitlines()


def test_the_local_name_comes_from_the_pinned_digest():
    assert DIGEST.startswith("sha256:") and LOCAL == "lina-test-postgres:" + DIGEST[7:23]


@pytest.mark.parametrize("image", ["", "pgvector/pgvector:0.8.7-pg18-bookworm", PINNED.replace("pgvector/", "other/", 1), PINNED[:-1]])
def test_an_image_without_a_whole_digest_or_of_another_repository_is_refused(tmp_path: Path, image: str):
    (tmp_path / "pin").write_text(image + "\n", encoding="utf-8")
    with pytest.raises(SystemExit):
        test_image.pinned(tmp_path / "pin")


def test_the_installed_image_is_used_only_when_asked_for_by_name(monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]):
    installed = test_image.pinned(test_image.INSTALLED)
    assert installed != PINNED and test_image.wanted() == PINNED
    monkeypatch.setenv("LINA_TEST_POSTGRES", "installed")
    test_image.main(["--digest"])
    assert capsys.readouterr().out.strip() == test_image.digest(installed)
    monkeypatch.setenv("LINA_TEST_POSTGRES", "15")
    with pytest.raises(SystemExit):
        test_image.wanted()


def test_the_client_programs_of_the_image_come_first_on_path(fake: Path, tmp_path: Path):
    assert test_image.main([str(tmp_path / "cache")]) == 0
    [folder] = (tmp_path / "github_path").read_text(encoding="utf-8").splitlines()
    for tool in ("pg_dump", "pg_restore", "psql"):
        said = subprocess.run([f"{folder}/{tool}", "--file", "a b"], capture_output=True, text=True, check=True).stdout
        assert said == f"{tool} of the image, --file a b\n"
    assert not Path(folder).is_relative_to(tmp_path / "cache")  # what is saved into the cache is the image alone


def test_a_failed_pull_is_tried_again_after_a_wait_and_the_log_names_the_pull(
    fake: Path, tmp_path: Path, capsys: pytest.CaptureFixture[str]
):
    (fake / "fails").write_text("2", encoding="utf-8")
    assert test_image.main([str(tmp_path / "cache")]) == 0
    out = capsys.readouterr().out
    assert out.count(f"::warning::pulling the test image {PINNED} failed") == 2
    assert (fake / "waits").read_text(encoding="utf-8").split() == ["15", "30"]
    assert f"tag {PINNED} {LOCAL}" in calls(fake)
    assert (tmp_path / "github_env").read_text(encoding="utf-8") == f"LINA_TEST_IMAGE={LOCAL}\n"
    assert (tmp_path / "cache/id").read_text(encoding="utf-8").strip() == "sha256:pulled-id"


def test_a_pull_that_keeps_failing_fails_the_job_and_says_it_was_the_pull(fake: Path, tmp_path: Path):
    (fake / "fails").write_text("9", encoding="utf-8")
    with pytest.raises(SystemExit) as failed:
        test_image.main([str(tmp_path / "cache")])
    assert f"::error::pulling the test image {PINNED} failed 5 times" in str(failed.value)
    assert "context deadline exceeded" in str(failed.value)
    assert not (tmp_path / "github_env").exists()


def test_an_image_pulled_with_another_digest_is_refused(fake: Path, tmp_path: Path):
    (fake / "digests").write_text("pgvector/pgvector@sha256:other\n", encoding="utf-8")
    with pytest.raises(SystemExit) as failed:
        test_image.main([str(tmp_path / "cache")])
    assert DIGEST in str(failed.value)
    assert not any(c.startswith("tag ") for c in calls(fake))


def test_a_cached_image_with_the_recorded_id_is_used_without_a_pull(fake: Path, tmp_path: Path):
    cache = tmp_path / "cache"
    cache.mkdir()
    (cache / "image.tar").write_text("sha256:pulled-id\n", encoding="utf-8")
    (cache / "id").write_text("sha256:pulled-id\n", encoding="utf-8")
    assert test_image.main([str(cache)]) == 0
    assert not any(c.startswith("pull ") for c in calls(fake))
    assert (tmp_path / "github_env").read_text(encoding="utf-8") == f"LINA_TEST_IMAGE={LOCAL}\n"


def test_a_cached_image_with_another_id_is_pulled_again_by_its_digest(fake: Path, tmp_path: Path):
    cache = tmp_path / "cache"
    cache.mkdir()
    (cache / "image.tar").write_text("sha256:something-else\n", encoding="utf-8")
    (cache / "id").write_text("sha256:pulled-id\n", encoding="utf-8")
    assert test_image.main([str(cache)]) == 0
    assert f"pull --quiet {PINNED}" in calls(fake)
    assert f"tag {PINNED} {LOCAL}" in calls(fake)

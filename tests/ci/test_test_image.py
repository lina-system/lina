"""The core tests' Postgres image comes from the cache or a retried pull, and is the pinned digest either way
(scripts/ci/test_image.py, .github/actions/test-image, lina#708).
"""

from __future__ import annotations

import re
import stat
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
    monkeypatch.setenv("FAKE", str(state))
    monkeypatch.setenv("PATH", f"{bin_dir}:/usr/bin:/bin")
    monkeypatch.setenv("GITHUB_ENV", str(tmp_path / "github_env"))
    monkeypatch.setattr(test_image.time, "sleep", lambda seconds: (state / "waits").open("a").write(f"{seconds}\n"))
    return state


def calls(fake: Path) -> list[str]:
    return (fake / "calls").read_text(encoding="utf-8").splitlines()


def test_the_pinned_image_is_the_db_services_line_with_its_digest():
    compose = (Path(test_image.ROOT) / "storage/postgres/compose.yaml").read_text(encoding="utf-8")
    assert f"image: {PINNED}" in compose
    assert DIGEST.startswith("sha256:") and LOCAL == "lina-test-postgres:" + DIGEST[7:23]


def test_the_runners_postgres_gets_the_pgvector_version_of_the_pinned_image():
    action = (Path(test_image.ROOT) / ".github/actions/runner-postgres/action.yml").read_text(encoding="utf-8")
    [version] = re.findall(r"^ +PGVECTOR_VERSION: (\S+)$", action, re.MULTILINE)
    assert PINNED.startswith(f"{test_image.REPOSITORY}:{version}-")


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

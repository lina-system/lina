#!/usr/bin/env python3
"""Make the core tests' Postgres image ready on a CI runner, so one Docker Hub outage does not fail the job (lina#708).

    python3 scripts/ci/test_image.py --digest      # the pinned digest, for the cache key
    python3 scripts/ci/test_image.py <cache dir>   # load or pull the image, then name it for the tests

The image is the tests' own pin, core/tests/support/postgres-image, as the tests read it (core/tests/support/mod.rs).
With LINA_TEST_POSTGRES=installed it is the one an installed LINA runs, storage/postgres/compose.yaml.
With a cache dir the Actions cache restored, the image is loaded from it and kept only when its id is the one recorded when it was pulled by its digest. Otherwise it is pulled by its digest, with
a wait between attempts, and saved into the cache dir with its id. Either way it gets a local name the tests run
(`LINA_TEST_IMAGE`, written to $GITHUB_ENV): a saved and loaded image may lose the digest it was pulled by, and the
tests would pull it again.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PIN = ROOT / "core/tests/support/postgres-image"
INSTALLED = ROOT / "storage/postgres/compose.yaml"
REPOSITORY = "pgvector/pgvector"
# Seconds to wait after each failed pull; one more attempt than waits.
WAITS = (15, 30, 60, 120)


def pinned(pin: Path = PIN) -> str:
    """The image `pin` names, `pgvector/pgvector:<tag>@sha256:<digest>`."""
    image = re.search(rf"^ *(?:image: )?({re.escape(REPOSITORY)}:[\w.-]+@sha256:[0-9a-f]{{64}})$", pin.read_text(encoding="utf-8"), re.MULTILINE)
    if not image:
        sys.exit(f"{pin}: no {REPOSITORY} image pinned by a digest")
    return image[1]


def wanted() -> str:
    """The image to run the tests on, chosen as core/tests/support/mod.rs chooses it."""
    name = os.environ.get("LINA_TEST_POSTGRES")
    if name not in (None, "installed"):
        sys.exit(f"LINA_TEST_POSTGRES={name} names no known image")
    return pinned(INSTALLED if name else PIN)


def digest(image: str) -> str:
    return image.split("@", 1)[1]


def local_name(image: str) -> str:
    return "lina-test-postgres:" + digest(image).removeprefix("sha256:")[:16]


def docker(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["docker", *args], capture_output=True, text=True, check=False)


def image_id(name: str) -> str:
    return docker("image", "inspect", "--format", "{{.Id}}", name).stdout.strip()


def pull(image: str) -> None:
    for attempt in range(1, len(WAITS) + 2):
        done = docker("pull", "--quiet", image)
        if done.returncode == 0:
            return
        why = (done.stderr.strip().splitlines() or ["no output"])[-1]
        if attempt > len(WAITS):
            sys.exit(f"::error::pulling the test image {image} failed {attempt} times; the last: {why}")
        wait = WAITS[attempt - 1]
        print(f"::warning::pulling the test image {image} failed (attempt {attempt}): {why}; trying again in {wait}s")
        time.sleep(wait)


def from_cache(cache: Path, image: str) -> str | None:
    """The cached image's id, when the cache holds the image pulled by `image`'s digest."""
    archive, recorded = cache / "image.tar", cache / "id"
    if not (archive.is_file() and recorded.is_file()):
        return None
    if docker("load", "--quiet", "--input", str(archive)).returncode != 0:
        print(f"::warning::the cached test image could not be loaded; pulling {image}")
        return None
    loaded = image_id(local_name(image))
    if not loaded or loaded != recorded.read_text(encoding="utf-8").strip():
        print(f"::warning::the cached test image is not the one pulled by {digest(image)}; pulling it")
        return None
    return loaded


def pulled_into(cache: Path, image: str) -> str:
    """Pulls `image` by its digest, checks that digest, and saves it into `cache` with its id."""
    pull(image)
    digests = docker("image", "inspect", "--format", "{{join .RepoDigests \" \"}}", image).stdout.split()
    if f"{REPOSITORY}@{digest(image)}" not in digests:
        sys.exit(f"::error::the pulled test image carries {digests}, not {digest(image)}")
    name = local_name(image)
    if docker("tag", image, name).returncode != 0:
        sys.exit(f"::error::could not name the test image {name}")
    pulled = image_id(name)
    cache.mkdir(parents=True, exist_ok=True)
    if docker("save", "--output", str(cache / "image.tar"), name).returncode == 0:
        (cache / "id").write_text(pulled + "\n", encoding="utf-8")
    return pulled


def main(argv: list[str]) -> int:
    if argv == ["--digest"]:
        print(digest(wanted()))
        return 0
    if len(argv) != 1:
        sys.exit(__doc__)
    image, cache = wanted(), Path(argv[0])
    loaded = from_cache(cache, image)
    ready = loaded or pulled_into(cache, image)
    name = local_name(image)
    print(f"test image {image} ready as {name} ({ready}, {'from the cache' if loaded else 'pulled'})")
    if env := os.environ.get("GITHUB_ENV"):
        with open(env, "a", encoding="utf-8") as out:
            out.write(f"LINA_TEST_IMAGE={name}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

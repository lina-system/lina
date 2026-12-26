import subprocess
import sys
import tomllib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release"))
from fold_changelog import fragments


def workspace_version(rev: str) -> str:
    manifest = subprocess.check_output(["git", "show", f"{rev}:Cargo.toml"], stderr=subprocess.PIPE)
    version = tomllib.loads(manifest.decode())["workspace"]["package"]["version"]
    if not isinstance(version, str) or not version:
        raise ValueError("missing workspace version")
    return version


def main() -> int:
    try:
        fragments(Path())
    except ValueError as error:
        sys.exit(str(error))
    changed = subprocess.check_output(["git", "diff", "--name-only", "HEAD^1", "HEAD", "--", "CHANGELOG.md"])
    if not changed:
        return 0
    try:
        if workspace_version("HEAD^1") != workspace_version("HEAD"):
            return 0
    except (KeyError, TypeError, ValueError, subprocess.CalledProcessError):
        sys.exit("Cannot read the release version in Cargo.toml. Put ordinary changes in changelog.d/.")
    sys.exit("Only a release can edit CHANGELOG.md. Add your change to changelog.d/<issue>.md.")


if __name__ == "__main__":
    sys.exit(main())

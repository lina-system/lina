"""Install the Rust lexical memory reader into Lina's managed bin."""

import shutil
import subprocess
from collections.abc import Callable
from pathlib import Path
from typing import Final

from hermes_cli.lina_deps import lina_root
from hermes_platform.resolver import locate_command

_CRATE: Final = Path(__file__).resolve().parents[1] / "crates" / "lina-store-reader"
_RETRY: Final = "Memory search uses the Python reader until then; rerun `lina install` to retry."


def install_step(*, out: Callable[[str], None] = print) -> None:
    """Build the optional reader and let Cargo record its installed version beside bin."""
    cargo = locate_command("cargo").command
    if not cargo:
        out(f"Store reader: Cargo was not found. Install Cargo and Rust 1.91 or newer. {_RETRY}")
        return
    if not (_CRATE / "Cargo.toml").is_file():
        out(f"Store reader: install Lina from a source checkout containing crates/lina-store-reader. {_RETRY}")
        return

    from tools.environments.local import build_subprocess_env

    root = lina_root()
    runtime = root / "runtime"
    target = runtime / "store-reader-target"
    env = build_subprocess_env(scrub_secrets=False, inherit_profile_home=False)
    env.setdefault("CARGO_HOME", str(runtime / "cargo"))
    try:
        subprocess.run(
            [*cargo, "install", "--locked", "--force", "--root", str(root), "--path", str(_CRATE),
             "--target-dir", str(target)],
            env=env, check=True, timeout=900,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        out(f"Store reader: could not install lina-store-reader ({exc}). {_RETRY}")
    finally:
        shutil.rmtree(target, ignore_errors=True)

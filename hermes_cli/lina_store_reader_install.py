"""Install the Rust lexical memory reader into Lina's managed bin."""

import os
import subprocess
from collections.abc import Callable
from pathlib import Path
from typing import Final

from hermes_cli.lina_deps import lina_root
from hermes_platform.resolver import locate_command

_CRATE: Final = Path(__file__).resolve().parents[1] / "crates" / "lina-store-reader"


def install_step(*, out: Callable[[str], None] = print) -> int:
    """Build the reader and let Cargo record its installed version beside bin."""
    cargo = locate_command("cargo").command
    if not cargo:
        out("Store reader: Cargo was not found. Install Cargo and Rust 1.91 or newer and rerun "
            "`lina install` to install the optional Rust reader.")
        return 0
    if not (_CRATE / "Cargo.toml").is_file():
        out("Store reader: install Lina from a source checkout containing crates/lina-store-reader.")
        return 1

    root = lina_root()
    runtime = root / "runtime"
    env = os.environ.copy()
    env.setdefault("CARGO_HOME", str(runtime / "cargo"))
    try:
        subprocess.run(
            [*cargo, "install", "--locked", "--force", "--root", str(root), "--path", str(_CRATE),
             "--target-dir", str(runtime / "store-reader-target")],
            env=env, check=True, timeout=900,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        out(f"Store reader: could not install lina-store-reader ({exc}).")
        return 1
    return 0

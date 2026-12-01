"""Executed second-hop update dependencies the update journeys never run."""

import sys
from pathlib import Path

from tests.ci.test_update_ci_routing import _REPO


# Off the update lanes (review K132346-ci-cost: 4 of 7 replayed main commits that newly started
# both update journeys touched only these): the journeys cannot observe code their update never runs.
_PLUGIN_INSTALL = ("hermes_cli/plugins_cmd.py", "hermes_cli/plugins_cmd_install.py")


def test_update_migration_on_a_journey_home_runs_no_plugin_install_code():
    """The journeys' homes configure no memory provider that left core. If the migration ever runs
    plugin-install code there, the journeys exercise it: route these modules again."""
    from hermes_cli.memory_provider_migration import migrate_all_homes

    ran: set[tuple[str, str]] = set()

    def profile(frame, event, _arg):
        if event != "call" or frame.f_code.co_name == "<module>":
            return
        # A class statement or module-level comprehension runs at import, called by its own
        # file's <module> frame: importing a module is not running its install code.
        caller = frame.f_back
        if caller and caller.f_code.co_name == "<module>" and caller.f_code.co_filename == frame.f_code.co_filename:
            return
        ran.add((Path(frame.f_code.co_filename).resolve().as_posix(), frame.f_code.co_name))

    sys.setprofile(profile)
    try:
        assert migrate_all_homes() == []
    finally:
        sys.setprofile(None)
    files = {f for f, _name in ran}
    assert (_REPO / "hermes_cli/memory_provider_migration.py").resolve().as_posix() in files
    hit = [rel for rel in _PLUGIN_INSTALL if (_REPO / rel).resolve().as_posix() in files]
    assert hit == [], f"the update runs {hit} on a journey home"

"""Record the provider wire fixtures from the Python transports.

    scripts/run-in-hermes-env python -m tests.agent.transports.record_provider_wire_fixtures [api_mode ...]

Each case in ``_provider_wire_<api_mode>.py`` names an input and the raw responses to serve. The
recorder replays it through the real ``AIAgent`` request path against a loopback server and writes
``tests/fixtures/provider_wire/<api_mode>/<case>.json`` with what Python sent and produced. Run it
after an intended wire change, then review the fixture diff.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile


def _record(api_mode: str) -> None:
    from tests.agent.transports._provider_wire import FIXTURE_ROOT, FORMAT, mode_module, replay

    mode = mode_module(api_mode)
    target = FIXTURE_ROOT / api_mode
    target.mkdir(parents=True, exist_ok=True)
    for case in mode.CASES:
        fixture = {"format": FORMAT, "api_mode": api_mode, "case": case["case"],
                   "description": case["description"], "input": case["input"],
                   "exchanges": [{"response": response} for response in case["responses"]]}
        observed = replay(fixture, mode)
        if len(observed["requests"]) != len(case["responses"]):
            raise SystemExit(f"{api_mode}/{case['case']}: Python sent {len(observed['requests'])} requests "
                             f"for {len(case['responses'])} scripted responses")
        fixture["exchanges"] = [{"request": request, "response": response}
                                for request, response in zip(observed["requests"], case["responses"])]
        fixture["expected"] = observed["expected"]
        path = target / f"{case['case']}.json"
        path.write_text(json.dumps(fixture, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {path.relative_to(FIXTURE_ROOT)}")


def main(argv: list[str]) -> None:
    # A throwaway home, set before any Hermes import resolves one.
    os.environ["HERMES_HOME"] = tempfile.mkdtemp(prefix="provider-wire-")
    for key in [k for k in os.environ if k.endswith(("_API_KEY", "_TOKEN", "_BASE_URL"))]:
        del os.environ[key]
    from tests.agent.transports._provider_wire import MODE_MODULES

    for api_mode in argv or list(MODE_MODULES):
        _record(api_mode)


if __name__ == "__main__":
    main(sys.argv[1:])

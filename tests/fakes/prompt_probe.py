"""Config snippets and byte-stability helpers shared by the prompt-cache and session-prompt tests."""

from __future__ import annotations

import json
from typing import Any

# No network from probes: no update check, models.dev fetch fails fast on a closed port.
OFFLINE_CONFIG = "updates:\n  check: false\nmodels_dev:\n  url: http://127.0.0.1:9/api.json\n"
# The periodic memory/skill background review forks a second agent against the same provider on
# its own thread; its requests would race the scripted turns.
NO_BACKGROUND_REVIEW = "skills:\n  creation_nudge_interval: 0\nmemory:\n  nudge_interval: 0\n"


def canon(obj: Any) -> str:
    """Canonical JSON: key order is not semantic on the wire, every value byte is."""
    return json.dumps(obj, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def first_divergence(a: str, b: str) -> str:
    n = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
    return f"first diverging byte at {n}: {a[max(0, n - 60):n + 60]!r}  vs  {b[max(0, n - 60):n + 60]!r}"


def tools_diff(a: Any, b: Any) -> str:
    an = {t["function"]["name"]: canon(t) for t in a or ()}
    bn = {t["function"]["name"]: canon(t) for t in b or ()}
    if list(an) != list(bn):
        return f"names/order differ: -{sorted(set(an) - set(bn))} +{sorted(set(bn) - set(an))}"
    for name, a_tool in an.items():
        if a_tool != bn[name]:
            return f"tool {name!r}: {first_divergence(a_tool, bn[name])}"
    return "?"


def prefix_breaks(requests: list[dict[str, Any]], *, tools: bool = True) -> list[tuple[int, str]]:
    """Indices i where request i is NOT a byte-identical extension of request i-1.

    Byte-stability covers the tools array (unless ``tools=False``), the system prompt and every
    earlier message.
    """
    breaks = []
    for i in range(1, len(requests)):
        prev, cur = requests[i - 1], requests[i]
        if tools and canon(prev.get("tools")) != canon(cur.get("tools")):
            breaks.append((i, "tools array changed: " + tools_diff(prev.get("tools"), cur.get("tools"))))
            continue
        pm, cm = prev["messages"], cur["messages"]
        if len(cm) < len(pm):
            breaks.append((i, f"message list shrank {len(pm)} -> {len(cm)}"))
            continue
        for j, (a, b) in enumerate(zip(pm, cm)):
            ca, cb = canon(a), canon(b)
            if ca != cb:
                breaks.append((i, f"messages[{j}] ({a.get('role')}) changed; {first_divergence(ca, cb)}"))
                break
    return breaks

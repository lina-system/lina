#!/usr/bin/env python3
"""Reads and acts on a desktop through libatspi. Runs inside the desktop's D-Bus session and speaks JSON lines:
one request per line on stdin, one reply per line on stdout.

  {"id": 1, "op": "ready"}                                  -> apps and their windows, to poll readiness
  {"id": 2, "op": "tree"}                                   -> top-level windows with their controls
  {"id": 3, "op": "do", "node": "<id>", "action": "click"}
  {"id": 4, "op": "set_text", "node": "<id>", "text": "..."}

Replies go to file descriptor 3: services the session bus activates share stdout and print on it.
A node id is the AT-SPI bus name and object path of the control, which stay the same while the object lives.
"""
import json
import os
import sys
import traceback

import gi

gi.require_version("Atspi", "2.0")
gi.require_version("Gio", "2.0")
from gi.repository import Atspi, Gio, GLib  # noqa: E402

MAX_DEPTH = 14
MAX_NODES = 3000
MAX_TEXT = 4000

# The accessibility bus starts on demand. Toolkits read its Status property to decide whether to export a tree.
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
bus.call_sync(
    "org.a11y.Bus",
    "/org/a11y/bus",
    "org.freedesktop.DBus.Properties",
    "Set",
    GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", True))),
    None,
    Gio.DBusCallFlags.NONE,
    -1,
    None,
)
Atspi.init()

known = {}  # node id -> Atspi.Accessible, so a later action reaches the same object


def node_id(acc):
    return f"{acc.app.bus_name}{acc.path}"


def states_of(acc):
    return [s.value_nick.replace("-", " ") for s in acc.get_state_set().get_states()]


def bounds_of(acc):
    try:
        e = Atspi.Component.get_extents(acc, Atspi.CoordType.SCREEN)
        return {"x": e.x, "y": e.y, "width": e.width, "height": e.height}
    except Exception:
        return {"x": 0, "y": 0, "width": 0, "height": 0}


def text_of(acc):
    if acc.get_text_iface() is None:
        return None
    n = Atspi.Text.get_character_count(acc)
    return Atspi.Text.get_text(acc, 0, min(n, MAX_TEXT)) if n > 0 else None


def actions_of(acc):
    if acc.get_action_iface() is None:
        return []
    return [Atspi.Action.get_action_name(acc, i) for i in range(Atspi.Action.get_n_actions(acc))]


def build(acc, depth, budget):
    acc.clear_cache()
    nid = node_id(acc)
    known[nid] = acc
    node = {
        "id": nid,
        "role": acc.get_role_name(),
        "name": acc.get_name() or "",
        "states": states_of(acc),
        "actions": actions_of(acc),
        "bounds": bounds_of(acc),
        "children": [],
    }
    text = text_of(acc)
    if text is not None:
        node["text"] = text
    if depth < MAX_DEPTH:
        for i in range(acc.get_child_count()):
            if budget[0] <= 0:
                break
            child = acc.get_child_at_index(i)
            if child is None:
                continue
            budget[0] -= 1
            node["children"].append(build(child, depth + 1, budget))
    return node


def applications():
    desktop = Atspi.get_desktop(0)
    desktop.clear_cache()
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app is not None:
            app.clear_cache()
            yield app


def windows(app):
    for i in range(app.get_child_count()):
        w = app.get_child_at_index(i)
        if w is not None:
            yield w


def named_control(acc, depth=0):
    if depth > MAX_DEPTH:
        return False
    for i in range(acc.get_child_count()):
        c = acc.get_child_at_index(i)
        if c is not None and (c.get_name() or named_control(c, depth + 1)):
            return True
    return False


def ready():
    out = []
    for app in applications():
        wins = []
        for w in windows(app):
            w.clear_cache()
            wins.append({"id": node_id(w), "name": w.get_name() or "", "named": named_control(w)})
        out.append({"name": app.get_name() or "", "pid": app.get_process_id(), "windows": wins})
    return out


def tree():
    budget = [MAX_NODES]
    out = []
    for app in applications():
        pid = app.get_process_id()
        for w in windows(app):
            node = build(w, 0, budget)
            node["pid"] = pid
            out.append(node)
    return out


def resolve(nid):
    acc = known.get(nid)
    if acc is None:
        raise LookupError(f"unknown node {nid}: read the tree again")
    return acc


def do(nid, name):
    acc = resolve(nid)
    names = actions_of(acc)
    if name not in names:
        raise LookupError(f"{nid} has no action {name!r}; it offers {names}")
    if not Atspi.Action.do_action(acc, names.index(name)):
        raise RuntimeError(f"action {name!r} of {nid} failed")


def set_text(nid, text):
    acc = resolve(nid)
    if acc.get_editable_text_iface() is None:
        raise LookupError(f"{nid} is not editable text")
    if not Atspi.EditableText.set_text_contents(acc, text):
        raise RuntimeError(f"{nid} refused the text")


def handle(req):
    op = req["op"]
    if op == "ready":
        return ready()
    if op == "tree":
        return tree()
    if op == "do":
        do(req["node"], req["action"])
        return None
    if op == "set_text":
        set_text(req["node"], req["text"])
        return None
    raise ValueError(f"unknown op {op!r}")


def main():
    out = os.fdopen(3, "w", encoding="utf-8")
    print(json.dumps({"hello": os.environ["DBUS_SESSION_BUS_ADDRESS"]}), file=out, flush=True)
    for line in sys.stdin:
        req = json.loads(line)
        try:
            reply = {"id": req["id"], "ok": handle(req)}
        except Exception as e:  # reported to the caller, which owns the decision
            where = traceback.extract_tb(e.__traceback__)[-1]
            reply = {"id": req["id"], "error": f"{type(e).__name__}: {e} (bridge line {where.lineno}, {where.name})"}
        print(json.dumps(reply, ensure_ascii=False), file=out, flush=True)


main()

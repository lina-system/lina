"""Shared by the Python fixture apps: each app writes its state, and every input it receives, as JSON into
$DESKTOP_RUN_DIR/<app>.json after every change. Inputs carry a sequence number and a wall-clock time in ms."""
import json
import os
import time

RUN_DIR = os.environ["DESKTOP_RUN_DIR"]


def config(app):
    try:
        with open(os.path.join(RUN_DIR, f"{app}.config.json"), encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        return {}


def read_state(app):
    try:
        with open(os.path.join(RUN_DIR, f"{app}.json"), encoding="utf-8") as f:
            return json.load(f)["state"]
    except (FileNotFoundError, KeyError):
        return {}


class Recorder:
    def __init__(self, app, state):
        self.app = app
        self.state = state
        self.inputs = []
        self.flush()

    def update(self, **changes):
        self.state.update(changes)
        self.flush()

    def input(self, kind, detail, window="", **changes):
        """Logs an input; `changes` land in the state in the same write, so a reader never sees one without the other."""
        self.state.update(changes)
        self.inputs.append({"seq": len(self.inputs) + 1, "t": int(time.time() * 1000), "kind": kind, "detail": detail, "window": window})
        self.flush()

    def flush(self):
        path = os.path.join(RUN_DIR, f"{self.app}.json")
        tmp = f"{path}.tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump({"app": self.app, "pid": os.getpid(), "state": self.state, "inputs": self.inputs}, f)
        os.replace(tmp, path)


def gtk_input_log(rec, title):
    """Logs every key press and pointer press the app receives, before any widget handles it."""
    import gi

    gi.require_version("Gtk", "3.0")
    from gi.repository import Gdk, Gtk

    def combo(event):
        mods = []
        state = event.state
        if state & Gdk.ModifierType.CONTROL_MASK:
            mods.append("ctrl")
        if state & Gdk.ModifierType.MOD1_MASK:
            mods.append("alt")
        if state & Gdk.ModifierType.SHIFT_MASK:
            mods.append("shift")
        name = Gdk.keyval_name(Gdk.keyval_to_lower(event.keyval)) or str(event.keyval)
        return "+".join(mods + [name])

    # A modifier pressed on its own is not an input of its own: the key it modifies is.
    modifiers = {"Control_L", "Control_R", "Shift_L", "Shift_R", "Alt_L", "Alt_R", "Super_L", "Super_R", "Meta_L", "Meta_R", "ISO_Level3_Shift"}

    def handler(event, _data=None):
        kind = event.type
        if kind == Gdk.EventType.KEY_PRESS and Gdk.keyval_name(event.keyval) not in modifiers:
            rec.input("key", combo(event), title)
        elif kind == Gdk.EventType.BUTTON_PRESS:
            rec.input("pointer", f"{int(event.x_root)},{int(event.y_root)}", title)
        Gtk.main_do_event(event)

    Gdk.Event.handler_set(handler, None)

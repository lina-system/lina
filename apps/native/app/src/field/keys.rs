// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The keys of the message field. Enter is not here: whether it sends depends on the composition.

use gpui::{App, KeyBinding, OperatingSystem, actions};

actions!(
    message_field,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        Start,
        End,
        SelectStart,
        SelectEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
    ]
);

pub(super) const CONTEXT: &str = "MessageField";

pub fn bind_keys(cx: &mut App) {
    let context = Some(CONTEXT);
    let [select_all, copy, cut, paste] = match cx.platform_info().os {
        OperatingSystem::Mac | OperatingSystem::Ios => ["cmd-a", "cmd-c", "cmd-x", "cmd-v"],
        _ => ["ctrl-a", "ctrl-c", "ctrl-x", "ctrl-v"],
    };
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("home", Start, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("cmd-left", Start, context),
        KeyBinding::new("cmd-right", End, context),
        KeyBinding::new("shift-home", SelectStart, context),
        KeyBinding::new("shift-end", SelectEnd, context),
        KeyBinding::new("cmd-shift-left", SelectStart, context),
        KeyBinding::new("cmd-shift-right", SelectEnd, context),
        KeyBinding::new(select_all, SelectAll, context),
        KeyBinding::new(copy, Copy, context),
        KeyBinding::new(cut, Cut, context),
    ]);
    // A browser hands over the clipboard only in its own paste event, which a key binding would stop.
    if cfg!(not(target_family = "wasm")) {
        cx.bind_keys([KeyBinding::new(paste, Paste, context)]);
    }
}

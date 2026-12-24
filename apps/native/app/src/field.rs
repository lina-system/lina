// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The drawn message field: one line that scrolls sideways with the caret. The rules for what typing
//! does are in [`Draft`]; this file connects them to GPUI's input handler, keys and mouse.

mod input_method;
mod keys;
mod line;

use gpui::{
    App, ClipboardItem, Context, CursorStyle, EntityInputHandler, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Role, SharedString, Window, div, prelude::*,
};

pub use keys::bind_keys;
use keys::{
    Backspace, CONTEXT, Copy, Cut, Delete, End, Left, Paste, Right, SelectAll, SelectEnd, SelectLeft, SelectRight,
    SelectStart, Start,
};
use line::{Drawn, FieldLine};

use crate::draft::{Draft, Motion};

/// The owner sent this message.
pub struct Submit(pub String);

pub struct MessageField {
    draft: Draft,
    placeholder: SharedString,
    focus: FocusHandle,
    drawn: Option<Drawn>,
    scroll: Pixels,
    selecting: bool,
}

impl EventEmitter<Submit> for MessageField {}

impl Focusable for MessageField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MessageField {
    pub fn new(placeholder: SharedString, cx: &mut Context<Self>) -> Self {
        Self {
            draft: Draft::default(),
            placeholder,
            focus: cx.focus_handle(),
            drawn: None,
            scroll: Pixels::ZERO,
            selecting: false,
        }
    }

    /// The send button: what is in the field goes, an unfinished syllable included.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.draft.take_message();
        self.edited(message, window, cx);
    }

    pub fn text(&self) -> &str {
        self.draft.text()
    }

    /// Puts the words of an earlier message back, in front of what was written since.
    pub fn put_back(&mut self, words: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.put_back(words);
        self.edited(None, window, cx);
    }

    /// While held, the field takes text but sends nothing.
    pub fn hold(&mut self, held: bool) {
        self.draft.held = held;
    }

    fn edited(&mut self, message: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        if let Some(message) = message {
            cx.emit(Submit(message));
        }
        cx.notify();
    }

    fn move_caret(&mut self, motion: Motion, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.move_caret(motion, extend);
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn on_motion<A>(motion: Motion, extend: bool) -> impl Fn(&mut Self, &A, &mut Window, &mut Context<Self>) {
        move |this, _, window, cx| this.move_caret(motion, extend, window, cx)
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.backspace();
        self.edited(None, window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.delete_forward();
        self.edited(None, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.select_all();
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let selected = &self.draft.text()[self.draft.selection()];
        if !selected.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.copy(&Copy, window, cx);
        if !self.draft.selection().is_empty() {
            self.draft.backspace();
            self.edited(None, window, cx);
        }
    }

    fn paste_from_clipboard(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            self.paste(item, window, cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "enter" || event.keystroke.modifiers.modified() {
            return;
        }
        cx.stop_propagation();
        // Holding Enter down must not send what is typed next.
        if !event.is_held {
            let message = self.draft.enter();
            self.edited(message, window, cx);
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.selecting = true;
        window.request_virtual_keyboard();
        self.move_caret(self.motion_to(event.position), event.modifiers.shift, window, cx);
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.selecting {
            self.move_caret(self.motion_to(event.position), true, window, cx);
        }
    }

    fn motion_to(&self, position: Point<Pixels>) -> Motion {
        Motion::To(self.index_at(position).unwrap_or(0))
    }

    /// The offset in the text nearest to a point, once this text has been drawn.
    fn index_at(&self, position: Point<Pixels>) -> Option<usize> {
        let drawn = self.drawn_text()?;
        let x = position.x - drawn.bounds.left() + self.scroll;
        Some(drawn.line.closest_index_for_x(x))
    }

    fn drawn_text(&self) -> Option<&Drawn> {
        self.drawn
            .as_ref()
            .filter(|drawn| drawn.line.text.as_ref() == self.draft.text())
    }
}

impl Render for MessageField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("message-field")
            .role(Role::TextInput)
            .aria_label(self.placeholder.clone())
            .aria_value(self.draft.text().to_owned())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .tab_stop(true)
            .cursor(CursorStyle::IBeam)
            .flex()
            .items_center()
            .size_full()
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::on_motion::<Left>(Motion::Left, false)))
            .on_action(cx.listener(Self::on_motion::<Right>(Motion::Right, false)))
            .on_action(cx.listener(Self::on_motion::<SelectLeft>(Motion::Left, true)))
            .on_action(cx.listener(Self::on_motion::<SelectRight>(Motion::Right, true)))
            .on_action(cx.listener(Self::on_motion::<Start>(Motion::Start, false)))
            .on_action(cx.listener(Self::on_motion::<End>(Motion::End, false)))
            .on_action(cx.listener(Self::on_motion::<SelectStart>(Motion::Start, true)))
            .on_action(cx.listener(Self::on_motion::<SelectEnd>(Motion::End, true)))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste_from_clipboard))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(|this, _, _, _| this.draft.end_input_event()))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.selecting = false))
            .child(FieldLine::new(cx.entity()))
    }
}

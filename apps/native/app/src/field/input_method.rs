// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the platform's input method asks of the field and tells it.

use std::ops::Range;

use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, Pixels, Point, TextInputAction, TextInputConfiguration,
    UTF16Selection, Window, point, size,
};

use super::MessageField;

impl MessageField {
    /// Forgets that a composition just ended once the event that ended it is over.
    fn end_event_later(&self, cx: &mut Context<Self>) {
        // AppKit and UIKit deliver a commit and its Enter in one call, before any task runs. A browser
        // may run tasks between them, so there only the key's release ends the event.
        if cfg!(not(target_family = "wasm")) {
            cx.spawn(async move |this, cx| this.update(cx, |this, _| this.draft.end_input_event()))
                .detach();
        }
    }
}

impl EntityInputHandler for MessageField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.draft.from_utf16_range(&range);
        *adjusted = Some(self.draft.to_utf16_range(&range));
        Some(self.draft.text()[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.to_utf16_range(&self.draft.selection()),
            reversed: self.draft.is_reversed(),
        })
    }

    fn set_selected_text_range(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.select_utf16(range);
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.draft.utf16_len())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft.marked().map(|range| self.draft.to_utf16_range(&range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.unmark();
        self.end_event_later(cx);
        self.edited(None, window, cx);
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            // A pasted line break is text, never the Return key.
            self.draft.insert(None, &text.replace(['\r', '\n'], " "));
            self.edited(None, window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = self.draft.insert(range, text);
        self.end_event_later(cx);
        self.edited(message, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft.mark(range, text, selected);
        self.edited(None, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.draft.text().is_empty() {
            // The placeholder is what is drawn, but the caret already has a place.
            return Some(Bounds::new(bounds.origin, size(Pixels::ZERO, bounds.size.height)));
        }
        let range = self.draft.from_utf16_range(&range);
        let line = &self.drawn_text()?.line;
        let x = |offset| bounds.left() + line.x_for_index(offset) - self.scroll;
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range, bounds, window, cx).into_iter().collect()
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.index_at(position)?;
        Some(self.draft.to_utf16_range(&(index..index)).start)
    }

    fn text_input_configuration(&mut self, _: &mut Window, _: &mut Context<Self>) -> TextInputConfiguration {
        TextInputConfiguration {
            input_action: TextInputAction::Send,
            ..Default::default()
        }
    }
}

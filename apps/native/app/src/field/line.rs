// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Draws the field's one line of text, its marked part, selection and caret.

use std::ops::Range;

use gpui::{
    App, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity, GlobalElementId, InspectorElementId,
    LayoutId, PaintQuad, Pixels, ShapedLine, Style, TextAlign, TextRun, UnderlineStyle, Window, fill, point, px,
    relative, size,
};

use super::MessageField;
use crate::theme::Theme;

const CARET_WIDTH: Pixels = px(2.);

/// The line as last drawn, which answers where a character is.
pub(super) struct Drawn {
    pub(super) line: ShapedLine,
    pub(super) bounds: Bounds<Pixels>,
}

/// The sideways scroll that shows the caret and leaves no gap after the text.
fn scroll_to_caret(scroll: Pixels, caret: Pixels, content: Pixels, room: Pixels) -> Pixels {
    let shown = scroll.max(caret + CARET_WIDTH - room).min(caret);
    shown.min((content + CARET_WIDTH - room).max(Pixels::ZERO))
}

pub(super) struct FieldLine {
    field: Entity<MessageField>,
}

impl FieldLine {
    pub(super) fn new(field: Entity<MessageField>) -> Self {
        Self { field }
    }
}

pub(super) struct Prepared {
    line: ShapedLine,
    scroll: Pixels,
    behind: Option<PaintQuad>,
    caret: Option<PaintQuad>,
}

impl Element for FieldLine {
    type RequestLayoutState = ();
    type PrepaintState = Prepared;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepared {
        let field = self.field.read(cx);
        let color = &Theme::of(cx).color;
        let draft = &field.draft;
        let style = window.text_style();
        let empty = draft.text().is_empty();
        let shown = if empty {
            field.placeholder.clone()
        } else {
            draft.text().to_owned().into()
        };
        let run = TextRun {
            len: shown.len(),
            font: style.font(),
            color: if empty { color.placeholder.into() } else { style.color },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match draft.marked() {
            Some(marked) => {
                let underline = UnderlineStyle {
                    color: Some(run.color),
                    thickness: px(1.),
                    wavy: false,
                };
                let part = |range: Range<usize>, underline| TextRun {
                    len: range.len(),
                    underline,
                    ..run.clone()
                };
                let mut parts = vec![
                    part(0..marked.start, None),
                    part(marked.clone(), Some(underline)),
                    part(marked.end..shown.len(), None),
                ];
                parts.retain(|part| part.len > 0);
                parts
            }
            None => vec![run],
        };
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window.text_system().shape_line(shown, font_size, &runs, None);

        let caret = line.x_for_index(draft.caret());
        let content = if empty { Pixels::ZERO } else { line.width() };
        let scroll = scroll_to_caret(field.scroll, caret, content, bounds.size.width);
        let x = |offset| bounds.left() + line.x_for_index(offset) - scroll;
        let selection = draft.selection();
        let (behind, caret) = if selection.is_empty() {
            let origin = point(x(selection.end), bounds.top());
            let caret = Bounds::new(origin, size(CARET_WIDTH, bounds.size.height));
            let focused = field.focus.is_focused(window) && window.is_window_active();
            (None, focused.then(|| fill(caret, color.accent)))
        } else {
            let selected = Bounds::from_corners(
                point(x(selection.start), bounds.top()),
                point(x(selection.end), bounds.bottom()),
            );
            (Some(fill(selected, color.accent_soft)), None)
        };
        Prepared {
            line,
            scroll,
            behind,
            caret,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepared: &mut Prepared,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.field.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.field.clone()), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(behind) = prepared.behind.take() {
                window.paint_quad(behind);
            }
            let origin = point(bounds.left() - prepared.scroll, bounds.top());
            let painted = prepared
                .line
                .paint(origin, window.line_height(), TextAlign::Left, None, window, cx);
            painted.expect("a shaped line paints");
            if let Some(caret) = prepared.caret.take() {
                window.paint_quad(caret);
            }
        });
        self.field.update(cx, |field, _| {
            field.scroll = prepared.scroll;
            field.drawn = Some(Drawn {
                line: prepared.line.clone(),
                bounds,
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_draft_scrolls_with_the_caret() {
        let scroll =
            |scroll: f32, caret: f32, content: f32| scroll_to_caret(px(scroll), px(caret), px(content), px(100.));
        assert_eq!(scroll(0., 40., 40.), px(0.));
        assert_eq!(scroll(0., 300., 300.), px(202.));
        // Moving left keeps the text still until the caret reaches the edge.
        assert_eq!(scroll(202., 250., 300.), px(202.));
        assert_eq!(scroll(202., 50., 300.), px(50.));
        // Deleting from the end pulls the text back.
        assert_eq!(scroll(202., 150., 150.), px(52.));
    }
}

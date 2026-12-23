// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The text of a one-line message field while it is typed, without any drawing.
//!
//! Input methods address text in UTF-16 units and keep an unfinished syllable as *marked* text that
//! they replace until it is done. Offsets inside this module are UTF-8; only the methods named
//! `utf16` and the ranges given by an input method are UTF-16.

use std::{mem, ops::Range};

use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub struct Draft {
    text: String,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    /// The input event being handled ended a composition, so an Enter in it belongs to the input
    /// method. macOS commits the syllable and then passes the same Enter on.
    composition_ended: bool,
    /// The message before this one is on its way. This one can be written, but not taken yet.
    pub held: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Start,
    End,
    To(usize),
}

impl Draft {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn is_reversed(&self) -> bool {
        self.reversed
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn caret(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// Inserts finished text over `range`, else over the marked text, else over the selection.
    /// Returns the message when the text is the Return key of a phone keyboard and it sends.
    pub fn insert(&mut self, range_utf16: Option<Range<usize>>, text: &str) -> Option<String> {
        if range_utf16.is_none() && matches!(text, "\n" | "\r") {
            // UIKit delivers Return as text. It must not replace the syllable it ends.
            return match self.marked.take() {
                Some(_) => None,
                None => self.enter(),
            };
        }
        let was_composing = self.marked.is_some();
        let inserted = self.replace(range_utf16, text);
        self.marked = None;
        self.selection = inserted.end..inserted.end;
        self.composition_ended = was_composing;
        None
    }

    /// Replaces the unfinished text. `selected_utf16` is relative to the start of `text`.
    pub fn mark(&mut self, range_utf16: Option<Range<usize>>, text: &str, selected_utf16: Option<Range<usize>>) {
        let inserted = self.replace(range_utf16, text);
        self.marked = (!inserted.is_empty()).then(|| inserted.clone());
        self.selection = match selected_utf16 {
            Some(selected) => {
                let start = to_utf16(&self.text, inserted.start);
                let selected = self.utf8_range(&(start + selected.start..start + selected.end));
                selected.start.min(inserted.end)..selected.end.min(inserted.end)
            }
            None => inserted.end..inserted.end,
        };
        self.composition_ended = false;
    }

    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.composition_ended = true;
        }
    }

    /// The key or input event is over: a later Enter is a new, deliberate one.
    pub fn end_input_event(&mut self) {
        self.composition_ended = false;
    }

    /// Enter was pressed. Takes the message out of the field, unless this Enter ends a composition.
    pub fn enter(&mut self) -> Option<String> {
        if mem::take(&mut self.composition_ended) || self.marked.is_some() {
            return None;
        }
        self.take_message()
    }

    /// Takes the whole message, an unfinished syllable included. Blank or held text stays in the field.
    pub fn take_message(&mut self) -> Option<String> {
        let message = self.text.trim();
        if self.held || message.is_empty() {
            return None;
        }
        let message = message.to_owned();
        *self = Self::default();
        Some(message)
    }

    /// Puts the words of an earlier message back, in front of what was written since.
    pub fn put_back(&mut self, words: &str) {
        let gap = if self.text.is_empty() { "" } else { " " };
        self.text.insert_str(0, &format!("{words}{gap}"));
        self.move_caret(Motion::End, false);
    }

    pub fn backspace(&mut self) {
        let range = if self.selection.is_empty() {
            self.boundary_before(self.selection.start)..self.selection.start
        } else {
            self.selection()
        };
        self.delete(range);
    }

    pub fn delete_forward(&mut self) {
        let range = if self.selection.is_empty() {
            self.selection.end..self.boundary_after(self.selection.end)
        } else {
            self.selection()
        };
        self.delete(range);
    }

    /// Moves the caret, or the free end of the selection when `extend` is set. This ends a
    /// composition and keeps its text.
    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        self.marked = None;
        self.composition_ended = false;
        let collapses = !extend && !self.selection.is_empty();
        let caret = self.caret();
        let target = match motion {
            Motion::Left if collapses => self.selection.start,
            Motion::Right if collapses => self.selection.end,
            Motion::Left => self.boundary_before(caret),
            Motion::Right => self.boundary_after(caret),
            Motion::Start => 0,
            Motion::End => self.text.len(),
            Motion::To(offset) => offset,
        };
        let anchor = match (extend, self.reversed) {
            (false, _) => target,
            (true, true) => self.selection.end,
            (true, false) => self.selection.start,
        };
        self.selection = anchor.min(target)..anchor.max(target);
        self.reversed = target < anchor;
    }

    pub fn select_all(&mut self) {
        self.move_caret(Motion::Start, false);
        self.move_caret(Motion::End, true);
    }

    /// The input method moved the selection; marked text stays marked.
    pub fn select_utf16(&mut self, range: Range<usize>) {
        self.selection = self.utf8_range(&range);
        self.reversed = false;
    }

    pub fn utf16_len(&self) -> usize {
        to_utf16(&self.text, self.text.len())
    }

    pub fn to_utf16_range(&self, range: &Range<usize>) -> Range<usize> {
        to_utf16(&self.text, range.start)..to_utf16(&self.text, range.end)
    }

    /// An offset inside a surrogate pair moves to the end of its character, one past the end of the
    /// text to that end.
    pub fn utf8_range(&self, range: &Range<usize>) -> Range<usize> {
        let start = from_utf16(&self.text, range.start);
        start..from_utf16(&self.text, range.end).max(start)
    }

    fn replace(&mut self, range_utf16: Option<Range<usize>>, text: &str) -> Range<usize> {
        let range = match range_utf16 {
            Some(range) => self.utf8_range(&range),
            None => self.marked().unwrap_or_else(|| self.selection()),
        };
        // One line only: pasted line breaks become spaces.
        let text = text.replace("\r\n", " ").replace(['\n', '\r'], " ");
        self.text.replace_range(range.clone(), &text);
        self.reversed = false;
        range.start..range.start + text.len()
    }

    fn delete(&mut self, range: Range<usize>) {
        self.text.replace_range(range.clone(), "");
        self.selection = range.start..range.start;
        self.reversed = false;
        self.composition_ended = false;
        self.marked = self.marked.take().and_then(|marked| {
            let after = |offset: usize| offset - range.end.min(offset).saturating_sub(range.start);
            let left = after(marked.start)..after(marked.end);
            (!left.is_empty()).then_some(left)
        });
    }

    fn boundary_before(&self, offset: usize) -> usize {
        self.text[..offset]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn boundary_after(&self, offset: usize) -> usize {
        self.text[offset..]
            .graphemes(true)
            .next()
            .map_or(offset, |grapheme| offset + grapheme.len())
    }
}

fn to_utf16(text: &str, offset: usize) -> usize {
    text[..offset].encode_utf16().count()
}

fn from_utf16(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= offset {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a two-set Korean input method marks and commits for 안녕하세요, jamo by jamo. A final
    /// consonant moves to the next syllable when a vowel follows it.
    fn compose_greeting(draft: &mut Draft) {
        let steps: [(&str, &[&str]); 5] = [
            ("", &["ㅇ", "아", "안"]),
            ("안", &["ㄴ", "녀", "녕"]),
            ("녕", &["ㅎ", "하", "핫"]),
            ("하", &["세", "셍"]),
            ("세", &["요"]),
        ];
        let mut done = String::new();
        for (committed, marked) in steps {
            if !committed.is_empty() {
                assert_eq!(draft.insert(None, committed), None);
                done.push_str(committed);
            }
            for syllable in marked {
                draft.mark(None, syllable, Some(1..1));
                assert_eq!(draft.text(), format!("{done}{syllable}"));
                assert_eq!(draft.marked(), Some(done.len()..done.len() + syllable.len()));
                assert_eq!(draft.caret(), draft.text().len());
            }
        }
    }

    #[test]
    fn composes_the_korean_greeting_jamo_by_jamo() {
        let mut draft = Draft::default();
        compose_greeting(&mut draft);
        assert_eq!(draft.text(), "안녕하세요");
        assert_eq!(draft.to_utf16_range(&draft.marked().unwrap()), 4..5);
    }

    #[test]
    fn enter_that_commits_a_syllable_sends_nothing_and_the_next_sends_once() {
        // macOS: the input method commits, then hands on the same Enter.
        let mut draft = Draft::default();
        compose_greeting(&mut draft);
        assert_eq!(draft.insert(None, "요"), None);
        assert_eq!(draft.enter(), None);
        draft.end_input_event();
        assert_eq!(draft.text(), "안녕하세요");
        assert_eq!(draft.enter().as_deref(), Some("안녕하세요"));
        assert_eq!(draft.enter(), None);
    }

    #[test]
    fn enter_seen_before_the_commit_sends_nothing() {
        // Browsers: Enter arrives while the text is still marked, the commit follows, and then the
        // line break of the same press.
        let mut draft = Draft::default();
        compose_greeting(&mut draft);
        assert_eq!(draft.enter(), None);
        assert_eq!(draft.insert(None, "요"), None);
        draft.unmark();
        assert_eq!(draft.enter(), None);
        draft.end_input_event();
        assert_eq!(draft.enter().as_deref(), Some("안녕하세요"));
    }

    #[test]
    fn return_typed_as_text_follows_the_same_rule() {
        // UIKit: Return is inserted text, with or without an unmark before it.
        let mut draft = Draft::default();
        compose_greeting(&mut draft);
        assert_eq!(draft.insert(None, "\n"), None);
        assert_eq!(draft.text(), "안녕하세요");
        assert_eq!(draft.insert(None, "\n").as_deref(), Some("안녕하세요"));

        compose_greeting(&mut draft);
        draft.unmark();
        assert_eq!(draft.insert(None, "\n"), None);
        assert_eq!(draft.insert(None, "\n").as_deref(), Some("안녕하세요"));
    }

    #[test]
    fn enter_after_a_word_committed_by_a_space_sends() {
        let mut draft = Draft::default();
        draft.mark(None, "네", None);
        draft.insert(None, "네");
        draft.insert(None, " ");
        assert_eq!(draft.enter().as_deref(), Some("네"));
    }

    #[test]
    fn backspace_inside_a_composition_keeps_the_rest_marked() {
        let mut draft = Draft::default();
        draft.insert(None, "가");
        // The input method takes the last jamo off the syllable.
        draft.mark(None, "한", None);
        draft.mark(None, "하", None);
        assert_eq!((draft.text(), draft.marked()), ("가하", Some(3..6)));
        // A browser also reports the key, and then the text that is left.
        draft.mark(None, "하나", None);
        draft.backspace();
        assert_eq!((draft.text(), draft.marked()), ("가하", Some(3..6)));
        draft.mark(None, "하", None);
        assert_eq!((draft.text(), draft.caret()), ("가하", 6));
        draft.mark(None, "", None);
        assert_eq!((draft.text(), draft.marked()), ("가", None));
    }

    #[test]
    fn backspace_and_caret_step_over_whole_characters() {
        let mut draft = Draft::default();
        draft.insert(None, "a👩‍💻한");
        draft.move_caret(Motion::Left, false);
        draft.backspace();
        assert_eq!((draft.text(), draft.caret()), ("a한", 1));
        draft.move_caret(Motion::Right, true);
        assert_eq!(draft.selection(), 1..4);
        draft.backspace();
        draft.backspace();
        draft.backspace();
        assert_eq!((draft.text(), draft.caret()), ("", 0));
    }

    #[test]
    fn selection_extends_from_its_fixed_end() {
        let mut draft = Draft::default();
        draft.insert(None, "abcd");
        draft.move_caret(Motion::To(2), false);
        draft.move_caret(Motion::Left, true);
        assert_eq!((draft.selection(), draft.caret()), (1..2, 1));
        draft.move_caret(Motion::End, true);
        assert_eq!((draft.selection(), draft.caret()), (2..4, 4));
        draft.move_caret(Motion::Left, false);
        assert_eq!(draft.selection(), 2..2);
    }

    #[test]
    fn maps_ranges_between_utf16_and_utf8() {
        let mut draft = Draft::default();
        draft.insert(None, "e🙂한");
        assert_eq!(draft.utf16_len(), 4);
        assert_eq!(draft.utf8_range(&(1..3)), 1..5);
        assert_eq!(draft.to_utf16_range(&(5..8)), 3..4);
        // Inside the surrogate pair, and past the end.
        assert_eq!(draft.utf8_range(&(2..99)), 5..8);
        draft.mark(Some(1..3), "é🙂", Some(1..3));
        assert_eq!(draft.text(), "eé🙂한");
        assert_eq!(draft.marked(), Some(1..7));
        assert_eq!(draft.selection(), 3..7);
    }

    #[test]
    fn pasted_lines_become_one_line() {
        let mut draft = Draft::default();
        draft.insert(None, "one\r\ntwo\nthree");
        assert_eq!(draft.text(), "one two three");
    }
}

//! Windows line endings in egui's text field. The field counts `\r\n` as two
//! characters, so End, a click past the text or an arrow key can leave its
//! caret between them, where typing or deleting would split the line ending.
//! Here the pair is one character: carets sit before or after it, and every
//! edit of the field goes through [`Paired`].

use std::{any::TypeId, borrow::Cow, ops::Range};

use eframe::egui::{
    os::OperatingSystem,
    text::{CCursor, CCursorRange, CharIndex},
    Event, Galley, Key, Modifiers, TextBuffer,
};

use crate::notes::{lines, markdown::commands::byte_at};

/// Whether `\r\n` starts at char `at`.
fn starts(text: &str, at: usize) -> bool {
    let mut chars = text.chars().skip(at);
    chars.next() == Some('\r') && chars.next() == Some('\n')
}

/// Char position `at`, moved before a `\r\n` it would split.
fn outside(text: &str, at: usize) -> usize {
    match at.checked_sub(1) {
        Some(before) if starts(text, before) => before,
        _ => at,
    }
}

fn cursor_outside(text: &str, cursor: CCursor) -> CCursor {
    CCursor { index: CharIndex(outside(text, cursor.index.0)), ..cursor }
}

/// The selection with neither end inside a `\r\n`.
pub(super) fn range_outside(text: &str, range: &Range<usize>) -> Range<usize> {
    outside(text, range.start)..outside(text, range.end)
}

/// The field's selection with neither end inside a `\r\n`.
pub(super) fn cursors_outside(text: &str, cursors: CCursorRange) -> CCursorRange {
    CCursorRange {
        primary: cursor_outside(text, cursors.primary),
        secondary: cursor_outside(text, cursors.secondary),
        ..cursors
    }
}

/// Whether a key press moves the caret one character, and if so, whether to
/// the right.
pub(super) fn char_move(event: &Event, os: OperatingSystem) -> Option<bool> {
    let Event::Key { key, pressed: true, modifiers: m, .. } = event else { return None };
    match key {
        Key::ArrowLeft | Key::ArrowRight if !(m.alt || m.ctrl || m.command || m.mac_cmd) => Some(*key == Key::ArrowRight),
        Key::B | Key::F if os == OperatingSystem::Mac && m.ctrl && !m.shift => Some(*key == Key::F),
        _ => None,
    }
}

/// Whether a key press moves the caret to the end of its row.
fn row_end(event: &Event, os: OperatingSystem) -> bool {
    let Event::Key { key, pressed: true, modifiers: m, .. } = event else { return false };
    match key {
        Key::End => !m.ctrl,
        Key::ArrowRight => m.mac_cmd && !m.alt && !m.ctrl,
        Key::E => os == OperatingSystem::Mac && m.ctrl && !m.shift,
        _ => false,
    }
}

/// The first event that has to wait for the next frame, when the caret is
/// known to be outside any line ending. That is a one-character move after
/// something else that moves the caret or edits (`edited`: something did
/// before `events`), which [`cross`] can't help. It is also a deletion or
/// copy after a key for the end of the row, which can select just the `\r`.
pub(super) fn stranded(events: &[Event], mut edited: bool, os: OperatingSystem) -> Option<usize> {
    let mut ended = false;
    events.iter().position(|event| {
        let takes = matches!(event, Event::Cut | Event::Copy | Event::Key { key: Key::Backspace | Key::Delete, pressed: true, .. });
        if takes && ended {
            return true;
        }
        ended |= row_end(event, os);
        let step = char_move(event, os).is_some();
        edited |= !step && super::may_change_text_or_selection(event);
        step && edited
    })
}

/// Press a key that steps onto a `\r\n` twice, so the caret crosses all of
/// it. Follows moves from `cursors` up to the first event that does more.
/// With `redo`, a key for the end of the row that the caret is already at is
/// dropped: egui would see the caret move, and end what can be redone.
pub(super) fn cross(events: &mut Vec<Event>, text: &str, cursors: CCursorRange, redo: bool, os: OperatingSystem) {
    let (mut caret, mut anchor) = (cursors.primary.index.0, cursors.secondary.index.0);
    let mut i = 0;
    while i < events.len() {
        let event = events[i].clone();
        let modifiers = match event {
            Event::Key { modifiers, .. } => modifiers,
            _ => Modifiers::NONE,
        };
        if let Some(right) = char_move(&event, os) {
            if modifiers.is_none() && caret != anchor {
                // Only drops the selection.
                caret = if right { caret.max(anchor) } else { caret.min(anchor) };
            } else {
                let pair = if right { starts(text, caret) } else { caret.checked_sub(2).is_some_and(|at| starts(text, at)) };
                if pair {
                    events.insert(i, event);
                    i += 1;
                }
                let by = 1 + usize::from(pair);
                caret = if right { caret + by } else { caret.saturating_sub(by) };
            }
            if !modifiers.shift {
                anchor = caret;
            }
        } else if redo && caret == anchor && starts(text, caret) && row_end(&event, os) {
            events.remove(i);
            continue;
        } else if super::may_change_text_or_selection(&event) {
            return;
        }
        i += 1;
    }
}

/// Text for egui's field to edit that never splits a `\r\n`: typing at the
/// end of a line goes before it, and Backspace and Delete take all of it.
/// Line breaks typed or pasted become the kind the text uses.
pub(super) struct Paired<'a> {
    text: &'a mut String,
    /// For new line breaks in text that has none.
    newline: Option<&'static str>,
}

impl<'a> Paired<'a> {
    pub(super) fn new(text: &'a mut String, newline: Option<&'static str>) -> Self {
        Self { text, newline }
    }
}

impl TextBuffer for Paired<'_> {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        self.text
    }

    fn insert_text(&mut self, text: &str, at: CharIndex) -> usize {
        self.text.insert_text(text, at)
    }

    fn delete_char_range(&mut self, range: Range<CharIndex>) {
        self.text.delete_char_range(range);
    }

    fn replace_with(&mut self, text: &str) {
        self.text.replace_with(text);
    }

    fn insert_text_at(&mut self, cursor: &mut CCursor, text: &str, char_limit: usize) {
        *cursor = cursor_outside(self.text, *cursor);
        let newline = lines::newline_at(self.text, byte_at(self.text, cursor.index.0)).or(self.newline);
        let text = newline.map_or(Cow::Borrowed(text), |newline| lines::with_newlines(text, newline));
        self.text.insert_text_at(cursor, &text, char_limit);
    }

    fn delete_selected_ccursor_range(&mut self, [min, max]: [CCursor; 2]) -> CCursor {
        let ends = [cursor_outside(self.text, min), cursor_outside(self.text, max)];
        self.text.delete_selected_ccursor_range(ends)
    }

    fn delete_previous_char(&mut self, cursor: CCursor) -> CCursor {
        let max = cursor_outside(self.text, cursor);
        let pair = max.index.0.checked_sub(2).is_some_and(|at| starts(self.text, at));
        self.text.delete_selected_ccursor_range([max - (1 + usize::from(pair)), max])
    }

    fn delete_next_char(&mut self, cursor: CCursor) -> CCursor {
        let min = cursor_outside(self.text, cursor);
        let pair = starts(self.text, min.index.0);
        self.text.delete_selected_ccursor_range([min, min + (1 + usize::from(pair))])
    }

    fn delete_previous_word(&mut self, cursor: CCursor) -> CCursor {
        let max = cursor_outside(self.text, cursor);
        self.text.delete_previous_word(max)
    }

    fn delete_next_word(&mut self, cursor: CCursor) -> CCursor {
        let min = cursor_outside(self.text, cursor);
        self.text.delete_next_word(min)
    }

    fn delete_paragraph_before_cursor(&mut self, galley: &Galley, cursors: &CCursorRange) -> CCursor {
        let [min, max] = cursors_outside(self.text, *cursors).sorted_cursors();
        let min = galley.cursor_begin_of_paragraph(&min);
        if min == max {
            self.delete_previous_char(min)
        } else {
            self.delete_selected_ccursor_range([min, max])
        }
    }

    fn delete_paragraph_after_cursor(&mut self, galley: &Galley, cursors: &CCursorRange) -> CCursor {
        let [min, max] = cursors_outside(self.text, *cursors).sorted_cursors();
        let max = cursor_outside(self.text, galley.cursor_end_of_paragraph(&max));
        if min == max {
            self.delete_next_char(min)
        } else {
            self.delete_selected_ccursor_range([min, max])
        }
    }

    fn type_id(&self) -> TypeId {
        TypeId::of::<Paired<'static>>()
    }
}

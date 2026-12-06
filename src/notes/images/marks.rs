//! Places in the open note that must survive edits made while a file is
//! still being copied: where it was dropped, and which image a found file
//! is for. A mark is a byte offset that follows every change to the text.
//!
//! Marks exist only while copies run, so the cost is nil otherwise: with
//! marks, each change is compared with the text they refer to (common
//! prefix and suffix), and known multi-part edits (a move rewriting
//! links) are followed exactly.

use std::sync::atomic::{AtomicU64, Ordering};

use super::links::Edit;

/// Mark ids are unique for the whole run, so a file finishing for a note
/// that was closed can never release a mark of the note open now.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Which way a mark goes when text is inserted exactly at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gravity {
    /// Stays before the new text: where a drop goes in, so typing that
    /// continues there ends up after the picture.
    Before,
    /// Moves on with the text that starts at it: the start of an image.
    After,
}

#[derive(Debug)]
struct Mark {
    id: u64,
    at: usize,
    gravity: Gravity,
    /// The text at the mark was deleted or replaced.
    lost: bool,
    /// Files still to arrive for it; it goes away when none are left.
    waiting: usize,
}

#[derive(Debug, Default)]
pub struct Marks {
    marks: Vec<Mark>,
    /// The text the offsets refer to (kept only while there are marks).
    text: String,
}

impl Marks {
    /// A new mark at byte `at` of `text`, for `waiting` files.
    pub fn add(&mut self, text: &str, at: usize, gravity: Gravity, waiting: usize) -> u64 {
        self.follow(text);
        if self.marks.is_empty() {
            self.text = text.to_owned();
        }
        let mut at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.marks.push(Mark { id, at, gravity, lost: false, waiting: waiting.max(1) });
        id
    }

    /// Where the mark is in the text last followed, and whether the text
    /// there is gone.
    pub fn get(&self, id: u64) -> Option<(usize, bool)> {
        self.marks.iter().find(|m| m.id == id).map(|m| (m.at, m.lost))
    }

    /// Move a mark (the next file of a drop goes after the one inserted).
    pub fn set(&mut self, id: u64, at: usize) {
        if let Some(m) = self.marks.iter_mut().find(|m| m.id == id) {
            m.at = at.min(self.text.len());
        }
    }

    /// One file for the mark arrived (or failed); the mark goes with the last.
    pub fn release(&mut self, id: u64) {
        if let Some(i) = self.marks.iter().position(|m| m.id == id) {
            self.marks[i].waiting -= 1;
            if self.marks[i].waiting == 0 {
                self.marks.swap_remove(i);
            }
        }
        if self.marks.is_empty() {
            self.text = String::new();
        }
    }

    /// The text changed to `text` in one place (typing, a paste, undo, an
    /// edit the editor made): move the marks with it.
    pub fn follow(&mut self, text: &str) {
        if self.marks.is_empty() || self.text == text {
            return;
        }
        let (old, new) = (self.text.as_bytes(), text.as_bytes());
        let mut start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        while !text.is_char_boundary(start) || !self.text.is_char_boundary(start) {
            start -= 1;
        }
        let room = old.len().min(new.len()) - start;
        let mut tail = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        while !self.text.is_char_boundary(old.len() - tail) || !text.is_char_boundary(new.len() - tail) {
            tail -= 1;
        }
        let edit = Edit { range: start..old.len() - tail, text: text[start..new.len() - tail].to_owned() };
        self.shift(&[edit]);
        self.text = text.to_owned();
    }

    /// `edits` (sorted, not overlapping, on the text last followed) made
    /// `text`: move the marks exactly.
    pub fn follow_edits(&mut self, edits: &[Edit], text: &str) {
        if self.marks.is_empty() {
            return;
        }
        self.shift(edits);
        self.text = text.to_owned();
    }

    fn shift(&mut self, edits: &[Edit]) {
        for m in &mut self.marks {
            let mut delta: isize = 0;
            for e in edits {
                let (start, end) = (e.range.start, e.range.end);
                let inserted_here = start == end && m.at == start;
                if m.at < start || (inserted_here && m.gravity == Gravity::Before) {
                    break;
                }
                if m.at < end {
                    // Inside text that was deleted or replaced.
                    m.lost = true;
                    m.at = start;
                    break;
                }
                delta += e.text.len() as isize - (end - start) as isize;
            }
            m.at = m.at.saturating_add_signed(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_follow_typing_before_after_and_at_them() {
        let mut marks = Marks::default();
        let mut text = String::from("Cells divide. Mitosis");
        let drop = marks.add(&text, 13, Gravity::Before, 2);
        let image = marks.add(&text, 14, Gravity::After, 1);
        // Typing at the drop point stays after it; the image moves along.
        text.insert_str(13, " Fast");
        marks.follow(&text);
        assert_eq!(marks.get(drop), Some((13, false)));
        assert_eq!(marks.get(image), Some((19, false)));
        // Typing before both shifts both, by bytes.
        text.insert_str(0, "é ");
        marks.follow(&text);
        assert_eq!(marks.get(drop), Some((16, false)));
        assert_eq!(marks.get(image), Some((22, false)));
        // Deleting the text that starts at the image loses it.
        text.replace_range(22.., "");
        marks.follow(&text);
        assert_eq!(marks.get(image), Some((22, true)));
        // Marks go away once their files arrived.
        marks.release(image);
        marks.release(drop);
        assert!(!marks.marks.is_empty());
        marks.release(drop);
        assert!(marks.marks.is_empty() && marks.text.is_empty());
    }

    #[test]
    fn several_edits_at_once_move_marks_exactly() {
        let mut marks = Marks::default();
        let text = "![a](x.png) and ![b](y.png)";
        let second = marks.add(text, 16, Gravity::After, 1);
        // A move rewrote both links: the image between them is still found.
        let edits = [Edit { range: 5..10, text: "../x.png".into() }, Edit { range: 21..26, text: "../y.png".into() }];
        let moved = super::super::links::apply(text, &edits);
        marks.follow_edits(&edits, &moved);
        assert_eq!(marks.get(second), Some((19, false)));
        assert!(moved[19..].starts_with("![b](../y.png)"));
    }

    #[test]
    fn following_never_splits_a_character() {
        let mut marks = Marks::default();
        let mark = marks.add("aé b", 4, Gravity::After, 1);
        // "é" and "è" share their first byte: the change starts before it.
        marks.follow("aè b");
        assert_eq!(marks.get(mark), Some((4, false)));
        marks.follow("aè");
        assert_eq!(marks.get(mark), Some((3, true)));
    }
}

//! Places in the open note that must survive edits made while a file is
//! still being copied: where it was dropped (a point), and the link of the
//! image a found file is for (a span). Marks follow every change to the
//! text, by byte offsets.
//!
//! A span is lost as soon as an edit touches it, so a relink never writes
//! over a link the user (or another relink) changed meanwhile. The one
//! exception is a rewrite that keeps a link pointing at the same file
//! after a move (`follow_rewrite`).
//!
//! Marks exist only while copies run, so the cost is nil otherwise: with
//! marks, each change is compared with the text they refer to (common
//! prefix and suffix), and edits the editor knows exactly (a replace-all,
//! a move's rewrite) are followed as they are.

use std::ops::Range;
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
    /// The end of a span; `at` for a point.
    end: usize,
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
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// A new mark at byte `at` of `text`, for `waiting` files.
    pub fn add(&mut self, text: &str, at: usize, gravity: Gravity, waiting: usize) -> u64 {
        self.add_mark(text, at..at, gravity, waiting)
    }

    /// A new mark on the bytes `span` of `text`, for one file. Text typed
    /// right before it moves it along.
    pub fn add_span(&mut self, text: &str, span: Range<usize>) -> u64 {
        self.add_mark(text, span, Gravity::After, 1)
    }

    fn add_mark(&mut self, text: &str, span: Range<usize>, gravity: Gravity, waiting: usize) -> u64 {
        self.follow(text);
        if self.marks.is_empty() {
            self.text = text.to_owned();
        }
        let boundary = |mut i: usize| {
            i = i.min(text.len());
            while !text.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        let (at, end) = (boundary(span.start), boundary(span.end));
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.marks.push(Mark { id, at, end: end.max(at), gravity, lost: false, waiting: waiting.max(1) });
        id
    }

    /// Where the mark starts in the text last followed, and whether the
    /// text there is gone (or, for a span, was changed).
    pub fn get(&self, id: u64) -> Option<(usize, bool)> {
        self.span(id).map(|(span, lost)| (span.start, lost))
    }

    /// The bytes a mark covers in the text last followed, and whether it
    /// is lost.
    pub fn span(&self, id: u64) -> Option<(Range<usize>, bool)> {
        self.marks.iter().find(|m| m.id == id).map(|m| (m.at..m.end, m.lost))
    }

    /// The live spans over exactly `span` of `text` (requests for the same
    /// image).
    pub fn spans_over(&mut self, text: &str, span: &Range<usize>) -> Vec<u64> {
        self.follow(text);
        self.marks.iter().filter(|m| !m.lost && m.end > m.at && m.at == span.start && m.end == span.end).map(|m| m.id).collect()
    }

    /// Move a mark to a point (the next file of a drop goes after the one
    /// inserted).
    pub fn set(&mut self, id: u64, at: usize) {
        if let Some(m) = self.marks.iter_mut().find(|m| m.id == id) {
            m.at = at.min(self.text.len());
            m.end = m.at;
        }
    }

    /// Keep the mark for one more.
    pub fn hold(&mut self, id: u64) {
        if let Some(m) = self.marks.iter_mut().find(|m| m.id == id) {
            m.waiting += 1;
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
        self.follow_change(text, None);
    }

    /// As `follow`, for a change that left the caret at byte `caret` of
    /// `text`. Typing in a run of the same letters could have happened at
    /// any of them; the caret tells which.
    pub fn follow_near(&mut self, text: &str, caret: usize) {
        self.follow_change(text, Some(caret));
    }

    fn follow_change(&mut self, text: &str, caret: Option<usize>) {
        if self.marks.is_empty() || self.text == text {
            return;
        }
        let edit = inferred_edit(&self.text, text, caret);
        self.shift(&[edit], false);
        self.text = text.to_owned();
    }

    /// The user's `edits` (sorted, not overlapping, on the text last
    /// followed) made `text`: move the marks exactly, as edits apart.
    pub fn follow_edits(&mut self, edits: &[Edit], text: &str) {
        if !self.marks.is_empty() {
            self.shift(edits, false);
            self.text = text.to_owned();
        }
    }

    /// Like `follow_edits`, for a rewrite that keeps each link naming the
    /// same file: a span the rewrite changed inside stays, and grows or
    /// shrinks with it.
    pub fn follow_rewrite(&mut self, edits: &[Edit], text: &str) {
        if !self.marks.is_empty() {
            self.shift(edits, true);
            self.text = text.to_owned();
        }
    }

    fn shift(&mut self, edits: &[Edit], rewrite: bool) {
        for m in &mut self.marks {
            // How much the text before the mark, and inside it, grew.
            let (mut before, mut inside) = (0isize, 0isize);
            for e in edits {
                let (start, end) = (e.range.start, e.range.end);
                let delta = e.text.len() as isize - (end - start) as isize;
                if m.at == m.end {
                    let inserted_here = start == end && m.at == start;
                    if m.at < start || (inserted_here && m.gravity == Gravity::Before) {
                        break;
                    }
                    if m.at < end {
                        // Inside text that was deleted or replaced.
                        m.lost = true;
                        (m.at, m.end) = (start, start);
                        break;
                    }
                    before += delta;
                } else if end <= m.at {
                    before += delta;
                } else if start >= m.end {
                    break;
                } else if rewrite && start >= m.at && end <= m.end {
                    inside += delta;
                } else {
                    // The span itself was edited: it now marks where it began.
                    m.lost = true;
                    m.at = m.at.min(start);
                    m.end = m.at;
                    inside = 0;
                    break;
                }
            }
            m.at = m.at.saturating_add_signed(before);
            m.end = m.end.saturating_add_signed(before + inside);
        }
    }
}

/// The one edit that made `new` from `old`: what lies between their
/// common start and end. An insertion or a deletion inside a run of the
/// same text fits several places; with `caret` (where the caret was left,
/// in `new`), the place at it is taken.
fn inferred_edit(old: &str, new: &str, caret: Option<usize>) -> Edit {
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let mut start = o.iter().zip(n).take_while(|(a, b)| a == b).count();
    while !new.is_char_boundary(start) || !old.is_char_boundary(start) {
        start -= 1;
    }
    let room = o.len().min(n.len()) - start;
    let mut tail = o.iter().rev().zip(n.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(o.len() - tail) || !new.is_char_boundary(n.len() - tail) {
        tail -= 1;
    }
    let (removed, inserted) = (o.len() - tail - start, n.len() - tail - start);
    if let Some(caret) = caret.filter(|_| removed == 0 || inserted == 0) {
        // The same bytes inserted (or deleted) anywhere from `lo` to `start`
        // give the same text.
        let same_end = o.iter().rev().zip(n.iter().rev()).take_while(|(a, b)| a == b).count();
        let lo = o.len().min(n.len()).saturating_sub(same_end);
        // Typing leaves the caret after what it inserted, deleting where
        // the text was.
        let want = if removed == 0 { caret.saturating_sub(inserted) } else { caret };
        let fits = |s: usize| {
            old.is_char_boundary(s) && new.is_char_boundary(s) && old.is_char_boundary(s + removed) && new.is_char_boundary(s + inserted)
        };
        if lo <= start {
            let mut s = want.clamp(lo, start);
            while s > lo && !fits(s) {
                s -= 1;
            }
            if fits(s) {
                (start, tail) = (s, o.len() - s - removed);
            }
        }
    }
    Edit { range: start..o.len() - tail, text: new[start..n.len() - tail].to_owned() }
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
    fn typing_in_a_run_of_the_same_letters_goes_where_the_caret_says() {
        // A drop between the second and third `a`.
        let mut m = Marks::default();
        let drop = m.add("aaaa", 2, Gravity::Before, 1);
        // An `a` typed at the start: the caret is left after it.
        m.follow_near("aaaaa", 1);
        assert_eq!(m.get(drop), Some((3, false)));
        // Deleted again from the start (the caret stays there).
        m.follow_near("aaaa", 0);
        assert_eq!(m.get(drop), Some((2, false)));
        // Typed at the drop point itself: the picture stays before it.
        m.follow_near("aaaaa", 3);
        assert_eq!(m.get(drop), Some((2, false)));
        // Typed after it.
        m.follow_near("aaaaaa", 5);
        assert_eq!(m.get(drop), Some((2, false)));
        // Several letters at once in a run of accented ones.
        let mut m = Marks::default();
        let drop = m.add("\u{e9}\u{e9}\u{e9}", 4, Gravity::Before, 1);
        m.follow_near("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}", 4);
        assert_eq!(m.get(drop), Some((8, false)));
        // A caret that can't have made the change still finds one that could.
        m.follow_near("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}x", 1);
        assert_eq!(m.get(drop), Some((8, false)));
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
    fn a_span_is_lost_when_anything_inside_it_changes_except_a_rewrite() {
        let mut marks = Marks::default();
        let text = "![a](gone.png)\n![a](other.png)\n";
        // Deleting the first line: the second shares its start, but the
        // link of the first was still changed, so it isn't taken for it.
        let first = marks.add_span(text, 5..13);
        marks.follow("![a](other.png)\n");
        assert_eq!(marks.span(first), Some((5..5, true)));
        // Replacing text on both sides of a link, apart, keeps it.
        let text = "foo![i](i.png)foo";
        let link = marks.add_span(text, 8..13);
        let edits = [Edit { range: 0..3, text: "barbaz".into() }, Edit { range: 14..17, text: "bar".into() }];
        marks.follow_edits(&edits, &super::super::links::apply(text, &edits));
        assert_eq!(marks.span(link), Some((11..16, false)));
        // A rewrite inside it keeps it; the same edit by the user doesn't.
        let text = "barbaz![i](i.png)bar";
        let edit = [Edit { range: 11..16, text: "../i.png".into() }];
        let moved = super::super::links::apply(text, &edit);
        marks.follow_rewrite(&edit, &moved);
        assert_eq!(marks.span(link), Some((11..19, false)));
        let typed = moved.replace("../i.png", "mine.png");
        marks.follow(&typed);
        assert_eq!(marks.span(link).map(|(_, lost)| lost), Some(true));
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

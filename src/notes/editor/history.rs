//! Undo by the parts of the text that changed, for formatted editing and for
//! Vim mode in the source editor. `S` is what the editor restores of its
//! selection.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditKind {
    Typing,
    Deleting,
    Other,
}

/// One undo step: bytes `at..at + removed.len()` of the earlier text became
/// `inserted`.
struct Step<S> {
    at: usize,
    removed: String,
    inserted: String,
    before: S,
    after: S,
    kind: EditKind,
    time: f64,
}

/// Whether the next change recorded becomes part of the last step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Join {
    /// Typing that goes on from the last change does.
    #[default]
    Auto,
    /// So does the first typing after the selection it replaces was deleted.
    Typing,
    /// Several edits make one step: the first of them is still to come.
    First,
    /// Everything does, until the edits are done.
    Rest,
}

/// What an editor restores of its selection.
pub(super) trait Selection: Clone + PartialEq {
    /// Whether both are in one field.
    fn same_field(&self, other: &Self) -> bool;
}

/// The source editor has only the one.
impl Selection for Range<usize> {
    fn same_field(&self, _: &Self) -> bool {
        true
    }
}

pub(super) struct History<S> {
    undo: Vec<Step<S>>,
    redo: Vec<Step<S>>,
    pub join: Join,
}

impl<S> Default for History<S> {
    fn default() -> Self {
        Self { undo: Vec::new(), redo: Vec::new(), join: Join::Auto }
    }
}

const MAX_STEPS: usize = 500;
const MAX_STEP_BYTES: usize = 8 << 20;

/// The changed part of `old` → `new`, on character boundaries.
pub(super) fn splice(old: &str, new: &str) -> (usize, String, String) {
    let mut p = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(p) || !new.is_char_boundary(p) {
        p -= 1;
    }
    let room = old.len().min(new.len()) - p;
    let mut s = old.bytes().rev().zip(new.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - s) || !new.is_char_boundary(new.len() - s) {
        s -= 1;
    }
    (p, old[p..old.len() - s].to_owned(), new[p..new.len() - s].to_owned())
}

impl<S: Selection> History<S> {
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The selection the next step to redo was made from.
    pub fn redoes_from(&self) -> Option<S> {
        self.redo.last().map(|s| s.before.clone())
    }

    /// How many steps can be undone.
    #[cfg(test)]
    pub fn steps(&self) -> usize {
        self.undo.len()
    }

    /// The step undone last can't be redone.
    pub fn forget_undone(&mut self) {
        self.redo.pop();
    }

    /// Whether the edits recorded now make one step.
    pub fn grouped(&self) -> bool {
        matches!(self.join, Join::First | Join::Rest)
    }

    /// Make the edits from now on one step, or stop doing so.
    pub fn group(&mut self, on: bool) {
        self.join = if on { Join::First } else { Join::Auto };
    }

    /// An open group goes on with a step of its own after an undo or redo.
    fn stepped(&mut self) {
        if self.join == Join::Rest {
            self.join = Join::First;
        }
    }

    /// Record `old` → `new`. Typing in one field within a second of the last
    /// keystroke joins the previous step, as in a word processor.
    pub fn record(&mut self, old: &str, new: &str, before: S, after: S, kind: EditKind, time: f64) {
        let (at, removed, inserted) = splice(old, new);
        self.redo.clear();
        let join = self.join;
        self.join = match join {
            Join::First | Join::Rest => Join::Rest,
            Join::Auto | Join::Typing => Join::Auto,
        };
        if let Some(last) = self.undo.last_mut() {
            // Only what was typed changes, however much it replaced.
            let within = at >= last.at && at + removed.len() <= last.at + last.inserted.len();
            let small = last.inserted.len() < 4096 && (within || last.removed.len() < 4096);
            let goes_on = kind != EditKind::Other && last.kind == kind && last.after == before;
            let joins = match join {
                Join::Auto => goes_on && small && time - last.time < 1.0,
                // An input method moved the caret in text not yet written.
                Join::Typing => kind == EditKind::Typing && last.kind == kind && last.after.same_field(&before),
                Join::First => false,
                Join::Rest => true,
            };
            if joins {
                // `last` took T0 to `old`; this takes `old` to `new`.
                let lo = last.at.min(at);
                let hi = (last.at + last.inserted.len()).max(at + removed.len());
                let (Some(head), Some(tail)) =
                    (old.get(lo..last.at), old.get(last.at + last.inserted.len()..hi))
                else {
                    self.clear();
                    return;
                };
                let Some(now) = new.get(lo..hi + inserted.len() - removed.len()) else {
                    self.clear();
                    return;
                };
                if !(head.is_empty() && tail.is_empty()) {
                    last.removed = format!("{head}{}{tail}", last.removed);
                }
                last.inserted = now.to_owned();
                last.at = lo;
                last.after = after;
                last.time = time;
                return;
            }
        }
        self.undo.push(Step { at, removed, inserted, before, after, kind, time });
        let mut bytes: usize = self.undo.iter().map(|s| s.removed.len() + s.inserted.len()).sum();
        while self.undo.len() > MAX_STEPS || (bytes > MAX_STEP_BYTES && self.undo.len() > 1) {
            let first = self.undo.remove(0);
            bytes -= first.removed.len() + first.inserted.len();
        }
    }

    /// Undo the last step in `text`; the caret it restores.
    pub fn undo(&mut self, text: &mut String) -> Option<S> {
        self.stepped();
        let step = self.undo.pop()?;
        let end = step.at + step.inserted.len();
        if text.get(step.at..end) != Some(step.inserted.as_str()) {
            // The text changed under the history: it no longer applies.
            self.clear();
            return None;
        }
        text.replace_range(step.at..end, &step.removed);
        let sel = step.before.clone();
        self.redo.push(step);
        Some(sel)
    }

    pub fn redo(&mut self, text: &mut String) -> Option<S> {
        self.stepped();
        let step = self.redo.pop()?;
        let end = step.at + step.removed.len();
        if text.get(step.at..end) != Some(step.removed.as_str()) {
            self.clear();
            return None;
        }
        text.replace_range(step.at..end, &step.inserted);
        let sel = step.after.clone();
        self.undo.push(step);
        Some(sel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(i: usize) -> Range<usize> {
        i..i
    }

    #[test]
    fn undo_steps_join_typing_and_survive_bad_input() {
        let (byte, removed, inserted) = splice("aé b", "aé xb");
        assert_eq!((byte, removed.as_str(), inserted.as_str()), (4, "", "x"));
        let mut history = History::default();
        history.record("ab", "axb", at(1), at(2), EditKind::Typing, 0.0);
        history.record("axb", "axyb", at(2), at(3), EditKind::Typing, 0.5);
        assert_eq!(history.undo.len(), 1, "typing within a second is one step");
        let mut text = "axyb".to_owned();
        assert_eq!(history.undo(&mut text), Some(at(1)));
        assert_eq!(text, "ab");
        // A text the history doesn't match is left alone, and the history
        // that no longer fits it is dropped.
        history.record("ab", "abc", at(2), at(3), EditKind::Other, 5.0);
        let mut other = "zzz".to_owned();
        assert_eq!(history.undo(&mut other), None);
        assert_eq!(other, "zzz");
        assert!(!history.can_undo() && !history.can_redo());
    }

    #[test]
    fn a_group_is_one_step() {
        let mut history = History::default();
        history.record("", "a", at(0), at(1), EditKind::Typing, 0.0);
        history.group(true);
        history.record("a", "ab", at(1), at(2), EditKind::Typing, 0.1);
        history.record("ab", "b", at(2), at(0), EditKind::Other, 0.2);
        history.group(false);
        history.group(true);
        history.record("b", "bc", at(0), at(2), EditKind::Typing, 0.3);
        history.group(false);
        let mut text = "bc".to_owned();
        assert_eq!((history.undo(&mut text), text.as_str()), (Some(at(0)), "b"));
        assert_eq!((history.undo(&mut text), text.as_str()), (Some(at(1)), "a"));
        assert_eq!((history.undo(&mut text), text.as_str()), (Some(at(0)), ""));
        assert_eq!((history.redo(&mut text), text.as_str()), (Some(at(1)), "a"));
        assert_eq!((history.redo(&mut text), text.as_str()), (Some(at(0)), "b"));
        assert_eq!((history.redo(&mut text), text.as_str()), (Some(at(2)), "bc"));
        assert_eq!(history.redo(&mut text), None);
        // Going back within a group leaves the steps before it alone.
        history.group(true);
        history.record("bc", "bcd", at(2), at(3), EditKind::Other, 0.4);
        text.push('d');
        assert_eq!((history.undo(&mut text), text.as_str()), (Some(at(2)), "bc"));
        history.record("bc", "bce", at(2), at(3), EditKind::Other, 0.5);
        text.push('e');
        assert_eq!((history.undo(&mut text), text.as_str()), (Some(at(2)), "bc"));
    }
}

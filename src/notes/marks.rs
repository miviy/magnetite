//! The notes the user pinned and starred.
//!
//! A pinned note shows at the top of the folder it is in; a starred one is
//! also listed under Starred in the sidebar. The two are separate, and a
//! note can have both. They are kept apart from the notes, by path, in
//! `Settings/note-marks.json`, so marking a note never touches its file.
//!
//! A mark follows its note through renames, moves, the trash (under
//! `.trash/<name>` while it is there) and the archive (`.archive/<path>`).
//! Marks of notes that are gone are dropped the next time one is set.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::path_key;
use super::ui::{is_within, rewrite_rel};
use crate::model::At;

/// Most notes of each kind: far beyond real use, it only bounds a
/// hand-edited file.
const MAX_MARKS: usize = 10_000;

/// Paths are spelled the way they are compared (see `path_key`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMarks {
    #[serde(default)]
    pinned: BTreeSet<String>,
    /// In the order the Starred section lists them.
    #[serde(default)]
    starred: Vec<String>,
    /// Changed since it was read or saved.
    #[serde(skip)]
    pub dirty: bool,
}

impl NoteMarks {
    /// Saved marks read back: each note once, up to the limits.
    pub fn bounded(self) -> Self {
        let spelled = |paths: &mut dyn Iterator<Item = String>| -> Vec<String> {
            let mut seen = std::collections::HashSet::new();
            let keys = paths.filter(|p| !p.is_empty()).map(|p| path_key(&p).into_owned());
            keys.filter(|p| seen.insert(p.clone())).take(MAX_MARKS).collect()
        };
        Self {
            pinned: spelled(&mut self.pinned.into_iter()).into_iter().collect(),
            starred: spelled(&mut self.starred.into_iter()),
            dirty: self.dirty,
        }
    }

    pub(super) fn any_pinned(&self) -> bool {
        !self.pinned.is_empty()
    }

    pub fn is_pinned(&self, rel: &str) -> bool {
        !self.pinned.is_empty() && self.pinned.contains(path_key(rel).as_ref())
    }

    pub fn is_starred(&self, rel: &str) -> bool {
        if self.starred.is_empty() {
            return false;
        }
        let key = path_key(rel);
        self.starred.iter().any(|s| *s == key)
    }

    /// The starred notes' paths, in the user's order, those in the trash or
    /// the archive included. [`super::store::NoteStore::starred`] gives the
    /// ones there are to show.
    pub(super) fn starred_paths(&self) -> &[String] {
        &self.starred
    }

    /// Returns whether that changed anything.
    pub(super) fn set_pinned(&mut self, rel: &str, on: bool) -> bool {
        let key = path_key(rel);
        let changed = if on {
            self.pinned.len() < MAX_MARKS && self.pinned.insert(key.into_owned())
        } else {
            self.pinned.remove(key.as_ref())
        };
        self.dirty |= changed;
        changed
    }

    /// Star the note (last in the list), or take its star away. Returns
    /// whether that changed anything.
    pub(super) fn set_starred(&mut self, rel: &str, on: bool) -> bool {
        if self.is_starred(rel) == on {
            return false;
        }
        if on {
            return self.place_starred(rel, At::End);
        }
        let key = path_key(rel);
        self.starred.retain(|s| *s != key);
        self.dirty = true;
        true
    }

    /// Put the note at `at` among the starred ones, starring it if it isn't
    /// yet. Returns whether that changed anything.
    pub(super) fn place_starred(&mut self, rel: &str, at: At<&str>) -> bool {
        let key = |s: &str| path_key(s).into_owned();
        if self.starred.len() >= MAX_MARKS && !self.is_starred(rel) {
            return false;
        }
        let mut seq = self.starred.clone();
        at.map(key).insert(&mut seq, key(rel));
        if seq == self.starred {
            return false;
        }
        self.starred = seq;
        self.dirty = true;
        true
    }

    /// The note or folder at `old` is now at `new`, and so are the marks of
    /// it and of what is in it. Marks left at `new` by something that is
    /// gone from there don't pass to it.
    pub fn follow(&mut self, old: &str, new: &str) {
        let (old, new) = (path_key(old), path_key(new));
        if old == new || old.is_empty() || (self.pinned.is_empty() && self.starred.is_empty()) {
            return;
        }
        self.forget(&new);
        let moved: Vec<(String, String)> =
            self.pinned.iter().filter_map(|p| Some((p.clone(), rewrite_rel(&old, &new, p)?))).collect();
        self.dirty |= !moved.is_empty();
        for (from, to) in moved {
            self.pinned.remove(&from);
            self.pinned.insert(to);
        }
        for path in &mut self.starred {
            if let Some(to) = rewrite_rel(&old, &new, path) {
                *path = to;
                self.dirty = true;
            }
        }
    }

    /// Drop the marks of the item at `rel` and of everything in it.
    pub fn forget(&mut self, rel: &str) {
        let rel = path_key(rel);
        self.retain(|p| p != rel && !is_within(p, &rel));
    }

    /// Keep only the marks of paths that `keep` says to.
    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        let before = self.pinned.len() + self.starred.len();
        self.pinned.retain(|p| keep(p));
        self.starred.retain(|p| keep(p));
        self.dirty |= self.pinned.len() + self.starred.len() != before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(pinned: &[&str], starred: &[&str]) -> NoteMarks {
        NoteMarks {
            pinned: pinned.iter().map(|s| (*s).to_owned()).collect(),
            starred: starred.iter().map(|s| (*s).to_owned()).collect(),
            dirty: false,
        }
    }

    #[test]
    fn a_note_can_be_pinned_starred_or_both() {
        let mut m = NoteMarks::default();
        assert!(m.set_pinned("CS/A.md", true) && m.dirty);
        assert!(m.is_pinned("CS/A.md") && !m.is_starred("CS/A.md"));
        assert!(m.set_starred("CS/A.md", true) && m.set_starred("B.md", true));
        assert!(m.is_pinned("CS/A.md") && m.is_starred("CS/A.md") && !m.is_pinned("B.md"));
        m.dirty = false;
        assert!(!m.set_pinned("CS/A.md", true) && !m.set_starred("B.md", true) && !m.set_starred("C.md", false));
        assert!(!m.dirty, "nothing changed: nothing to save");
        assert!(m.set_starred("CS/A.md", false));
        assert!(m.is_pinned("CS/A.md") && !m.is_starred("CS/A.md"));
    }

    #[test]
    fn stars_keep_the_order_they_are_put_in() {
        let mut m = marks(&[], &["A.md", "B.md", "C.md"]);
        assert!(m.place_starred("C.md", At::Before("A.md")));
        assert!(m.place_starred("New.md", At::After("C.md")));
        assert_eq!(m.starred, ["C.md", "New.md", "A.md", "B.md"]);
        m.dirty = false;
        assert!(!m.place_starred("New.md", At::Before("A.md")) && !m.dirty);
    }

    #[test]
    fn marks_follow_a_note_and_the_folder_it_is_in() {
        let mut m = marks(&["CS/A.md", "CS 2/A.md"], &["X.md", "CS/A.md", "CS/Labs/B.md"]);
        m.follow("CS/A.md", "CS/Alpha.md");
        m.follow("CS", "School/CS");
        assert_eq!(m, NoteMarks { dirty: true, ..marks(&["CS 2/A.md", "School/CS/Alpha.md"], &["X.md", "School/CS/Alpha.md", "School/CS/Labs/B.md"]) });
        // To the trash and back, in the same place among the stars.
        m.follow("School/CS/Alpha.md", ".trash/20261223-101500 Alpha.md");
        assert!(!m.is_pinned("School/CS/Alpha.md"));
        m.follow(".trash/20261223-101500 Alpha.md", "Alpha 2.md");
        assert!(m.is_pinned("Alpha 2.md"));
        assert_eq!(m.starred, ["X.md", "Alpha 2.md", "School/CS/Labs/B.md"]);
    }

    #[test]
    fn marks_left_behind_dont_pass_to_another_note() {
        let mut m = marks(&["B.md"], &["B.md", "C.md"]);
        m.follow("A.md", "B.md");
        assert_eq!(m, NoteMarks { dirty: true, ..marks(&[], &["C.md"]) });
        // Neither do those of names that only start alike.
        let mut m = marks(&["CS/A.md", "CS2/A.md"], &[]);
        m.forget("CS");
        assert!(!m.is_pinned("CS/A.md") && m.is_pinned("CS2/A.md"));
    }

    #[test]
    fn a_saved_file_round_trips_and_a_hand_edited_one_is_cleaned() {
        let m = marks(&["A.md"], &["B.md", "A.md"]);
        let back: NoteMarks = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back.bounded(), m);
        let edited: NoteMarks = serde_json::from_str(r#"{"starred":["B.md","","A.md","B.md"],"later":1}"#).unwrap();
        assert_eq!(edited.bounded(), marks(&[], &["B.md", "A.md"]));
    }
}

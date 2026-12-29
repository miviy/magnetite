//! What the user set about single notes: which are pinned, which are
//! starred, and the settings a note has of its own.
//!
//! A pinned note shows at the top of the folder it is in; a starred one is
//! also listed under Starred in the sidebar. The two are separate, and a
//! note can have both. They are kept apart from the notes, by path, in
//! `Settings/note-marks.json`, so marking a note never touches its file.
//!
//! A mark follows its note through renames, moves, the trash (under
//! `.trash/<name>` while it is there) and the archive (`.archive/<path>`).
//! Marks of notes that are gone are dropped the next time one is set.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::bullets::Bullets;
use super::page::{self, Margins};
use super::path_key;
use super::ui::{is_within, rewrite_rel};
use crate::model::{read_known, At, NOTE_FONT_SIZE, NOTE_WIDTH};

/// Most notes of each kind: far beyond real use, it only bounds a
/// hand-edited file.
const MAX_MARKS: usize = 10_000;

/// A note's own settings (its Settings, by right-clicking it). What is `None`
/// follows the app's settings ([`crate::model::Settings::note_look`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoteOwn {
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub markdown: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub font_size: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub max_width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub zoom: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub margins: Option<Margins>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub paper: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub outline: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub spell_check: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub bullets: Option<Bullets>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "read_known")]
    pub cross_out: Option<bool>,
}

impl NoteOwn {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Without the sizes that Settings wouldn't offer.
    fn bounded(self) -> Self {
        Self {
            font_size: self.font_size.filter(|v| NOTE_FONT_SIZE.contains(v)),
            max_width: self.max_width.filter(|v| NOTE_WIDTH.contains(v)),
            zoom: self.zoom.filter(|v| page::ZOOM.contains(v)),
            margins: self.margins.filter(Margins::valid),
            ..self
        }
    }
}

/// Each note's settings, without what can't be read: that must not cost the
/// user the rest of the file.
fn read_own<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, NoteOwn>, D::Error> {
    let notes: Option<BTreeMap<String, serde_json::Value>> = read_known(d)?;
    Ok(notes.unwrap_or_default().into_iter().filter_map(|(p, own)| Some((p, serde_json::from_value(own).ok()?))).collect())
}

/// Paths are spelled the way they are compared (see `path_key`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NoteMarks {
    #[serde(default)]
    pinned: BTreeSet<String>,
    /// In the order the Starred section lists them.
    #[serde(default)]
    starred: Vec<String>,
    /// The settings of the notes that have their own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "read_own")]
    own: BTreeMap<String, NoteOwn>,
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
            own: self
                .own
                .into_iter()
                .map(|(p, own)| (path_key(&p).into_owned(), own.bounded()))
                .filter(|(p, own)| !p.is_empty() && !own.is_empty())
                .take(MAX_MARKS)
                .collect(),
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

    /// The note's own settings: none of them, for most notes.
    pub fn own(&self, rel: &str) -> NoteOwn {
        if self.own.is_empty() {
            return NoteOwn::default();
        }
        self.own.get(path_key(rel).as_ref()).copied().unwrap_or_default()
    }

    /// Some note has spelling checked by its own choice.
    pub fn any_spell_checked(&self) -> bool {
        self.own.values().any(|own| own.spell_check == Some(true))
    }

    /// Returns whether that changed anything.
    pub(super) fn set_own(&mut self, rel: &str, own: NoteOwn) -> bool {
        let own = own.bounded();
        if self.own(rel) == own {
            return false;
        }
        let key = path_key(rel);
        if own.is_empty() {
            self.own.remove(key.as_ref());
        } else if self.own.len() < MAX_MARKS || self.own.contains_key(key.as_ref()) {
            self.own.insert(key.into_owned(), own);
        } else {
            return false;
        }
        self.dirty = true;
        true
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
        if old == new || old.is_empty() || self.len() == 0 {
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
        let moved: Vec<(String, String)> =
            self.own.keys().filter_map(|p| Some((p.clone(), rewrite_rel(&old, &new, p)?))).collect();
        self.dirty |= !moved.is_empty();
        for (from, to) in moved {
            if let Some(own) = self.own.remove(&from) {
                self.own.insert(to, own);
            }
        }
        for path in &mut self.starred {
            if let Some(to) = rewrite_rel(&old, &new, path) {
                *path = to;
                self.dirty = true;
            }
        }
    }

    /// Every path becomes what `to` says it is now.
    pub(crate) fn remap(&mut self, to: impl Fn(&str) -> String) {
        let to = |p: &str| path_key(&to(p)).into_owned();
        self.pinned = self.pinned.iter().map(|p| to(p)).collect();
        self.starred.iter_mut().for_each(|p| *p = to(p));
        self.own = std::mem::take(&mut self.own).into_iter().map(|(p, own)| (to(&p), own)).collect();
        self.dirty = true;
    }

    fn len(&self) -> usize {
        self.pinned.len() + self.starred.len() + self.own.len()
    }

    /// Drop the marks of the item at `rel` and of everything in it.
    pub fn forget(&mut self, rel: &str) {
        let rel = path_key(rel);
        self.retain(|p| p != rel && !is_within(p, &rel));
    }

    /// Keep only the marks of paths that `keep` says to.
    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        let before = self.len();
        self.pinned.retain(|p| keep(p));
        self.starred.retain(|p| keep(p));
        self.own.retain(|p, _| keep(p));
        self.dirty |= self.len() != before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(pinned: &[&str], starred: &[&str]) -> NoteMarks {
        NoteMarks {
            pinned: pinned.iter().map(|s| (*s).to_owned()).collect(),
            starred: starred.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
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

    #[test]
    fn a_notes_own_settings_go_where_it_goes() {
        let mut m = NoteMarks::default();
        let big = NoteOwn { font_size: Some(24.0), paper: Some(true), ..Default::default() };
        assert!(m.set_own("CS/A.md", big) && m.dirty && !m.set_own("CS/A.md", big));
        assert_eq!((m.own("CS/A.md"), m.own("CS/B.md")), (big, NoteOwn::default()));
        m.follow("CS", "School/CS");
        m.follow("School/CS/A.md", ".trash/20261223-101500 A.md");
        assert!(m.own("School/CS/A.md").is_empty());
        m.follow(".trash/20261223-101500 A.md", "A.md");
        assert_eq!(m.own("A.md"), big);
        // Another note that comes to its place has none of them.
        m.follow("B.md", "A.md");
        assert!(m.own("A.md").is_empty());
        // Giving up the last one leaves nothing behind.
        assert!(m.set_own("C.md", big) && m.set_own("C.md", NoteOwn::default()));
        assert_eq!(m.len(), 0);
    }

    #[test]
    fn own_settings_round_trip_and_unreadable_ones_are_left_out() {
        let mut m = marks(&["A.md"], &[]);
        m.set_own("A.md", NoteOwn { markdown: Some(true), max_width: Some(500.0), ..Default::default() });
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains(r#""own":{"A.md":{"markdown":true,"max_width":500.0}}"#), "{json}");
        assert_eq!(serde_json::from_str::<NoteMarks>(&json).unwrap().bounded().own("A.md"), m.own("A.md"));
        // Bullets are kept by name, so that a later version's are only skipped.
        let mut lists = marks(&[], &[]);
        lists.set_own("A.md", NoteOwn { bullets: Some(Bullets::PRESETS[1]), cross_out: Some(false), ..Default::default() });
        let json = serde_json::to_string(&lists).unwrap();
        assert!(json.contains(r#"{"bullets":["diamonds","arrowhead","square"],"cross_out":false}"#), "{json}");
        assert_eq!(serde_json::from_str::<NoteMarks>(&json).unwrap().bounded().own("A.md"), lists.own("A.md"));
        let odd: NoteMarks = serde_json::from_str(r#"{"own":{"A.md":{"bullets":"stars","cross_out":true}}}"#).unwrap();
        assert_eq!(odd.own("A.md"), NoteOwn { cross_out: Some(true), ..Default::default() });
        let edited = r#"{"pinned":["A.md"],"own":{"A.md":{"font_size":9000,"paper":"later","outline":false,"new":1},"B.md":{"max_width":-1}}}"#;
        let edited = serde_json::from_str::<NoteMarks>(edited).unwrap().bounded();
        assert_eq!(edited.own("A.md"), NoteOwn { outline: Some(false), ..Default::default() });
        assert_eq!((edited.is_pinned("A.md"), edited.own.len()), (true, 1));
        for (own, kept) in [(r#"{"A.md":null,"B.md":{"outline":false},"C.md":7}"#, 1), ("null", 0), ("[1]", 0)] {
            let edited: NoteMarks = serde_json::from_str(&format!(r#"{{"pinned":["A.md"],"own":{own}}}"#)).unwrap();
            assert_eq!((edited.is_pinned("A.md"), edited.own.len()), (true, kept), "{own}");
        }
    }
}

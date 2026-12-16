//! The order of notes and folders in the sidebar tree, where the user set
//! one by dragging (or Move up / Move down).
//!
//! It is kept apart from the notes, in `Settings/note-order.json`: for each
//! folder (`""` = the top level), the names of its items in order, as they
//! are on disk (`Intro.md`, `Lectures`). Reordering never touches a note's
//! file. A folder with no saved order lists its folders and then its notes
//! by name; in one with an order, items it doesn't name (new ones, or ones
//! renamed elsewhere) follow the named ones in that same way. Names of items
//! that are gone are dropped the next time that folder is reordered.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::path_key;
use super::store::parent_rel;
use crate::model::At;

/// Most folders an order is kept for, and most names kept for one folder:
/// far beyond any real tree, it only bounds a hand-edited file.
const MAX_FOLDERS: usize = 10_000;
const MAX_NAMES: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteOrder {
    #[serde(default)]
    folders: BTreeMap<String, Vec<String>>,
    /// Changed since it was read or saved.
    #[serde(skip)]
    pub dirty: bool,
}

/// The last part of a path: an item's name in its folder.
fn name_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

impl NoteOrder {
    /// A saved order read back: anything beyond the limits is left out.
    /// Spelled the way names are compared (see `path_key`).
    pub fn bounded(self) -> Self {
        let folders = self
            .folders
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .take(MAX_FOLDERS)
            .map(|(dir, names)| {
                let names = names.iter().take(MAX_NAMES).map(|n| path_key(n).into_owned()).collect();
                (path_key(&dir).into_owned(), names)
            })
            .collect();
        Self { folders, dirty: self.dirty }
    }

    /// Where the item named `name` goes in folder `dir`: its place in the
    /// saved order, or `None` when the folder has none or doesn't name it.
    pub fn rank(&self, dir: &str, name: &str) -> Option<usize> {
        let names = self.folders.get(path_key(dir).as_ref())?;
        let name = path_key(name);
        names.iter().position(|n| *n == name)
    }

    /// Whether folder `dir` has an order of its own.
    pub fn has(&self, dir: &str) -> bool {
        self.folders.contains_key(path_key(dir).as_ref())
    }

    /// Put the item named `name` at `at` among the items of folder `dir`,
    /// whose names `shown` lists in the order the tree shows them (so it
    /// is also the order kept for the rest). Returns whether the order
    /// changed.
    pub fn place(&mut self, dir: &str, shown: &[&str], name: &str, at: At<&str>) -> bool {
        let key = |s: &str| path_key(s).into_owned();
        let mut seq: Vec<String> = shown.iter().map(|n| key(n)).collect();
        let before = seq.clone();
        let at = match at {
            At::Start => At::Start,
            At::End => At::End,
            At::Before(a) => At::Before(key(a)),
            At::After(a) => At::After(key(a)),
        };
        at.insert(&mut seq, key(name));
        seq.truncate(MAX_NAMES);
        let dir = key(dir);
        // Where it already was: the saved order, or for a folder without
        // one, the order shown.
        match self.folders.get(&dir) {
            Some(saved) if *saved == seq => return false,
            None if before == seq => return false,
            _ => {}
        }
        if !self.folders.contains_key(&dir) && self.folders.len() >= MAX_FOLDERS {
            return false;
        }
        self.folders.insert(dir, seq);
        self.dirty = true;
        true
    }

    /// The item at `old` is now at `new` (renamed or moved). A rename keeps
    /// its place; a move takes it out of its old folder's order (it goes
    /// where it was put). The orders of a folder and of the folders inside
    /// it follow it to its new path.
    pub fn follow(&mut self, old: &str, new: &str) {
        if old == new || old.is_empty() {
            return;
        }
        let (old_key, new_key) = (path_key(old).into_owned(), path_key(new).into_owned());
        // Only the spelling changed (a decomposed é for a composed one on a
        // Mac): it is listed by the same name already.
        if old_key == new_key {
            return;
        }
        let (old_dir, new_dir) = (parent_rel(&old_key), parent_rel(&new_key));
        let (old_name, new_name) = (name_of(&old_key), name_of(&new_key));
        let mut changed = false;
        if let Some(names) = self.folders.get_mut(old_dir) {
            if old_dir == new_dir {
                // Renamed where it is: the same place, by its new name. A
                // name the folder already listed (a case-only rename on a
                // drive that ignores case) isn't listed twice.
                let had_new = names.iter().any(|n| n == new_name);
                if let Some(i) = names.iter().position(|n| n == old_name) {
                    if had_new {
                        names.remove(i);
                    } else {
                        names[i] = new_name.to_owned();
                    }
                    changed = true;
                }
            } else {
                let before = names.len();
                names.retain(|n| n != old_name);
                changed |= names.len() != before;
            }
            if names.is_empty() {
                self.folders.remove(old_dir);
            }
        }
        let inside = |k: &str| k == old_key || k.strip_prefix(old_key.as_str()).is_some_and(|rest| rest.starts_with('/'));
        let moved: Vec<String> = self.folders.keys().filter(|k| inside(k)).cloned().collect();
        for k in moved {
            if let Some(names) = self.folders.remove(&k) {
                self.folders.insert(format!("{new_key}{}", &k[old_key.len()..]), names);
                changed = true;
            }
        }
        self.dirty |= changed;
    }

    /// Forget the orders of the folders that `gone` says no longer exist
    /// (never the top level's).
    pub fn forget(&mut self, gone: impl Fn(&str) -> bool) {
        let before = self.folders.len();
        self.folders.retain(|dir, _| dir.is_empty() || !gone(dir));
        self.dirty |= self.folders.len() != before;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(pairs: &[(&str, &[&str])]) -> NoteOrder {
        let mut o = NoteOrder::default();
        for (dir, names) in pairs {
            o.folders.insert((*dir).to_owned(), names.iter().map(|n| (*n).to_owned()).collect());
        }
        o
    }

    #[test]
    fn place_keeps_the_shown_order_with_the_item_moved() {
        let mut o = NoteOrder::default();
        assert!(o.place("CS", &["Lectures", "A.md", "B.md"], "B.md", At::Before("A.md")));
        assert_eq!(o.rank("CS", "Lectures"), Some(0));
        assert_eq!(o.rank("CS", "B.md"), Some(1));
        assert_eq!(o.rank("CS", "A.md"), Some(2));
        assert!(o.dirty);
        // The same again changes nothing.
        o.dirty = false;
        assert!(!o.place("CS", &["Lectures", "B.md", "A.md"], "B.md", At::After("Lectures")));
        assert!(!o.dirty);
        // An item coming from elsewhere is added.
        assert!(o.place("CS", &["Lectures", "B.md", "A.md"], "New.md", At::Start));
        assert_eq!(o.rank("CS", "New.md"), Some(0));
        assert_eq!(o.rank("Other", "New.md"), None);
    }

    #[test]
    fn place_drops_names_no_longer_shown() {
        let mut o = order(&[("", &["Gone", "A", "B"])]);
        assert!(o.place("", &["A", "B"], "B", At::Start));
        assert_eq!(o.folders[""], vec!["B".to_owned(), "A".to_owned()]);
    }

    #[test]
    fn a_rename_keeps_its_place_and_a_move_leaves_the_old_folder() {
        let mut o = order(&[("CS", &["B.md", "A.md", "Lectures"]), ("CS/Lectures", &["Two.md", "One.md"])]);
        o.follow("CS/B.md", "CS/Bee.md");
        assert_eq!(o.rank("CS", "Bee.md"), Some(0));
        assert_eq!(o.rank("CS", "B.md"), None);
        assert!(o.dirty);
        // A folder renamed: its own order follows it.
        o.follow("CS/Lectures", "CS/Talks");
        assert_eq!(o.rank("CS", "Talks"), Some(2));
        assert_eq!(o.rank("CS/Talks", "Two.md"), Some(0));
        assert!(!o.has("CS/Lectures"));
        // Moved to the top level: out of CS's order, and its folders' orders go with it.
        o.follow("CS/Talks", "Talks");
        assert_eq!(o.rank("CS", "Talks"), None);
        assert_eq!(o.rank("Talks", "One.md"), Some(1));
        // A notebook renamed: everything inside keeps its order.
        o.follow("CS", "Computing");
        assert_eq!(o.rank("Computing", "Bee.md"), Some(0));
        assert!(!o.has("CS"));
    }

    #[test]
    fn follow_doesnt_take_folders_that_only_start_alike() {
        let mut o = order(&[("CS", &["A.md"]), ("CS 2", &["B.md"])]);
        o.follow("CS", "Comp");
        assert!(o.has("Comp"));
        assert!(o.has("CS 2"));
    }

    #[test]
    fn a_case_only_rename_isnt_listed_twice() {
        let mut o = order(&[("", &["notes", "Notes"])]);
        o.follow("notes", "Notes");
        assert_eq!(o.folders[""], vec!["Notes".to_owned()]);
    }

    #[test]
    fn only_gone_folders_lose_their_order() {
        let mut o = order(&[("", &["A"]), ("A", &["x.md"]), ("Gone", &["y.md"])]);
        o.forget(|d| d == "Gone" || d.is_empty());
        assert!(o.has("") && o.has("A") && !o.has("Gone"));
        assert!(o.dirty);
    }

    #[test]
    fn placing_an_item_where_it_already_shows_saves_nothing() {
        let mut o = NoteOrder::default();
        assert!(!o.place("CS", &["A.md", "B.md"], "B.md", At::After("A.md")));
        assert!(!o.has("CS") && !o.dirty);
        assert!(o.place("CS", &["A.md", "B.md"], "B.md", At::Start));
        assert_eq!(o.rank("CS", "B.md"), Some(0));
    }

    #[test]
    fn a_rename_to_another_spelling_of_the_same_name_keeps_its_place() {
        let first = path_key("Caf\u{e9}.md").into_owned();
        let mut o = order(&[("", &["B.md", &first, "A.md"])]);
        o.follow("Caf\u{e9}.md", "Cafe\u{301}.md");
        assert_eq!(o.rank("", "Cafe\u{301}.md"), Some(1));
        assert_eq!(o.folders[""].len(), 3);
    }

    #[test]
    fn a_saved_file_round_trips_and_unknown_fields_are_ignored() {
        let o = order(&[("", &["B", "A"])]);
        let text = serde_json::to_string(&o).unwrap();
        let back: NoteOrder = serde_json::from_str(&text).unwrap();
        assert_eq!(back.folders, o.folders);
        let newer: NoteOrder = serde_json::from_str(r#"{"folders":{"":["A"]},"later":1}"#).unwrap();
        assert_eq!(newer.rank("", "A"), Some(0));
        let empty = NoteOrder { folders: [(String::from("x"), Vec::new())].into(), dirty: false }.bounded();
        assert!(empty.folders.is_empty());
    }
}

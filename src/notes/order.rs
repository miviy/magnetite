//! The order of notes and folders in the sidebar tree, where the user set
//! one by dragging (or Move up / Move down), and which folders are notebooks.
//!
//! It is kept apart from the notes, in `Settings/note-order.json`: for each
//! folder (`""` = the top level), the names of its items in order, as they
//! are on disk (`Intro.md`, `Lectures`). Reordering never touches a note's
//! file. A folder with no saved order lists its folders and then its notes
//! by name; in one with an order, items it doesn't name (new ones, or ones
//! renamed elsewhere) follow the named ones in that same way. Names of items
//! that are gone are dropped the next time that folder is reordered.
//!
//! A notebook and a plain folder are the same thing on disk, and either can
//! hold notes, notebooks and folders. `kinds` keeps what the user chose
//! (`{"School": "folder", "School/CS 101": "notebook"}`). A folder it
//! doesn't name is a notebook unless it is inside one: so the folders at
//! the top are notebooks, and those in a notebook, or made in another app,
//! are folders in it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::path_key;
use super::store::parent_rel;
use crate::model::At;

/// Most folders an order is kept for, and most names kept for one folder:
/// far beyond any real tree, it only bounds a hand-edited file.
const MAX_FOLDERS: usize = 10_000;
const MAX_NAMES: usize = 10_000;

/// What a folder of the notes tree is shown as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderKind {
    Notebook,
    Folder,
}

impl FolderKind {
    pub fn id(self) -> &'static str {
        match self {
            FolderKind::Notebook => "notebook",
            FolderKind::Folder => "folder",
        }
    }

    /// `None` for one a newer version may know: the folder then counts as
    /// not named, and what was saved is kept.
    fn from_id(id: &str) -> Option<Self> {
        [FolderKind::Notebook, FolderKind::Folder].into_iter().find(|k| k.id() == id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteOrder {
    #[serde(default)]
    folders: BTreeMap<String, Vec<String>>,
    /// The kinds the user chose, by path (see [`FolderKind::id`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    kinds: BTreeMap<String, String>,
    /// Changed since it was read or saved.
    #[serde(skip)]
    pub dirty: bool,
}

/// The last part of a path: an item's name in its folder.
fn name_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// Whether `path` is `dir` or in it.
fn within(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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
        let kinds = self.kinds.into_iter().take(MAX_FOLDERS).map(|(dir, kind)| (path_key(&dir).into_owned(), kind)).collect();
        Self { folders, kinds, dirty: self.dirty }
    }

    /// The kind saved for folder `dir`, if any.
    pub fn saved_kind(&self, dir: &str) -> Option<FolderKind> {
        if self.kinds.is_empty() {
            return None;
        }
        self.kinds.get(path_key(dir).as_ref()).and_then(|id| FolderKind::from_id(id))
    }

    /// What folder `dir` is: as the user chose, else a notebook unless it
    /// is inside one.
    pub fn kind(&self, dir: &str) -> FolderKind {
        let mut inside = false;
        let mut kind = FolderKind::Folder;
        for end in dir.match_indices('/').map(|(i, _)| i).chain([dir.len()]) {
            kind = self.saved_kind(&dir[..end]).unwrap_or(if inside { FolderKind::Folder } else { FolderKind::Notebook });
            inside |= kind == FolderKind::Notebook;
        }
        kind
    }

    /// Keep `kind` as what the user chose for folder `dir`.
    pub fn set_kind(&mut self, dir: &str, kind: FolderKind) {
        let dir = path_key(dir);
        let saved = self.kinds.get(dir.as_ref());
        if saved.is_some_and(|k| k == kind.id()) || (saved.is_none() && self.kinds.len() >= MAX_FOLDERS) {
            return;
        }
        self.kinds.insert(dir.into_owned(), kind.id().to_owned());
        self.dirty = true;
    }

    /// Forget the kinds saved for `dir` and the folders in it, left from
    /// another folder that had this path: a new one is made there.
    pub fn clear_kinds(&mut self, dir: &str) {
        let dir = path_key(dir);
        let before = self.kinds.len();
        self.kinds.retain(|k, _| !within(k, &dir));
        self.dirty |= self.kinds.len() != before;
    }

    /// The kinds saved for the folder at `old`, and for those in it, go with
    /// it to `new` (also into the trash and back).
    pub fn move_kinds(&mut self, old: &str, new: &str) {
        let (old, new) = (path_key(old), path_key(new));
        if old == new || self.kinds.is_empty() {
            return;
        }
        // Not what an earlier folder left at the new path.
        self.clear_kinds(&new);
        let moved: Vec<String> = self.kinds.keys().filter(|k| within(k, &old)).cloned().collect();
        for k in moved {
            if let Some(kind) = self.kinds.remove(&k) {
                self.kinds.insert(format!("{new}{}", &k[old.len()..]), kind);
                self.dirty = true;
            }
        }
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
        at.map(key).insert(&mut seq, key(name));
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
        let moved: Vec<String> = self.folders.keys().filter(|k| within(k, &old_key)).cloned().collect();
        for k in moved {
            if let Some(names) = self.folders.remove(&k) {
                self.folders.insert(format!("{new_key}{}", &k[old_key.len()..]), names);
                changed = true;
            }
        }
        self.dirty |= changed;
        self.move_kinds(&old_key, &new_key);
    }

    /// Drop what is kept for every path that `gone` says is no item's.
    pub(crate) fn drop_items(&mut self, gone: impl Fn(&str) -> bool) {
        let size = |o: &Self| o.kinds.len() + o.folders.values().map(|names| names.len() + 1).sum::<usize>();
        let before = size(self);
        self.folders.retain(|dir, _| dir.is_empty() || !gone(dir));
        self.kinds.retain(|dir, _| !gone(dir));
        for (dir, names) in &mut self.folders {
            names.retain(|n| if dir.is_empty() { !gone(n) } else { !gone(&format!("{dir}/{n}")) });
        }
        self.dirty |= size(self) != before;
    }

    /// Every path becomes what `to` says it is now.
    pub(crate) fn remap(&mut self, to: impl Fn(&str) -> String) {
        let name = |dir: &str, name: String| {
            let path = to(&if dir.is_empty() { name } else { format!("{dir}/{name}") });
            path_key(name_of(&path)).into_owned()
        };
        let key = |dir: &str| path_key(&to(dir)).into_owned();
        let folders = std::mem::take(&mut self.folders).into_iter();
        self.folders = folders.map(|(dir, names)| (key(&dir), names.into_iter().map(|n| name(&dir, n)).collect())).collect();
        self.kinds = std::mem::take(&mut self.kinds).into_iter().map(|(dir, kind)| (key(&dir), kind)).collect();
        self.dirty = true;
    }

    /// Forget the orders and kinds of the folders that `gone` says no longer exist
    /// (never the top level's).
    pub fn forget(&mut self, gone: impl Fn(&str) -> bool) {
        let before = self.folders.len() + self.kinds.len();
        self.folders.retain(|dir, _| dir.is_empty() || !gone(dir));
        self.kinds.retain(|dir, _| !gone(dir));
        self.dirty |= self.folders.len() + self.kinds.len() != before;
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
        let empty = NoteOrder { folders: [(String::from("x"), Vec::new())].into(), ..Default::default() }.bounded();
        assert!(empty.folders.is_empty());
    }

    #[test]
    fn folders_are_notebooks_unless_inside_one_or_chosen() {
        use FolderKind::{Folder, Notebook};
        let mut o = NoteOrder::default();
        // As trees were shown before kinds: notebooks at the top, folders in them.
        assert_eq!((o.kind("CS"), o.kind("CS/Lectures"), o.kind("CS/Lectures/Week 1")), (Notebook, Folder, Folder));
        // A folder of notebooks: what is in it needs no kind of its own.
        o.set_kind("School", Folder);
        assert_eq!((o.kind("School"), o.kind("School/CS"), o.kind("School/CS/Lectures")), (Folder, Notebook, Folder));
        // A notebook in a notebook, and a folder in it.
        o.set_kind("CS/Lab", Notebook);
        assert_eq!((o.kind("CS/Lab"), o.kind("CS/Lab/Data"), o.kind("CS/Labels")), (Notebook, Folder, Folder));
        assert!(o.dirty);
        o.dirty = false;
        o.set_kind("CS/Lab", Notebook);
        assert!(!o.dirty, "nothing changed");
    }

    #[test]
    fn kinds_follow_their_folders() {
        use FolderKind::{Folder, Notebook};
        let mut o = NoteOrder::default();
        o.set_kind("School", Folder);
        o.set_kind("School/CS", Notebook);
        o.set_kind("Schoolwork", Folder);
        o.follow("School", "Study");
        assert_eq!((o.saved_kind("Study"), o.saved_kind("Study/CS"), o.saved_kind("School")), (Some(Folder), Some(Notebook), None));
        assert_eq!(o.saved_kind("Schoolwork"), Some(Folder), "only its own path starts alike");
        // Into the trash and back, past one made there meanwhile.
        o.move_kinds("Study", ".trash/1 Study");
        assert_eq!(o.saved_kind("Study/CS"), None);
        o.set_kind("Study", Notebook);
        o.clear_kinds("Study");
        o.move_kinds(".trash/1 Study", "Study 2");
        assert_eq!((o.saved_kind("Study"), o.saved_kind("Study 2/CS")), (None, Some(Notebook)));
        o.forget(|d| d.starts_with("Study 2"));
        assert_eq!((o.saved_kind("Study 2"), o.saved_kind("Schoolwork")), (None, Some(Folder)));
    }

    #[test]
    fn a_kind_this_version_doesnt_know_is_kept_and_counts_as_none() {
        let o: NoteOrder = serde_json::from_str(r#"{"folders":{},"kinds":{"A":"shelf","B":"folder"}}"#).unwrap();
        let o = o.bounded();
        assert_eq!((o.kind("A"), o.kind("B")), (FolderKind::Notebook, FolderKind::Folder));
        assert!(serde_json::to_string(&o).unwrap().contains(r#""A":"shelf""#));
        // A tree without kinds is saved as it was before them.
        assert_eq!(serde_json::to_string(&order(&[("", &["A"])])).unwrap(), r#"{"folders":{"":["A"]}}"#);
    }
}

//! What Magnetite's own folders are called.
//!
//! The code names them by the constants of `storage` (`NOTES_DIR`, …), which
//! are what every folder made before this had. The marker
//! (`folder::MARKER`) says which spelling a folder uses: one without a word
//! about it (`"layout":1`) has those names. A folder with others is
//! `"layout":2`, which versions that know only the old names refuse to open
//! rather than start empty ones beside them.
//!
//! Renaming writes the marker first, with the spelling it comes from
//! (`"renaming"`), then renames folder by folder, then takes that out again.
//! So a marker that still has it means a renaming was cut off: [`settle`] goes
//! on with it. A sync app can also bring the marker before the folders.

use std::ffi::OsString;

use serde::{Deserialize, Serialize};

use super::*;
use crate::folder::{same_entry, MARKER};

/// How the folders are spelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// "Notes database", "Tasks", …
    #[default]
    Old,
    /// "Notes", "Tasks", …: what a new folder gets.
    Capitals,
    /// "notes", "tasks", …
    Lowercase,
}

/// The newest marker this version reads.
const NEWEST: u64 = 2;
const ALL: [Layout; 3] = [Layout::Old, Layout::Capitals, Layout::Lowercase];

/// What a marker says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marked {
    As(Layout),
    /// Written by a newer version.
    Newer,
    /// Damaged: it still marks the folder.
    Unclear,
}

impl Marked {
    pub fn read(bytes: &[u8]) -> Self {
        let Ok(marker) = serde_json::from_slice::<serde_json::Value>(bytes) else { return Marked::Unclear };
        match marker.get("layout").and_then(serde_json::Value::as_u64) {
            Some(1) => Marked::As(Layout::Old),
            Some(NEWEST) => match marker.get("names").map(Layout::deserialize) {
                Some(Ok(layout)) => Marked::As(layout),
                _ => Marked::Newer,
            },
            Some(n) if n > NEWEST => Marked::Newer,
            _ => Marked::Unclear,
        }
    }
}

/// The spelling a renaming that isn't done comes from, by the marker in `root`.
fn renaming(root: &Path) -> Option<Layout> {
    let marker: serde_json::Value = serde_json::from_slice(&fs::read(root.join(MARKER)).ok()?).ok()?;
    Layout::deserialize(marker.get("renaming")?).ok()
}

impl Layout {
    /// The name of `dir`, one of `SUBFOLDERS`.
    pub fn name(self, dir: &'static str) -> &'static str {
        match (self, dir) {
            (Layout::Old, _) => dir,
            (Layout::Capitals, NOTES_DIR) => "Notes",
            (Layout::Capitals, _) => dir,
            (Layout::Lowercase, NOTES_DIR) => "notes",
            (Layout::Lowercase, TASKS_DIR) => "tasks",
            (Layout::Lowercase, CALENDAR_DIR) => "calendar",
            (Layout::Lowercase, SETTINGS_DIR) => "settings",
            (Layout::Lowercase, EXPORTS_DIR) => "exports",
            (Layout::Lowercase, ARCHIVE_DIR) => "archive",
            (Layout::Lowercase, _) => dir,
        }
    }

    /// The name the Magnetite folder itself has with these, if it has the
    /// usual one.
    pub fn top(self) -> &'static str {
        if self == Layout::Lowercase { "magnetite" } else { crate::folder::DEFAULT_NAME }
    }

    /// How the folder at `root` spells its folders. One that isn't marked
    /// is looked through.
    pub fn of(root: &Path) -> Self {
        match fs::read(root.join(MARKER)).map(|bytes| Marked::read(&bytes)) {
            Ok(Marked::As(layout)) => layout,
            _ => Self::seen(root).ok().flatten().unwrap_or_default(),
        }
    }

    /// The spelling of the folders that are in `root`, if what is there
    /// shows that they are Magnetite's. "Notes" alone, or "notes" and
    /// "tasks", can be anyone's.
    pub fn seen(root: &Path) -> io::Result<Option<Self>> {
        let there = names(root)?;
        let has = |layout: Layout, dir| there.iter().any(|n| n == layout.name(dir));
        if has(Layout::Old, NOTES_DIR) {
            return Ok(Some(Layout::Old));
        }
        let whole = |layout: Layout| SUBFOLDERS.into_iter().all(|dir| has(layout, dir) && root.join(layout.name(dir)).is_dir());
        let file = |layout: Layout, dir, file: &str| has(layout, dir) && root.join(layout.name(dir)).join(file).is_file();
        let files = |layout: Layout| [file(layout, TASKS_DIR, TASKS_FILE), file(layout, SETTINGS_DIR, SETTINGS_FILE)];
        Ok(if whole(Layout::Capitals) || files(Layout::Capitals).contains(&true) {
            // The others are called the same in both.
            Some(if has(Layout::Capitals, NOTES_DIR) { Layout::Capitals } else { Layout::Old })
        } else {
            let found = files(Layout::Lowercase);
            let ours = found == [true, true] || (has(Layout::Lowercase, NOTES_DIR) && found.contains(&true));
            (ours || whole(Layout::Lowercase)).then_some(Layout::Lowercase)
        })
    }

    pub fn marker(self) -> Vec<u8> {
        match self {
            Layout::Old => b"{\"layout\":1}\n".to_vec(),
            Layout::Capitals => b"{\"layout\":2,\"names\":\"capitals\"}\n".to_vec(),
            Layout::Lowercase => b"{\"layout\":2,\"names\":\"lowercase\"}\n".to_vec(),
        }
    }

    /// The marker while folders spelled as in `from` get these names. Never
    /// `"layout":1`: older versions would make their folders again.
    fn marker_from(self, from: Self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(&serde_json::json!({"layout": NEWEST, "names": self, "renaming": from})).map_err(io::Error::other)
    }

    /// The folders whose names differ in `to`: what they are called, before
    /// and after.
    pub fn changes(self, to: Self) -> impl Iterator<Item = (&'static str, &'static str)> {
        SUBFOLDERS.into_iter().map(move |dir| (self.name(dir), to.name(dir))).filter(|(from, to)| from != to)
    }
}

/// Everything in `root`, spelled as it is there.
fn names(root: &Path) -> io::Result<Vec<OsString>> {
    match fs::read_dir(root) {
        Ok(entries) => entries.map(|e| Ok(e?.file_name())).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// A folder's other name, and the one it is to have.
pub type Names = [&'static str; 2];

/// What a cut off renaming left: folders to rename, and folders that are
/// there twice.
fn left(root: &Path) -> io::Result<(Vec<Names>, Vec<Names>)> {
    let (mut todo, mut twice) = (Vec::new(), Vec::new());
    let (layout, from) = (Layout::of(root), renaming(root));
    if layout == Layout::Old && from.is_none() {
        return Ok((todo, twice));
    }
    let there = names(root)?;
    let has = |name: &str| there.iter().any(|n| n == name);
    let folder = |name: &str| has(name) && root.join(name).is_dir();
    if let Some(from) = from {
        for (other, want) in from.changes(layout).filter(|(other, _)| folder(other)) {
            if has(want) && !is_empty(&root.join(want)) {
                twice.push([other, want]);
            } else {
                todo.push([other, want]);
            }
        }
        return Ok((todo, twice));
    }
    // Without word of a renaming, only notes or data that aren't where they
    // should be say that there was one: a sync app brings folders and marker
    // in any order. Other folders can be anyone's.
    for dir in SUBFOLDERS {
        let want = layout.name(dir);
        let other = ALL.map(|l| l.name(dir)).into_iter().find(|&other| other != want && folder(other) && ours(dir, &root.join(other)));
        match other {
            Some(other) if !has(want) => todo.push([other, want]),
            // From a computer that didn't know the new name yet. Settings
            // can be another program's, and "notes" anyone's.
            Some(other) if dir != SETTINGS_DIR && (dir != NOTES_DIR || (other == NOTES_DIR && !is_empty(&root.join(other)))) => twice.push([other, want]),
            _ => {}
        }
    }
    Ok((todo, twice))
}

/// Whether the folder at `path`, another spelling of `dir`, holds what
/// Magnetite keeps in it.
fn ours(dir: &str, path: &Path) -> bool {
    match dir {
        NOTES_DIR => true,
        TASKS_DIR => path.join(TASKS_FILE).is_file(),
        CALENDAR_DIR => path.join(CALENDAR_FILE).is_file(),
        SETTINGS_DIR => path.join(SETTINGS_FILE).is_file(),
        ARCHIVE_DIR => crate::archive::Kind::ALL.iter().any(|k| fs::read_dir(path.join(k.label())).is_ok_and(|mut entries| entries.next().is_some())),
        // Exports are only copies.
        _ => false,
    }
}

/// The new spelling, if a sync app brought folders before their marker: it
/// still says the old one, but data isn't there and is under the other name.
/// A "Notes" isn't enough, as it can be anyone's ([`notes_elsewhere`]).
fn ahead(root: &Path) -> Option<Layout> {
    let marked = Marked::read(&fs::read(root.join(MARKER)).ok()?);
    if marked != Marked::As(Layout::Old) || renaming(root).is_some() {
        return None;
    }
    let there = names(root).ok()?;
    let has = |name: &str| there.iter().any(|n| n == name);
    // The window that is open makes empty ones again. But one can be empty
    // because nothing was saved in it yet.
    let no_notes = !has(NOTES_DIR) || is_empty(&root.join(NOTES_DIR));
    let gone = |name: &str| !has(name) || (no_notes && is_empty(&root.join(name)));
    Layout::Old
        .changes(Layout::Lowercase)
        .any(|(old, new)| old != NOTES_DIR && gone(old) && has(new) && root.join(new).is_dir() && ours(old, &root.join(new)))
        .then_some(Layout::Lowercase)
}

/// The folder the notes may be in, when there are none where the marker says:
/// a sync app may have brought it first.
pub fn notes_elsewhere(root: &Path) -> Option<&'static str> {
    if Layout::of(root) != Layout::Old {
        return None;
    }
    let old = root.join(NOTES_DIR);
    if fs::symlink_metadata(&old).is_ok() && !is_empty(&old) {
        return None;
    }
    ["Notes", "notes"].into_iter().find(|name| root.join(name).is_dir() && !is_empty(&root.join(name)))
}

/// What to do about [`notes_elsewhere`].
pub fn elsewhere_says(root: &Path) -> Option<String> {
    let other = notes_elsewhere(root)?;
    let take = if other == "Notes" { " If your notes are all in it, choose Rename to Notes in Settings > Data & storage." } else { "" };
    Some(format!("There are no notes in \u{201c}{NOTES_DIR}\u{201d}, but there is a folder \u{201c}{other}\u{201d} beside it. If a sync app is still bringing your notes from another computer, close Magnetite and open it again when it's done.{take} If that folder isn't Magnetite's, make a note in Magnetite."))
}

/// Whether nothing is in a folder.
fn is_empty(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) && fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// Whether a renaming of the folders in `root` was cut off. An assistant
/// waits for the window to finish it.
pub fn unsettled(root: &Path) -> bool {
    renaming(root).is_some() || ahead(root).is_some() || left(root).is_ok_and(|(todo, _)| !todo.is_empty())
}

/// Finish a renaming that was cut off, holding the lock. Returns the folders
/// that are there with two names, the one that isn't used first.
pub fn settle(root: &Path) -> io::Result<Vec<Names>> {
    if let Some(layout) = ahead(root) {
        atomic_write(&root.join(MARKER), &layout.marker())?;
    }
    let (todo, twice) = left(root)?;
    for [from, to] in todo {
        let to_path = root.join(to);
        if is_empty(&to_path) && !same_entry(&root.join(from), &to_path) {
            // Made again before its notes or files came.
            fs::remove_dir(&to_path)?;
        }
        rename_folder(root, from, to)?;
    }
    if renaming(root).is_some() {
        atomic_write(&root.join(MARKER), &Layout::of(root).marker())?;
    }
    Ok(twice)
}

fn rename_folder(root: &Path, from: &str, to: &str) -> io::Result<()> {
    #[cfg(test)]
    tests::may_rename(to)?;
    let (from, to) = (root.join(from), root.join(to));
    // Only the capitals differ, on a drive that ignores them.
    if same_entry(&from, &to) {
        fs::rename(&from, &to)?;
        sync_move(&from, &to);
        return Ok(());
    }
    rename_no_replace(&from, &to)
}

/// Why the folders weren't renamed.
#[derive(Debug, PartialEq, Eq)]
pub enum Failed {
    /// They are as they were.
    Unchanged(String),
    /// Some have their new name. Opening the folder goes on with it.
    Unfinished(String),
}

/// Give the folders in `root` the names of `to`, holding the lock, with
/// nothing using them. Returns how many got another name.
pub fn rename(root: &Path, to: Layout) -> Result<usize, Failed> {
    let from = Layout::of(root);
    // Notes that a sync app brought without the marker: take them, asked to.
    let (empty, wanted) = (root.join(from.name(NOTES_DIR)), root.join(to.name(NOTES_DIR)));
    if from != to && is_empty(&empty) && wanted.is_dir() && !is_empty(&wanted) && !same_entry(&empty, &wanted) {
        fs::remove_dir(&empty).map_err(|e| Failed::Unchanged(format!("Magnetite's own folders weren't renamed: {e}")))?;
    }
    let changes: Vec<_> = from.changes(to).filter(|(old, _)| fs::symlink_metadata(root.join(old)).is_ok()).collect();
    if let Some((_, new)) = changes.iter().find(|(old, new)| fs::symlink_metadata(root.join(new)).is_ok() && !same_entry(&root.join(old), &root.join(new))) {
        return Err(Failed::Unchanged(format!(
            "Magnetite's own folders weren't renamed: there's something else called \u{201c}{new}\u{201d} in the Magnetite folder. Move or rename it, then try again."
        )));
    }
    if from == to {
        return Ok(0);
    }
    let marker = root.join(MARKER);
    to.marker_from(from).and_then(|bytes| atomic_write(&marker, &bytes)).map_err(|e| Failed::Unchanged(format!("Magnetite's own folders weren't renamed: {e}")))?;
    for (i, (old, new)) in changes.iter().enumerate() {
        let Err(e) = rename_folder(root, old, new) else { continue };
        let why = format!("Couldn't rename \u{201c}{old}\u{201d} to \u{201c}{new}\u{201d}: {e}.");
        // The marker goes back last: until then it says what to finish.
        let back = changes[..i].iter().rev().try_for_each(|(old, new)| rename_folder(root, new, old)).and_then(|()| atomic_write(&marker, &from.marker()));
        return Err(match back {
            Ok(()) => Failed::Unchanged(format!("{why} Magnetite's own folders keep the names they had. Close other apps that use them, then try again.")),
            Err(_) => Failed::Unfinished(format!("{why} Close other apps that use the Magnetite folder, then try again. Nothing is lost.")),
        });
    }
    // Without this, opening the folder finds nothing left to do and does it.
    let _ = atomic_write(&marker, &to.marker());
    Ok(changes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// How many more folders can be renamed, and how many fail after that.
        static LIMIT: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    }

    pub(super) fn may_rename(_: &str) -> io::Result<()> {
        match LIMIT.get() {
            Some((0, 0)) | None => Ok(()),
            Some((0, fail)) => {
                LIMIT.set(Some((0, fail - 1)));
                Err(io::Error::other("in use"))
            }
            Some((n, fail)) => {
                LIMIT.set(Some((n - 1, fail)));
                Ok(())
            }
        }
    }

    fn made(tag: &str, layout: Layout) -> PathBuf {
        let root = std::env::temp_dir().join(format!("magnetite-layout-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in SUBFOLDERS {
            fs::create_dir_all(root.join(layout.name(dir))).unwrap();
            fs::write(root.join(layout.name(dir)).join("mine.txt"), dir).unwrap();
        }
        fs::write(root.join(MARKER), layout.marker()).unwrap();
        root
    }

    fn check(root: &Path, layout: Layout) {
        assert_eq!(Layout::of(root), layout);
        let mut there: Vec<_> = names(root).unwrap().into_iter().filter(|n| n != MARKER).collect();
        there.sort();
        let mut want = SUBFOLDERS.map(|d| OsString::from(layout.name(d)));
        want.sort();
        assert_eq!(there, want);
        for dir in SUBFOLDERS {
            assert_eq!(fs::read_to_string(root.join(layout.name(dir)).join("mine.txt")).unwrap(), dir);
        }
        assert!(!unsettled(root));
    }

    #[test]
    fn markers_say_how_folders_are_spelled() {
        for layout in ALL {
            assert_eq!(Marked::read(&layout.marker()), Marked::As(layout));
        }
        assert_eq!(Marked::read(b"{\"layout\":3}"), Marked::Newer);
        assert_eq!(Marked::read(b"{\"layout\":2,\"names\":\"klingon\"}"), Marked::Newer);
        assert_eq!(Marked::read(b"{\"layout\":2}"), Marked::Newer);
        for damaged in [&b"{ damaged"[..], b"", b"{}", b"{\"layout\":\"x\"}"] {
            assert_eq!(Marked::read(damaged), Marked::Unclear);
        }
        for layout in ALL {
            let root = made("lost", layout);
            fs::write(root.join(MARKER), "{ damaged").unwrap();
            assert_eq!(Layout::of(&root), layout, "seen from the folders");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn folders_are_renamed_there_and_back() {
        let root = made("round", Layout::Old);
        assert_eq!(rename(&root, Layout::Capitals), Ok(1));
        check(&root, Layout::Capitals);
        assert_eq!(rename(&root, Layout::Lowercase), Ok(6));
        check(&root, Layout::Lowercase);
        assert_eq!(rename(&root, Layout::Lowercase), Ok(0));
        assert_eq!(rename(&root, Layout::Capitals), Ok(6));
        check(&root, Layout::Capitals);
        fs::remove_dir_all(root).unwrap();
    }

    /// Whatever step it stops at, the folders end up all renamed or all as
    /// they were.
    #[test]
    fn a_renaming_that_stops_is_undone_or_finished() {
        for n in 0..6 {
            // One can't be renamed: the others go back.
            let root = made("undo", Layout::Old);
            LIMIT.set(Some((n, 1)));
            let result = rename(&root, Layout::Lowercase);
            LIMIT.set(None);
            assert!(matches!(result, Err(Failed::Unchanged(_))), "{result:?}");
            check(&root, Layout::Old);
            // Nor can they go back: opening the folder finishes it.
            LIMIT.set(Some((n, 2)));
            let result = rename(&root, Layout::Lowercase);
            LIMIT.set(None);
            if n > 0 {
                assert!(matches!(result, Err(Failed::Unfinished(_))), "{result:?}");
                assert!(unsettled(&root));
                assert_eq!(settle(&root).unwrap(), Vec::<[&str; 2]>::new());
                check(&root, Layout::Lowercase);
            } else {
                check(&root, Layout::Old);
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_folder_in_the_way_stops_it_and_one_there_twice_is_said() {
        let root = made("way", Layout::Old);
        fs::create_dir(root.join("Notes")).unwrap();
        let result = rename(&root, Layout::Capitals);
        assert!(matches!(&result, Err(Failed::Unchanged(why)) if why.contains("\u{201c}Notes\u{201d}")), "{result:?}");
        assert_eq!(Layout::of(&root), Layout::Old);
        assert_eq!(fs::read_to_string(root.join("Notes database/mine.txt")).unwrap(), NOTES_DIR);
        // As a sync app can leave it.
        fs::write(root.join(MARKER), Layout::Capitals.marker()).unwrap();
        assert!(!unsettled(&root));
        assert_eq!(settle(&root).unwrap(), [["Notes database", "Notes"]]);
        assert!(root.join("Notes database/mine.txt").is_file() && root.join("Notes").is_dir());
        fs::remove_dir_all(root).unwrap();
        // Unless the notes are in it, and none where they should be.
        let root = made("brought", Layout::Old);
        fs::rename(root.join(NOTES_DIR), root.join("Notes")).unwrap();
        fs::create_dir(root.join(NOTES_DIR)).unwrap();
        assert_eq!(notes_elsewhere(&root), Some("Notes"));
        assert!(rename(&root, Layout::Capitals).is_ok());
        check(&root, Layout::Capitals);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_sync_app_can_bring_the_marker_first() {
        let root = made("synced", Layout::Old);
        fs::write(root.join(MARKER), Layout::Lowercase.marker()).unwrap();
        fs::write(root.join("Tasks").join(TASKS_FILE), "{}").unwrap();
        // The notes came already, the tasks didn't.
        fs::rename(root.join("Notes database"), root.join("notes")).unwrap();
        assert!(unsettled(&root));
        assert_eq!(settle(&root).unwrap(), Vec::<Names>::new());
        assert!(root.join("tasks").join(TASKS_FILE).is_file() && !names(&root).unwrap().contains(&"Tasks".into()));
        assert!(root.join("Exports").is_dir() && !unsettled(&root), "nothing of Magnetite's in it");
        // The archive comes, and then tasks saved where they used to be.
        fs::remove_dir_all(root.join("archive")).ok();
        fs::create_dir_all(root.join("Archive/Notes/1")).unwrap();
        assert!(unsettled(&root));
        assert!(settle(&root).unwrap().is_empty() && root.join("archive/Notes/1").is_dir());
        // A drive that ignores capitals can't have both.
        if !root.join("Tasks").exists() {
            fs::create_dir(root.join("Tasks")).unwrap();
            assert!(settle(&root).unwrap().is_empty(), "empty");
            fs::write(root.join("Tasks").join(TASKS_FILE), "{}").unwrap();
            assert_eq!(settle(&root).unwrap(), [["Tasks", "tasks"]]);
        }
        fs::remove_dir_all(&root).unwrap();
        // Or the marker comes last.
        let root = made("synced-late", Layout::Lowercase);
        fs::write(root.join("tasks").join(TASKS_FILE), "{}").unwrap();
        fs::write(root.join(MARKER), Layout::Old.marker()).unwrap();
        assert!(unsettled(&root));
        assert!(settle(&root).unwrap().is_empty());
        check(&root, Layout::Lowercase);
        fs::remove_dir_all(root).unwrap();
        // An empty folder of Magnetite's beside someone's own says nothing.
        let root = made("own-calendar", Layout::Old);
        fs::remove_file(root.join(CALENDAR_DIR).join("mine.txt")).unwrap();
        if !root.join("calendar").exists() {
            fs::create_dir(root.join("calendar")).unwrap();
            fs::write(root.join("calendar").join(CALENDAR_FILE), "{}").unwrap();
            assert!(!unsettled(&root));
        }
        fs::remove_dir_all(root).unwrap();
        // Or after only some of the folders.
        for again in [false, true] {
            let root = made("synced-partly", Layout::Old);
            for (dir, file) in [(TASKS_DIR, TASKS_FILE), (CALENDAR_DIR, CALENDAR_FILE), (SETTINGS_DIR, SETTINGS_FILE)] {
                fs::write(root.join(dir).join(file), "{}").unwrap();
            }
            // Notes alone can be anyone's: said, and left as it is.
            fs::rename(root.join(NOTES_DIR), root.join("notes")).unwrap();
            if again {
                fs::create_dir(root.join(NOTES_DIR)).unwrap();
            }
            assert!(!unsettled(&root) && notes_elsewhere(&root).is_some_and(|n| n.eq_ignore_ascii_case("notes")));
            fs::rename(root.join(TASKS_DIR), root.join("tasks")).unwrap();
            assert!(unsettled(&root));
            assert!(settle(&root).unwrap().is_empty());
            assert_eq!((Layout::of(&root), notes_elsewhere(&root)), (Layout::Lowercase, None));
            assert!(root.join("tasks").join(TASKS_FILE).is_file() && root.join("notes/mine.txt").is_file());
            assert!(!unsettled(&root));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn going_on_takes_the_place_of_folders_made_again_but_not_of_others() {
        let root = made("again", Layout::Old);
        fs::write(root.join(MARKER), Layout::Capitals.marker_from(Layout::Old).unwrap()).unwrap();
        // An empty one, and someone's own in other letters.
        fs::create_dir(root.join("Notes")).unwrap();
        assert!(unsettled(&root));
        assert_eq!(settle(&root).unwrap(), Vec::<Names>::new());
        check(&root, Layout::Capitals);
        fs::create_dir(root.join("my tasks")).unwrap();
        assert!(!unsettled(&root) && settle(&root).unwrap().is_empty());
        assert_eq!(fs::read(root.join(MARKER)).unwrap(), Layout::Capitals.marker());
        fs::remove_dir_all(root).unwrap();
    }
}

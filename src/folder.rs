//! The Magnetite folder: the one folder that holds everything Magnetite
//! keeps. This module knows where it is, what a folder holds, and how a
//! folder from before is brought into the layout; `storage` knows the files
//! inside it and `transfer` copies or moves it.
//!
//! * **Where it is** is saved outside it, in `data-folder.txt` in the
//!   per-user configuration folder (`Config`), so the folder can live
//!   anywhere: Documents, a synced folder, another drive. `--data-dir` and
//!   `MAGNETITE_DIR` override it for one launch. A temporary folder is
//!   never saved, and a saved folder that went missing is never made again:
//!   the window asks where it went instead.
//! * **What a folder is** (`kind`): one marked with `.magnetite-folder`, one
//!   laid out by Magnetite 0.2 and earlier (files at its top, notes in
//!   `notes/`), an empty one, or someone else's.
//! * A folder from before is reorganized item by item (`older_items`),
//!   never as a whole: it may be the Desktop, shared with other files.

pub mod transfer;

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::storage::layout::{self, Marked};
use crate::storage::{self, Layout, CALENDAR_DIR, EXPORTS_DIR, LOCK_FILE, NOTES_DIR, SETTINGS_DIR, TASKS_DIR};

/// The name a new Magnetite folder gets unless the user picks another.
pub const DEFAULT_NAME: &str = "Magnetite";
/// Marks a folder as a Magnetite folder, with its layout's version.
pub const MARKER: &str = ".magnetite-folder";
/// In a folder from before while it is reorganized: until the marker is
/// written, it is still a folder from before, whatever was moved already.
const CONVERTING: &str = ".magnetite-converting";
/// In a folder a move made, its mark (`Config::begin_move`) until the move
/// is over.
pub(crate) const MOVED_FILE: &str = ".magnetite-moved";
/// Inside a copy that isn't finished, naming the folder it is for; gone
/// once the copy is in place.
const STAGING_MARK: &str = ".magnetite-unfinished-copy";
/// Left behind by the system's file browsers; never counts as content.
const CLUTTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Where a new Magnetite folder goes unless the user picks another place:
/// Documents, or the home folder without one.
pub fn default_location() -> Option<PathBuf> {
    let home = home_dir()?;
    let docs = home.join("Documents");
    Some(if docs.is_dir() { docs } else { home })
}

// ---------------------------------------------------------------------------
// Where the folder is
// ---------------------------------------------------------------------------

/// The per-user configuration folder, which holds only where the Magnetite
/// folder is (so that folder itself can live anywhere).
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| h.join("Library/Application Support/Magnetite"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|p| PathBuf::from(p).join("Magnetite"))
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".config")))
            .map(|p| p.join("magnetite"))
    }
}

/// Where Magnetite 0.2 and earlier saved a data folder chosen in Settings.
fn older_pointer_file() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| h.join("Library/Application Support/Tempo/data_dir.txt"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|p| PathBuf::from(p).join("Tempo").join("data_dir.txt"))
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".config")))
            .map(|p| p.join("tempo").join("data_dir.txt"))
    }
}

/// Where the Magnetite folder is, saved in the configuration folder.
#[derive(Clone, Debug)]
pub struct Config {
    dir: PathBuf,
}

const LOCATION_FILE: &str = "data-folder.txt";
/// A move in progress: the folder it leaves, then the folder it goes to.
const MOVING_FILE: &str = "data-folder-moving.txt";
/// Held while the move note is used (`Config::hold_note`).
const MOVING_LOCK: &str = "data-folder-moving.lock";

impl Config {
    pub fn user() -> Option<Self> {
        config_dir().map(|dir| Self { dir })
    }

    #[cfg(test)]
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The saved folder, if one was chosen.
    pub fn saved(&self) -> io::Result<Option<PathBuf>> {
        Ok(read_paths(&self.dir.join(LOCATION_FILE))?.into_iter().next())
    }

    /// Save `folder` as the Magnetite folder (see `can_save`). `Ok(false)`:
    /// saved, and what starts next opens it, but the drive didn't confirm
    /// it keeps the change through a power cut (a move keeps its originals).
    pub fn save(&self, folder: &Path) -> io::Result<bool> {
        self.can_save(folder)?;
        Ok(publish_paths(&self.dir.join(LOCATION_FILE), &[folder])?.is_ok())
    }

    /// Whether `folder` can be saved: a full path, not in a temporary
    /// folder, apart from this configuration folder, and one line.
    pub fn can_save(&self, folder: &Path) -> io::Result<()> {
        let refuse = |why: String| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        if !folder.is_absolute() {
            return refuse("the folder must be given by its full path".into());
        }
        if is_temporary(folder) {
            return refuse(format!("{} is a temporary folder, which your computer empties", folder.display()));
        }
        if self.overlaps(folder) {
            return refuse(format!("{} holds where Magnetite keeps note of its folder", folder.display()));
        }
        encode(folder).map(|_| ())
    }

    /// Note a move about to happen, so that a crash part way leaves the
    /// saved folder naming whichever folder holds the data (`recover_move`).
    /// Returns the move's mark, to put in the folder it makes before that
    /// folder appears (`transfer::Plan::moving`): what is found at `to`
    /// later is this move's folder only if it has that mark.
    ///
    /// There is one note: while another window's move may still need its
    /// note, this one is refused rather than replace it.
    pub fn begin_move(&self, from: &Path, to: &Path) -> io::Result<String> {
        let _held = self.hold_note()?;
        let note = self.dir.join(MOVING_FILE);
        self.recover_held(&note);
        match read_paths(&note)?.as_slice() {
            [other, going, ..] if other != from => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("Magnetite is still moving {} to {}. Try again once that's done", other.display(), going.display()),
            )),
            _ => {
                let mark = move_mark();
                write_paths(&note, &[from, to, Path::new(&mark)])?;
                Ok(mark)
            }
        }
    }

    /// The move from `from` to `to` is over, done or not: its note goes,
    /// and its mark in the folder it made. A note of any other move stays.
    pub fn end_move(&self, from: &Path, to: &Path) {
        let Ok(_held) = self.hold_note() else { return };
        let note = self.dir.join(MOVING_FILE);
        let Ok(paths) = read_paths(&note) else { return };
        if let [noted_from, noted_to, mark] = paths.as_slice() {
            if noted_from == from && noted_to == to {
                if moved_here(to, mark) {
                    let _ = fs::remove_file(to.join(MOVED_FILE));
                }
                let _ = fs::remove_file(note);
            }
        }
    }

    /// Held while the move note is read, written or removed, so that one
    /// window's look at it and another's move never cross. The file stays.
    fn hold_note(&self) -> io::Result<fs::File> {
        storage::ensure_dir(&self.dir)?;
        let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join(MOVING_LOCK))?;
        file.lock()?;
        Ok(file)
    }

    /// After a crash in the middle of a move: when the saved folder is gone
    /// and the folder it was moving to is a Magnetite folder, that is where
    /// the data is now. Anything else stays as saved.
    ///
    /// The note stays while it may still be needed: while the folder it
    /// leaves is held by the window moving it, and while the folder it went
    /// to can't be reached (a drive that isn't connected).
    pub fn recover_move(&self) {
        let note = self.dir.join(MOVING_FILE);
        if fs::symlink_metadata(&note).is_err() {
            return;
        }
        // From here to the end: a move begun or ended meanwhile waits.
        let Ok(_held) = self.hold_note() else { return };
        self.recover_held(&note);
    }

    /// `recover_move`, with the note held.
    fn recover_held(&self, note: &Path) {
        let Ok(moving) = read_paths(note) else { return };
        if moving.is_empty() {
            return;
        }
        let forget = || {
            let _ = fs::remove_file(note);
        };
        let [from, to, mark] = moving.as_slice() else {
            // Not a note this app writes.
            forget();
            return;
        };
        match self.saved() {
            Ok(saved) if saved.as_deref() == Some(from.as_path()) => {}
            // Another folder was saved since: the note is out of date, once
            // no window is moving it (that window holds one of the two).
            Ok(_) => {
                if !storage::is_held(from) && !storage::is_held(to) {
                    forget();
                }
                return;
            }
            // Unreadable for now: the note may be all that says where the
            // folder went.
            Err(_) => return,
        }
        // Following links: a saved link to a folder that was renamed away
        // leads nowhere now.
        match fs::metadata(from) {
            Ok(_) => {
                // Not moved (yet). Over only if no window holds the folder,
                // and while none can.
                if let Ok(lock) = storage::lock_data_dir(from) {
                    forget();
                    drop(lock);
                }
            }
            // Only the folder this move made, by its mark: another one
            // put there meanwhile (the move stopped before its folder
            // appeared) isn't where the data went, and the note stays.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if matches!(kind(to), Ok(Kind::Magnetite)) && moved_here(to, mark) && self.save(to).is_ok() {
                    let _ = fs::remove_file(to.join(MOVED_FILE));
                    forget();
                }
            }
            Err(_) => {}
        }
    }

    /// Where the saved folder is now, for Try again on `root`, the folder
    /// last tried as the saved one: when it is gone, a move that stopped
    /// part way may have put it elsewhere (on a drive connected since), or
    /// another window may have found where it went and saved that. A folder
    /// chosen with Find it isn't looked up here: it is that folder or none.
    pub fn where_now(&self, root: PathBuf) -> PathBuf {
        if root.is_dir() {
            return root;
        }
        self.recover_move();
        self.saved().ok().flatten().filter(|saved| saved.is_dir()).unwrap_or(root)
    }

    /// Whether this configuration folder is `path`, inside it or holds it:
    /// the Magnetite folder can't be any of those, or moving it would move
    /// the note of where it is.
    pub fn overlaps(&self, path: &Path) -> bool {
        let dir = real_path(&self.dir);
        let path = real_path(path);
        dir.starts_with(&path) || path.starts_with(&dir)
    }
}

/// A new move's mark: random, and never the same twice.
fn move_mark() -> String {
    use std::hash::{BuildHasher, Hasher};
    let random = std::hash::RandomState::new().build_hasher().finish();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{random:016x}-{now:x}-{:x}", std::process::id())
}

/// Whether the folder at `to` is the one the move marked `mark` made.
fn moved_here(to: &Path, mark: &Path) -> bool {
    let mark = mark.as_os_str().as_encoded_bytes();
    !mark.is_empty() && fs::read(to.join(MOVED_FILE)).is_ok_and(|found| found == mark)
}

/// A path as one line of a file: its bytes on Unix, UTF-8 on Windows. A
/// path with a line break in it can't be saved.
fn encode(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    let bytes = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the folder's name can't be saved"))?
        .as_bytes()
        .to_vec();
    if bytes.is_empty() || bytes.iter().any(|b| *b == b'\n' || *b == b'\r') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "folder names with line breaks can't be saved"));
    }
    Ok(bytes)
}

fn decode(line: &[u8]) -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(PathBuf::from(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(line)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(line).map(PathBuf::from).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// The paths saved in `file`, one per line. A missing file holds none.
fn read_paths(file: &Path) -> io::Result<Vec<PathBuf>> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    bytes
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
        .map(decode)
        .collect()
}

fn write_paths(file: &Path, paths: &[&Path]) -> io::Result<()> {
    publish_paths(file, paths)?
}

/// Write the paths to `file`: `Err`, nothing was written; `Ok(Err)`, the
/// file is in place (and read from now on) but its name couldn't be flushed
/// to the drive.
fn publish_paths(file: &Path, paths: &[&Path]) -> io::Result<io::Result<()>> {
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend(encode(path)?);
        bytes.push(b'\n');
    }
    storage::write_unconfirmed(file, &bytes)?;
    // Its name too, before anything that relies on it (a move) goes on.
    Ok(file.parent().map_or(Ok(()), storage::sync_dir))
}

/// How this launch's folder was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chosen {
    /// `--data-dir`.
    Flag,
    /// An environment variable, named.
    Env(&'static str),
    /// The saved folder, which Settings can change.
    Saved,
}

impl Chosen {
    /// Why the folder can't be changed in Settings, if it can't.
    pub fn locked_reason(self) -> Option<String> {
        match self {
            Chosen::Saved => None,
            Chosen::Flag => Some("Magnetite was opened with --data-dir, which chooses the folder for this launch.".into()),
            Chosen::Env(var) => Some(format!("{var} chooses the folder while it is set.")),
        }
    }
}

/// What a window or an assistant opens.
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    Open(PathBuf, Chosen),
    /// The saved folder isn't there (a drive that isn't connected, say).
    Missing(PathBuf),
    /// No folder chosen yet.
    FirstRun,
    /// The saved location can't be read.
    Unreadable(String),
}

/// The environment variables that choose the folder for a launch.
const ENV_VARS: [&str; 2] = ["MAGNETITE_DIR", "TEMPO_DIR"];

/// Decide which folder to open: `--data-dir`, then the environment, then
/// the saved folder.
pub fn startup(flag: Option<PathBuf>, config: Option<&Config>) -> Startup {
    if let Some(path) = flag {
        return Startup::Open(path, Chosen::Flag);
    }
    if let Some((var, path)) = ENV_VARS.iter().find_map(|var| std::env::var_os(var).filter(|p| !p.is_empty()).map(|p| (*var, p))) {
        return Startup::Open(PathBuf::from(path), Chosen::Env(var));
    }
    let Some(config) = config else {
        return Startup::Unreadable("Magnetite couldn't find your home folder to keep its settings in.".into());
    };
    config.recover_move();
    match config.saved() {
        Ok(Some(folder)) => match fs::metadata(&folder) {
            Ok(meta) if meta.is_dir() => Startup::Open(folder, Chosen::Saved),
            _ => Startup::Missing(folder),
        },
        Ok(None) => Startup::FirstRun,
        Err(e) => Startup::Unreadable(format!("Magnetite couldn't read where its folder is: {e}")),
    }
}

// ---------------------------------------------------------------------------
// What a folder holds
// ---------------------------------------------------------------------------

/// What is at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Missing,
    NotAFolder,
    /// Nothing in it (system clutter and a lock aside).
    Empty,
    /// A Magnetite folder.
    Magnetite,
    /// A folder laid out by Magnetite 0.2 and earlier.
    Older,
    /// A Magnetite folder from a newer version, laid out in a way this one
    /// doesn't know.
    Newer,
    /// Someone else's folder.
    Other,
}

/// Files only Magnetite 0.2 and earlier keep at a folder's top.
const OLDER_FILES: [&str; 5] = ["tasks.json", "calendar.json", "settings.json", "archive.jsonl", "task-history.jsonl"];
/// Files Magnetite set aside because they couldn't be read
/// (`tasks.json.corrupt-…`), kept beside the file they replaced.
const SET_ASIDE: [&str; 3] = ["tasks.json", "calendar.json", "settings.json"];

fn set_aside(name: &str, file: &str) -> bool {
    name.strip_prefix(file).is_some_and(|rest| rest.starts_with(".corrupt-"))
}

/// A data file of Magnetite 0.2 and earlier, by name, at a folder's top.
fn older_file(name: &str) -> bool {
    OLDER_FILES.contains(&name) || SET_ASIDE.iter().any(|file| set_aside(name, file))
}

pub fn kind(path: &Path) -> io::Result<Kind> {
    kind_of(path, true)
}

/// [`kind`], with the folder's lock file counted as a sign of a folder
/// from before only when `lock_counts`: not a lock file this launch made.
pub fn kind_of(path: &Path, lock_counts: bool) -> io::Result<Kind> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Kind::Missing),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok(Kind::NotAFolder);
    }
    match fs::read(path.join(MARKER)) {
        Ok(bytes) => {
            // A damaged marker still marks the folder.
            return Ok(if Marked::read(&bytes) == Marked::Newer { Kind::Newer } else { Kind::Magnetite });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let (mut empty, mut older, mut locked, mut notes, mut converting) = (true, false, false, false, false);
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            empty = false;
            continue;
        };
        if name == LOCK_FILE {
            locked = lock_counts;
            continue;
        }
        if name == CONVERTING {
            converting = true;
            continue;
        }
        if CLUTTER.contains(&name) {
            continue;
        }
        empty = false;
        // Only files count: a folder called tasks.json isn't Magnetite's.
        let is_file = || fs::metadata(entry.path()).is_ok_and(|m| m.is_file());
        if older_file(name) && is_file() {
            older = true;
        } else if name == "notes" {
            notes = true;
        }
    }
    // The layout's own files, from a folder whose marker was lost.
    let current = Layout::seen(path)?.is_some();
    // Older files win over the layout's: a reorganization that stopped part
    // way carries on (marked, in case only exports were left to move, after
    // any of the data had gone into its folder).
    let begun = converting && (notes || current || moved_data(path));
    Ok(if older || (notes && locked && !current) || begun {
        Kind::Older
    } else if current {
        Kind::Magnetite
    } else if empty {
        Kind::Empty
    } else {
        Kind::Other
    })
}

/// Give `root` the layout's folders and mark it as a Magnetite folder.
/// Leaves what is there alone, with the names it has.
pub fn init(root: &Path) -> io::Result<()> {
    storage::ensure_dir(root)?;
    if fs::symlink_metadata(root.join(MARKER)).is_err() {
        let layout = match Layout::seen(root)? {
            Some(layout) => layout,
            // Someone's own "Notes" isn't taken for Magnetite's.
            None if fs::read_dir(root)?.flatten().any(|e| e.file_name().eq_ignore_ascii_case("notes")) => Layout::Old,
            None => Layout::Capitals,
        };
        // First: without it, these names alone don't say whose they are.
        mark(root, layout)?;
    }
    storage::Storage::new(root.to_path_buf()).ensure_dirs()
}

fn mark(root: &Path, layout: Layout) -> io::Result<()> {
    match storage::atomic_create(&root.join(MARKER), &layout.marker()) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Make a new folder that only its owner can open.
pub fn make_private_dir(path: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// What `prepare` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Prepared {
    Ready,
    /// A folder from before was reorganized into the layout.
    Converted,
}

/// Make `root` ready to open, holding its lock: write the layout's folders
/// and marker, and reorganize a folder from before. `adopt` also takes an
/// unmarked folder with other files in it (`--data-dir` names one on purpose).
pub fn prepare(root: &Path, adopt: bool) -> Result<Prepared, String> {
    prepare_locked(root, adopt, false)
}

/// [`prepare`], for a folder whose lock file was made just now (`made`):
/// that lock isn't a sign of a folder from before.
pub fn prepare_locked(root: &Path, adopt: bool, made: bool) -> Result<Prepared, String> {
    let shown = root.display();
    match kind_of(root, !made).map_err(|e| format!("Couldn't look in {shown}: {e}"))? {
        Kind::Magnetite => {
            // A copy's mark a crash left as the copy went in (`transfer::copy`).
            let _ = fs::remove_file(root.join(STAGING_MARK));
            // Folders that were being renamed, before any is made again.
            let twice = layout::settle(root)
                .map_err(|e| format!("Magnetite's own folders in {shown} were being renamed, and one can't be: {e}. Close other apps that use them, then try again. Nothing is lost."))?;
            for [other, used] in twice {
                storage::warn(format!("There's both \u{201c}{other}\u{201d} and \u{201c}{used}\u{201d} in {shown}. Magnetite uses \u{201c}{used}\u{201d}. If you miss something, look in \u{201c}{other}\u{201d}."));
            }
            if let Some(says) = layout::elsewhere_says(root) {
                storage::warn(says);
            }
            init(root).map(|_| Prepared::Ready).map_err(|e| format!("Couldn't set up {shown}: {e}"))
        }
        Kind::Empty => init(root).map(|_| Prepared::Ready).map_err(|e| format!("Couldn't set up {shown}: {e}")),
        Kind::Other if adopt => init(root).map(|_| Prepared::Ready).map_err(|e| format!("Couldn't set up {shown}: {e}")),
        Kind::Older => convert_in_place(root).map(|_| Prepared::Converted).map_err(|e| format!("Couldn't reorganize {shown}: {e}")),
        Kind::Missing => Err(format!("{shown} isn't there.")),
        Kind::NotAFolder => Err(format!("{shown} is a file, not a folder.")),
        Kind::Newer => Err(format!("{shown} was set up by a newer version of Magnetite. Update Magnetite to open it.")),
        Kind::Other => Err(format!("{shown} doesn't look like a Magnetite folder anymore.")),
    }
}

// ---------------------------------------------------------------------------
// Folders from before
// ---------------------------------------------------------------------------

/// One thing in a folder from before, and where it goes in the layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldItem {
    pub from: PathBuf,
    /// Relative to the Magnetite folder.
    pub to: PathBuf,
}

/// The layout's folder for a data file of Magnetite 0.2 and earlier.
fn data_folder(name: &str) -> Option<&'static str> {
    match name {
        "tasks.json" | "task-history.jsonl" | "archive.jsonl" => Some(TASKS_DIR),
        "calendar.json" => Some(CALENDAR_DIR),
        "settings.json" => Some(SETTINGS_DIR),
        _ if set_aside(name, "tasks.json") => Some(TASKS_DIR),
        _ if set_aside(name, "calendar.json") => Some(CALENDAR_DIR),
        _ if set_aside(name, "settings.json") => Some(SETTINGS_DIR),
        _ => None,
    }
}

/// Whether any of the data a reorganization moves is in its folder now
/// (`Calendar/calendar.json`, say). Not through a link.
fn moved_data(root: &Path) -> bool {
    let dirs = [TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR].into_iter().flat_map(|dir| [Layout::Old, Layout::Lowercase].map(|l| (dir, l.name(dir))));
    dirs.into_iter().any(|(dir, name)| {
        let path = root.join(name);
        fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir())
            && fs::read_dir(&path).is_ok_and(|entries| {
                entries.flatten().any(|e| {
                    e.file_name().to_str().is_some_and(|name| data_folder(name) == Some(dir)) && e.file_type().is_ok_and(|t| t.is_file())
                })
            })
    })
}

/// A tasks export Magnetite wrote at the folder's top: `export-2026-12-01.md`.
fn tasks_export(name: &str) -> bool {
    name.strip_prefix("export-").and_then(|rest| rest.strip_suffix(".md")).is_some_and(dated)
}

/// An export Magnetite wrote into an exports folder (the file at `path`):
/// tasks as above, a calendar as `Name 2026-12-01.ics` that says Magnetite
/// made it. Other files there aren't ours.
fn export_file(name: &str, path: &Path) -> bool {
    let calendar = || name.strip_suffix(".ics").and_then(|rest| rest.rsplit_once(' ')).is_some_and(|(_, date)| dated(date));
    tasks_export(name) || (calendar() && made_by_magnetite(path))
}

/// Whether the calendar file at `path` names Magnetite as what made it, as
/// every calendar it exported does (near the top).
fn made_by_magnetite(path: &Path) -> bool {
    use std::io::Read;
    let mut head = Vec::new();
    let read = fs::File::open(path).and_then(|file| file.take(4096).read_to_end(&mut head));
    read.is_ok() && head.split(|b| *b == b'\n').any(|line| line.strip_suffix(b"\r").unwrap_or(line) == ICS_PRODID)
}

/// The line every calendar Magnetite exported has (`ics.rs`).
const ICS_PRODID: &[u8] = b"PRODID:-//Magnetite//Calendar//EN";

fn dated(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// How the folders are spelled that a folder from before is reorganized
/// into: as those that are there already, or as they always were.
fn older_layout(root: &Path) -> io::Result<Layout> {
    Ok(Layout::seen(root)?.unwrap_or(Layout::Old))
}

/// What Magnetite 0.2 and earlier kept in `root`, and where each goes:
/// its files by name, the notes folder whole, and from an exports folder
/// only the exports Magnetite wrote. What a reorganization that stopped part
/// way already put in the layout counts too. Anything else (another app's
/// files, if the folder is shared) stays. Two items that would land in one
/// place are refused, so neither is lost.
pub fn older_items(root: &Path) -> io::Result<Vec<OldItem>> {
    let layout = older_layout(root)?;
    let mut items = Vec::new();
    // Files Magnetite wrote inside one of `root`'s folders (never through a link).
    let inside = |items: &mut Vec<OldItem>, dir: &Path, to: &str, ours: &dyn Fn(&str, &Path) -> bool| -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file() && name.to_str().is_some_and(|name| ours(name, &entry.path())) {
                items.push(OldItem { from: entry.path(), to: Path::new(to).join(name) });
            }
        }
        Ok(())
    };
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        // A link to the notes folder comes as the link; a link isn't
        // followed into anywhere else.
        let real_dir = entry.file_type()?.is_dir();
        let is_dir = real_dir || fs::metadata(&path).is_ok_and(|m| m.is_dir());
        if is_dir && (name == "notes" || name == layout.name(NOTES_DIR)) {
            items.push(OldItem { from: path, to: PathBuf::from(layout.name(NOTES_DIR)) });
        } else if is_dir {
            if !real_dir {
                continue;
            }
            if name == "exports" || name == EXPORTS_DIR {
                inside(&mut items, &path, layout.name(EXPORTS_DIR), &export_file)?;
            } else if let Some(dir) = [TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR].into_iter().find(|&dir| name == layout.name(dir)) {
                inside(&mut items, &path, name, &|file, _| data_folder(file) == Some(dir))?;
            }
        } else if let Some(dir) = data_folder(name) {
            items.push(OldItem { from: path, to: Path::new(layout.name(dir)).join(name) });
        } else if tasks_export(name) && entry.file_type()?.is_file() {
            // An export Magnetite wrote is a file, never a link.
            items.push(OldItem { from: path, to: Path::new(layout.name(EXPORTS_DIR)).join(name) });
        }
    }
    // Folders first, then files; each in name order, so the order is the
    // same on every run.
    items.sort_by(|a, b| (a.to.components().count(), &a.to).cmp(&(b.to.components().count(), &b.to)));
    // Letter case aside: some drives can't tell the names apart.
    let mut places = std::collections::HashMap::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        if let Some(first) = places.insert(item.to.to_string_lossy().to_lowercase(), i) {
            let (a, b) = (&items[first], item);
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "both {} and {} belong in {}. Move one of them out of the folder, then try again",
                    a.from.display(),
                    b.from.display(),
                    a.to.display()
                ),
            ));
        }
    }
    Ok(items)
}

/// Whether two paths name the same entry (one name on a drive that ignores
/// letter case, say).
pub(crate) fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::symlink_metadata(a), fs::symlink_metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev() && x.ino() == y.ino())
    }
    #[cfg(not(unix))]
    {
        let same_name = match (a.file_name().and_then(OsStr::to_str), b.file_name().and_then(OsStr::to_str)) {
            (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
            _ => false,
        };
        let parent = |p: &Path| p.parent().and_then(|p| fs::canonicalize(p).ok());
        same_name && fs::symlink_metadata(b).is_ok() && parent(a).is_some() && parent(a) == parent(b)
    }
}

/// Reorganize a folder from before where it is, holding its lock. Each item
/// is renamed to its new place in one step, so a crash part way leaves
/// every item in one place or the other and the next start carries on. The
/// marker is written last.
pub fn convert_in_place(root: &Path) -> io::Result<()> {
    let (layout, items) = (older_layout(root)?, older_items(root)?);
    // Each of the layout's folders can be made, before anything moves: a
    // file in the way is said now, not once half the items have gone.
    for dir in storage::SUBFOLDERS {
        let at = root.join(layout.name(dir));
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            // A link to a folder (one made on purpose); nothing moves
            // through it (below).
            Ok(meta) if meta.file_type().is_symlink() && fs::metadata(&at).is_ok_and(|m| m.is_dir()) => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} isn't a folder, and Magnetite needs a folder there. Move or rename it, then open Magnetite again", at.display()),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    // A link that leads somewhere by a way from where it is would lead
    // nowhere once it goes into a folder below: said before anything moves.
    for item in &items {
        let deeper = item.to.components().count() > item.from.strip_prefix(root).map_or(1, |rest| rest.components().count());
        let relative = fs::symlink_metadata(&item.from).is_ok_and(|m| m.file_type().is_symlink())
            && fs::read_link(&item.from).is_ok_and(|target| target.is_relative());
        if deeper && relative {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a link that leads to its file from where it is, so it would lead nowhere in {}. Put the file itself there instead, then open Magnetite again",
                    item.from.display(),
                    root.join(&item.to).parent().unwrap_or(root).display()
                ),
            ));
        }
    }
    // Nothing goes through a link: a layout folder that is one would take
    // the file out of the Magnetite folder.
    for item in &items {
        let mut at = root.to_path_buf();
        let parents: Vec<_> = item.to.parent().map(|p| p.components().collect()).unwrap_or_default();
        for part in parents {
            at.push(part);
            if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is a link, and Magnetite won't move files through it. Put a folder there instead, then open Magnetite again", at.display()),
                ));
            }
        }
    }
    let mark = root.join(CONVERTING);
    storage::atomic_write(&mark, b"")?;
    for item in items {
        let to = root.join(&item.to);
        // Already there: put there before a stop, or `exports/x` and
        // `Exports/x` are one name on this drive.
        if item.from == to || same_entry(&item.from, &to) {
            continue;
        }
        if let Some(parent) = to.parent() {
            storage::ensure_dir(parent)?;
        }
        match storage::rename_no_replace(&item.from, &to) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "both {} and {} exist. Move one of them out of the folder, then open Magnetite again",
                        item.from.display(),
                        to.display()
                    ),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    // An exports folder that held only exports is left empty.
    if fs::symlink_metadata(root.join("exports")).is_ok_and(|m| m.is_dir()) && !same_entry(&root.join("exports"), &root.join(layout.name(EXPORTS_DIR))) {
        let _ = fs::remove_dir(root.join("exports"));
    }
    // Last, with the names used above.
    for dir in storage::SUBFOLDERS {
        storage::ensure_dir(&root.join(layout.name(dir)))?;
    }
    self::mark(root, layout)?;
    let _ = fs::remove_file(mark);
    Ok(())
}

/// Data from Magnetite 0.2 and earlier, found when no folder is saved yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub folder: PathBuf,
    pub notes: usize,
    pub tasks: usize,
    /// When something in it last changed.
    pub changed: Option<SystemTime>,
    /// It is in a temporary folder (a copy made for a test, say).
    pub temporary: bool,
    /// It was the folder chosen in Settings.
    pub chosen: bool,
    /// Everything in it was counted (nothing unreadable, not too big).
    pub counted: bool,
}

impl Found {
    /// "14 notes and 23 tasks".
    pub fn summary(&self) -> String {
        let count = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        let text = match (self.notes, self.tasks) {
            (0, 0) => "No notes or tasks".to_owned(),
            (n, 0) => count(n, "note", "notes"),
            (0, t) => count(t, "task", "tasks"),
            (n, t) => format!("{} and {}", count(n, "note", "notes"), count(t, "task", "tasks")),
        };
        match (self.counted, self.notes + self.tasks) {
            (true, _) => text,
            (false, 0) => "Couldn't count what's in it".to_owned(),
            (false, _) => format!("At least {text}"),
        }
    }
}

/// Look for data from before: the folder 0.2 saved as chosen, and its
/// default folder (`Documents/Tempo`, or `Tempo` in the home folder).
/// The most useful comes first.
pub fn find_older() -> Vec<Found> {
    // Read as 0.2 read it: the whole file, spaces around it trimmed.
    let chosen = older_pointer_file()
        .and_then(|file| fs::read_to_string(file).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .map(PathBuf::from);
    let home = home_dir();
    let defaults = home.iter().flat_map(|h| [h.join("Documents").join("Tempo"), h.join("Tempo")]);
    find_older_in(chosen, defaults)
}

fn find_older_in(chosen: Option<PathBuf>, defaults: impl Iterator<Item = PathBuf>) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let candidates = chosen.iter().map(|p| (p.clone(), true)).chain(defaults.map(|p| (p, false)));
    for (folder, was_chosen) in candidates {
        if !folder.is_absolute() || !matches!(kind(&folder), Ok(Kind::Older)) {
            continue;
        }
        let real = fs::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
        if found.iter().any(|f| fs::canonicalize(&f.folder).unwrap_or_else(|_| f.folder.clone()) == real) {
            continue;
        }
        // Where 0.2 kept them, or where a reorganization that stopped part
        // way put them.
        let notes_dir = [folder.join("notes"), folder.join(NOTES_DIR), folder.join(Layout::Capitals.name(NOTES_DIR))].into_iter().find(|d| d.is_dir()).unwrap_or_else(|| folder.join("notes"));
        let (notes, mut changed, mut counted) = count_notes(&notes_dir);
        for file in OLDER_FILES {
            if let Ok(time) = fs::metadata(folder.join(file)).and_then(|m| m.modified()) {
                changed = changed.max(Some(time));
            }
        }
        let tasks_file = [folder.join(storage::TASKS_FILE), folder.join(TASKS_DIR).join(storage::TASKS_FILE)]
            .into_iter()
            .find(|f| f.is_file())
            .unwrap_or_else(|| folder.join(storage::TASKS_FILE));
        let tasks = count_tasks(&tasks_file).unwrap_or_else(|| {
            counted = false;
            0
        });
        found.push(Found { temporary: is_temporary(&real), folder, notes, tasks, changed, chosen: was_chosen, counted });
    }
    // Real folders before temporary ones, then the most notes and tasks.
    found.sort_by_key(|f| (f.temporary, std::cmp::Reverse(f.notes + f.tasks), !f.chosen));
    found
}

/// The documents in a notes folder (not their versions or the trash), when
/// the newest changed, and whether all were counted: it stops after a while
/// on a huge folder, and skips what it can't read.
fn count_notes(dir: &Path) -> (usize, Option<SystemTime>, bool) {
    const LOOK_AT_MOST: usize = 20_000;
    let (mut notes, mut changed, mut looked, mut counted) = (0, None, 0, true);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                counted = false;
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                counted = false;
                continue;
            };
            looked += 1;
            if looked > LOOK_AT_MOST {
                return (notes, changed, false);
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                counted = false;
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && crate::notes::format::Format::of(name).is_some() {
                notes += 1;
                if let Ok(time) = entry.metadata().and_then(|m| m.modified()) {
                    changed = changed.max(Some(time));
                }
            }
        }
    }
    (notes, changed, counted)
}

/// The tasks in a tasks file: none without one, `None` when it can't be read.
fn count_tasks(file: &Path) -> Option<usize> {
    #[derive(serde::Deserialize)]
    struct Tasks {
        #[serde(default)]
        tasks: Vec<serde::de::IgnoredAny>,
    }
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice::<Tasks>(&bytes).ok().map(|t| t.tasks.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(0),
        Err(_) => None,
    }
}

// ---------------------------------------------------------------------------
// The folder's own name
// ---------------------------------------------------------------------------

/// The name `root` gets when its folders are spelled as in `layout`, if it
/// has the usual one in other letters. A name someone chose stays.
pub fn top_rename(root: &Path, layout: Layout) -> Option<(String, &'static str)> {
    let name = root.file_name()?.to_str()?;
    let to = layout.top();
    (name != to && name.eq_ignore_ascii_case(to)).then(|| (name.to_owned(), to))
}

/// Call the Magnetite folder `root` `name`, holding its lock, and save where
/// it is. Returns its path. After an error it is where it was.
pub fn rename_top(config: &Config, root: &Path, name: &str) -> Result<PathBuf, String> {
    let failed = |e: io::Error| format!("The Magnetite folder keeps its name: {e}.");
    if fs::symlink_metadata(root).map_err(failed)?.file_type().is_symlink() {
        return Err("The Magnetite folder keeps its name, because it is opened through a link.".into());
    }
    let to = root.with_file_name(name);
    config.can_save(&to).map_err(failed)?;
    // On a drive that ignores capitals, either name leads there whatever
    // happens in between.
    if same_entry(root, &to) {
        fs::rename(root, &to).map_err(failed)?;
        storage::sync_move(root, &to);
        return match config.save(&to) {
            Err(e) if fs::rename(&to, root).is_ok() => Err(failed(e)),
            _ => Ok(to),
        };
    }
    if fs::symlink_metadata(&to).is_ok() {
        return Err(format!("The Magnetite folder keeps its name, because there's already a \u{201c}{name}\u{201d} beside it."));
    }
    // Noted as any move is, so a crash part way finds it again.
    let mark = config.begin_move(root, &to).map_err(failed)?;
    let marked = root.join(MOVED_FILE);
    let mut moved = storage::atomic_write(&marked, mark.as_bytes()).and_then(|()| storage::rename_no_replace(root, &to));
    if let (Ok(()), Err(e)) = (&moved, moved.is_ok().then(|| config.save(&to)).transpose()) {
        if storage::rename_no_replace(&to, root).is_err() {
            // It can't go back either. The note of the move stays, so the
            // next launch finds it there.
            storage::warn(format!("Magnetite couldn't save where its folder is now ({e}). It looks for it again the next time it opens."));
            return Ok(to);
        }
        moved = Err(e);
    }
    if moved.is_err() {
        let _ = fs::remove_file(&marked);
    }
    config.end_move(root, &to);
    moved.map(|_| to).map_err(failed)
}

// ---------------------------------------------------------------------------
// Choosing a folder
// ---------------------------------------------------------------------------

/// A place the user chose for the Magnetite folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Nothing there yet, or an empty folder: a new Magnetite folder.
    New(PathBuf),
    /// A Magnetite folder is there already.
    Existing(PathBuf),
    /// A folder from Magnetite 0.2 or earlier, reorganized when it is used.
    Older(PathBuf),
}

impl Target {
    pub fn path(&self) -> &Path {
        match self {
            Target::New(p) | Target::Existing(p) | Target::Older(p) => p,
        }
    }
}

/// A folder to switch to, and what to do to get there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub target: Target,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Copy or move a folder's data into the new one (`Target::New` only).
    Bring(transfer::Source, transfer::Mode),
    /// Start an empty folder (`Target::New` only).
    Fresh,
    /// Open the folder that is there (`Target::Existing` or `Target::Older`).
    Use,
}

/// Check the folder named `name` in `location` as the Magnetite folder,
/// `current` being the one in use (if any).
pub fn check(location: &Path, name: &str, current: Option<&Path>) -> Result<Target, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the folder a name.".into());
    }
    if crate::notes::store::sanitize_component(name).as_deref() != Some(name) {
        return Err("A folder name can't start with a dot, end with a dot or space, or use / \\ : * ? \" < > |.".into());
    }
    if location.as_os_str().is_empty() {
        return Err("Choose where the folder goes.".into());
    }
    if !location.is_absolute() {
        return Err(format!("\u{201c}{}\u{201d} isn't a full path. Choose the place with Choose\u{2026}", location.display()));
    }
    let place = match fs::canonicalize(location) {
        Ok(place) => place,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(format!("{} doesn't exist.", location.display())),
        Err(e) => return Err(format!("Couldn't open {}: {e}", location.display())),
    };
    if !place.is_dir() {
        return Err(format!("{} isn't a folder.", location.display()));
    }
    check_path(resolved(place.join(name))?, current)
}

/// A Magnetite folder (or one from before) chosen as it is, by its exact
/// path: the name rules for a new folder don't apply to it.
pub fn check_folder(path: &Path, current: Option<&Path>) -> Result<Target, String> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(format!("{} can't be used. Choose another folder.", path.display()));
    };
    let parent = fs::canonicalize(parent).map_err(|e| format!("Couldn't open {}: {e}", parent.display()))?;
    match check_path(resolved(parent.join(name))?, current)? {
        Target::New(path) => Err(format!("{} isn't a Magnetite folder any more. Choose it again.", path.display())),
        target => Ok(target),
    }
}

/// A link stands for the folder it leads to: that folder is what is saved,
/// moved and found again after a crash.
fn resolved(path: PathBuf) -> Result<PathBuf, String> {
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => match fs::canonicalize(&path) {
            Ok(real) => Ok(real),
            Err(_) => Err(format!("{} is a link to something that isn't there. Choose another name.", path.display())),
        },
        _ => Ok(path),
    }
}

/// The checks of `check` for the folder's full path.
fn check_path(path: PathBuf, current: Option<&Path>) -> Result<Target, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if encode(&path).is_err() {
        return Err("That folder's path can't be saved. Choose another place.".into());
    }
    if is_temporary(&path) {
        return Err(format!(
            "{} is in a temporary folder, which your computer empties. Choose a place like Documents.",
            path.display()
        ));
    }
    if in_app_bundle(&path) {
        return Err("Magnetite can't keep its folder inside an app. Choose a place like Documents.".into());
    }
    if is_protected(&path) {
        return Err(format!("{} belongs to your computer or holds other things. Choose a folder of its own.", path.display()));
    }
    if Config::user().is_some_and(|config| config.overlaps(&path)) {
        return Err(format!("{} holds Magnetite's own settings. Choose another place.", path.display()));
    }
    if let Some(current) = current {
        let current = fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
        if path == current {
            return Err("That's the folder Magnetite uses now.".into());
        }
        if path.starts_with(&current) {
            return Err("The new folder can't be inside the one Magnetite uses now.".into());
        }
        if current.starts_with(&path) {
            return Err("The new folder can't hold the one Magnetite uses now.".into());
        }
    }
    match kind(&path).map_err(|e| format!("Couldn't look in {}: {e}", path.display()))? {
        Kind::Missing | Kind::Empty => Ok(Target::New(path)),
        Kind::Magnetite => Ok(Target::Existing(path)),
        Kind::Older => Ok(Target::Older(path)),
        Kind::Newer => Err(format!("{} was set up by a newer version of Magnetite. Update Magnetite to use it.", path.display())),
        Kind::NotAFolder => Err(format!("There's a file called {name} there. Choose another name.")),
        Kind::Other => Err(format!("There's already a folder called {name} there, with other things in it. Choose another name.")),
    }
}

/// Folders the system empties: the temporary folders, and on macOS
/// everything under /private/var/folders (including App Translocation).
fn temporary_roots() -> Vec<PathBuf> {
    let mut roots = vec![std::env::temp_dir()];
    #[cfg(unix)]
    roots.extend(["/tmp", "/var/tmp", "/private/tmp", "/private/var/tmp", "/var/folders", "/private/var/folders", "/dev/shm", "/run/user"].map(PathBuf::from));
    #[cfg(windows)]
    {
        for var in ["TEMP", "TMP"] {
            if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
                roots.push(PathBuf::from(p));
            }
        }
        if let Some(p) = std::env::var_os("SystemRoot").filter(|p| !p.is_empty()) {
            roots.push(PathBuf::from(p).join("Temp"));
        }
        if let Some(p) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) {
            roots.push(PathBuf::from(p).join("Temp"));
        }
    }
    let real: Vec<PathBuf> = roots.iter().filter_map(|r| fs::canonicalize(r).ok()).collect();
    roots.extend(real);
    roots
}

/// Whether `path` is in a folder the system empties.
pub fn is_temporary(path: &Path) -> bool {
    let real = real_path(path);
    temporary_roots().iter().any(|root| real.starts_with(root) || path.starts_with(root))
}

/// `path` with its links resolved, as far as it exists.
pub fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(real) = fs::canonicalize(base) {
            return rest.iter().rev().fold(real, |p, part: &&OsStr| p.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

pub fn in_app_bundle(path: &Path) -> bool {
    cfg!(target_os = "macos")
        && path.ancestors().any(|a| a.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
}

/// A drive's top, the home folder, a standard folder in it (Documents,
/// Desktop, ...) or one of the system's: never a Magnetite folder itself.
pub fn is_protected(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return true };
    let home = home_dir().map(|h| fs::canonicalize(&h).unwrap_or(h));
    if home.as_deref() == Some(path) {
        return true;
    }
    const STANDARD: [&str; 13] = [
        "Desktop", "Documents", "Downloads", "Library", "Pictures", "Music", "Movies", "Videos", "Public", "Applications",
        "AppData", "OneDrive", "Dropbox",
    ];
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
    if home.as_deref() == Some(parent) && STANDARD.iter().any(|s| s.eq_ignore_ascii_case(name)) {
        return true;
    }
    #[cfg(unix)]
    const SYSTEM: &[&str] = &[
        "/bin", "/boot", "/dev", "/etc", "/lib", "/proc", "/sbin", "/sys", "/usr", "/System", "/Library", "/Applications",
        "/private/etc", "/opt",
    ];
    #[cfg(windows)]
    const SYSTEM: &[&str] = &[];
    if SYSTEM.iter().any(|s| path.starts_with(s)) {
        return true;
    }
    #[cfg(windows)]
    {
        for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
                let p = PathBuf::from(p);
                let p = fs::canonicalize(&p).unwrap_or(p);
                if path.starts_with(&p) {
                    return true;
                }
            }
        }
    }
    false
}

/// After a move, take away what is left of `folder` that is only
/// Magnetite's (its lock, the assistants' endpoint, system clutter), then
/// the folder itself if that leaves it empty. Anything else stays, and so
/// does a standard folder like the Desktop.
///
/// `lock` is the folder's lock, held until its file is gone: a window that
/// opens the folder meanwhile then makes a lock file of its own and is its
/// only writer. Removed after letting go, the name could be taken from a
/// window that already holds it.
pub fn remove_if_emptied(folder: &Path, lock: Option<fs::File>) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    let mut others = false;
    let mut ours = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let mine = name.to_str().is_some_and(|n| n == LOCK_FILE || n == crate::mcp::bridge::ENDPOINT_FILE || CLUTTER.contains(&n));
        if mine && entry.file_type().is_ok_and(|t| t.is_file()) {
            ours.push(entry.path());
        } else {
            others = true;
        }
    }
    if others || is_protected(folder) {
        // Only the lock and endpoint go: they mean nothing without the data.
        for path in ours.iter().filter(|p| p.file_name().is_some_and(|n| n == crate::mcp::bridge::ENDPOINT_FILE || (n == LOCK_FILE && lock.is_some()))) {
            let _ = fs::remove_file(path);
        }
        drop(lock);
        return;
    }
    for path in ours.iter().filter(|p| lock.is_some() || p.file_name().is_none_or(|n| n != LOCK_FILE)) {
        let _ = fs::remove_file(path);
    }
    drop(lock);
    let _ = fs::remove_dir(folder);
}

#[cfg(test)]
mod tests;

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

use crate::storage::{self, CALENDAR_DIR, EXPORTS_DIR, LOCK_FILE, NOTES_DIR, SETTINGS_DIR, TASKS_DIR};

/// The name a new Magnetite folder gets unless the user picks another.
pub const DEFAULT_NAME: &str = "Magnetite";
/// Marks a folder as a Magnetite folder, with its layout's version.
pub const MARKER: &str = ".magnetite-folder";
/// The layout this version writes and reads.
const LAYOUT: u64 = 1;
const MARKER_TEXT: &[u8] = b"{\"layout\":1}\n";
/// Where a folder from before is renamed to while it is reorganized in
/// place, so its `exports` can become `Exports` on a drive that ignores
/// letter case.
const OLD_EXPORTS: &str = ".magnetite-old-exports";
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

    /// Save `folder` as the Magnetite folder. Only a full path that isn't
    /// a temporary folder is saved.
    pub fn save(&self, folder: &Path) -> io::Result<()> {
        if !folder.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the folder must be given by its full path"));
        }
        if is_temporary(folder) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a temporary folder", folder.display())));
        }
        write_paths(&self.dir.join(LOCATION_FILE), &[folder])
    }

    /// Note a move about to happen, so that a crash part way leaves the
    /// saved folder naming whichever folder holds the data (`recover_move`).
    pub fn begin_move(&self, from: &Path, to: &Path) -> io::Result<()> {
        write_paths(&self.dir.join(MOVING_FILE), &[from, to])
    }

    /// The move is over, done or not.
    pub fn end_move(&self) {
        let _ = fs::remove_file(self.dir.join(MOVING_FILE));
    }

    /// After a crash in the middle of a move: when the saved folder is gone
    /// and the folder it was moving to is a Magnetite folder, that is where
    /// the data is now. Anything else stays as saved.
    pub fn recover_move(&self) {
        let Ok(moving) = read_paths(&self.dir.join(MOVING_FILE)) else { return };
        if let [from, to] = moving.as_slice() {
            let saved = self.saved().ok().flatten();
            if saved.as_deref() == Some(from.as_path())
                && matches!(fs::symlink_metadata(from), Err(e) if e.kind() == io::ErrorKind::NotFound)
                && matches!(kind(to), Ok(Kind::Magnetite))
                && self.save(to).is_err()
            {
                // Keep the note for the next start to try again.
                return;
            }
        }
        self.end_move();
    }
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
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend(encode(path)?);
        bytes.push(b'\n');
    }
    storage::atomic_write(file, &bytes)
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

pub fn kind(path: &Path) -> io::Result<Kind> {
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
            let layout = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v.get("layout")?.as_u64());
            // A damaged marker still marks the folder.
            return Ok(if layout.is_some_and(|l| l > LAYOUT) { Kind::Newer } else { Kind::Magnetite });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let (mut empty, mut older, mut locked, mut notes, mut current) = (true, false, false, false, false);
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            empty = false;
            continue;
        };
        if name == LOCK_FILE {
            locked = true;
            continue;
        }
        if CLUTTER.contains(&name) {
            continue;
        }
        empty = false;
        if OLDER_FILES.contains(&name) || name == OLD_EXPORTS {
            older = true;
        } else if name == "notes" {
            notes = true;
        } else if name == NOTES_DIR {
            current = true;
        }
    }
    // The layout's own files, from a folder whose marker was lost.
    current = current
        || path.join(TASKS_DIR).join(storage::TASKS_FILE).is_file()
        || path.join(SETTINGS_DIR).join(storage::SETTINGS_FILE).is_file();
    // Older files win over the layout's: a reorganization that stopped part
    // way carries on.
    Ok(if older || (notes && locked && !current) {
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
/// Leaves what is there alone.
pub fn init(root: &Path) -> io::Result<()> {
    storage::Storage::new(root.to_path_buf()).ensure_dirs()?;
    match storage::atomic_create(&root.join(MARKER), MARKER_TEXT) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Make a new folder that only its owner can open.
pub fn make_private_dir(path: &Path) -> io::Result<()> {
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
    let shown = root.display();
    match kind(root).map_err(|e| format!("Couldn't look in {shown}: {e}"))? {
        Kind::Magnetite | Kind::Empty => init(root).map(|_| Prepared::Ready).map_err(|e| format!("Couldn't set up {shown}: {e}")),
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

/// Where a file or folder at the top of a folder from before goes, by name.
fn new_place(name: &str, is_dir: bool) -> Option<PathBuf> {
    let into = |dir: &str| Some(Path::new(dir).join(name));
    let set_aside = |file: &str| name.strip_prefix(file).is_some_and(|rest| rest.starts_with(".corrupt-"));
    if is_dir {
        return (name == "notes").then(|| PathBuf::from(NOTES_DIR));
    }
    match name {
        "tasks.json" | "task-history.jsonl" | "archive.jsonl" => into(TASKS_DIR),
        "calendar.json" => into(CALENDAR_DIR),
        "settings.json" => into(SETTINGS_DIR),
        _ if set_aside("tasks.json") => into(TASKS_DIR),
        _ if set_aside("calendar.json") => into(CALENDAR_DIR),
        _ if set_aside("settings.json") => into(SETTINGS_DIR),
        _ if name.starts_with("export-") && name.ends_with(".md") => into(EXPORTS_DIR),
        _ => None,
    }
}

/// What Magnetite 0.2 and earlier kept in `root`, and where each goes.
/// Anything else (another app's files, if the folder is shared) stays.
pub fn older_items(root: &Path) -> io::Result<Vec<OldItem>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        // A link to a folder counts as the folder (it is copied as a link).
        let is_dir = fs::metadata(&path).is_ok_and(|m| m.is_dir());
        if name == "exports" || name == OLD_EXPORTS {
            if entry.file_type()?.is_dir() {
                // Its files go one by one into Exports.
                for inner in fs::read_dir(&path)? {
                    let inner = inner?;
                    items.push(OldItem { from: inner.path(), to: Path::new(EXPORTS_DIR).join(inner.file_name()) });
                }
            } else if name == "exports" && is_dir {
                items.push(OldItem { from: path, to: PathBuf::from(EXPORTS_DIR) });
            }
            continue;
        }
        if let Some(to) = new_place(name, is_dir) {
            items.push(OldItem { from: path, to });
        }
    }
    // Folders first, then files; each in name order, so the order is the
    // same on every run.
    items.sort_by(|a, b| (a.to.components().count(), &a.to).cmp(&(b.to.components().count(), &b.to)));
    Ok(items)
}

/// Reorganize a folder from before where it is, holding its lock. Each item
/// is renamed to its new place in one step, so a crash part way leaves
/// every item in one place or the other and the next start carries on. The
/// marker is written last.
pub fn convert_in_place(root: &Path) -> io::Result<()> {
    // `exports` and `Exports` are one name on a drive that ignores case:
    // the old folder steps aside first.
    let exports = root.join("exports");
    if fs::symlink_metadata(&exports).is_ok_and(|m| m.is_dir()) {
        match storage::rename_no_replace(&exports, &root.join(OLD_EXPORTS)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    for item in older_items(root)? {
        let to = root.join(&item.to);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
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
    for emptied in ["exports", OLD_EXPORTS] {
        let _ = fs::remove_dir(root.join(emptied));
    }
    init(root)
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
}

impl Found {
    /// "14 notes and 23 tasks".
    pub fn summary(&self) -> String {
        let count = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
        match (self.notes, self.tasks) {
            (0, 0) => "No notes or tasks".to_owned(),
            (n, 0) => count(n, "note", "notes"),
            (0, t) => count(t, "task", "tasks"),
            (n, t) => format!("{} and {}", count(n, "note", "notes"), count(t, "task", "tasks")),
        }
    }
}

/// Look for data from before: the folder 0.2 saved as chosen, and its
/// default folder (`Documents/Tempo`, or `Tempo` in the home folder).
/// The most useful comes first.
pub fn find_older() -> Vec<Found> {
    let chosen = older_pointer_file().and_then(|file| read_paths(&file).ok()).and_then(|paths| paths.into_iter().next());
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
        let (notes, mut changed) = count_notes(&folder.join("notes"));
        for file in OLDER_FILES {
            if let Ok(time) = fs::metadata(folder.join(file)).and_then(|m| m.modified()) {
                changed = changed.max(Some(time));
            }
        }
        let tasks = count_tasks(&folder.join(storage::TASKS_FILE));
        found.push(Found { temporary: is_temporary(&real), folder, notes, tasks, changed, chosen: was_chosen });
    }
    // Real folders before temporary ones, then the most notes and tasks.
    found.sort_by_key(|f| (f.temporary, std::cmp::Reverse(f.notes + f.tasks), !f.chosen));
    found
}

/// The documents in a notes folder (not their versions or the trash), and
/// when the newest changed. Stops counting after a while on a huge folder.
fn count_notes(dir: &Path) -> (usize, Option<SystemTime>) {
    const LOOK_AT_MOST: usize = 20_000;
    let (mut notes, mut changed, mut looked) = (0, None, 0);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            looked += 1;
            if looked > LOOK_AT_MOST {
                return (notes, changed);
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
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
    (notes, changed)
}

fn count_tasks(file: &Path) -> usize {
    #[derive(serde::Deserialize)]
    struct Tasks {
        #[serde(default)]
        tasks: Vec<serde::de::IgnoredAny>,
    }
    fs::read(file).ok().and_then(|bytes| serde_json::from_slice::<Tasks>(&bytes).ok()).map_or(0, |t| t.tasks.len())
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
    let path = place.join(name);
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
fn real_path(path: &Path) -> PathBuf {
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

fn in_app_bundle(path: &Path) -> bool {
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
pub fn remove_if_emptied(folder: &Path) {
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
        for path in ours.iter().filter(|p| p.file_name().is_some_and(|n| n == LOCK_FILE || n == crate::mcp::bridge::ENDPOINT_FILE)) {
            let _ = fs::remove_file(path);
        }
        return;
    }
    for path in ours {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir(folder);
}

#[cfg(test)]
mod tests;

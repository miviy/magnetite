//! Notes and other documents on disk.
//!
//! Notes are ordinary files in a folder tree under `<data>/notes`: Markdown
//! notes beside plain text, LaTeX, code and data files (see [`Format`]).
//!
//! ```text
//! notes/
//!   Shopping.md              <- a note outside notebooks
//!   School/                  <- folder of notebooks
//!     CS 101/                <- notebook (e.g. a class)
//!       Lectures/            <- folder in it (any depth up to MAX_DEPTH)
//!         2026-11-20 Recursion.md
//!         fib.py
//!       Syllabus.md
//!       Reading list.txt
//!   .trash/                  <- deleted notes, restorable
//! ```
//!
//! Notebooks and folders are the same on disk and nest freely; which one a
//! folder is shown as is kept in [`NoteOrder`](super::order::NoteOrder).
//!
//! Only names and metadata are kept in memory; a note's text is loaded when
//! it is opened and dropped when another note is opened. A document keeps
//! its extension through every rename, move, trash and restore.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime};

use chrono::{DateTime, Datelike, Local};

use super::format::{self, split_ext, Format};
use super::images::links::assets_owner;
use super::names::{clean_title, FileNames, NoteTitles};
use super::order::FolderKind;
use crate::model::At;
use crate::storage::{atomic_create, ensure_dir, recovery, rename_no_replace};
#[cfg(test)]
use crate::storage::atomic_write;

pub const TRASH_DIR: &str = ".trash";
pub const MAX_DEPTH: usize = 10;
/// Longest path in bytes the system opens a file by. Moving a folder never
/// makes the paths in it longer: they would exist and not open.
const MAX_PATH: usize = if cfg!(target_os = "macos") { 1024 } else if cfg!(windows) { 32_000 } else { 4096 };
/// Left below [`MAX_PATH`] for what is kept beside a note (its versions, its
/// image folder, a file being written).
const PATH_ROOM: usize = 200;
/// What the paths of archived notes start with where Magnetite's records
/// name them (they are in the Archive folder, not here).
pub const ARCHIVED: &str = ".archive/";
/// Documents larger than this open elsewhere: laying out so much text would
/// make typing slow and take a lot of memory. Search skips them too.
pub const MAX_EDIT_BYTES: u64 = 2 * 1024 * 1024;

/// What an item in the trash is called while it is being deleted for good:
/// `.<name>.delete`, beside its `.<name>.origin`.
const DELETING: &str = ".delete";
/// In the trash: when a check first found items kept past the limit, and the
/// limit then (`<Unix time> <days>`). See [`NoteStore::expired_trash`].
const TRASH_CHECK: &str = ".auto-delete";

/// Local time from the exact timestamp (and optional collision number)
/// written by `trash`. An unrecognised name must never trigger expiry.
pub(crate) fn trash_deleted_at(name: &str) -> Option<chrono::NaiveDateTime> {
    let (prefix, file) = name.split_once(' ')?;
    let stamp = prefix.get(..15)?;
    let (date, time) = stamp.split_once('-')?;
    if file.is_empty() || date.len() != 8 || !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    if prefix.len() > stamp.len() {
        let n = prefix[15..].strip_prefix('-')?;
        if !n.bytes().all(|b| b.is_ascii_digit()) || !matches!(n.parse::<u32>(), Ok(2..=10_000)) {
            return None;
        }
    }
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d-%H%M%S").ok()
}

/// Where an item in the trash goes back to when its origin file is missing:
/// its name, without the time `trash` put before it.
fn trash_origin(name: &str) -> &str {
    if trash_deleted_at(name).is_some() { name.split_once(' ').map_or(name, |(_, file)| file) } else { name }
}

/// When the file, or anything in the folder, at `path` last changed.
fn last_change(path: PathBuf, meta: &fs::Metadata) -> io::Result<SystemTime> {
    let mut newest = meta.modified()?;
    let mut dirs = Vec::new();
    if meta.is_dir() {
        dirs.push(path);
    }
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?; // of a link, not of what it leads to
            newest = newest.max(meta.modified()?);
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(newest)
}

/// One entry of the flattened notes tree (directory or note).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteEntry {
    /// Path relative to the notes root, `/`-separated, e.g. `CS 101/Lectures/Intro.md`.
    pub rel: String,
    /// Its title: the one typed for it (see `names`), else the file name
    /// without its extension (the folder's name, for a folder).
    pub name: String,
    pub is_dir: bool,
    /// 0 = at the top level.
    pub depth: usize,
    /// Bytes of `rel` that are the path of the notebook it is in, the
    /// nearest one; all of them for a notebook, 0 outside notebooks.
    pub notebook_len: usize,
    pub modified: Option<SystemTime>,
    /// `None` for folders.
    pub format: Option<Format>,
    /// File size in bytes (0 for folders).
    pub len: u64,
}

impl NoteEntry {
    /// A notebook, not a plain folder (or a document).
    pub fn is_notebook(&self) -> bool {
        self.is_dir && self.notebook_len == self.rel.len()
    }

    /// The name on disk, without a document's extension.
    pub fn stem(&self) -> &str {
        if self.is_dir { self.rel.rsplit('/').next().unwrap_or(&self.rel) } else { format::stem(&self.rel) }
    }

    /// The path of the nearest notebook it is in (its own, for a notebook),
    /// "" outside notebooks.
    pub fn notebook(&self) -> &str {
        &self.rel[..self.notebook_len]
    }

    /// The extension shown after the name: every document's but a Markdown note's.
    pub fn shown_ext(&self) -> Option<&str> {
        self.format.filter(|f| *f != Format::Markdown).and_then(|_| format::ext_of(&self.rel))
    }

    /// The name as shown in lists: `Shopping.txt`, but `Intro` for `Intro.md`.
    pub fn label(&self) -> std::borrow::Cow<'_, str> {
        match self.shown_ext() {
            Some(ext) => format!("{}.{ext}", self.name).into(),
            None => self.name.as_str().into(),
        }
    }
}

#[cfg(test)]
impl NoteEntry {
    /// The entry of a path in a tree where the user chose no kinds.
    pub fn test(rel: &str, is_dir: bool) -> Self {
        let file = rel.rsplit('/').next().unwrap_or(rel);
        let in_notebook = is_dir || rel.contains('/');
        Self {
            rel: rel.into(),
            name: display_name(if is_dir { file } else { format::stem(file) }).into_owned(),
            is_dir,
            depth: rel.matches('/').count(),
            notebook_len: if in_notebook { rel.find('/').unwrap_or(rel.len()) } else { 0 },
            modified: None,
            format: if is_dir { None } else { Format::of(rel) },
            len: 0,
        }
    }
}

/// The note and folder a person was asked about moving, so the move they
/// agree to never takes an item put in their place meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub file: u64,
    pub folder: u64,
}

/// Why a move the person agreed to didn't happen.
pub(crate) fn moved_meanwhile() -> io::Error {
    io::Error::other("the file or folder changed. Choose the move again")
}

pub fn parent_rel(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

/// The notes tree, flattened in display order, depth-first: in each folder
/// the order the user gave it (`notes::order`), else folders then notes,
/// each alphabetical.
#[derive(Debug, Default)]
pub struct NoteStore {
    pub root: PathBuf,
    pub entries: Vec<NoteEntry>,
    pub last_scan: Option<Instant>,
    /// A version history problem during a save or file operation that
    /// otherwise succeeded, for the app to report.
    pub history_warning: Option<String>,
    /// Likewise for a note's images (its image folder or links).
    pub image_warning: Option<String>,
    /// The shared image folder (Settings), hidden from the tree while it
    /// holds only images.
    pub image_folder: String,
    /// Plain text is edited as Markdown (Settings): its image links follow
    /// moves too.
    pub markdown_in_text: bool,
    /// Image links rewritten in note files by the last move (see
    /// [`crate::notes::images::attach::LinkRewrite`]).
    pub link_rewrites: Vec<crate::notes::images::attach::LinkRewrite>,
    /// Image files and folders the last note move took along: (old, new),
    /// files before folders. A file in a merged folder can get a number.
    pub image_moves: Vec<(String, String)>,
    /// The order the user gave items in the tree (`scan` applies it).
    pub order: super::order::NoteOrder,
    /// Which notes are pinned (`scan` puts them first in their folder) and
    /// starred. Change them with [`Self::set_pinned`] and its kin.
    pub marks: super::marks::NoteMarks,
    /// The titles of notes and folders whose files are named differently.
    pub titles: NoteTitles,
    /// How files are named (Settings).
    pub naming: FileNames,
    /// A note or folder got another path since this was last cleared. The
    /// app then saves `order`, `marks` and `titles` without waiting: a crash would
    /// leave what they keep for it at a path that is gone.
    pub moved: bool,
    /// Where the starred notes are in `entries`, in the user's order.
    starred: Vec<usize>,
}

/// A note currently open in the editor.
#[derive(Debug)]
pub struct OpenNote {
    pub rel: String,
    /// Its title, when the file is named differently (see `names`).
    pub title: Option<String>,
    pub text: String,
    /// Hash of the text as last saved/loaded (detects real changes).
    pub saved_hash: u64,
    /// When the text was last edited (for idle auto-save).
    pub last_edit: Option<Instant>,
    /// File modification time when loaded/saved (detects external edits).
    pub disk_mtime: Option<SystemTime>,
    /// When this editing session last kept a version of the note, or first
    /// saved it: the periodic checkpoint while writing counts from here.
    pub checkpoint: Option<Instant>,
}

impl OpenNote {
    pub fn is_dirty(&self) -> bool {
        hash_str(&self.text) != self.saved_hash
    }
    /// Its title: the file name without its extension, unless it has another.
    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or_else(|| format::stem(&self.rel))
    }
    /// The format its extension names.
    pub fn format(&self) -> Format {
        Format::of(&self.rel).unwrap_or_default()
    }
}

/// FNV-1a: tiny, dependency-free, good enough for change detection.
pub fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^ s.len() as u64
}

/// Make a user-supplied name safe as a single path component on every OS.
/// Returns `None` when nothing usable is left.
pub fn sanitize_component(name: &str) -> Option<String> {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    // Collapse whitespace runs and trim.
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    // No leading dots (hidden files / "..") and no trailing dots/spaces (Windows).
    let s = s.trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        return None;
    }
    // Windows reserved device names.
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
        "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let s = if RESERVED.contains(&stem.as_str()) { format!("_{s}") } else { s };
    // Keep names comfortably below filesystem limits (255 bytes).
    let mut out = String::new();
    for c in s.chars() {
        if out.len() + c.len_utf8() > 120 {
            break;
        }
        out.push(c);
    }
    out.truncate(out.trim_end_matches(['.', ' ']).len());
    (!out.is_empty()).then_some(out)
}

impl NoteStore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: Vec::new(),
            last_scan: None,
            history_warning: None,
            image_warning: None,
            image_folder: crate::model::DEFAULT_IMAGE_FOLDER.to_owned(),
            markdown_in_text: false,
            link_rewrites: Vec::new(),
            image_moves: Vec::new(),
            order: Default::default(),
            marks: Default::default(),
            titles: Default::default(),
            naming: Default::default(),
            moved: false,
            starred: Vec::new(),
        }
    }

    /// Convert a relative `/` path to an absolute path, rejecting anything
    /// that would escape the notes root.
    pub fn abs(&self, rel: &str) -> io::Result<PathBuf> {
        let mut p = self.root.clone();
        if rel.starts_with('/') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a notebook-relative path"));
        }
        for part in rel.split('/').filter(|s| !s.is_empty()) {
            let comp = Path::new(part);
            let mut comps = comp.components();
            match (comps.next(), comps.next()) {
                (Some(Component::Normal(_)), None) => {
                    p.push(part);
                    match fs::symlink_metadata(&p) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Linked files and folders are outside the notebook tree"));
                        }
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => {}
                    }
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid path: {rel}"))),
            }
        }
        Ok(p)
    }

    /// Forget the saved orders of folders that are gone. One that can't be
    /// looked at now (no permission) keeps its order: the tree may only be
    /// missing it for a while.
    pub fn forget_gone_orders(&mut self) {
        let mut order = std::mem::take(&mut self.order);
        order.forget(|dir| match self.abs(dir).and_then(fs::symlink_metadata) {
            Ok(meta) => !meta.is_dir(),
            Err(e) => matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput),
        });
        self.order = order;
    }

    /// Rescan the whole tree (names + mtimes only).
    pub fn scan(&mut self) {
        let mut out = Vec::new();
        let _ = ensure_dir(&self.root);
        let look = Look { image_folder: &self.image_folder, order: &self.order, marks: &self.marks, titles: &self.titles };
        scan_dir(&self.root, "", 0, 0, &look, &mut out);
        self.entries = out;
        self.last_scan = Some(Instant::now());
        self.find_starred();
    }

    fn find_starred(&mut self) {
        self.starred.clear();
        let paths = self.marks.starred_paths();
        if paths.is_empty() {
            return;
        }
        let place: std::collections::HashMap<&str, usize> = paths.iter().enumerate().map(|(n, p)| (p.as_str(), n)).collect();
        let notes = self.entries.iter().enumerate().filter(|(_, e)| !e.is_dir);
        let mut found: Vec<(usize, usize)> =
            notes.filter_map(|(i, e)| Some((*place.get(super::path_key(&e.rel).as_ref())?, i))).collect();
        found.sort_unstable();
        self.starred.extend(found.into_iter().map(|(_, i)| i));
    }

    /// The starred notes, in the order the user keeps them in.
    pub fn starred(&self) -> impl Iterator<Item = &NoteEntry> {
        self.starred.iter().filter_map(|&i| self.entries.get(i))
    }

    /// Pin the note at `rel` to the top of its folder, or unpin it: it goes
    /// back to where the folder's order has it. Returns whether that
    /// changed anything.
    pub fn set_pinned(&mut self, rel: &str, on: bool) -> bool {
        let changed = self.markable(rel) && self.marks.set_pinned(rel, on);
        if changed {
            self.scan();
        }
        changed
    }

    /// Star the note at `rel`, or take its star away. Returns whether that
    /// changed anything.
    pub fn set_starred(&mut self, rel: &str, on: bool) -> bool {
        let changed = self.markable(rel) && self.marks.set_starred(rel, on);
        if changed {
            self.find_starred();
        }
        changed
    }

    /// Give the note at `rel` these settings of its own. Returns whether that
    /// changed anything.
    pub fn set_own(&mut self, rel: &str, own: super::marks::NoteOwn) -> bool {
        // Checked once, not at every step of a slider.
        (!self.marks.own(rel).is_empty() || self.markable(rel)) && self.marks.set_own(rel, own)
    }

    /// Put the note at `rel` at `at` among the starred ones, starring it if
    /// it isn't yet.
    pub fn place_starred(&mut self, rel: &str, at: At<&str>) -> bool {
        let changed = self.markable(rel) && self.marks.place_starred(rel, at);
        if changed {
            self.find_starred();
        }
        changed
    }

    /// Only notes in the tree are marked. Marks of notes that are gone are
    /// dropped here, not by a scan, which may only be missing them for a
    /// while. Archived ones are elsewhere, and keep theirs.
    fn markable(&mut self, rel: &str) -> bool {
        if !self.entries.iter().any(|e| !e.is_dir && e.rel == rel) || !self.exists(rel) {
            return false;
        }
        let mut marks = std::mem::take(&mut self.marks);
        marks.retain(|p| {
            p.starts_with(ARCHIVED) || !self.abs(p).and_then(fs::symlink_metadata).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        self.marks = marks;
        true
    }

    /// Put the item at `rel` at `at` among the items of its folder, as the
    /// tree shows them. Pinned notes show first whatever the saved order
    /// says, so an item goes between the ones it is listed with: the
    /// folder's other pinned notes, or its other items. Returns whether the
    /// order changed.
    pub fn place(&mut self, rel: &str, at: At<&str>) -> bool {
        let dir = parent_rel(rel);
        let key = |name: &str| super::path_key(name).into_owned();
        let Ok(path) = self.abs(dir) else { return false };
        let look = Look { image_folder: &self.image_folder, order: &self.order, marks: &self.marks, titles: &self.titles };
        let saved: Vec<String> = list_dir(&path, dir, &look).iter().map(|c| key(c.name())).collect();
        let pinned = |name: &str| self.marks.is_pinned(&join(dir, name));
        let name = key(rel.rsplit('/').next().unwrap_or(rel));
        let mut shown = saved.clone();
        shown.sort_by_key(|n| !pinned(n));
        at.map(key).insert(&mut shown, name.clone());
        let mine = pinned(&name);
        shown.retain(|n| pinned(n) == mine);
        let i = shown.iter().position(|n| *n == name).unwrap_or(0);
        let at = match (shown.get(i + 1), i.checked_sub(1)) {
            (Some(next), _) => At::Before(next.as_str()),
            (None, Some(before)) => At::After(shown[before].as_str()),
            // The only one of its kind: there is nothing to go between.
            (None, None) => return false,
        };
        let saved: Vec<&str> = saved.iter().map(String::as_str).collect();
        let changed = self.order.place(dir, &saved, &name, at);
        if changed {
            self.scan();
        }
        changed
    }

    /// The notebooks, wherever they are, in tree order.
    pub fn notebooks(&self) -> impl Iterator<Item = &NoteEntry> {
        self.entries.iter().filter(|e| e.is_notebook())
    }

    pub fn notes(&self) -> impl Iterator<Item = &NoteEntry> {
        self.entries.iter().filter(|e| !e.is_dir)
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.abs(rel).map(|p| p.exists()).unwrap_or(false)
    }

    /// Create a folder: a notebook unless it is inside one. Returns its rel path.
    pub fn create_dir(&mut self, parent: &str, name: &str) -> io::Result<String> {
        self.create_folder(parent, name, None)
    }

    /// Create a notebook or a plain folder, as the user chose (`None`: a
    /// notebook unless it is inside one). Returns its rel path.
    pub fn create_folder(&mut self, parent: &str, name: &str, kind: Option<FolderKind>) -> io::Result<String> {
        let title = clean_title(name).ok_or_else(|| io::Error::other("Please enter a name"))?;
        let (title, name) = self.free_name(parent, title, None);
        self.check_folder_name(parent, &name)?;
        if parent_depth(parent) >= MAX_DEPTH {
            return Err(io::Error::other("Folders are nested too deeply"));
        }
        let rel = self.place_unique(parent, &name, None, |path| {
            fs::create_dir(path)?;
            crate::storage::confirm(path);
            Ok(())
        })?;
        self.order.clear_kinds(&rel);
        if let Some(kind) = kind {
            self.order.set_kind(&rel, kind);
        }
        self.titles.forget(&rel);
        self.keep_title(&rel, &title, &name, true);
        self.scan();
        Ok(rel)
    }

    /// The title of a new note (with extension `ext`) or folder in `parent`,
    /// and the name for its file. Two that show together never have the same
    /// title: a number is added.
    fn free_name(&self, parent: &str, title: String, ext: Option<&str>) -> (String, String) {
        let folder = ext.is_none();
        let naming = self.naming.for_ext(ext);
        let name = |title: &str| naming.name(title, folder).unwrap_or_else(|| title.to_owned());
        let first = name(&title);
        // Named as typed, a file already there says that the name is taken.
        if (first == title && self.titles.is_empty()) || !self.title_taken(parent, &title, ext, None) {
            return (title, first);
        }
        let free = (2..=10_000).map(|i| format!("{title} {i}")).find(|t| !self.title_taken(parent, t, ext, None)).unwrap_or(title);
        let file = name(&free);
        (free, file)
    }

    /// Whether another note with extension `ext` (`None`: another folder)
    /// in `parent` than the one at `except` has this title.
    pub(super) fn title_taken(&self, parent: &str, title: &str, ext: Option<&str>, except: Option<&str>) -> bool {
        let same_kind = |e: &NoteEntry| match ext {
            None => e.is_dir,
            Some(ext) => !e.is_dir && format::ext_of(&e.rel).is_some_and(|x| x.eq_ignore_ascii_case(ext)),
        };
        self.entries.iter().any(|e| same_kind(e) && parent_rel(&e.rel) == parent && Some(e.rel.as_str()) != except && super::link_name_eq(&e.name, title))
    }

    /// [`Self::title_taken`], when files aren't all named as typed. If they
    /// are, the names of the files say it.
    pub(crate) fn title_in_use(&self, parent: &str, title: &str, ext: Option<&str>, except: Option<&str>) -> bool {
        !self.titles.is_empty() && self.title_taken(parent, title, ext, except)
    }

    /// Keep `title` for the item made at `rel`, whose file was to be named
    /// `name`. One named just as typed is called what its file is, with the
    /// number it may have got.
    fn keep_title(&mut self, rel: &str, title: &str, name: &str, folder: bool) {
        if name != title {
            self.titles.set(rel, title, folder);
        }
    }

    /// The title of the note at `rel` (see [`NoteTitles::title`]).
    pub fn title<'a>(&'a self, rel: &'a str) -> &'a str {
        self.titles.title(rel)
    }

    /// What lists show for the item at `rel` (see [`NoteTitles::label`]).
    pub fn label<'a>(&'a self, rel: &'a str) -> std::borrow::Cow<'a, str> {
        self.titles.label(rel)
    }

    /// The folder `dir` with every part that isn't there by that name, but
    /// is the title of a folder, given that folder's name: where something
    /// kept from before its folders were renamed goes back to. For a folder
    /// named in a style, the names of other styles count too.
    pub(crate) fn folder_now(&self, dir: &str) -> String {
        let mut at = String::new();
        for part in dir.split('/').filter(|p| !p.is_empty()) {
            let as_is = join(&at, part);
            if self.exists(&as_is) {
                // Spelled as it is on a drive that ignores capitals.
                let is = |e: &&NoteEntry| e.is_dir && super::link_name_eq(&e.rel, &as_is);
                let mut found = self.entries.iter().filter(is);
                at = match (found.next(), found.next()) {
                    (Some(e), None) => e.rel.clone(),
                    _ => as_is,
                };
                continue;
            }
            let here = || self.entries.iter().filter(|e| e.is_dir && parent_rel(&e.rel) == at);
            let once = || {
                let mut found = here().filter(|e| self.titles.get(&e.rel).is_some() && super::names::FileNames::folder_was(&e.name, part));
                found.next().filter(|_| found.next().is_none())
            };
            at = here().find(|e| super::link_name_eq(&e.name, part)).or_else(once).map_or(as_is, |e| e.rel.clone());
        }
        at
    }

    /// Show the folder at `rel` as `kind`. Folders in it that the user chose
    /// nothing for are then notebooks outside one, and folders inside.
    pub fn set_kind(&mut self, rel: &str, kind: FolderKind) {
        self.order.set_kind(rel, kind);
        self.scan();
    }

    /// The folder at `rel`, and those in it, with their kinds: moving them
    /// into or out of a notebook never changes what they are.
    fn kinds_in(&self, rel: &str) -> Vec<(String, FolderKind)> {
        let kind = |e: &NoteEntry| if e.is_notebook() { FolderKind::Notebook } else { FolderKind::Folder };
        let inside = |e: &&NoteEntry| e.is_dir && e.rel.strip_prefix(rel).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        self.entries.iter().filter(inside).map(|e| (e.rel[rel.len()..].to_owned(), kind(e))).collect()
    }

    /// After those folders moved to `new_rel`: save the kinds that being
    /// there would change. A folder is listed before the ones in it.
    fn keep_kinds(&mut self, new_rel: &str, kinds: &[(String, FolderKind)]) {
        for (rest, kind) in kinds {
            let rel = format!("{new_rel}{rest}");
            if self.order.kind(&rel) != *kind {
                self.order.set_kind(&rel, *kind);
            }
        }
    }

    /// Refuse to give the folder at `rel` a path that would make those of
    /// the notes in it too long for the system to open.
    pub(super) fn check_length(&self, rel: &str, new_rel: &str) -> io::Result<()> {
        if new_rel.len() <= rel.len() {
            return Ok(());
        }
        let inside = |e: &&NoteEntry| e.rel.strip_prefix(rel).is_some_and(|rest| rest.starts_with('/'));
        let longest = self.entries.iter().filter(inside).map(|e| e.rel.len()).max().unwrap_or(rel.len());
        if self.root.as_os_str().len() + 1 + longest + (new_rel.len() - rel.len()) + PATH_ROOM > MAX_PATH {
            return Err(io::Error::other("The names of the folders on the way there are too long together. Shorten some first"));
        }
        Ok(())
    }

    /// Create a document with initial content. Returns its rel path. The
    /// name is made unique by appending " 2", " 3", … if needed.
    pub fn create_note(&mut self, parent: &str, title: &str, format: Format, content: &str) -> io::Result<String> {
        self.create_file(parent, title, format.ext(), content)
    }

    /// Create a document with extension `ext` as written (`yml`, not the
    /// format's usual `yaml`), which must be a document's.
    pub fn create_file(&mut self, parent: &str, title: &str, ext: &str, content: &str) -> io::Result<String> {
        if Format::from_ext(ext).is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("\u{201c}.{ext}\u{201d} files aren't documents")));
        }
        let title = clean_title(title).unwrap_or_else(|| "Untitled".to_string());
        let root = self.root.clone();
        self.create_unique(parent, title, ext, |path| recovery::note(&root, path, content.as_bytes(), None))
    }

    fn create_unique(
        &mut self, parent: &str, title: String, ext: &str, create: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<String> {
        if parent_depth(parent) >= MAX_DEPTH {
            return Err(io::Error::other("Folders are nested too deeply"));
        }
        let (title, name) = self.free_name(parent, title, Some(ext));
        let rel = self.place_unique(parent, &name, Some(ext), create)?;
        // Another item had this path once: its marks aren't the new one's.
        self.marks.forget(&rel);
        self.titles.forget(&rel);
        self.keep_title(&rel, &title, &name, false);
        self.scan();
        Ok(rel)
    }

    /// Refuse a folder name that would be taken for a note's image folder
    /// (and so hidden from the tree).
    fn check_folder_name(&self, parent: &str, name: &str) -> io::Result<()> {
        let Some(stem) = name.strip_suffix(crate::notes::images::ASSETS_SUFFIX) else { return Ok(()) };
        let ext = Format::Markdown.ext();
        let note = if parent.is_empty() { format!("{stem}.{ext}") } else { format!("{parent}/{stem}.{ext}") };
        // As the tree judges it (`Stem.MD` too, on a volume that tells it
        // from `Stem.md`), and as the volume finds the note.
        let owner = || {
            let entries = fs::read_dir(self.abs(parent)?)?;
            io::Result::Ok(entries.filter_map(Result::ok).any(|e| {
                e.file_type().is_ok_and(|t| t.is_file()) && assets_owner(&e.file_name().to_string_lossy()) == Some(stem)
            }))
        };
        if self.exists(&note) || owner().unwrap_or(false) {
            return Err(io::Error::other(format!("\u{201c}{name}\u{201d} is the name of the image folder of the note \u{201c}{stem}\u{201d}")));
        }
        Ok(())
    }

    /// Publish at the first available name. Another writer can claim a
    /// candidate between the existence check and the exclusive operation.
    fn place_unique(
        &self, parent: &str, name: &str, ext: Option<&str>, mut place: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<String> {
        ensure_dir(&self.abs(parent)?)?;
        let room = (255 - " 10000".len()).saturating_sub(ext.map_or(0, |e| e.len() + 1));
        let short = truncate_bytes(name, room);
        let gap = if self.naming.for_ext(ext).formats(ext.is_none()) { self.naming.spaces.text() } else { " " };
        for i in 1..=10_000 {
            let mut file = if i == 1 { name.to_owned() } else { format!("{short}{gap}{i}") };
            if let Some(ext) = ext {
                file.push('.');
                file.push_str(ext);
            }
            let rel = if parent.is_empty() { file } else { format!("{parent}/{file}") };
            let path = self.abs(&rel)?;
            if path.try_exists()? { continue; }
            match place(&path) {
                Ok(()) => return Ok(rel),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Could not find a free name"))
    }

    pub fn read(&self, rel: &str) -> io::Result<String> {
        let bytes = fs::read(self.abs(rel)?)?;
        // Tolerate non-UTF-8 files instead of refusing to open them.
        Ok(match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        })
    }

    #[cfg(test)]
    pub fn write(&self, rel: &str, text: &str) -> io::Result<()> {
        atomic_write(&self.abs(rel)?, text.as_bytes())
    }

    pub fn mtime(&self, rel: &str) -> Option<SystemTime> {
        self.abs(rel).ok().and_then(|p| fs::metadata(p).ok()).and_then(|m| m.modified().ok())
    }

    /// Open a note: read it and build the editor state. Files too large to
    /// edit, and files that aren't text, are refused with a message that says so.
    pub fn open(&self, rel: &str) -> io::Result<OpenNote> {
        let path = self.abs(rel)?;
        let len = fs::metadata(&path)?.len();
        let name = self.label(rel);
        if len > MAX_EDIT_BYTES {
            let mb = len as f64 / (1024.0 * 1024.0);
            let msg = format!("\u{201c}{name}\u{201d} is too large to edit here ({mb:.1} MB). Open it in another app from its menu.");
            return Err(io::Error::new(io::ErrorKind::InvalidData, msg));
        }
        let bytes = fs::read(&path)?;
        if let Some(reason) = not_text(&bytes) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("\u{201c}{name}\u{201d} {reason}. Open it in another app from its menu.")));
        }
        // Tolerate invalid UTF-8 instead of refusing to open (a save keeps
        // the original bytes in a backup).
        let text = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        Ok(OpenNote {
            rel: rel.to_string(),
            title: self.titles.get(rel).map(str::to_owned),
            saved_hash: hash_str(&text),
            text,
            last_edit: None,
            disk_mtime: self.mtime(rel),
            checkpoint: None,
        })
    }

    /// Save changes. When another program also edited the file, keep the
    /// revision on disk beside the note, and return that copy's path. The
    /// note keeps its name throughout, and one more edit made meanwhile is
    /// kept by the save itself.
    /// Otherwise the replaced text may become a version (see `history`).
    pub fn save(&mut self, note: &mut OpenNote) -> io::Result<Option<String>> {
        let hash = hash_str(&note.text);
        if hash == note.saved_hash {
            note.last_edit = None;
            return Ok(None);
        }
        let path = self.abs(&note.rel)?;
        let on_disk = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        // Lossy decoding is safe for display only. Preserve original bytes before editing.
        let conflict = on_disk
            .as_deref()
            .is_some_and(|bytes| !std::str::from_utf8(bytes).is_ok_and(|disk| hash_str(disk) == note.saved_hash || disk == note.text));
        let backup = if conflict {
            let theirs = on_disk.as_deref().unwrap_or_default();
            let backup = self.conflict_backup(&note.rel, |backup_path| atomic_create(backup_path, theirs))?;
            if let Err(error) = recovery::note(&self.root, &path, note.text.as_bytes(), Some(theirs)) {
                // The next try makes its own copy. Keep this one only if it
                // is the last of that revision.
                if fs::read(&path).is_ok_and(|now| now == theirs) { let _ = fs::remove_file(self.abs(&backup)?); }
                return Err(error);
            }
            Some(backup)
        } else {
            if let Some(replaced) = on_disk.as_deref().filter(|bytes| *bytes != note.text.as_bytes()) {
                let replaced_at = fs::metadata(&path).and_then(|m| m.modified()).ok();
                // History never stands in the way of saving the note itself.
                if let Err(e) = self.checkpoint(note, replaced, replaced_at) {
                    self.history_warning = Some(format!("Saved, but could not keep an earlier version: {e}"));
                }
            }
            recovery::note(&self.root, &path, note.text.as_bytes(), on_disk.as_deref())?;
            None
        };
        note.saved_hash = hash;
        note.last_edit = None;
        note.disk_mtime = self.mtime(&note.rel);
        Ok(backup)
    }

    /// Change a note that isn't open: `edit` gets its text and returns the
    /// new text, or `None` to leave it. The replaced text is kept as a
    /// version first. A note that isn't valid UTF-8 is refused rather than
    /// rewritten from a lossy reading. Returns whether the file changed.
    pub fn rewrite(&mut self, rel: &str, edit: impl FnOnce(&str) -> Option<String>) -> io::Result<bool> {
        self.rewrite_file(rel, true, edit)
    }

    /// Like [`Self::rewrite`], keeping no version: for a change made to the
    /// note's earlier versions too (image links following their files), so
    /// the replaced text, changed the same way, would be the new text. It
    /// may be the open note's file, whose saved text the caller then updates.
    pub fn rewrite_unversioned(&mut self, rel: &str, edit: impl FnOnce(&str) -> Option<String>) -> io::Result<bool> {
        self.rewrite_file(rel, false, edit)
    }

    fn rewrite_file(&mut self, rel: &str, keep: bool, edit: impl FnOnce(&str) -> Option<String>) -> io::Result<bool> {
        let path = self.abs(rel)?;
        let bytes = fs::read(&path)?;
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "it isn't plain UTF-8 text"));
        };
        let Some(new) = edit(text).filter(|new| new != text) else { return Ok(false) };
        if keep {
            // The version is named by when the replaced text was written.
            let written = fs::metadata(&path).and_then(|m| m.modified()).ok().map(super::history::local);
            if let Err(e) = self.keep_version(rel, &bytes, written, None) {
                self.history_warning = Some(format!("Links were updated, but an earlier version could not be kept: {e}"));
            }
        }
        recovery::note(&self.root, &path, new.as_bytes(), Some(&bytes))?;
        Ok(true)
    }

    /// After a note moved from `from` to `to`, take its history along.
    fn follow_history(&mut self, from: &str, to: &str) {
        if let Err(e) = self.move_history(from, to) {
            let name = self.title(to);
            self.history_warning = Some(format!("Could not move the version history of \u{201c}{name}\u{201d}: {e}"));
        }
    }

    /// Publish a conflict copy beside `rel` with `publish`, which must fail
    /// with `AlreadyExists` rather than replace a file. The copy may sit at
    /// any depth the scanner accepts, and its name stays within the 255-byte
    /// filename limit. Returns the copy's rel path.
    fn conflict_backup(&self, rel: &str, mut publish: impl FnMut(&Path) -> io::Result<()>) -> io::Result<String> {
        const SUFFIX: &str = " (external edit)";
        let parent = parent_rel(rel);
        let file = rel.rsplit('/').next().unwrap_or(rel);
        let (stem, ext) = split_ext(file).map_or((file, ""), |(stem, ext)| (stem, ext));
        let dot_ext = if ext.is_empty() { String::new() } else { format!(".{ext}") };
        // Room for the suffix, a collision counter and the extension.
        let stem = truncate_bytes(stem, 255usize.saturating_sub(SUFFIX.len() + " 10000".len() + dot_ext.len()));
        // The parent is checked once; any entry already at a candidate name,
        // a link included, is a collision that moves on to the next name.
        let dir = self.abs(parent)?;
        for i in 1..=10_000 {
            let name = if i == 1 { format!("{stem}{SUFFIX}{dot_ext}") } else { format!("{stem}{SUFFIX} {i}{dot_ext}") };
            let leaf = dir.join(&name);
            let backup = if parent.is_empty() { name } else { format!("{parent}/{name}") };
            match publish(&leaf) {
                Ok(()) => return Ok(backup),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("Could not find a free name"))
    }

    /// Rename a note or folder in place. `new_name` is its new title, which
    /// its file is named after: a document keeps its extension. Returns the
    /// new rel path, the same one when only the title changed.
    pub fn rename(&mut self, rel: &str, new_name: &str) -> io::Result<String> {
        self.rename_with_ext(rel, new_name, None)
    }

    /// Give a document another format: the same text and exactly the same
    /// name (never cleaned up like a typed one), with the format's
    /// extension. Returns the new rel path.
    pub fn change_format(&mut self, rel: &str, format: Format) -> io::Result<String> {
        let (stem, _) = split_ext(rel).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Not a document"))?;
        let parent = parent_rel(rel);
        let file = format!("{stem}.{}", format.ext());
        let new_rel = if parent.is_empty() { file } else { format!("{parent}/{file}") };
        let title = self.titles.get(rel).map(str::to_owned);
        self.rename_to(rel, &new_rel, title.as_deref())
    }

    /// Rename in place; a file gets extension `ext`, or keeps its own.
    pub fn rename_with_ext(&mut self, rel: &str, new_name: &str, ext: Option<&str>) -> io::Result<String> {
        let src = self.abs(rel)?;
        let is_dir = src.is_dir();
        let empty = || io::Error::other("Please enter a name");
        let title = clean_title(new_name).ok_or_else(empty)?;
        let parent = parent_rel(rel);
        let ext = ext.or_else(|| split_ext(rel).map(|(_, ext)| ext)).filter(|_| !is_dir);
        let naming = self.naming.for_ext(ext);
        let name = naming.name(&title, is_dir).ok_or_else(empty)?;
        if is_dir {
            self.check_folder_name(parent, &name)?;
        }
        let target = |name: String| join(parent, &ext.map_or(name.clone(), |ext| format!("{name}.{ext}")));
        let taken = || io::Error::new(io::ErrorKind::AlreadyExists, "An item with that name already exists");
        if !(name == title && self.titles.is_empty()) && (is_dir || ext.is_some()) && self.title_taken(parent, &title, ext, Some(rel)) {
            return Err(taken());
        }
        if name == title {
            return self.rename_to(rel, &target(name), None);
        }
        // Only the names of the files are alike: a number tells them apart.
        for i in 1..=10_000 {
            match self.rename_to(rel, &target(naming.numbered(&name, i, is_dir)), Some(&title)) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(taken())
    }

    /// Move the note or folder at `rel` to `new_rel` in the same folder,
    /// never replacing another item, its history following. `title`: what it
    /// is called then, when that isn't what its file is named.
    fn rename_to(&mut self, rel: &str, new_rel: &str, title: Option<&str>) -> io::Result<String> {
        if new_rel == rel {
            if self.titles.get(rel) != title {
                let folder = self.abs(rel)?.is_dir();
                self.set_title(rel, title, folder);
                self.scan();
            }
            return Ok(new_rel.to_owned());
        }
        let src = self.abs(rel)?;
        let is_dir = src.is_dir();
        let parent = parent_rel(rel);
        let dst = self.abs(new_rel)?;
        if is_dir {
            self.check_length(rel, new_rel)?;
        }
        let taken = || io::Error::new(io::ErrorKind::AlreadyExists, "An item with that name already exists");
        if super::equivalent_name(new_rel, rel) {
            // Allow case-only renames on case-insensitive filesystems, where the
            // destination is the source itself. A differently cased destination
            // can be a distinct note on Linux, so look for an exact entry.
            if dst.symlink_metadata().is_err() {
                // Case-sensitive volume: the destination is a free name.
                rename_no_replace(&src, &dst).map_err(|e| if e.kind() == io::ErrorKind::AlreadyExists { taken() } else { e })?;
            } else {
                let names = fs::read_dir(self.abs(parent)?)?.map(|entry| entry.map(|e| e.file_name())).collect::<io::Result<Vec<_>>>()?;
                if names.iter().any(|name| Some(name.as_os_str()) == dst.file_name()) {
                    return Err(taken());
                }
                // Only the source itself answers to the new spelling.
                fs::rename(&src, &dst)?;
                crate::storage::sync_move(&src, &dst);
            }
        } else {
            rename_no_replace(&src, &dst).map_err(|e| if e.kind() == io::ErrorKind::AlreadyExists { taken() } else { e })?;
        }
        if is_dir {
            self.follow_images_in_folder(rel, new_rel);
        } else {
            // Images first: their links are rewritten in the versions
            // still kept under the old name too.
            self.follow_images(rel, new_rel, Some(rel));
            self.follow_history(rel, new_rel);
        }
        // It keeps its place in the tree, by its new name.
        self.order.follow(rel, new_rel);
        self.marks.follow(rel, new_rel);
        self.titles.follow(rel, new_rel);
        self.set_title(new_rel, title, is_dir);
        self.scan();
        Ok(new_rel.to_owned())
    }

    fn set_title(&mut self, rel: &str, title: Option<&str>, folder: bool) {
        match title {
            Some(title) => self.titles.set(rel, title, folder),
            None => {
                let named = if folder { rel.rsplit('/').next().unwrap_or(rel) } else { format::stem(rel) }.to_owned();
                self.titles.set(rel, &named, folder);
            }
        }
        self.moved = true;
    }

    /// Rename a saved note to its first line, preserving existing files:
    /// `name` as a file name, `title` as it is written. Add a suffix after
    /// sanitizing the base so long Unicode names stay distinct.
    /// `reserved` marks destination paths that must be treated as taken.
    pub(super) fn rename_from_line(&mut self, rel: &str, name: &str, title: &str, reserved: impl Fn(&str) -> bool) -> io::Result<String> {
        let title = clean_title(title).ok_or_else(|| io::Error::other("Empty first line"))?;
        let base = if self.naming.formats(false) { self.naming.name(&title, false) } else { sanitize_component(name) };
        let base = base.ok_or_else(|| io::Error::other("Empty first line"))?;
        let parent = parent_rel(rel).to_owned();
        let ext = split_ext(rel).map_or(String::new(), |(_, ext)| format!(".{ext}"));
        let target = |name: &str| {
            let file = format!("{name}{ext}");
            if parent.is_empty() { file } else { format!("{parent}/{file}") }
        };
        let own_ext = split_ext(rel).map(|(_, ext)| ext.to_owned());
        for i in 1..=10_000 {
            // Exactly the name the filesystem will get.
            let candidate = self.naming.numbered(&base, i, false);
            let titled = (base != title).then(|| if i == 1 { title.clone() } else { format!("{title} {i}") });
            // Named as typed, a file already there says that the name is taken.
            let taken = (titled.is_some() || !self.titles.is_empty())
                && self.title_taken(&parent, titled.as_deref().unwrap_or(&candidate), own_ext.as_deref(), Some(rel));
            if taken || reserved(&target(&candidate)) {
                continue;
            }
            match self.rename_to(rel, &target(&candidate), titled.as_deref()) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        Err(io::Error::other("Could not find a free filename"))
    }

    /// The identity of the folder (not a link) at `rel`, "" being the root.
    pub(crate) fn folder_identity(&self, rel: &str) -> Option<u64> {
        self.item_identity(rel, true)
    }

    pub(super) fn item_identity(&self, rel: &str, folder: bool) -> Option<u64> {
        let path = self.abs(rel).ok()?;
        // The notes folder itself may be a link; nothing in it is followed.
        let meta = if rel.is_empty() { fs::metadata(&path) } else { fs::symlink_metadata(&path) }.ok()?;
        if !(if folder { meta.is_dir() } else { meta.is_file() }) {
            return None;
        }
        #[cfg(windows)]
        let id = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};
            let file = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
            let info = super::outside::file_info(&file)?;
            let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
            index ^ u64::from(info.dwVolumeSerialNumber).rotate_left(32)
        };
        #[cfg(not(windows))]
        let id = file_identity(&meta);
        // A volume can give a new file the number of one just deleted: when
        // it was created tells the two apart.
        let created = meta.created().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        Some(id ^ created.rotate_left(17))
    }

    /// The note at `rel` and folder `dest`, to know them again once the
    /// person has agreed to the move.
    pub(crate) fn chosen(&self, rel: &str, dest: &str) -> Option<Chosen> {
        Some(Chosen { file: self.identity_of(rel)?, folder: self.folder_identity(dest)? })
    }

    /// Move a note or folder into another folder ("" = root). Returns new rel.
    pub fn move_to(&mut self, rel: &str, dest_dir: &str) -> io::Result<String> {
        self.move_item(rel, dest_dir, None, false)
    }

    /// Move the note the person chose, only while it and the folder are the
    /// ones they were asked about; with `copy_images`, taking copies of the
    /// images it links to and leaving the originals.
    pub(crate) fn move_chosen(&mut self, rel: &str, dest_dir: &str, chosen: Chosen, copy_images: bool) -> io::Result<String> {
        self.move_item(rel, dest_dir, Some(chosen), copy_images)
    }

    /// Give the item at `rel` the free name `new_rel` while `may_move`
    /// allows it there. A rename goes by name, so what arrived is looked at
    /// again, and goes back if something else was put at `rel` meanwhile.
    pub(super) fn rename_chosen(&self, rel: &str, new_rel: &str, may_move: impl Fn(&Self, &str) -> bool) -> io::Result<()> {
        if !may_move(self, rel) {
            return Err(moved_meanwhile());
        }
        let (src, dst) = (self.abs(rel)?, self.abs(new_rel)?);
        rename_no_replace(&src, &dst)?;
        if may_move(self, new_rel) {
            return Ok(());
        }
        Err(match rename_no_replace(&dst, &src) {
            Ok(()) => moved_meanwhile(),
            Err(e) => io::Error::other(format!("another file took its place and was moved to \u{201c}{new_rel}\u{201d} ({e})")),
        })
    }

    fn move_item(&mut self, rel: &str, dest_dir: &str, chosen: Option<Chosen>, copy_images: bool) -> io::Result<String> {
        if dest_dir == rel || dest_dir.starts_with(&format!("{rel}/")) {
            return Err(io::Error::other("Cannot move a folder into itself"));
        }
        let file = rel.rsplit('/').next().unwrap_or(rel);
        let new_rel = if dest_dir.is_empty() { file.to_string() } else { format!("{dest_dir}/{file}") };
        if new_rel == rel {
            return Ok(new_rel);
        }
        let is_dir = self.abs(rel)?.is_dir();
        if is_dir {
            // Beside a note it is named for, it would be taken for that
            // note's image folder.
            self.check_folder_name(dest_dir, file)?;
            self.check_length(rel, &new_rel)?;
        }
        let ext = if is_dir { None } else { format::ext_of(rel) };
        if self.title_in_use(dest_dir, if is_dir { self.titles.folder_label(rel) } else { self.title(rel) }, ext, None) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "An item with that name already exists there"));
        }
        let kinds = if is_dir { self.kinds_in(rel) } else { Vec::new() };
        let may_move = |store: &Self, at: &str| {
            chosen.is_none_or(|c| store.identity_of(at) == Some(c.file) && store.folder_identity(dest_dir) == Some(c.folder))
        };
        let copies = if copy_images {
            self.copy_images_and_move(rel, &new_rel, may_move).map(Some)
        } else {
            self.rename_chosen(rel, &new_rel, may_move).map(|()| None)
        };
        let copies = copies.map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(io::ErrorKind::AlreadyExists, "An item with that name already exists there")
            } else {
                e
            }
        })?;
        if is_dir {
            self.follow_images_in_folder(rel, &new_rel);
        } else {
            // Images first: their links are rewritten in the versions
            // still kept under the old name too.
            match copies {
                Some(copies) => self.follow_copies_in_versions(copies),
                None => self.follow_images(rel, &new_rel, Some(rel)),
            }
            self.follow_history(rel, &new_rel);
        }
        // Out of its old folder's order; a folder's own orders go with it.
        self.order.follow(rel, &new_rel);
        self.keep_kinds(&new_rel, &kinds);
        self.marks.follow(rel, &new_rel);
        self.titles.follow(rel, &new_rel);
        self.moved = true;
        self.scan();
        Ok(new_rel)
    }

    /// Move a note or folder to `.trash/` (never hard-deletes).
    /// Returns the rel path inside the trash.
    pub fn trash(&mut self, rel: &str) -> io::Result<String> {
        let src = self.abs(rel)?;
        if !src.exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Item no longer exists"));
        }
        let trash_root = self.abs(TRASH_DIR)?;
        ensure_dir(&trash_root)?;
        let file = rel.rsplit('/').next().unwrap_or(rel);
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        // Both the item and its ".<name>.origin" sidecar must fit the 255-byte
        // filename limit. The sidecar keeps the full original path for restore.
        let meta = fs::symlink_metadata(&src)?;
        let (stem, ext) = match split_ext(file).filter(|_| !meta.is_dir()) {
            Some((stem, ext)) => (stem, format!(".{ext}")),
            None => (file, String::new()),
        };
        let room = 255usize.saturating_sub(".".len() + ".origin".len() + format!("{ts}-10000 ").len() + ext.len());
        let file = format!("{}{ext}", truncate_bytes(stem, room));
        // Reserve the sidecar exclusively, then move the item in without
        // replacing anything.  A name taken by another attempt moves on.
        let identity = file_identity(&meta);
        for i in 1..=10_000 {
            let name = if i == 1 { format!("{ts} {file}") } else { format!("{ts}-{i} {file}") };
            let origin = trash_root.join(format!(".{name}.origin"));
            match atomic_create(&origin, rel.as_bytes()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            match rename_no_replace(&src, &trash_root.join(&name)) {
                Ok(()) => {
                    let trashed = format!("{TRASH_DIR}/{name}");
                    if !meta.is_dir() {
                        self.follow_history(rel, &trashed);
                        // Its links keep the paths they had; restoring puts it back there.
                        self.follow_images(rel, &trashed, None);
                    } else {
                        self.order.move_kinds(rel, &trashed);
                    }
                    self.marks.follow(rel, &trashed);
                    self.titles.follow(rel, &trashed);
                    self.moved = true;
                    self.scan();
                    return Ok(trashed);
                }
                Err(e) => {
                    // Ours, created just above. Kept only if this move failed
                    // after the item reached the trash (it still needs it).
                    let ours_arrived = e.kind() != io::ErrorKind::AlreadyExists
                        && fs::symlink_metadata(trash_root.join(&name)).is_ok_and(|meta| file_identity(&meta) == identity);
                    if !ours_arrived {
                        let _ = fs::remove_file(&origin);
                    }
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        Err(io::Error::other("Could not find a free name in the trash"))
    }

    /// The trash item is confirmed absent (not merely unreadable right now).
    pub fn trash_entry_gone(&self, name: &str) -> bool {
        self.abs(TRASH_DIR)
            .is_ok_and(|root| matches!(fs::symlink_metadata(root.join(name)), Err(e) if e.kind() == io::ErrorKind::NotFound))
    }

    /// Identity of a trash item (see [`Self::empty_trash`]), `None` if it is gone.
    pub fn trash_identity(&self, name: &str) -> Option<u64> {
        let meta = fs::symlink_metadata(self.abs(TRASH_DIR).ok()?.join(name)).ok()?;
        Some(file_identity(&meta))
    }

    /// Items currently in the trash: (trash file name, original rel path).
    pub fn trash_items(&self) -> Vec<(String, String)> {
        self.read_trash().unwrap_or_default()
    }

    /// [`Self::trash_items`], or why the trash can't be read.
    pub fn read_trash(&self) -> io::Result<Vec<(String, String)>> {
        let trash_root = self.abs(TRASH_DIR)?;
        let names = match trash_names(&trash_root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            names => names?,
        };
        let stems: HashSet<&str> = names.iter().filter_map(|n| assets_owner(n)).collect();
        let mut v: Vec<(String, String)> = names
            .iter()
            .filter_map(|name| {
                let name = name.clone();
                // A trashed note's image folder travels with it, not as an item.
                let images = || is_assets_of(&name, &stems) && files_only(&trash_root.join(&name)).is_some();
                if name.starts_with('.') || images() {
                    return None;
                }
                let origin = fs::read_to_string(trash_root.join(format!(".{name}.origin")))
                    .unwrap_or_else(|_| trash_origin(&name).to_owned());
                Some((name, origin))
            })
            .collect();
        // Newest first; those without a time, last.
        v.sort_by_cached_key(|(name, _)| std::cmp::Reverse((trash_deleted_at(name), name.clone())));
        Ok(v)
    }

    /// The items to delete because they have been in the trash for `days`
    /// full days (Settings > Data & storage > Trash). Nobody is asked, so
    /// whatever is unclear stays until the user empties the trash:
    ///
    /// * Only what `trash` put there counts: a time in the name, an origin
    ///   file, no link. A time before Magnetite existed is a wrong clock's.
    /// * The days count from the last sign of use: that time, or a later
    ///   change to the origin file or to anything in the item.
    /// * An item must be past the limit at two checks, an hour or more apart
    ///   (`storage::trash::past_limit`).
    pub fn expired_trash(&self, days: u32, now: DateTime<Local>) -> io::Result<Vec<(String, u64)>> {
        let Some(cutoff) = crate::storage::trash::days_before(now, days).filter(|_| days > 0) else { return Ok(Vec::new()) };
        let root = self.abs(TRASH_DIR)?;
        let names = match trash_names(&root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        let past: Vec<((String, u64), u64, SystemTime)> = names.into_iter().filter_map(|name| {
            trash_deleted_at(&name).filter(|t| t.year() >= 2026 && *t <= cutoff.naive_local())?;
            let origin = fs::symlink_metadata(root.join(format!(".{name}.origin"))).ok().filter(|m| m.is_file())?;
            let path = root.join(&name);
            let meta = fs::symlink_metadata(&path).ok().filter(|m| m.is_file() || m.is_dir())?;
            let used = origin.modified().ok()?.max(last_change(path, &meta).ok()?);
            let id = file_identity(&meta);
            (used <= cutoff.into()).then_some(((name, id), id, used))
        }).collect();
        crate::storage::trash::past_limit(&root.join(TRASH_CHECK), days, now, past)
    }

    /// Auto-delete was turned off: turned on again, it starts over.
    pub fn forget_trash_check(&self) {
        if let Ok(root) = self.abs(TRASH_DIR) {
            let _ = fs::remove_file(root.join(TRASH_CHECK));
        }
    }

    /// Restore a trashed item to its original location (or a free name next
    /// to it). Returns the restored rel path.
    pub fn restore(&mut self, trash_name: &str) -> io::Result<String> {
        let trash_root = self.abs(TRASH_DIR)?;
        let src = trash_root.join(trash_name);
        if trash_name.starts_with('.') || Path::new(trash_name).file_name().and_then(|n| n.to_str()) != Some(trash_name) || !src.exists() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Not in trash"));
        }
        let origin_file = trash_root.join(format!(".{trash_name}.origin"));
        let origin = fs::read_to_string(&origin_file)
            .unwrap_or_else(|_| trash_origin(trash_name).to_owned());
        // Its folder may have got another name since, by a new style.
        let parent = &self.folder_now(parent_rel(&origin));
        let file = origin.rsplit('/').next().unwrap_or(&origin);
        let is_dir = src.is_dir();
        let (stem, ext) = split_ext(file).filter(|_| !is_dir)
            .map_or((file, None), |(stem, ext)| (stem, Some(ext)));
        // The scanner lists notes in folders up to MAX_DEPTH deep, so a
        // trashed item from there can go back where it was.
        if parent_depth(parent) > MAX_DEPTH {
            return Err(io::Error::other("Folders are nested too deeply"));
        }
        let rel = self.place_unique(parent, stem, ext, |path| rename_no_replace(&src, path))?;
        let _ = fs::remove_file(origin_file);
        self.marks.follow(&format!("{TRASH_DIR}/{trash_name}"), &rel);
        self.titles.follow(&format!("{TRASH_DIR}/{trash_name}"), &rel);
        self.moved = true;
        if is_dir {
            self.order.move_kinds(&format!("{TRASH_DIR}/{trash_name}"), &rel);
            // Its notes' links were written for where it was; a folder back
            // under another name takes them along, as a rename does.
            if rel != origin {
                self.follow_images_in_folder(&origin, &rel);
            }
        } else {
            let trashed = format!("{TRASH_DIR}/{trash_name}");
            self.follow_images(&trashed, &rel, Some(&origin));
            self.follow_history(&trashed, &rel);
        }
        self.scan();
        Ok(rel)
    }

    /// Permanently delete the given trash items (names from [`Self::trash_items`])
    /// and their sidecars. Items added after the list was taken are kept.
    /// Returns the number of items removed. One that can't be deleted doesn't
    /// keep the others: the first problem is returned after the last item.
    pub fn empty_trash(&mut self, items: &[(String, u64)]) -> io::Result<usize> {
        let trash_root = self.abs(TRASH_DIR)?;
        let mut n = 0;
        let mut failed = None;
        for (name, identity) in items {
            match self.delete_trashed(&trash_root, name, *identity) {
                Ok(deleted) => n += usize::from(deleted),
                Err(e) => { failed.get_or_insert(e); }
            }
        }
        failed.map_or(Ok(n), Err)
    }

    /// Whether the item was there, was the one meant, and is now deleted.
    fn delete_trashed(&mut self, trash_root: &Path, name: &str, identity: u64) -> io::Result<bool> {
        if name.starts_with('.') || Path::new(name).file_name().and_then(|f| f.to_str()) != Some(name) {
            return Ok(false);
        }
        let p = trash_root.join(name);
        match fs::symlink_metadata(&p) {
            // Another item took this name since the user confirmed: keep it.
            Ok(meta) if file_identity(&meta) != identity => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        // Move the item to a private name first and check it there, so
        // the deletion only ever applies to the confirmed item. If the app
        // stops before it is gone, `trash_names` gives it its name back.
        let slot = trash_root.join(match name.len() {
            ..=247 => format!(".{name}{DELETING}"),
            // Too long for that, so not a name `trash` gave.
            _ => format!(".deleting-{}", std::process::id()),
        });
        match rename_no_replace(&p, &slot) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&slot)?;
        if file_identity(&meta) != identity {
            let _ = rename_no_replace(&slot, &p); // a replacement: put it back
            return Ok(false);
        }
        let deleted = if meta.is_dir() { fs::remove_dir_all(&slot) } else { fs::remove_file(&slot) };
        if let Err(e) = deleted {
            // Whatever is left stays visible in the trash, to restore or retry.
            let _ = rename_no_replace(&slot, &p);
            return Err(e);
        }
        let _ = fs::remove_file(trash_root.join(format!(".{name}.origin")));
        self.marks.forget(&format!("{TRASH_DIR}/{name}"));
        self.titles.forget(&format!("{TRASH_DIR}/{name}"));
        // A deleted note's versions go with it (a folder's went inside it).
        if !meta.is_dir() {
            if let Err(e) = self.clear_history(&format!("{TRASH_DIR}/{name}")) {
                self.history_warning = Some(format!("Could not delete the version history of a deleted note: {e}"));
            }
            if let Err(e) = self.delete_assets(&format!("{TRASH_DIR}/{name}")) {
                self.warn_images(format!("Could not delete the images of a deleted note: {e}"));
            }
        }
        Ok(true)
    }

    /// Return the first matching line of each searchable text document.
    /// Returns (rel, line number (1-based), line text) for up to
    /// `limit` hits. `needle_lower` must be lowercase.
    pub fn search(&self, needle_lower: &str, limit: usize) -> Vec<(String, usize, String)> {
        let mut out = Vec::new();
        if needle_lower.is_empty() {
            return out;
        }
        // Names compare in one composition (é typed or decomposed alike).
        let name_needle = display_name(needle_lower);
        let mut bytes = Vec::new();
        for e in self.notes() {
            if out.len() >= limit {
                break;
            }
            if crate::model::contains_ci(&display_name(&e.label()), &name_needle) {
                out.push((e.rel.clone(), 0, e.label().into_owned()));
                continue;
            }
            if e.len > MAX_EDIT_BYTES {
                continue;
            }
            let Ok(file) = self.abs(&e.rel).and_then(fs::File::open) else { continue };
            if let Some((number, snippet)) = first_text_match(file, needle_lower, &mut bytes) {
                out.push((e.rel.clone(), number, snippet));
            }
        }
        out
    }
}

/// A note that a search for several words found.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub rel: String,
    /// The line that has the most of the words, and what it says around
    /// them. `None` when the name alone has all of them.
    pub line: Option<(usize, String)>,
}

impl NoteStore {
    /// Every note with all of `terms` (lowercase) in its name or text, the
    /// best first: by name, then with them on one line, then the latest.
    pub fn search_all(&self, terms: &[String], wanted: impl Fn(&str) -> bool) -> Vec<Hit> {
        let named: Vec<_> = terms.iter().map(|t| display_name(t)).collect();
        let mut found = Vec::new();
        let mut bytes = Vec::new();
        for e in self.notes().filter(|e| wanted(&e.rel)) {
            let label = e.label();
            let name = display_name(&label);
            // The words still to be found in the text.
            let rest: Vec<bool> = named.iter().map(|t| !crate::model::contains_ci(&name, t)).collect();
            if !rest.contains(&true) {
                found.push((0, e, None));
                continue;
            }
            if e.len > MAX_EDIT_BYTES {
                continue;
            }
            let Ok(file) = self.abs(&e.rel).and_then(fs::File::open) else { continue };
            if let Some((count, line)) = best_line(file, terms, &rest, &mut bytes) {
                found.push((1 + terms.len() - count, e, Some(line)));
            }
        }
        found.sort_by(|(a, x, _), (b, y, _)| a.cmp(b).then_with(|| y.modified.cmp(&x.modified)).then_with(|| x.rel.cmp(&y.rel)));
        found.into_iter().map(|(_, e, line)| Hit { rel: e.rel.clone(), line }).collect()
    }
}

/// The line of a text file with the most of `terms`, and how many those are,
/// if the file has every one marked in `rest`.
fn best_line(file: fs::File, terms: &[String], rest: &[bool], bytes: &mut Vec<u8>) -> Option<(usize, (usize, String))> {
    bytes.clear();
    // The file may have grown since the last directory scan.
    file.take(MAX_EDIT_BYTES + 1).read_to_end(bytes).ok()?;
    if bytes.len() as u64 > MAX_EDIT_BYTES || bytes.contains(&0) || not_text(bytes).is_some() {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    // Most notes stop here, so this comes before a look at each line.
    let lower = if text.is_ascii() { text.to_ascii_lowercase() } else { text.to_lowercase() };
    if terms.iter().zip(rest).any(|(term, missing)| *missing && !lower.contains(term.as_str())) {
        return None;
    }
    let mut best: Option<(usize, usize, &str)> = None;
    // Lowercasing keeps the line breaks.
    for (i, (line, lower)) in text.split('\n').zip(lower.split('\n')).enumerate() {
        let count = terms.iter().filter(|t| lower.contains(t.as_str())).count();
        if count > best.map_or(0, |b| b.0) {
            best = Some((count, i + 1, line));
            if count == terms.len() {
                break;
            }
        }
    }
    best.map(|(count, number, line)| (count, (number, snippet(line.trim(), terms))))
}

/// At most 140 characters of `line`, with the first of `terms` it has in view.
fn snippet(line: &str, terms: &[String]) -> String {
    const LEN: usize = 140;
    if line.chars().count() <= LEN {
        return line.to_owned();
    }
    let lower = line.to_lowercase();
    // Close enough where a letter's lowercase has another length.
    let at = terms.iter().filter_map(|t| lower.find(t.as_str())).min().map_or(0, |i| lower[..i].chars().count());
    let skip = if at + 40 < LEN { 0 } else { at - 40 };
    let text: String = line.chars().skip(skip).take(LEN).collect();
    if skip > 0 { format!("\u{2026}{text}") } else { text }
}

/// The names in the trash folder. An item whose deletion was cut short (the
/// app was closed, say) gets its name back first, so it is never left out of
/// sight: it can be restored, or deleted again.
fn trash_names(root: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(root)?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    for name in &mut names {
        let Some(item) = name.strip_prefix('.').and_then(|n| n.strip_suffix(DELETING)).filter(|n| !n.is_empty() && !n.starts_with('.')) else { continue };
        if rename_no_replace(&root.join(&*name), &root.join(item)).is_ok() {
            *name = item.to_owned();
        }
    }
    Ok(names)
}

fn first_text_match(file: fs::File, needle: &str, bytes: &mut Vec<u8>) -> Option<(usize, String)> {
    // The file may have grown since the last directory scan.
    let mut reader = BufReader::new(file).take(MAX_EDIT_BYTES + 1);
    let mut hit = None;
    for number in 1.. {
        bytes.clear();
        if reader.read_until(b'\n', bytes).ok()? == 0 { break; }
        if reader.limit() == 0 || bytes.contains(&0) || (number == 1 && not_text(bytes).is_some()) {
            return None;
        }
        // A NUL later in the file also disqualifies a hit. Decode and match
        // lines only until we have a snippet, then finish the byte checks.
        if hit.is_some() { continue; }
        let line = String::from_utf8_lossy(bytes);
        let line = line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')).unwrap_or(&line);
        if crate::model::contains_ci(line, needle) {
            hit = Some((number, line.trim().chars().take(140).collect()));
        }
    }
    hit
}

/// Why `bytes` can't be edited as text, if they can't: a NUL byte near the
/// start marks a binary file, a UTF-16 byte order mark another encoding.
pub(crate) fn not_text(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Some("uses UTF-16 text encoding, which Magnetite can't edit");
    }
    bytes[..bytes.len().min(8192)].contains(&0).then_some("isn't a text file")
}

/// Distinguishes a file from a later one at the same path: the inode on
/// Unix, the modification time and size elsewhere.
pub(crate) fn file_identity(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.dev().rotate_left(32) ^ meta.ino()
    }
    #[cfg(not(unix))]
    {
        let nanos = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        nanos ^ meta.len().rotate_left(48)
    }
}

/// The longest prefix of `s` that fits in `max` bytes, cut at a character boundary.
pub(crate) fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].trim_end()
}

fn parent_depth(parent: &str) -> usize {
    if parent.is_empty() { 0 } else { parent.split('/').count() }
}

/// Normalize names for display and search while keeping the original filesystem path.
pub(crate) fn display_name(s: &str) -> std::borrow::Cow<'_, str> {
    icu_normalizer::ComposingNormalizer::new_nfc().normalize(s)
}

/// `name` is the image folder of a note whose stem is in `stems` (`X.assets` beside `X.md`).
fn is_assets_of(name: &str, stems: &HashSet<&str>) -> bool {
    name.strip_suffix(crate::notes::images::ASSETS_SUFFIX).is_some_and(|stem| !stem.is_empty() && stems.contains(stem))
}

/// Whether a folder holds files only, no notes and no folders: one Magnetite
/// keeps images in. `Some(true)` when it has at least one file, `Some(false)`
/// when it is empty, `None` when it holds notes or folders (or can't be read).
pub(crate) fn files_only(dir: &Path) -> Option<bool> {
    let rd = fs::read_dir(dir).ok()?;
    let mut any = false;
    // An entry that can't be read might be a note: then it isn't one.
    for e in rd {
        let e = e.ok()?;
        let ft = e.file_type().ok()?;
        // A folder in it, hidden or not, is the user's.
        if ft.is_dir() {
            return None;
        }
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        // A document of any format is one of the user's notes.
        if ft.is_file() && Format::of(&name).is_some() {
            return None;
        }
        any = true;
    }
    Some(any)
}

/// Whether a folder holds pictures and nothing else (hidden files and the
/// thumbnail caches systems leave aside), judged by their names. Only then
/// is a folder with the shared image folder's name kept out of the tree.
fn pictures_only(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else { return false };
    let mut any = false;
    for e in rd {
        let Ok(e) = e else { return false };
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name.eq_ignore_ascii_case("Thumbs.db") || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        match e.file_type() {
            Ok(ft) if ft.is_file() && crate::notes::images::attach::looks_like_image(Path::new(&*name)) => any = true,
            _ => return false,
        }
    }
    any
}

/// An item of a folder, as `scan_dir` lists it.
enum Child {
    Dir(String, Option<SystemTime>),
    Doc(String, Option<SystemTime>, Format, u64),
}

impl Child {
    fn name(&self) -> &str {
        match self {
            Child::Dir(name, _) | Child::Doc(name, ..) => name,
        }
    }
}

/// What decides how the tree lists the files: the shared image folder, the
/// order and kinds the user chose, and which notes are pinned.
struct Look<'a> {
    image_folder: &'a str,
    order: &'a super::order::NoteOrder,
    marks: &'a super::marks::NoteMarks,
    titles: &'a NoteTitles,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}/{name}") }
}

/// The items of a folder that the tree shows, in the order the user gave
/// them (pinned notes aren't first yet).
fn list_dir(dir: &Path, rel_prefix: &str, look: &Look) -> Vec<Child> {
    let order = look.order;
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut dirs: Vec<(String, Option<SystemTime>)> = Vec::new();
    let mut notes: Vec<(String, Option<SystemTime>, Format, u64)> = Vec::new();
    for e in rd.filter_map(|e| e.ok()) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue; // hidden files, .trash, temp files
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            dirs.push((name, e.metadata().ok().and_then(|m| m.modified().ok())));
        } else if let Some(format) = Format::of(&name).filter(|_| ft.is_file()) {
            let meta = e.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            notes.push((name, mtime, format, meta.map_or(0, |m| m.len())));
        }
    }
    let key = |s: &String| s.to_lowercase();
    if look.titles.is_empty() {
        dirs.sort_by_key(|d| key(&d.0));
        notes.sort_by_key(|n| key(&n.0));
    } else {
        let by_title = |name: &str| look.titles.get(&join(rel_prefix, name)).unwrap_or(name).to_lowercase();
        dirs.sort_by_cached_key(|d| by_title(&d.0));
        notes.sort_by_cached_key(|n| by_title(&n.0));
    }
    let stems: HashSet<&str> = notes.iter().filter_map(|n| assets_owner(&n.0)).collect();
    let mut children: Vec<Child> = Vec::with_capacity(dirs.len() + notes.len());
    for (name, mtime) in &dirs {
        // Image folders stay out of the tree while they hold only files: a
        // note's own folder, and the shared one once it has images (an
        // empty notebook of that name stays visible). Only folders named
        // like one are opened to look.
        let rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
        let hidden = if is_assets_of(name, &stems) {
            files_only(&dir.join(name)).is_some()
        } else {
            rel == look.image_folder && pictures_only(&dir.join(name))
        };
        if !hidden {
            children.push(Child::Dir(name.clone(), *mtime));
        }
    }
    children.extend(notes.iter().map(|(name, mtime, format, len)| Child::Doc(name.clone(), *mtime, *format, *len)));
    // Folders then documents, each by name, unless the user put this
    // folder's items in an order: those come first, in it.
    if order.has(rel_prefix) {
        children.sort_by_cached_key(|c| order.rank(rel_prefix, c.name()).unwrap_or(usize::MAX));
    }
    children
}

/// `notebook`: bytes of `rel_prefix` that are the path of the notebook the
/// folder is in (or is), 0 outside notebooks.
fn scan_dir(dir: &Path, rel_prefix: &str, depth: usize, notebook: usize, look: &Look, out: &mut Vec<NoteEntry>) {
    if depth > MAX_DEPTH {
        return;
    }
    let mut children = list_dir(dir, rel_prefix, look);
    if look.marks.any_pinned() {
        children.sort_by_cached_key(|c| !matches!(c, Child::Doc(name, ..) if look.marks.is_pinned(&join(rel_prefix, name))));
    }
    for child in children {
        match child {
            Child::Dir(name, mtime) => {
                let rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
                // As the user chose, else a notebook unless inside one (`NoteOrder::kind`).
                let is_notebook = look.order.saved_kind(&rel).map_or(notebook == 0, |k| k == FolderKind::Notebook);
                let notebook = if is_notebook { rel.len() } else { notebook };
                out.push(NoteEntry {
                    rel: rel.clone(),
                    name: look.titles.get(&rel).map_or_else(|| display_name(&name).into_owned(), str::to_owned),
                    is_dir: true,
                    depth,
                    notebook_len: notebook,
                    modified: mtime,
                    format: None,
                    len: 0,
                });
                scan_dir(&dir.join(&name), &rel, depth + 1, notebook, look, out);
            }
            Child::Doc(name, mtime, format, len) => {
                let rel = if rel_prefix.is_empty() { name.clone() } else { format!("{rel_prefix}/{name}") };
                let stem = look.titles.get(&rel).map_or_else(|| display_name(format::stem(&name)).into_owned(), str::to_owned);
                out.push(NoteEntry { rel, name: stem, is_dir: false, depth, notebook_len: notebook, modified: mtime, format: Some(format), len });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tempo-notes-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn a_notebook_named_like_the_shared_image_folder_shows_until_it_holds_images() {
        let root = tmp("shared-folder");
        let mut store = NoteStore::new(root.clone());
        store.image_folder = "Attachments".into();
        store.create_dir("", "Attachments").unwrap();
        assert!(store.entries.iter().any(|e| e.rel == "Attachments"), "a new empty notebook stays visible");
        fs::write(root.join("Attachments/photo.png"), b"x").unwrap();
        store.scan();
        assert!(!store.entries.iter().any(|e| e.rel == "Attachments"));
        fs::write(root.join("Attachments/report.pdf"), "").unwrap();
        store.scan();
        assert!(store.entries.iter().any(|e| e.rel == "Attachments"), "a file that isn't a picture shows it");
        fs::remove_file(root.join("Attachments/report.pdf")).unwrap();
        fs::write(root.join("Attachments/Plan.md"), "").unwrap();
        store.scan();
        assert!(store.entries.iter().any(|e| e.rel == "Attachments"), "with notes it is a notebook");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_tree_follows_a_saved_order_and_lists_the_rest_as_before() {
        use crate::model::At;
        let root = tmp("order");
        for dir in ["CS", "CS/Lectures", "Math"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["CS/b.md", "CS/a.md", "CS/Lectures/one.md", "Math/x.md", "Top.md"] {
            fs::write(root.join(file), "").unwrap();
        }
        let mut store = NoteStore::new(root.clone());
        store.scan();
        let rels = |s: &NoteStore| s.entries.iter().map(|e| e.rel.as_str()).collect::<Vec<_>>().join(", ");
        assert_eq!(rels(&store), "CS, CS/Lectures, CS/Lectures/one.md, CS/a.md, CS/b.md, Math, Math/x.md, Top.md");
        // A note above a folder, and the notebooks swapped.
        assert!(store.order.place("CS", &["Lectures", "a.md", "b.md"], "b.md", At::Start));
        assert!(store.order.place("", &["CS", "Math", "Top.md"], "Math", At::Start));
        store.scan();
        assert_eq!(rels(&store), "Math, Math/x.md, CS, CS/b.md, CS/Lectures, CS/Lectures/one.md, CS/a.md, Top.md");
        // Something new in an ordered folder comes after what the order names.
        fs::create_dir(root.join("CS/Archive")).unwrap();
        fs::write(root.join("CS/0 first.md"), "").unwrap();
        store.scan();
        assert_eq!(
            rels(&store),
            "Math, Math/x.md, CS, CS/b.md, CS/Lectures, CS/Lectures/one.md, CS/a.md, CS/Archive, CS/0 first.md, Top.md"
        );
        // Depths are unchanged by the order.
        assert!(store.entries.iter().all(|e| e.depth == e.rel.matches('/').count()));
        // A renamed note keeps its place at once; a moved one leaves it.
        store.rename("CS/b.md", "z").unwrap();
        assert_eq!(rels(&store), "Math, Math/x.md, CS, CS/z.md, CS/Lectures, CS/Lectures/one.md, CS/a.md, CS/Archive, CS/0 first.md, Top.md");
        store.move_to("CS/z.md", "").unwrap();
        assert_eq!(store.order.rank("CS", "z.md"), None);
        // A renamed folder takes its order along.
        store.rename("CS", "Courses").unwrap();
        assert_eq!(store.order.rank("Courses", "Lectures"), Some(0));
        assert!(!store.order.has("CS"));
        // Orders of folders that are gone (or never could be) are let go;
        // a folder that is there keeps its order even when unlisted.
        store.order.place("Gone", &["a.md"], "b.md", At::Start);
        store.order.place("../Out", &["a.md"], "b.md", At::Start);
        store.order.place("Courses/Lectures", &["one.md"], "two.md", At::Start);
        store.forget_gone_orders();
        assert!(!store.order.has("Gone") && !store.order.has("../Out"));
        assert!(store.order.has("Courses") && store.order.has("Courses/Lectures") && store.order.has(""));
        fs::remove_dir_all(root).unwrap();
    }

    /// Only a folder of files is an image folder: a folder inside it, even
    /// a hidden one, makes it the user's. Hidden files don't count.
    #[test]
    fn a_folder_inside_even_hidden_means_it_is_not_an_image_folder() {
        let root = tmp("files-only");
        fs::create_dir_all(root.join("A.assets/.archive")).unwrap();
        fs::write(root.join("A.assets/photo.png"), b"x").unwrap();
        assert_eq!(files_only(&root.join("A.assets")), None);
        fs::remove_dir(root.join("A.assets/.archive")).unwrap();
        fs::write(root.join("A.assets/.DS_Store"), b"x").unwrap();
        assert_eq!(files_only(&root.join("A.assets")), Some(true));
        fs::remove_file(root.join("A.assets/photo.png")).unwrap();
        assert_eq!(files_only(&root.join("A.assets")), Some(false));
        fs::remove_dir_all(root).unwrap();
    }

    /// A folder named like a note's image folder is refused, so it never
    /// disappears from the tree: also beside `Plan.MD`, which the tree
    /// takes for the folder's owner on a volume that tells it from
    /// `Plan.md`. Another note's name doesn't reserve it.
    #[test]
    fn a_folder_is_never_named_like_a_notes_image_folder() {
        let root = tmp("folder-owner");
        let mut store = NoteStore::new(root.clone());
        fs::write(root.join("Plan.MD"), "").unwrap();
        store.scan();
        assert!(store.create_dir("", "Plan.assets").is_err());
        assert!(!root.join("Plan.assets").exists());
        fs::write(root.join("Other.txt"), "").unwrap();
        store.create_dir("", "Other.assets").unwrap();
        store.scan();
        assert!(store.entries.iter().any(|e| e.rel == "Other.assets"));
        // Nor moved in beside the note it is named for.
        fs::create_dir_all(root.join("Loose/Plan.assets")).unwrap();
        fs::create_dir_all(root.join("Work")).unwrap();
        fs::write(root.join("Work/Plan.MD"), "").unwrap();
        store.scan();
        assert!(store.move_to("Loose/Plan.assets", "Work").is_err());
        assert!(root.join("Loose/Plan.assets").is_dir() && !root.join("Work/Plan.assets").exists());
        assert!(store.move_to("Loose/Plan.assets", "").is_err(), "Plan.MD is at the top too");
        fs::create_dir_all(root.join("Spare")).unwrap();
        store.scan();
        assert_eq!(store.move_to("Loose/Plan.assets", "Spare").unwrap(), "Spare/Plan.assets", "no note there owns it");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_component("a/b:c").as_deref(), Some("a-b-c"));
        assert_eq!(sanitize_component("  ..hidden  ").as_deref(), Some("hidden"));
        assert_eq!(sanitize_component("..").as_deref(), None);
        assert_eq!(sanitize_component("CON").as_deref(), Some("_CON"));
        assert_eq!(sanitize_component("Lecture 1.").as_deref(), Some("Lecture 1"));
        assert_eq!(sanitize_component("a\n\tb").as_deref(), Some("a b"));
    }

    #[test]
    fn abs_rejects_escape() {
        let s = NoteStore::new(PathBuf::from("/tmp/x"));
        assert!(s.abs("../etc").is_err());
        assert!(s.abs("a/../../b").is_err());
        assert!(s.abs("CS 101/Intro.md").is_ok());
    }

    #[test]
    fn autosave_preserves_external_edits() {
        let root = tmp("conflict");
        let mut notes = NoteStore::new(root.clone());
        let rel = notes.create_note("", "Lecture", Format::Markdown, "Original").unwrap();
        let mut open = notes.open(&rel).unwrap();
        open.text.push_str(" with local edits");
        fs::write(root.join(&rel), "External revision").unwrap();
        let backup = notes.save(&mut open).unwrap().unwrap();
        assert_eq!(notes.read(&backup).unwrap(), "External revision");
        assert_eq!(notes.read(&rel).unwrap(), open.text);
        assert!(!open.is_dirty());
        assert!(notes.save(&mut open).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creating_a_note_retries_when_an_external_file_arrives() {
        let root = tmp("creation-collision");
        let mut notes = NoteStore::new(root.clone());
        let first = root.join("Essay.md");
        let rel = notes.create_unique("", "Essay".to_owned(), Format::Markdown.ext(), |path| {
            if path == first { fs::write(path, "Synced draft")?; }
            atomic_create(path, b"New draft")
        }).unwrap();
        assert_eq!(rel, "Essay 2.md");
        assert_eq!(notes.read("Essay.md").unwrap(), "Synced draft");
        assert_eq!(notes.read(&rel).unwrap(), "New draft");
        assert_eq!(notes.notes().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn search_preserves_line_numbers_and_lossy_utf8_snippets() {
        let root = tmp("stream-search");
        let mut notes = NoteStore::new(root.clone());
        let mut bytes = vec![b'a'; 20_000];
        bytes.extend_from_slice(b"\r\n\xff\r\n  MATCH \xff  \r\nmatch again");
        fs::write(root.join("Draft.md"), bytes).unwrap();
        notes.scan();
        assert_eq!(notes.search("match", 1), vec![("Draft.md".into(), 3, "MATCH �".into())]);
        assert_eq!(notes.search("again", 1), vec![("Draft.md".into(), 4, "match again".into())]);
        assert!(notes.search("match", 0).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lifecycle() {
        let root = tmp("life");
        let mut s = NoteStore::new(root.clone());
        let nb = s.create_dir("", "CS 101").unwrap();
        assert_eq!(nb, "CS 101");
        let sec = s.create_dir(&nb, "Lectures").unwrap();
        let n1 = s.create_note(&sec, "Intro", Format::Markdown, "# Intro\n").unwrap();
        assert_eq!(n1, "CS 101/Lectures/Intro.md");
        let n2 = s.create_note(&sec, "Intro", Format::Markdown, "").unwrap();
        assert_eq!(n2, "CS 101/Lectures/Intro 2.md");
        assert_eq!(s.notebooks().count(), 1);
        assert_eq!(s.notes().count(), 2);

        let mut open = s.open(&n1).unwrap();
        assert!(!open.is_dirty());
        open.text.push_str("hello\n");
        assert!(open.is_dirty());
        assert!(s.save(&mut open).unwrap().is_none());
        assert!(s.save(&mut open).unwrap().is_none());
        assert_eq!(s.read(&n1).unwrap(), "# Intro\nhello\n");

        let r = s.rename(&n2, "Second").unwrap();
        assert_eq!(r, "CS 101/Lectures/Second.md");
        assert!(s.rename(&r, "Intro").is_err());

        let moved = s.move_to(&r, "CS 101").unwrap();
        assert_eq!(moved, "CS 101/Second.md");
        assert!(s.move_to("CS 101", "CS 101/Lectures").is_err());

        let hits = s.search("hello", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1, 2);

        let t = s.trash(&moved).unwrap();
        assert!(t.starts_with(".trash/"));
        assert!(!s.exists(&moved));
        let items = s.trash_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].1, "CS 101/Second.md");
        let back = s.restore(&items[0].0).unwrap();
        assert_eq!(back, "CS 101/Second.md");
        s.trash(&back).unwrap();
        let names: Vec<(String, u64)> =
            s.trash_items().into_iter().map(|(name, _)| { let id = s.trash_identity(&name).unwrap(); (name, id) }).collect();
        let late = s.create_note("", "Late", Format::Markdown, "x").unwrap();
        s.trash(&late).unwrap();
        // A replacement under a confirmed name is a different item.
        let reused = (names[0].0.clone(), names[0].1.wrapping_add(1));
        assert_eq!(s.empty_trash(std::slice::from_ref(&reused)).unwrap(), 0);
        assert_eq!(s.empty_trash(&names).unwrap(), 1);
        assert_eq!(s.trash_items().len(), 1, "an item trashed after confirming is kept");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn conflict_backups_never_replace_files_and_fit_name_limits() {
        let root = tmp("backup-limits");
        let mut notes = NoteStore::new(root.clone());
        // An existing note deeper than new notes may be created, with a long name.
        let deep = "a/b/c/d/e/f";
        fs::create_dir_all(root.join(deep)).unwrap();
        let long = "\u{e9}".repeat(118) + "x"; // 237 bytes
        let rel = format!("{deep}/{long}.md");
        fs::write(root.join(&rel), "Original").unwrap();
        notes.scan();
        let mut open = notes.open(&rel).unwrap();
        open.text.push_str(" with local edits");
        fs::write(root.join(&rel), "External revision").unwrap();
        let backup = notes.save(&mut open).unwrap().unwrap();
        assert!(backup.rsplit('/').next().unwrap().len() <= 255);
        assert_eq!(notes.read(&backup).unwrap(), "External revision");
        assert_eq!(notes.read(&rel).unwrap(), open.text);
        // A file already at the backup name is kept: the next name is used.
        open.text.push_str(" again");
        fs::write(root.join(&rel), "Second external revision").unwrap();
        let second = notes.save(&mut open).unwrap().unwrap();
        assert_ne!(second, backup);
        assert_eq!(notes.read(&backup).unwrap(), "External revision");
        assert_eq!(notes.read(&second).unwrap(), "Second external revision");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_note_names_can_be_trashed_and_restored() {
        let root = tmp("trash-long");
        let mut s = NoteStore::new(root.clone());
        let name = "n".repeat(235);
        fs::write(root.join(format!("{name}.md")), "x").unwrap();
        s.scan();
        let trashed = s.trash(&format!("{name}.md")).unwrap();
        let item = trashed.rsplit('/').next().unwrap();
        assert!(format!(".{item}.origin").len() <= 255);
        let items = s.trash_items();
        assert_eq!(items[0].1, format!("{name}.md"));
        assert_eq!(s.restore(&items[0].0).unwrap(), format!("{name}.md"));
        fs::remove_dir_all(root).unwrap();
    }

    /// The names `expired_trash` gives, without their times.
    fn expired(s: &NoteStore, days: u32, now: DateTime<Local>) -> Vec<String> {
        let mut names: Vec<String> = s.expired_trash(days, now).unwrap().into_iter().map(|(n, _)| trash_origin(&n).to_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn automatic_deletion_needs_two_looks_past_the_limit() {
        use chrono::Duration;
        let root = tmp("trash-expiry");
        let mut s = NoteStore::new(root.clone());
        let essay = s.create_note("", "Essay", Format::Markdown, "x").unwrap();
        let old = s.create_dir("", "Old").unwrap();
        s.create_note(&old, "Plan", Format::Markdown, "x").unwrap();
        s.trash(&essay).unwrap();
        s.trash(&old).unwrap();
        let check = root.join(TRASH_DIR).join(TRASH_CHECK);
        let day = |n| Local::now() + Duration::days(n);
        let (hour, both) = (Duration::hours(1), ["Essay.md", "Old"]);

        assert!(expired(&s, 7, day(6)).is_empty() && !check.exists());
        for (days, now) in [(0, day(400)), (u32::MAX, day(400)), (36_500, day(400))] {
            assert!(expired(&s, days, now).is_empty() && !check.exists(), "{days}");
        }
        assert!(expired(&s, 7, day(8)).is_empty(), "the first look only takes note of them");
        assert!(expired(&s, 7, day(8) + hour / 2).is_empty());
        assert_eq!(expired(&s, 7, day(8) + hour * 2), both);
        // What a later look finds was not past the limit at the first one.
        let late = s.create_note("", "Late", Format::Markdown, "x").unwrap();
        let late = s.trash(&late).unwrap();
        fs::File::options().append(true).open(root.join(late)).unwrap().set_modified((day(2)).into()).unwrap();
        assert_eq!(expired(&s, 7, day(20)), both);
        // Whatever is past the limit now is noted, also when it is up.
        assert_eq!(expired(&s, 7, day(20) + hour * 2), ["Essay.md", "Late.md", "Old"]);
        // Another limit, a clock set back and an unreadable note start over.
        assert!(expired(&s, 8, day(20) + hour * 4).is_empty());
        assert!(expired(&s, 8, day(15)).is_empty());
        assert_eq!(expired(&s, 8, day(15) + hour * 2).len(), 3);
        fs::write(&check, "soon").unwrap();
        assert!(expired(&s, 8, day(15) + hour * 4).is_empty());
        s.forget_trash_check();
        assert!(!check.exists());
        assert_eq!(s.trash_items().len(), 3, "looking deletes nothing");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn automatic_deletion_leaves_what_is_unclear() {
        use chrono::Duration;
        let root = tmp("trash-unclear");
        let mut s = NoteStore::new(root.clone());
        let trash = root.join(TRASH_DIR);
        fs::create_dir_all(&trash).unwrap();
        let put = |name: &str, origin: bool| {
            fs::write(trash.join(name), "x").unwrap();
            if origin {
                fs::write(trash.join(format!(".{name}.origin")), "Essay.md").unwrap();
            }
        };
        put("20260101-090000 Clear.md", true);
        put("20260101-090000 No origin.md", false);
        put("20260101-090000x No time.md", true);
        put("20010101-000000 Wrong clock.md", true);
        put("Loose file.md", true);
        fs::create_dir(trash.join("20260101-090000 Orphan.assets")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&trash, trash.join("20260101-090000 Link")).unwrap();
            fs::write(trash.join(".20260101-090000 Link.origin"), "Link").unwrap();
        }
        // Edited since, deep in a folder that is itself unchanged (by a sync
        // app, or it was trashed while the clock was behind).
        let used = trash.join("20260101-090000 Used");
        fs::create_dir_all(used.join("Lectures")).unwrap();
        fs::write(trash.join(".20260101-090000 Used.origin"), "Used").unwrap();
        fs::write(used.join("Lectures/Week 1.md"), "x").unwrap();
        fs::File::options().append(true).open(used.join("Lectures/Week 1.md")).unwrap()
            .set_modified((Local::now() + Duration::days(20)).into()).unwrap();
        let now = Local::now() + Duration::days(25);
        assert!(expired(&s, 10, now).is_empty());
        assert_eq!(expired(&s, 10, now + Duration::hours(1)), ["Clear.md"]);
        // The user can still delete all of it (a link, not what it leads to).
        let all: Vec<_> = s.trash_items().into_iter().map(|(n, _)| { let id = s.trash_identity(&n).unwrap(); (n, id) }).collect();
        assert_eq!(s.empty_trash(&all).unwrap(), all.len());
        assert!(trash.is_dir() && s.trash_items().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_deletion_that_stops_or_fails_leaves_the_item_in_the_trash() {
        let root = tmp("trash-interrupted");
        let mut s = NoteStore::new(root.clone());
        let trash = root.join(TRASH_DIR);
        for name in ["A", "B"] {
            let rel = s.create_note("", name, Format::Markdown, name).unwrap();
            s.trash(&rel).unwrap();
        }
        let items: Vec<(String, u64)> =
            s.trash_items().into_iter().map(|(n, _)| { let id = s.trash_identity(&n).unwrap(); (n, id) }).collect();
        let a = items.iter().find(|(n, _)| n.ends_with(" A.md")).unwrap().0.clone();
        // A can't go now (its place while deleting is taken): B still does.
        let slot = trash.join(format!(".{a}{DELETING}"));
        fs::write(&slot, "in the way").unwrap();
        assert!(s.empty_trash(&items).is_err());
        assert!(trash.join(&a).exists());
        fs::remove_file(&slot).unwrap();
        assert_eq!(s.trash_items().len(), 1);
        // The app stopped before A was gone.
        fs::rename(trash.join(&a), &slot).unwrap();
        assert_eq!(s.trash_items(), [(a.clone(), "A.md".to_owned())]);
        assert_eq!(s.restore(&a).unwrap(), "A.md");
        assert_eq!(s.read("A.md").unwrap(), "A");
        // Without a time or an origin file, the whole name is the note's.
        fs::write(trash.join("Reading list.md"), "x").unwrap();
        s.trash("A.md").unwrap();
        let origins: Vec<String> = s.trash_items().into_iter().map(|(_, origin)| origin).collect();
        assert_eq!(origins, ["A.md", "Reading list.md"], "the ones without a time come last");
        assert_eq!(s.restore("Reading list.md").unwrap(), "Reading list.md");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rename_and_move_refuse_an_existing_destination() {
        let root = tmp("no-replace");
        let mut s = NoteStore::new(root.clone());
        let a = s.create_note("", "A", Format::Markdown, "a").unwrap();
        s.create_note("", "B", Format::Markdown, "b").unwrap();
        assert_eq!(s.rename(&a, "B").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let nb = s.create_dir("", "NB").unwrap();
        s.create_note(&nb, "A", Format::Markdown, "other").unwrap();
        assert_eq!(s.move_to(&a, &nb).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(s.read("B.md").unwrap(), "b");
        assert_eq!(s.read("NB/A.md").unwrap(), "other");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_utf8_note_bytes_survive_first_save() {
        let root = tmp("verify-non-utf8");
        let mut notes = NoteStore::new(root.clone());
        let rel = "Chimie.md";
        fs::write(root.join(rel), b"r\xe9action\n").unwrap();
        let mut open = notes.open(rel).unwrap();
        assert_eq!(open.text, "r\u{fffd}action\n");
        open.text.push_str("typo fixed\n"); // any edit, then autosave
        let backup = notes.save(&mut open).unwrap();
        let on_disk = fs::read(root.join(rel)).unwrap();
        let backup_bytes = backup.as_ref().map(|b| fs::read(root.join(b)).unwrap());
        let _ = fs::remove_dir_all(&root);
        let kept = backup_bytes.as_deref() == Some(&b"r\xe9action\n"[..]) || on_disk.windows(2).any(|w| w == b"r\xe9");
        assert!(kept, "original bytes lost: backup={backup:?}, disk={on_disk:?}");
    }

    #[test]
    fn case_only_rename_non_ascii() {
        let root = tmp("verify-case-unicode");
        let mut s = NoteStore::new(root.clone());
        let ascii = s.create_note("", "intro", Format::Markdown, "x").unwrap();
        let r0 = s.rename(&ascii, "Intro");
        let n = s.create_note("", "\u{e9}conomie", Format::Markdown, "x").unwrap();
        let r1 = s.rename(&n, "\u{c9}conomie");
        let nb = s.create_dir("", "\u{fc}ber").unwrap();
        let r2 = s.rename(&nb, "\u{dc}ber");
        let _ = fs::remove_dir_all(&root);
        assert_eq!(r0.map_err(|e| e.to_string()).as_deref(), Ok("Intro.md"));
        assert_eq!(r1.map_err(|e| e.to_string()).as_deref(), Ok("\u{c9}conomie.md"));
        assert_eq!(r2.map_err(|e| e.to_string()).as_deref(), Ok("\u{dc}ber"));
    }

    #[test]
    fn documents_of_every_format_are_listed_and_keep_their_extension() {
        let root = tmp("formats");
        let mut s = NoteStore::new(root.clone());
        for file in ["List.TXT", "fib.py", "Essay.tex", "photo.png", "Readme.md", ".hidden.txt"] {
            fs::write(root.join(file), "x").unwrap();
        }
        s.scan();
        let listed: Vec<(&str, &str, Option<&str>)> = s.notes().map(|e| (e.rel.as_str(), e.name.as_str(), e.shown_ext())).collect();
        assert_eq!(
            listed,
            [("Essay.tex", "Essay", Some("tex")), ("fib.py", "fib", Some("py")), ("List.TXT", "List", Some("TXT")), ("Readme.md", "Readme", None)]
        );
        assert_eq!(s.rename("List.TXT", "Shopping").unwrap(), "Shopping.TXT");
        assert_eq!(s.change_format("fib.py", Format::Text).unwrap(), "fib.txt");
        assert!(s.rename("fib.txt", "Readme").is_ok(), "Readme.txt is free beside Readme.md");
        assert!(s.change_format("Essay.tex", Format::Markdown).is_ok());
        // Another program's edit is kept beside it with the same extension.
        let mut open = s.open("Shopping.TXT").unwrap();
        open.text.push_str(" mine");
        fs::write(root.join("Shopping.TXT"), "theirs").unwrap();
        let backup = s.save(&mut open).unwrap().unwrap();
        assert_eq!(backup, "Shopping (external edit).TXT");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creating_and_restoring_colliding_files_keep_the_original_extension() {
        let root = tmp("format-collision");
        let mut s = NoteStore::new(root.clone());
        let original = s.create_file("", "Config", "YML", "original").unwrap();
        let second = s.create_file("", "Config", "YML", "second").unwrap();
        assert_eq!(second, "Config 2.YML");
        let trash = s.trash(&original).unwrap();
        s.create_file("", "Config", "YML", "synced").unwrap();
        let restored = s.restore(trash.strip_prefix(".trash/").unwrap()).unwrap();
        assert_eq!(restored, "Config 3.YML");
        assert_eq!(s.read(&original).unwrap(), "synced");
        assert_eq!(s.read(&second).unwrap(), "second");
        assert_eq!(s.read(&restored).unwrap(), "original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_format_change_keeps_the_name_exactly() {
        let root = tmp("format-name");
        let mut s = NoteStore::new(root.clone());
        let long = "w".repeat(130);
        fs::write(root.join(format!("{long}.txt")), "x").unwrap();
        s.scan();
        assert_eq!(s.change_format(&format!("{long}.txt"), Format::Markdown).unwrap(), format!("{long}.md"));
        #[cfg(unix)]
        {
            fs::write(root.join("Plan: draft  .txt"), "y").unwrap();
            s.scan();
            assert_eq!(s.change_format("Plan: draft  .txt", Format::Latex).unwrap(), "Plan: draft  .tex");
        }
        assert_eq!(s.read(&format!("{long}.md")).unwrap(), "x");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_too_large_or_not_text_open_elsewhere() {
        let root = tmp("guards");
        let mut s = NoteStore::new(root.clone());
        fs::write(root.join("big.csv"), vec![b'a'; MAX_EDIT_BYTES as usize + 1]).unwrap();
        fs::write(root.join("video.ts"), b"G\0\0\x10binary").unwrap();
        fs::write(root.join("wide.txt"), b"\xff\xfeh\0i\0").unwrap();
        fs::write(root.join("ok.txt"), b"hello").unwrap();
        fs::write(root.join("late.ts"), b"candidate\nmore\n\0").unwrap();
        fs::write(root.join("growing.txt"), b"candidate\n").unwrap();
        s.scan();
        let mut grown = b"candidate\n".to_vec();
        grown.resize(MAX_EDIT_BYTES as usize + 1, b'a');
        fs::write(root.join("growing.txt"), grown).unwrap();
        let big = s.open("big.csv").unwrap_err().to_string();
        assert!(big.contains("too large") && big.contains("big.csv"), "{big}");
        assert!(s.open("video.ts").unwrap_err().to_string().contains("isn't a text file"));
        assert!(s.open("wide.txt").unwrap_err().to_string().contains("UTF-16"));
        assert_eq!(s.open("ok.txt").unwrap().text, "hello");
        // Search reads only what can be edited.
        assert!(s.search("binary", 10).is_empty());
        assert!(s.search("aaaa", 10).is_empty());
        assert!(s.search("candidate", 10).is_empty());
        assert_eq!(s.search("hello", 10).len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn folder_named_assets_is_visible_or_refused() {
        let root = tmp("verify-assets");
        let mut s = NoteStore::new(root.clone());
        let created = s.create_dir("", "assets");
        let Ok(dir) = created else {
            let _ = fs::remove_dir_all(&root);
            return; // refusing the reserved name is fine
        };
        let note = s.create_note(&dir, "Flexbox", Format::Markdown, "x").unwrap();
        let dir_listed = s.entries.iter().any(|e| e.rel == dir);
        let note_listed = s.entries.iter().any(|e| e.rel == note);
        let entries = s.entries.clone();
        let _ = fs::remove_dir_all(&root);
        assert!(dir_listed && note_listed, "created {dir:?} and {note:?} but entries = {entries:?}");
    }

    #[test]
    fn titles_stay_apart_and_old_folder_names_lead_on() {
        use crate::notes::names::{Letters, Spaces};
        let root = tmp("titles-apart");
        let mut s = NoteStore::new(root.clone());
        s.naming = FileNames { letters: Letters::Lowercase, spaces: Spaces::Underscore, ..Default::default() };
        assert_eq!(s.create_note("", "My Plan", Format::Markdown, "a").unwrap(), "my_plan.md");
        assert_eq!(s.create_dir("", "My Folder").unwrap(), "my_folder");
        // Named as typed from now on.
        s.naming = FileNames::default();
        let auto = s.create_note("", "Untitled", Format::Markdown, "My Plan").unwrap();
        let auto = s.rename_from_line(&auto, "My Plan", "My Plan", |_| false).unwrap();
        assert_eq!(s.title(&auto), "My Plan 2");
        let other = s.create_note("my_folder", "My Plan", Format::Markdown, "b").unwrap();
        assert_eq!(s.move_to("my_plan.md", "my_folder").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(s.move_to(&other, "").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        // The folder had these names in other styles.
        for old in ["My Folder", "my_folder", "my-folder", "My_Folder"] {
            assert_eq!(s.folder_now(old), "my_folder", "{old}");
        }
        assert_eq!(s.folder_now("my.folder"), "my.folder");
        // One that is named as typed never had another name.
        s.create_dir("", "CS 101").unwrap();
        assert_eq!(s.folder_now("CS-101"), "CS-101");
        fs::remove_dir_all(root).unwrap();
    }
}

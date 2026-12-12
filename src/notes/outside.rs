//! Documents opened from folders outside the Magnetite folder ("editor
//! mode").
//!
//! Everything Magnetite makes lives in the Magnetite folder: a new note
//! always goes to the Notes database. A document from anywhere else can
//! still be opened and edited, and then Magnetite writes that file and
//! nothing else: no version history, conflict copy or picture folder beside
//! it, and never a folder (a folder that is gone, such as a drive that was
//! removed, stays gone). When another app changes the file while it has
//! unsaved edits, nothing is written until the user picks which version to
//! keep.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use super::format::{self, Format};
use super::store::{hash_str, not_text, OpenNote, MAX_EDIT_BYTES};
use crate::storage::{rename_no_replace, temp_file_in};

/// How many documents the recent list keeps.
pub const RECENT_MAX: usize = 8;

/// Where a file the user asked to open belongs.
#[derive(Debug, PartialEq, Eq)]
pub enum Place {
    /// A document in the Notes database: it opens as a note (its path
    /// relative to the Notes database).
    Note(String),
    /// Outside the Magnetite folder: the path with links resolved.
    Outside(PathBuf),
}

/// Sort `path` by where it is. A file in the Notes database opens as a
/// note, so it keeps its history and links. Magnetite's other files (tasks,
/// settings, versions, the trash) are refused: the app keeps them, and
/// editing them by hand would race with it.
pub fn place(path: &Path, data_root: &Path, notes_root: &Path) -> Result<Place, String> {
    let name = file_name(path);
    let real = fs::canonicalize(path).map_err(|e| open_error(&name, &e))?;
    let resolved = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if let Ok(inside) = real.strip_prefix(resolved(notes_root)) {
        return note_rel(inside).map(Place::Note).ok_or_else(|| {
            format!("\u{201c}{name}\u{201d} is kept by Magnetite (version history, trash or a hidden file), so it isn\u{2019}t opened as a document")
        });
    }
    if real.starts_with(resolved(data_root)) {
        return Err(format!("\u{201c}{name}\u{201d} is one of Magnetite\u{2019}s own files, so it isn\u{2019}t opened as a document"));
    }
    Ok(Place::Outside(real))
}

/// The `/`-separated path of a file in the Notes database, or `None` for
/// one in a hidden folder (versions, the trash) or a hidden file.
fn note_rel(inside: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in inside.components() {
        let Component::Normal(part) = c else { return None };
        let part = part.to_str()?;
        if part.starts_with('.') {
            return None;
        }
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The file name of `path`, for messages.
pub fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| shown(path), |n| n.to_string_lossy().into_owned())
}

/// `path` as people write it: without Windows' `\\?\` prefix, which
/// resolving links adds.
pub fn shown(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    s.strip_prefix(r"\\?\").map_or(s.clone(), str::to_owned)
}

/// The home folder, links resolved like the paths it is compared with.
pub fn home() -> Option<PathBuf> {
    crate::folder::home_dir().map(|h| fs::canonicalize(&h).unwrap_or(h))
}

/// `path`'s folder as people write it, with the home folder as `~`.
pub fn shown_folder(path: &Path, home: Option<&Path>) -> String {
    let Some(dir) = path.parent() else { return String::new() };
    let full = shown(dir);
    if let Some(home) = home.map(shown).filter(|h| h.len() > 1) {
        if let Some(rest) = full.strip_prefix(&home) {
            if rest.is_empty() {
                return "~".to_owned();
            }
            if rest.starts_with(['/', '\\']) {
                return format!("~{rest}");
            }
        }
    }
    full
}

fn open_error(name: &str, e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => format!("\u{201c}{name}\u{201d} isn\u{2019}t there anymore"),
        io::ErrorKind::PermissionDenied => format!("Magnetite isn\u{2019}t allowed to open \u{201c}{name}\u{201d}"),
        _ => format!("Could not open \u{201c}{name}\u{201d}: {e}"),
    }
}

/// Why a document can be read but not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locked {
    /// The file (or its lock in Finder) doesn't let the user write it.
    ReadOnly,
    /// Not UTF-8: saving would replace the characters it couldn't read.
    Encoding,
}

impl Locked {
    pub fn reason(self) -> &'static str {
        match self {
            Locked::ReadOnly => "This file is read-only, so it can\u{2019}t be changed here.",
            Locked::Encoding => "This file isn\u{2019}t UTF-8 text. It opens read-only so its characters stay exactly as they are.",
        }
    }
}

/// What a save did.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    /// Nothing had changed.
    Nothing,
    Written,
    /// The file was gone (moved or deleted elsewhere) and was saved again
    /// where it was.
    Recreated,
}

/// Why a save didn't happen.
#[derive(Debug)]
pub enum SaveError {
    /// Another app changed the file: the user picks the version to keep.
    Changed,
    Locked(Locked),
    Io(io::Error),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Changed => f.write_str("another app changed it"),
            SaveError::Locked(Locked::ReadOnly) => f.write_str("it is read-only"),
            SaveError::Locked(Locked::Encoding) => f.write_str("it isn\u{2019}t UTF-8 text"),
            SaveError::Io(e) if e.kind() == io::ErrorKind::NotFound => f.write_str("its folder isn\u{2019}t there anymore"),
            SaveError::Io(e) => e.fmt(f),
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e)
    }
}

/// What a look at the file on disk found.
#[derive(Debug, PartialEq, Eq)]
pub enum Disk {
    /// As Magnetite last read or wrote it (or unreadable for now).
    Same,
    /// Another app changed it, and the open text had no unsaved edits: the
    /// new text is now open.
    Reloaded,
    /// Another app changed it while there were unsaved edits. `true` the
    /// first time this version is seen.
    Changed(bool),
    /// Gone from its folder. `true` the first time.
    Missing(bool),
}

/// A document open from outside the Magnetite folder.
#[derive(Debug)]
pub struct OutsideDoc {
    /// The file, links resolved.
    pub path: PathBuf,
    /// Its folder: picture links in the document are relative to it.
    pub dir: PathBuf,
    /// Its file name, as shown.
    pub name: String,
    /// Its folder as shown, from the home folder (`~/Documents`).
    pub folder: String,
    /// The text. `note.rel` is the name the format is read from: the file
    /// name, or the file name with `.txt` added when its extension names no
    /// format (`README`, `Makefile`), so it is edited as plain text.
    pub note: OpenNote,
    pub locked: Option<Locked>,
    /// A locked document's text as read, to take an edit back.
    pristine: Option<String>,
    /// The hash of a version another app saved while there were unsaved
    /// edits here. Nothing is saved until the user picks a version.
    pub conflict: Option<u64>,
    /// The file was gone at the last look.
    pub missing: bool,
    /// Size and time of the file as last read or written, to notice
    /// changes without reading it.
    stamp: Option<(u64, Option<SystemTime>)>,
    /// The file's permissions as last seen, for a file saved again after
    /// it was deleted.
    permissions: Option<fs::Permissions>,
}

impl OutsideDoc {
    /// Open the file at `path` (resolved by [`place`]). Files too large to
    /// edit and files that aren't text are refused, with a message.
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let name = file_name(&path);
        let (bytes, meta) = read_file(&path).map_err(|e| open_error(&name, &e))?;
        let Some(bytes) = bytes else {
            let mb = meta.len() as f64 / (1024.0 * 1024.0);
            return Err(format!("\u{201c}{name}\u{201d} is too large to edit here ({mb:.1} MB). Open it in another app."));
        };
        if let Some(reason) = not_text(&bytes) {
            return Err(format!("\u{201c}{name}\u{201d} {reason}."));
        }
        let (text, utf8) = decode(bytes);
        let rel = if Format::of(&name).is_some() { name.clone() } else { format!("{name}.txt") };
        let locked = if !writable(&path, &meta) {
            Some(Locked::ReadOnly)
        } else if !utf8 {
            Some(Locked::Encoding)
        } else {
            None
        };
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let folder = shown_folder(&path, home().as_deref());
        let pristine = locked.is_some().then(|| text.clone());
        Ok(Self {
            note: OpenNote { rel, saved_hash: hash_str(&text), text, last_edit: None, disk_mtime: meta.modified().ok(), checkpoint: None },
            path,
            dir,
            name,
            folder,
            locked,
            pristine,
            conflict: None,
            missing: false,
            stamp: Some(stamp(&meta)),
            permissions: Some(meta.permissions()),
        })
    }

    pub fn is_dirty(&self) -> bool {
        self.note.is_dirty()
    }

    /// Put back the text of a locked document after an edit. Returns
    /// whether there was one to put back.
    pub fn take_back(&mut self) -> bool {
        let Some(text) = self.pristine.as_ref() else { return false };
        self.note.text.clone_from(text);
        self.note.last_edit = None;
        true
    }

    /// The format the document is edited in.
    pub fn format(&self) -> Format {
        self.note.format()
    }

    /// How the document is named in lists and messages: a Markdown file
    /// by its name alone, like a note.
    pub fn label(&self) -> &str {
        if Format::of(&self.note.rel) == Some(Format::Markdown) { format::stem(&self.name) } else { &self.name }
    }

    /// Save the text if it changed. When another app changed the file
    /// since it was read, nothing is written: the choice is the user's
    /// ([`Self::keep_mine`], [`Self::use_theirs`]).
    pub fn save(&mut self) -> Result<Saved, SaveError> {
        if !self.is_dirty() {
            self.note.last_edit = None;
            return Ok(Saved::Nothing);
        }
        if let Some(locked) = self.locked {
            return Err(SaveError::Locked(locked));
        }
        if self.conflict.is_some() {
            return Err(SaveError::Changed);
        }
        match read_file(&self.path) {
            Ok((bytes, _)) => {
                let ours = bytes.as_deref().is_some_and(|b| std::str::from_utf8(b).is_ok_and(|disk| hash_str(disk) == self.note.saved_hash || disk == self.note.text));
                if !ours {
                    self.conflict = Some(bytes.as_deref().map_or(0, text_hash));
                    return Err(SaveError::Changed);
                }
                self.write(false)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.write(true),
            Err(e) => Err(e.into()),
        }
    }

    /// Save this version over whatever the file holds now.
    pub fn keep_mine(&mut self) -> Result<Saved, SaveError> {
        if let Some(locked) = self.locked {
            return Err(SaveError::Locked(locked));
        }
        let gone = matches!(fs::symlink_metadata(&self.path), Err(e) if e.kind() == io::ErrorKind::NotFound);
        let saved = self.write(gone)?;
        self.conflict = None;
        Ok(saved)
    }

    /// Open the file as it is now, dropping the unsaved edits.
    pub fn use_theirs(&mut self) -> io::Result<()> {
        let (bytes, meta) = read_file(&self.path)?;
        let bytes = bytes.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "it is now too large to edit here"))?;
        self.load(bytes, &meta)
    }

    /// Take `bytes`, just read with `meta`, as the saved text.
    fn load(&mut self, bytes: Vec<u8>, meta: &fs::Metadata) -> io::Result<()> {
        if let Some(reason) = not_text(&bytes) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("it {reason}")));
        }
        let (text, utf8) = decode(bytes);
        self.locked = if !writable(&self.path, meta) {
            Some(Locked::ReadOnly)
        } else if !utf8 {
            Some(Locked::Encoding)
        } else {
            None
        };
        self.pristine = self.locked.is_some().then(|| text.clone());
        self.note.saved_hash = hash_str(&text);
        self.note.text = text;
        self.note.last_edit = None;
        self.note.disk_mtime = meta.modified().ok();
        self.conflict = None;
        self.missing = false;
        self.stamp = Some(stamp(meta));
        self.permissions = Some(meta.permissions());
        Ok(())
    }

    /// Look at the file on disk. `read` compares its text even when its
    /// size and time are unchanged (sync tools can keep a file's time).
    /// Unsaved edits are never replaced.
    pub fn check_disk(&mut self, read: bool) -> Disk {
        let meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let first = !self.missing;
                self.missing = true;
                self.stamp = None;
                return Disk::Missing(first);
            }
            Err(_) => return Disk::Same,
        };
        self.missing = false;
        if !read && self.stamp == Some(stamp(&meta)) {
            return Disk::Same;
        }
        let Ok((Some(bytes), meta)) = read_file(&self.path) else { return Disk::Same };
        let disk = text_hash(&bytes);
        if disk == self.note.saved_hash {
            self.stamp = Some(stamp(&meta));
            self.note.disk_mtime = meta.modified().ok();
            // Changed back to what was saved here: the edits can be saved.
            self.conflict = None;
            return Disk::Same;
        }
        if self.is_dirty() {
            let first = self.conflict != Some(disk);
            self.conflict = Some(disk);
            return Disk::Changed(first);
        }
        if self.load(bytes, &meta).is_ok() { Disk::Reloaded } else { Disk::Same }
    }

    fn write(&mut self, gone: bool) -> Result<Saved, SaveError> {
        if gone {
            create_file(&self.path, self.note.text.as_bytes(), self.permissions.as_ref())?;
        } else {
            write_over(&self.path, self.note.text.as_bytes())?;
        }
        self.note.saved_hash = hash_str(&self.note.text);
        self.note.last_edit = None;
        self.missing = false;
        if let Ok(meta) = fs::metadata(&self.path) {
            self.note.disk_mtime = meta.modified().ok();
            self.stamp = Some(stamp(&meta));
            self.permissions = Some(meta.permissions());
        }
        Ok(if gone { Saved::Recreated } else { Saved::Written })
    }
}

fn stamp(meta: &fs::Metadata) -> (u64, Option<SystemTime>) {
    (meta.len(), meta.modified().ok())
}

/// The hash of the text `bytes` hold, as [`decode`] would read it.
fn text_hash(bytes: &[u8]) -> u64 {
    match std::str::from_utf8(bytes) {
        Ok(text) => hash_str(text),
        Err(_) => hash_str(&String::from_utf8_lossy(bytes)),
    }
}

/// The text of `bytes`, and whether they were valid UTF-8 (otherwise each
/// unreadable sequence shows as U+FFFD).
fn decode(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(s) => (s, true),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), false),
    }
}

/// Read a regular file of at most [`MAX_EDIT_BYTES`]: `None` for a larger
/// one. A FIFO or device in its place is refused without blocking.
fn read_file(path: &Path) -> io::Result<(Option<Vec<u8>>, fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "it isn\u{2019}t a file"));
    }
    if meta.len() > MAX_EDIT_BYTES {
        return Ok((None, meta));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_EDIT_BYTES + 1).read_to_end(&mut bytes)?;
    Ok(((bytes.len() as u64 <= MAX_EDIT_BYTES).then_some(bytes), meta))
}

/// Whether the user may change the file at `path`.
fn writable(path: &Path, meta: &fs::Metadata) -> bool {
    !meta.permissions().readonly() && !locked_in_finder(meta) && may_write(path)
}

/// Locked in Finder (or by `chflags`): the system refuses to change it.
#[cfg(target_os = "macos")]
fn locked_in_finder(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    meta.st_flags() & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND) != 0
}

#[cfg(not(target_os = "macos"))]
fn locked_in_finder(_: &fs::Metadata) -> bool {
    false
}

/// What the system says about writing the file as this user (its
/// permission bits alone don't say whose they are).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn may_write(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn may_write(_: &Path) -> bool {
    true
}

/// Whether replacing the file with a new one (the rename of an atomic save)
/// keeps what it is. A file with other hard links would part from them,
/// and one owned by someone else would become the user's.
fn replace_keeps_identity(meta: &fs::Metadata) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and can't fail.
        let me = unsafe { libc::geteuid() };
        meta.nlink() == 1 && meta.uid() == me
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = meta;
        true
    }
}

/// Write `bytes` over the existing file at `path`, which isn't Magnetite's.
/// No folder is ever made. The new text goes to a temporary file beside it,
/// which gets the file's permissions (on macOS also its extended attributes,
/// such as Finder tags, and its access list) and then replaces it in one
/// rename, so the file is never half-written. A file that replacing would
/// change ([`replace_keeps_identity`]), or one in a folder that doesn't
/// take new files, is written in place instead.
pub fn write_over(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "it isn\u{2019}t a file"));
    }
    if !writable(path, &meta) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "it is read-only"));
    }
    if replace_keeps_identity(&meta) {
        let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it has no folder"))?;
        match temp_file_in(dir) {
            Ok((tmp, file)) => return replace(path, &meta, &tmp, file, bytes),
            // A folder the user can't add files to: write the file itself.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
            Err(e) => return Err(e),
        }
    }
    let mut file = OpenOptions::new().write(true).open(path)?;
    file.write_all(bytes)?;
    // Cut what is left of a longer text only after the new one is written:
    // the file is never empty on the way.
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

fn replace(path: &Path, meta: &fs::Metadata, tmp: &Path, mut file: File, bytes: &[u8]) -> io::Result<()> {
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(meta.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A new file takes the folder's group on some systems: give it
            // the file's (allowed when the user is in that group).
            if file.metadata().is_ok_and(|m| m.gid() != meta.gid()) {
                let _ = std::os::unix::fs::fchown(&file, None, Some(meta.gid()));
            }
        }
        #[cfg(target_os = "macos")]
        copy_attributes(path, &file);
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Give `to` the extended attributes (Finder tags, comments) and access
/// list of the file at `from`, as far as the system allows.
#[cfg(target_os = "macos")]
fn copy_attributes(from: &Path, to: &File) {
    use std::os::fd::AsRawFd;
    let Ok(source) = File::open(from) else { return };
    // SAFETY: both descriptors are open for the duration of the call, and
    // a null state is allowed.
    unsafe {
        libc::fcopyfile(source.as_raw_fd(), to.as_raw_fd(), std::ptr::null_mut(), libc::COPYFILE_XATTR | libc::COPYFILE_ACL);
    }
}

/// Save a document whose file is gone again where it was, if its folder is
/// still there (never made again), and only if nothing has taken the name
/// meanwhile. It gets the permissions it last had.
fn create_file(path: &Path, bytes: &[u8], permissions: Option<&fs::Permissions>) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it has no folder"))?;
    let (tmp, mut file) = temp_file_in(dir)?;
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(p) = permissions {
            file.set_permissions(p.clone())?;
        }
        file.sync_all()?;
        drop(file);
        rename_no_replace(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The recent list as saved: one path per entry.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct RecentFile {
    files: Vec<PathBuf>,
}

/// Read the recent list. A missing or unreadable list is empty.
pub fn load_recent(path: &Path) -> Vec<PathBuf> {
    let Ok(bytes) = fs::read(path) else { return Vec::new() };
    let mut files = serde_json::from_slice::<RecentFile>(&bytes).map(|r| r.files).unwrap_or_default();
    files.retain(|p| p.is_absolute());
    files.truncate(RECENT_MAX);
    files
}

pub fn save_recent(path: &Path, files: &[PathBuf]) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&RecentFile { files: files.to_vec() }).map_err(io::Error::other)?;
    crate::storage::atomic_write(path, &bytes)
}

/// Put `path` first in `files`, keeping at most [`RECENT_MAX`].
pub fn remember(files: &mut Vec<PathBuf>, path: &Path) {
    files.retain(|p| p != path);
    files.insert(0, path.to_path_buf());
    files.truncate(RECENT_MAX);
}

#[cfg(test)]
mod tests;

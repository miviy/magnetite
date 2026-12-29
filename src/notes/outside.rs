//! Documents opened from folders outside the Magnetite folder ("editor
//! mode").
//!
//! A new note always goes to the Notes database. A document in another
//! folder can be created or opened there. Magnetite writes that file and
//! nothing else: no version history, conflict copy or picture folder beside
//! it, and never a folder (a folder that is gone, such as a drive that was
//! removed, stays gone). When another app changes the file while it has
//! unsaved edits, nothing is written until the user picks which version to
//! keep.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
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
    /// Its path leads somewhere else now (see [`OutsideDoc::elsewhere`]).
    Elsewhere,
    /// The text can't be saved as it is: written, the file couldn't be
    /// opened here again ([`TOO_LARGE`], [`HAS_NUL`]).
    Refused(&'static str),
    /// Writing into the file itself stopped part way, and what it held
    /// couldn't be put back (see [`OutsideDoc::unfinished`]).
    Unfinished(io::Error),
    Io(io::Error),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Changed => f.write_str("another app changed it"),
            SaveError::Locked(Locked::ReadOnly) => f.write_str("it is read-only"),
            SaveError::Locked(Locked::Encoding) => f.write_str("it isn\u{2019}t UTF-8 text"),
            SaveError::Elsewhere => f.write_str(ELSEWHERE),
            SaveError::Refused(why) => f.write_str(why),
            SaveError::Unfinished(e) => write!(f, "{e}. The file may be incomplete until it saves; your text is still open"),
            SaveError::Io(e) if e.kind() == io::ErrorKind::NotFound => f.write_str("its folder isn\u{2019}t there anymore"),
            SaveError::Io(e) => e.fmt(f),
        }
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        if changed_meanwhile(&e) {
            SaveError::Changed
        } else if partly_written(&e) {
            SaveError::Unfinished(e)
        } else {
            SaveError::Io(e)
        }
    }
}

const ELSEWHERE: &str = "its path now leads to another place";

/// Why text over [`MAX_EDIT_BYTES`] isn't saved, and what to do.
pub const TOO_LARGE: &str = "the text is larger than 2 MB, the most Magnetite edits. Shorten it to save it";
const _: () = assert!(MAX_EDIT_BYTES == 2 * 1024 * 1024, "TOO_LARGE names the limit");

/// Why text with a NUL near its start isn't saved ([`not_text`] would
/// refuse the file), and what to do.
pub const HAS_NUL: &str = "it has a NUL character in its first 8 KB, so it wouldn\u{2019}t open as text again. Remove it to save it";

/// Why a deleted file that had an access list of its own isn't saved again.
const OWN_ACCESS: &str = "it had an access list of its own, which a new file wouldn\u{2019}t get, so it isn\u{2019}t saved again. Copy your text into your notes to keep it";

/// Writing into a file itself failed part way, and what it held couldn't be
/// written back: it may hold some of each version. With the file as that
/// write left it, seen through the handle it wrote with (`None` if even
/// that couldn't be told).
#[derive(Debug)]
struct PartlyWritten(io::Error, Option<Version>);

impl std::fmt::Display for PartlyWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "saving stopped part way ({})", self.0)
    }
}

impl std::error::Error for PartlyWritten {}

fn partly_written(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<PartlyWritten>())
}

/// The file as a write that stopped part way left it ([`PartlyWritten`]).
fn partly_left(e: &io::Error) -> Option<Version> {
    e.get_ref()?.downcast_ref::<PartlyWritten>()?.1.clone()
}

/// Another app wrote the file while it was being saved (between the look
/// at it and the write): it is a [`SaveError::Changed`].
#[derive(Debug)]
struct ChangedMeanwhile;

impl std::fmt::Display for ChangedMeanwhile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another app changed it while it was being saved")
    }
}

impl std::error::Error for ChangedMeanwhile {}

fn changed_meanwhile(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<ChangedMeanwhile>())
}

/// A file as one look at it found it: its metadata and, on Windows, its
/// volume and file IDs, which tell it from another file put in its place
/// (Windows metadata doesn't carry them; on Unix the device and inode in
/// the metadata do).
#[derive(Debug, Clone)]
pub struct Version {
    meta: fs::Metadata,
    #[cfg(windows)]
    id: Option<(u32, u64)>,
}

impl std::ops::Deref for Version {
    type Target = fs::Metadata;

    fn deref(&self) -> &fs::Metadata {
        &self.meta
    }
}

impl Version {
    /// The file `file` is open on.
    fn of_file(file: &File) -> io::Result<Version> {
        Ok(Version {
            meta: file.metadata()?,
            #[cfg(windows)]
            id: file_info(file).map(|i| (i.dwVolumeSerialNumber, u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow))),
        })
    }

    /// The file at `path` now, links followed.
    fn of_path(path: &Path) -> io::Result<Version> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
            // As `fs::metadata` opens it: no access to what it holds.
            match OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path) {
                Ok(file) => Version::of_file(&file),
                Err(_) => Ok(Version { meta: fs::metadata(path)?, id: None }),
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Version { meta: fs::metadata(path)? })
        }
    }
}

/// What Windows says about the file `file` is open on: its IDs and links.
#[cfg(windows)]
pub(super) fn file_info(file: &File) -> Option<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    // SAFETY: all-zero bytes are a valid value of this plain struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open for the duration of the call and `info` is
    // valid for writes.
    (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0).then_some(info)
}

/// Fails with [`ChangedMeanwhile`] unless the file `now` describes is the
/// one `seen` described: the same file, size and time, and on Unix the
/// same change time (a sync tool can write a file and put its modification
/// time back; the change time it can't). On Windows the same file is the
/// same volume and file ID, where both looks could tell them.
fn unchanged_since(now: &Version, seen: &Version) -> io::Result<()> {
    #[cfg(unix)]
    let same_file = {
        use std::os::unix::fs::MetadataExt;
        now.dev() == seen.dev() && now.ino() == seen.ino() && (now.ctime(), now.ctime_nsec()) == (seen.ctime(), seen.ctime_nsec())
    };
    #[cfg(windows)]
    let same_file = match (now.id, seen.id) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    #[cfg(not(any(unix, windows)))]
    let same_file = true;
    if same_file && stamp(now) == stamp(seen) { Ok(()) } else { Err(io::Error::other(ChangedMeanwhile)) }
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
    /// Its path leads to another place now. `true` the first time.
    Elsewhere(bool),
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
    /// At the last look, the path led to another place than the file that
    /// was opened: the file, or a folder on the way, was replaced with a
    /// link (perhaps into the Magnetite folder). Nothing is read or written
    /// there until it leads back.
    pub elsewhere: bool,
    /// At the last save, the text couldn't be saved as it is, and why
    /// ([`SaveError::Refused`]).
    pub refused: Option<&'static str>,
    /// A save into the file itself stopped part way and what the file held
    /// couldn't be put back, so it may hold part of this text. Until a save
    /// finishes, what is there is this text unfinished, not another app's
    /// version: it is neither offered nor opened as one. The text counts as
    /// unsaved until then, even if it is edited back to what was saved.
    pub unfinished: bool,
    /// The file as the stopped save left it: a save finishes it only while
    /// it is still that (another app may have written it since).
    left: Option<Version>,
    /// Why the last save failed (an error from the system), until one
    /// works.
    failed: Option<String>,
    /// The device its folder was on when it opened (Unix): a file is saved
    /// again after it is deleted only on that device, never in the empty
    /// folder a removed drive leaves behind.
    dir_dev: Option<u64>,
    /// Size and time of the file as last read or written, to notice
    /// changes without reading it.
    stamp: Option<(u64, Option<SystemTime>)>,
    /// The file's permissions as last seen, for a file saved again after
    /// it was deleted.
    permissions: Option<fs::Permissions>,
    /// At the last look the file had an access list of its own (macOS,
    /// Linux): a new file wouldn't get it, so once deleted it isn't saved
    /// again on its own.
    own_access: bool,
}

/// What [`OutsideDoc::set_aside`] changed, for [`OutsideDoc::restore`]
/// when the text wasn't kept elsewhere after all.
pub struct Aside {
    saved_hash: u64,
    last_edit: Option<std::time::Instant>,
    unfinished: bool,
    left: Option<Version>,
    failed: Option<String>,
}

fn create_empty(path: &Path) -> io::Result<File> {
    open_checked(path, true)
}

/// Use the same no-link walk for images selected by Markdown.
pub(super) fn read_checked(path: &Path) -> io::Result<File> {
    open_checked(path, false)
}

/// A folder on the resolved path could be replaced with a symlink between
/// the location check and creation. Walk from the root using directory
/// handles, refusing links at every step. O_PATH needs no directory listing.
#[cfg(target_os = "linux")]
fn open_checked(path: &Path, create: bool) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let folder = libc::O_PATH | libc::O_DIRECTORY;
    let mut dir = OpenOptions::new().read(true).custom_flags(folder).open("/")?;
    let mut parts = path.strip_prefix("/").map_err(io::Error::other)?.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else { break };
        let name = std::ffi::CString::new(name.as_bytes())?;
        let last = parts.peek().is_none();
        let flags = match (last, create) {
            (false, _) => folder,
            (true, true) => libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            (true, false) => libc::O_RDONLY | libc::O_NONBLOCK,
        };
        // SAFETY: dir is live, name is a single NUL-terminated component,
        // and the mode argument is supplied for O_CREAT.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC | libc::O_NOFOLLOW, 0o600u32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh descriptor owned by this call.
        let file = unsafe { File::from_raw_fd(fd) };
        if last {
            return Ok(file);
        }
        dir = file;
    }
    Err(io::ErrorKind::InvalidInput.into())
}

/// Open each component relative to the preceding handle. A junction put
/// in the resolved path cannot redirect creation, even if it is swapped
/// back before the post-create check. Win32 CreateFileW takes no parent
/// handle, so use the underlying NT operation for these relative opens.
#[cfg(windows)]
fn open_checked(path: &Path, create: bool) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, SYNCHRONIZE,
    };

    let root = path.ancestors().last().ok_or(io::ErrorKind::InvalidInput)?;
    let access = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let mut dir = OpenOptions::new().access_mode(access).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(root)?;
    let mut parts = path.strip_prefix(root).map_err(io::Error::other)?.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else { break };
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let bytes = u16::try_from(wide.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
        let name = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: wide.as_mut_ptr() };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: dir.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let last = parts.peek().is_none();
        let (rights, disposition, kind) = if last && !create {
            (FILE_GENERIC_READ, FILE_OPEN, FILE_NON_DIRECTORY_FILE)
        } else if last {
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE, FILE_CREATE, FILE_NON_DIRECTORY_FILE)
        } else {
            (access, FILE_OPEN, FILE_DIRECTORY_FILE)
        };
        let mut handle = null_mut();
        // SAFETY: dir, attrs and its counted UTF-16 component remain live
        // for the synchronous call. Both output pointers are writable.
        let status = unsafe {
            NtCreateFile(&mut handle, rights, &attrs, &mut Default::default(), null(), 0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, disposition,
                kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT, null(), 0)
        };
        if status < 0 {
            // SAFETY: any NTSTATUS can be translated to a Win32 error.
            return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
        }
        // SAFETY: NtCreateFile succeeded and transferred a fresh handle.
        let file = unsafe { File::from_raw_handle(handle) };
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("a path component became a link"));
        }
        if last {
            return Ok(file);
        }
        dir = file;
    }
    Err(io::ErrorKind::InvalidInput.into())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn open_checked(path: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(create).create_new(create);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(target_os = "macos")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK);
    options.open(path)
}

impl OutsideDoc {
    /// Create an empty file in an existing folder outside Magnetite. Resolve
    /// only the folder before creation: even a dangling link owns its name.
    pub fn create(path: &Path, data_root: &Path, notes_root: &Path) -> Result<Self, String> {
        let invalid = "Choose a folder and a name for the new file.";
        let name = path.file_name().ok_or(invalid)?;
        let parent = path.parent().ok_or(invalid)?;
        // Reject a trailing separator or "/." instead of losing it in file_name.
        if !path.is_absolute() || parent.join(name).as_os_str() != path.as_os_str() {
            return Err(invalid.into());
        }
        // A colon in a Windows file name addresses a stream of another file.
        #[cfg(windows)]
        if name.to_string_lossy().contains(':') {
            return Err(invalid.into());
        }
        let dir = fs::canonicalize(parent)
            .map_err(|e| format!("Could not open the folder for the new file: {e}"))?;
        for root in [data_root, notes_root] {
            let root = fs::canonicalize(root).map_err(|e| format!("Could not check the Magnetite folder: {e}"))?;
            if dir.starts_with(root) {
                return Err("Choose a folder outside Magnetite, or use New note to write in the Notes database.".into());
            }
        }
        let path = dir.join(name);
        let file = create_empty(&path).map_err(|e| {
            let name = file_name(&path);
            if e.kind() == io::ErrorKind::AlreadyExists {
                format!("“{name}” already exists. Choose another name or use Open file to edit it.")
            } else {
                format!("Could not create “{name}”: {e}")
            }
        })?;
        // Use the handle we created, never read a replacement at this path.
        // Resolve the spelling on disk (macOS may normalize the name).
        let changed = "The file was created, but Magnetite couldn’t open it safely. Check the folder and use Open file.";
        let meta = Version::of_file(&file).map_err(|_| changed)?;
        let real = fs::canonicalize(&path).map_err(|_| changed)?;
        let same_path = real == path;
        #[cfg(target_os = "macos")]
        let same_path = same_path || (real.parent() == Some(&dir) && real.file_name().and_then(|n| n.to_str())
            .zip(name.to_str()).is_some_and(|(a, b)| super::same_spelling(a, b)));
        if !same_path || !meta.is_file() || meta.len() != 0 {
            return Err(changed.into());
        }
        Version::of_path(&real).and_then(|now| unchanged_since(&now, &meta)).map_err(|_| changed)?;
        crate::storage::confirm(&real);
        Ok(Self::from_text(real, meta, String::new(), true))
    }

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
        Ok(Self::from_text(path, meta, text, utf8))
    }

    fn from_text(path: PathBuf, meta: Version, text: String, utf8: bool) -> Self {
        let name = file_name(&path);
        let rel = if Format::of(&name).is_some() { name.clone() } else { format!("{name}.txt") };
        let locked = lock_for(&path, &meta, utf8);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let dir_dev = device(&dir);
        let own_access = has_access_list(&path);
        let folder = shown_folder(&path, home().as_deref());
        let pristine = locked.is_some().then(|| text.clone());
        Self {
            note: OpenNote { rel, title: None, saved_hash: hash_str(&text), text, last_edit: None, disk_mtime: meta.modified().ok(), checkpoint: None },
            path,
            dir,
            name,
            folder,
            locked,
            pristine,
            conflict: None,
            missing: false,
            elsewhere: false,
            refused: None,
            unfinished: false,
            left: None,
            failed: None,
            dir_dev,
            stamp: Some(stamp(&meta)),
            permissions: Some(meta.permissions()),
            own_access,
        }
    }

    /// Whether there is something to save: edits, or a save that stopped
    /// part way.
    pub fn is_dirty(&self) -> bool {
        self.note.is_dirty() || self.unfinished
    }

    /// Why what is open isn't saved, when that isn't just the wait for the
    /// next automatic save: a save that stopped part way or failed, another
    /// app's version to choose against, a path that leads somewhere else,
    /// or text that can't be saved as it is.
    pub fn held(&self) -> Option<String> {
        if !self.is_dirty() {
            None
        } else if self.unfinished && self.conflict.is_some() {
            Some("Saving stopped part way, and the file changed since: choose which version to keep, above the text".to_owned())
        } else if self.unfinished {
            Some("Saving stopped part way, so the file may be incomplete. Magnetite keeps trying to save it.".to_owned())
        } else if self.conflict.is_some() {
            Some("Another app changed the file: choose which version to keep, above the text".to_owned())
        } else if self.elsewhere {
            Some("Its path now leads to another place: copy your text into your notes to keep it".to_owned())
        } else if let Some(why) = self.refused {
            Some(format!("Not saved: {why}"))
        } else {
            self.failed.as_ref().map(|e| format!("Not saved: {e}"))
        }
    }

    /// Whether a deleted file is saved again: not when it had an access list
    /// of its own, which a new file wouldn't get.
    pub fn saves_again(&self) -> bool {
        !self.own_access
    }

    /// Whether its folder is there, on the device it was on: a folder left
    /// where a removed drive was mounted isn't.
    pub fn folder_there(&self) -> bool {
        fs::metadata(&self.dir).is_ok_and(|m| m.is_dir()) && self.dir_dev.is_some() && device(&self.dir) == self.dir_dev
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
        let result = self.try_save();
        self.note_failure(&result);
        result
    }

    fn try_save(&mut self) -> Result<Saved, SaveError> {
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
        self.check_text()?;
        self.check_place()?;
        if self.unfinished {
            return self.finish();
        }
        match read_file(&self.path) {
            Ok((bytes, seen)) => {
                let ours = bytes.as_deref().is_some_and(|b| std::str::from_utf8(b).is_ok_and(|disk| hash_str(disk) == self.note.saved_hash || disk == self.note.text));
                if !ours {
                    self.conflict = Some(bytes.as_deref().map_or(0, text_hash));
                    return Err(SaveError::Changed);
                }
                self.write(false, Some(&seen))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.write(true, None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether the path still leads to the file that was opened. `path`
    /// and `dir` were resolved then, so they hold no links: if resolving
    /// them now gives another path, something on the way was replaced.
    fn moved_away(&self) -> bool {
        match fs::canonicalize(&self.path) {
            Ok(real) => real != self.path,
            // Gone: only its folder can say (a folder that is gone too is
            // missing, which never makes anything).
            Err(_) => fs::canonicalize(&self.dir).is_ok_and(|real| real != self.dir),
        }
    }

    /// Keep why a save failed for [`Self::held`], until one works. Other
    /// refusals are shown by their own state.
    fn note_failure(&mut self, result: &Result<Saved, SaveError>) {
        self.failed = match result {
            Err(e @ (SaveError::Io(_) | SaveError::Unfinished(_))) => Some(e.to_string()),
            _ => None,
        };
    }

    /// Finish a save that stopped part way: over what it left, and only
    /// while the file is still that. Otherwise the user chooses
    /// ([`Self::ask_after_stopped_save`]).
    fn finish(&mut self) -> Result<Saved, SaveError> {
        match Version::of_path(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.write(true, None),
            Err(e) => Err(e.into()),
            Ok(now) if self.left.as_ref().is_some_and(|left| unchanged_since(&now, left).is_ok()) => self.write(false, Some(&now)),
            Ok(_) => {
                self.ask_after_stopped_save();
                Err(SaveError::Changed)
            }
        }
    }

    /// A save stopped part way, and the file can't be shown to be what it
    /// left: it changed since (perhaps only its permissions), or couldn't
    /// be looked at through the handle that wrote it. It may hold part of
    /// this text or another app's, so it is neither finished over nor
    /// taken as theirs: nothing is written until the user chooses, and the
    /// stopped save stays pending (the text unsaved, even after an undo)
    /// until a save works or the user chooses. Returns whether the file
    /// differs from when this last asked.
    fn ask_after_stopped_save(&mut self) -> bool {
        self.left = None;
        let (disk, seen) = match read_file(&self.path) {
            Ok((bytes, seen)) => (bytes.as_deref().map_or(0, text_hash), Some(stamp(&seen))),
            Err(_) => (0, None),
        };
        self.stamp = seen;
        let first = self.conflict != Some(disk);
        self.conflict = Some(disk);
        first
    }

    /// [`SaveError::Refused`] (and noted) when the text can't be saved as it
    /// is: larger than Magnetite edits, or with a NUL near the start. Saved,
    /// the file would no longer open here, and each later save would take
    /// it for another app's version.
    fn check_text(&mut self) -> Result<(), SaveError> {
        let bytes = self.note.text.as_bytes();
        self.refused = if bytes.len() as u64 > MAX_EDIT_BYTES {
            Some(TOO_LARGE)
        } else if not_text(bytes).is_some() {
            Some(HAS_NUL)
        } else {
            None
        };
        self.refused.map_or(Ok(()), |why| Err(SaveError::Refused(why)))
    }

    /// [`SaveError::Elsewhere`] (and noted) when the path leads to another
    /// place, so nothing is written there.
    fn check_place(&mut self) -> Result<(), SaveError> {
        self.elsewhere = self.moved_away();
        if self.elsewhere { Err(SaveError::Elsewhere) } else { Ok(()) }
    }

    /// Keep the text open but stop asking to save it here: it was kept
    /// somewhere else (copied into a note), or the user chose to drop it.
    pub fn set_aside(&mut self) -> Aside {
        let aside = Aside {
            saved_hash: self.note.saved_hash,
            last_edit: self.note.last_edit.take(),
            // A save that stopped part way is left as it is, by choice.
            unfinished: std::mem::take(&mut self.unfinished),
            left: self.left.take(),
            failed: self.failed.take(),
        };
        self.note.saved_hash = hash_str(&self.note.text);
        aside
    }

    /// Undo [`Self::set_aside`]: the text is unsaved again, and a stopped
    /// save is finished (or not) as before.
    pub fn restore(&mut self, aside: Aside) {
        self.note.saved_hash = aside.saved_hash;
        self.note.last_edit = aside.last_edit;
        self.unfinished = aside.unfinished;
        self.left = aside.left;
        self.failed = aside.failed;
    }

    /// Save this version over whatever the file holds now.
    pub fn keep_mine(&mut self) -> Result<Saved, SaveError> {
        let result = self.try_keep_mine();
        self.note_failure(&result);
        result
    }

    fn try_keep_mine(&mut self) -> Result<Saved, SaveError> {
        if let Some(locked) = self.locked {
            return Err(SaveError::Locked(locked));
        }
        self.check_text()?;
        self.check_place()?;
        let gone = matches!(fs::symlink_metadata(&self.path), Err(e) if e.kind() == io::ErrorKind::NotFound);
        let saved = self.write(gone, None)?;
        self.conflict = None;
        Ok(saved)
    }

    /// Open the file as it is now, dropping the unsaved edits.
    pub fn use_theirs(&mut self) -> io::Result<()> {
        let theirs = self.theirs()?;
        self.take_theirs(theirs);
        Ok(())
    }

    /// The file as it is now, read and checked: [`Self::take_theirs`]
    /// opens it. Reading it changes nothing, so a step in between (keeping
    /// the open text as a note) can fail and leave all as it was.
    pub fn theirs(&mut self) -> io::Result<Theirs> {
        if self.check_place().is_err() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, ELSEWHERE));
        }
        let (bytes, meta) = read_file(&self.path)?;
        let bytes = bytes.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "it is now too large to edit here"))?;
        if let Some(reason) = not_text(&bytes) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("it {reason}")));
        }
        Ok(Theirs { bytes, meta })
    }

    pub fn take_theirs(&mut self, theirs: Theirs) {
        self.load(theirs.bytes, &theirs.meta);
    }

    /// Take `bytes` (text), just read with `meta`, as the saved text.
    fn load(&mut self, bytes: Vec<u8>, meta: &fs::Metadata) {
        let (text, utf8) = decode(bytes);
        self.locked = lock_for(&self.path, meta, utf8);
        self.pristine = self.locked.is_some().then(|| text.clone());
        self.note.saved_hash = hash_str(&text);
        self.note.text = text;
        self.note.last_edit = None;
        self.note.disk_mtime = meta.modified().ok();
        self.conflict = None;
        self.missing = false;
        self.refused = None;
        self.unfinished = false;
        self.left = None;
        self.failed = None;
        self.stamp = Some(stamp(meta));
        self.permissions = Some(meta.permissions());
        // This version's, for saving it again if it is deleted.
        self.own_access = has_access_list(&self.path);
    }

    /// Follow a change of the file's permissions: a file made writable can
    /// be edited again, and one made read-only stops taking edits (unless
    /// there are unsaved ones: saving them says why it can't, and Copy into
    /// notes keeps them). Text that isn't UTF-8 stays locked.
    fn refresh_lock(&mut self, meta: &fs::Metadata) {
        if self.locked == Some(Locked::Encoding) {
            return;
        }
        let read_only = !writable(&self.path, meta);
        match (self.locked, read_only) {
            (Some(_), false) => {
                self.locked = None;
                self.pristine = None;
            }
            (None, true) if !self.is_dirty() => {
                self.locked = Some(Locked::ReadOnly);
                self.pristine = Some(self.note.text.clone());
            }
            _ => {}
        }
    }

    /// Look at the file on disk. `read` compares its text even when its
    /// size and time are unchanged (sync tools can keep a file's time).
    /// Unsaved edits are never replaced.
    pub fn check_disk(&mut self, read: bool) -> Disk {
        if self.moved_away() {
            let first = !self.elsewhere;
            self.elsewhere = true;
            return Disk::Elsewhere(first);
        }
        self.elsewhere = false;
        let meta = match Version::of_path(&self.path) {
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
        // Kept for saving the file again if it is deleted.
        self.permissions = Some(meta.permissions());
        self.own_access = has_access_list(&self.path);
        self.refresh_lock(&meta);
        if self.unfinished {
            // As the save that stopped left it: the next save finishes it.
            if self.left.as_ref().is_some_and(|left| unchanged_since(&meta, left).is_ok()) {
                return Disk::Same;
            }
            // Asked already, and the file is as it was then.
            if self.left.is_none() && self.conflict.is_some() && !read && self.stamp == Some(stamp(&meta)) {
                return Disk::Same;
            }
            // Changed since, perhaps only its permissions, or never known:
            // it isn't taken for another app's version.
            return Disk::Changed(self.ask_after_stopped_save());
        }
        if !read && self.stamp == Some(stamp(&meta)) {
            return Disk::Same;
        }
        let Ok((Some(bytes), meta)) = read_file(&self.path) else { return Disk::Same };
        let disk = text_hash(&bytes);
        // Text that reads the same but no longer is (or now is) UTF-8 has
        // changed: saved here, its bytes would be replaced.
        let utf8 = std::str::from_utf8(&bytes).is_ok();
        if disk == self.note.saved_hash && utf8 == (self.locked != Some(Locked::Encoding)) {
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
        if not_text(&bytes).is_some() {
            return Disk::Same;
        }
        self.load(bytes, &meta);
        Disk::Reloaded
    }

    /// Write the text: over the file, which must still be the one `seen`
    /// describes (when given), or as a new file when it is `gone`.
    fn write(&mut self, gone: bool, seen: Option<&Version>) -> Result<Saved, SaveError> {
        if gone && !self.folder_there() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "its folder isn\u{2019}t there").into());
        }
        if gone && !self.saves_again() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, OWN_ACCESS).into());
        }
        let written = if gone {
            create_file(&self.path, self.note.text.as_bytes(), self.permissions.as_ref())
        } else {
            write_over(&self.path, self.note.text.as_bytes(), seen)
        };
        // The file as written, not as the path shows it a moment later
        // (another app may have saved over it since).
        let meta = match written {
            Ok(meta) => meta,
            Err(e) => {
                if changed_meanwhile(&e) {
                    let now = read_file(&self.path).ok().and_then(|(bytes, _)| bytes);
                    self.conflict = Some(now.as_deref().map_or(0, text_hash));
                } else if partly_written(&e) {
                    // This text, partly written: not another app's version.
                    // Only the file as that write left it (seen through the
                    // handle it wrote with) is finished later; when even
                    // that can't be told, the user chooses.
                    self.unfinished = true;
                    self.left = partly_left(&e);
                    if self.left.is_some() {
                        self.conflict = None;
                    } else {
                        self.ask_after_stopped_save();
                    }
                }
                return Err(e.into());
            }
        };
        self.note.saved_hash = hash_str(&self.note.text);
        self.note.last_edit = None;
        self.missing = false;
        self.unfinished = false;
        self.left = None;
        self.note.disk_mtime = meta.modified().ok();
        self.stamp = Some(stamp(&meta));
        self.permissions = Some(meta.permissions());
        Ok(if gone { Saved::Recreated } else { Saved::Written })
    }
}

/// The file as another app left it, read by [`OutsideDoc::theirs`].
pub struct Theirs {
    bytes: Vec<u8>,
    meta: Version,
}

fn stamp(meta: &fs::Metadata) -> (u64, Option<SystemTime>) {
    (meta.len(), meta.modified().ok())
}

/// Whether the file at `path` has an access list of its own, beyond its
/// permissions: one a new file made in its place wouldn't get.
#[cfg(target_os = "linux")]
fn has_access_list(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(p) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: both strings are NUL-terminated and outlive the call; a null
    // buffer of size 0 asks only for the value's size.
    unsafe { libc::getxattr(p.as_ptr(), c"system.posix_acl_access".as_ptr(), std::ptr::null_mut(), 0) >= 0 }
}

#[cfg(target_os = "macos")]
fn has_access_list(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(p) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `p` is NUL-terminated and outlives the call. With
    // COPYFILE_CHECK nothing is copied: it answers which of the asked-for
    // parts the file has, so no destination or state is needed.
    let has = unsafe { libc::copyfile(p.as_ptr(), std::ptr::null(), std::ptr::null_mut(), libc::COPYFILE_CHECK | libc::COPYFILE_ACL) };
    has > 0 && has as libc::copyfile_flags_t & libc::COPYFILE_ACL != 0
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn has_access_list(_: &Path) -> bool {
    false
}

/// The device the folder at `dir` is on: on Windows, its volume serial
/// number.
fn device(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(dir).ok().map(|m| m.dev())
    }
    #[cfg(windows)]
    {
        Version::of_path(dir).ok().and_then(|v| v.id).map(|(volume, _)| u64::from(volume))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

/// Why a file read with `meta` (`utf8`: its bytes were UTF-8) can't be
/// changed here. Text that isn't UTF-8 says so first: it stays locked when
/// the file is made writable.
fn lock_for(path: &Path, meta: &fs::Metadata, utf8: bool) -> Option<Locked> {
    if !utf8 {
        Some(Locked::Encoding)
    } else if !writable(path, meta) {
        Some(Locked::ReadOnly)
    } else {
        None
    }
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
fn read_file(path: &Path) -> io::Result<(Option<Vec<u8>>, Version)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = Version::of_file(&file)?;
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

/// Whether replacing the file at `path` (described by `meta`) with a new one
/// (the rename of an atomic save) keeps what it is. A file with other hard
/// links would part from them, and one owned by someone else would become
/// the user's. Where that can't be told, it is written in place.
fn replace_keeps_identity(path: &Path, meta: &fs::Metadata) -> bool {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        // SAFETY: geteuid has no preconditions and can't fail.
        let me = unsafe { libc::geteuid() };
        meta.nlink() == 1 && meta.uid() == me
    }
    #[cfg(windows)]
    {
        let _ = meta;
        File::open(path).ok().and_then(|file| file_info(&file)).is_some_and(|info| info.nNumberOfLinks == 1)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (path, meta);
        false
    }
}

/// Write `bytes` over the existing file at `path`, which isn't Magnetite's.
/// No folder is ever made. The new text goes to a temporary file beside it,
/// which gets the file's permissions (and group, and its extended
/// attributes, such as Finder tags, and its access list on macOS and
/// Linux) and then replaces it in one rename, so the file is never
/// half-written. A file that replacing would change
/// ([`replace_keeps_identity`]), one whose attributes a new file can't be
/// given, or one in a folder that doesn't take new files, is written in
/// place instead ([`write_in_place`]). Returns the written file's metadata.
///
/// With `seen`, the file must still be the one it describes (as it was
/// read before saving), or nothing is written ([`ChangedMeanwhile`]). That
/// is checked again just before the rename or the write. No system offers
/// a rename that replaces only an unchanged file, so a write by another
/// app in the instant between that last check and the rename is still
/// replaced.
pub fn write_over(path: &Path, bytes: &[u8], seen: Option<&Version>) -> io::Result<fs::Metadata> {
    let meta = Version::of_path(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "it isn\u{2019}t a file"));
    }
    if let Some(seen) = seen {
        unchanged_since(&meta, seen)?;
    }
    if !writable(path, &meta) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "it is read-only"));
    }
    if replace_keeps_identity(path, &meta) {
        let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it has no folder"))?;
        match temp_file_in(dir) {
            Ok((tmp, file)) => {
                if let Some(written) = replace(path, &meta, &tmp, file, bytes)? {
                    return Ok(written);
                }
                // Its attributes would be lost: write the file itself.
            }
            // A folder the user can't add files to: write the file itself.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
            Err(e) => return Err(e),
        }
    }
    write_in_place(path, bytes, &meta)
}

/// Write `bytes` into the file at `path` itself, which must still be the
/// file `meta` describes. What it held is read first: if the write fails
/// part way (a full disk, a size limit), that is written back, so the file
/// is as it was. Only if even that fails is the error [`PartlyWritten`]:
/// the file may hold some of each version.
fn write_in_place(path: &Path, bytes: &[u8], meta: &Version) -> io::Result<fs::Metadata> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    // A link put in the file's place since the check isn't followed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    // The file opened is the one checked, not another put in its place.
    unchanged_since(&Version::of_file(&file)?, meta)?;
    write_into(&file, bytes, put)
}

/// Write `bytes` into `file` with `put` ([`put`] but in tests), and put
/// back what it held if that fails (see [`write_in_place`]).
fn write_into(file: &File, bytes: &[u8], put: impl Fn(&File, &[u8]) -> io::Result<()>) -> io::Result<fs::Metadata> {
    let mut held = Vec::new();
    let kept = file.take(MAX_EDIT_BYTES + 1).read_to_end(&mut held).is_ok() && held.len() as u64 <= MAX_EDIT_BYTES;
    match put(file, bytes) {
        Ok(()) => file.metadata(),
        Err(e) if kept && put(file, &held).is_ok() => Err(e),
        Err(e) => {
            let left = Version::of_file(file).ok();
            Err(io::Error::new(e.kind(), PartlyWritten(e, left)))
        }
    }
}

/// Make `bytes` all that `file` holds.
fn put(mut file: &File, bytes: &[u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    // Cut what is left of a longer text only after the new one is written:
    // the file is never empty on the way.
    file.set_len(bytes.len() as u64)?;
    crate::storage::flush(file)
}

/// Replace the file at `path` (described by `meta`) with `file`, the new
/// temporary file at `tmp`, after writing `bytes` to it, and return its
/// metadata. `Ok(None)` when the file's attributes can't be given to the
/// new one: nothing changed and the temporary file is gone.
fn replace(path: &Path, meta: &Version, tmp: &Path, mut file: File, bytes: &[u8]) -> io::Result<Option<fs::Metadata>> {
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(meta.permissions())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // A new file takes the folder's group on some systems: give it
            // the file's (allowed when the user is in that group). If it
            // can't be, the file is written in place.
            if file.metadata()?.gid() != meta.gid() && std::os::unix::fs::fchown(&file, None, Some(meta.gid())).is_err() {
                return Ok(None);
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if !copy_attributes(path, &file) {
            return Ok(None);
        }
        // Again: an access list the new file was given can change its mode.
        file.set_permissions(meta.permissions())?;
        crate::storage::flush(&file)?;
        let written = file.metadata()?;
        drop(file);
        unchanged_since(&Version::of_path(path)?, meta)?;
        crate::storage::replace_file(tmp, path)?;
        crate::storage::confirm(path);
        Ok(Some(written))
    })();
    if !matches!(result, Ok(Some(_))) {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Give `to` the extended attributes (Finder tags, comments) and access
/// list of the file at `from`. Returns false when the system can't, so the
/// file is written in place instead.
#[cfg(target_os = "macos")]
fn copy_attributes(from: &Path, to: &File) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(source) = File::open(from) else { return false };
    // SAFETY: both descriptors are open for the duration of the call, and
    // a null state is allowed.
    unsafe { libc::fcopyfile(source.as_raw_fd(), to.as_raw_fd(), std::ptr::null_mut(), libc::COPYFILE_XATTR | libc::COPYFILE_ACL) == 0 }
}

/// Give `to` the extended attributes of the file at `from`, and only those:
/// its access list (`system.posix_acl_access`) and the rest, and none that
/// `to` got from its folder (an inherited access list) that `from` doesn't
/// have. Returns false when one can't be read, given or taken away, so the
/// file is written in place instead. A security label the system won't let
/// the user set is left to the folder's default, as for any new file there.
#[cfg(target_os = "linux")]
fn copy_attributes(from: &Path, to: &File) -> bool {
    use std::os::fd::AsRawFd;
    /// Fill a buffer from `call`, asked first for the size it needs.
    fn read_all(call: impl Fn(*mut libc::c_void, usize) -> libc::ssize_t) -> Option<Vec<u8>> {
        let size = call(std::ptr::null_mut(), 0);
        if size < 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let got = call(buf.as_mut_ptr().cast(), buf.len());
        // A size that changed in between: give up rather than guess.
        (got >= 0 && got as usize == buf.len()).then_some(buf)
    }
    let Ok(source) = File::open(from) else { return false };
    let (src, dst) = (source.as_raw_fd(), to.as_raw_fd());
    // SAFETY: `src` is open and the buffer is valid for `len` bytes.
    let names = match read_all(|buf, len| unsafe { libc::flistxattr(src, buf.cast(), len) }) {
        Some(names) => names,
        // A file system without extended attributes has none to keep.
        None => return io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP),
    };
    let names: Vec<&[u8]> = names.split(|&b| b == 0).filter(|n| !n.is_empty()).collect();
    for &name in &names {
        let Ok(c_name) = std::ffi::CString::new(name) else { return false };
        // SAFETY: as above; `c_name` is NUL-terminated and outlives the call.
        let Some(value) = read_all(|buf, len| unsafe { libc::fgetxattr(src, c_name.as_ptr(), buf, len) }) else { return false };
        // SAFETY: `dst` is open; `value` is valid for its length.
        let set = unsafe { libc::fsetxattr(dst, c_name.as_ptr(), value.as_ptr().cast(), value.len(), 0) } == 0;
        if !set && !name.starts_with(b"security.") {
            return false;
        }
    }
    // SAFETY: `dst` is open and the buffer is valid for `len` bytes.
    let Some(own) = read_all(|buf, len| unsafe { libc::flistxattr(dst, buf.cast(), len) }) else { return false };
    for name in own.split(|&b| b == 0).filter(|n| !n.is_empty() && !names.contains(n)) {
        let Ok(c_name) = std::ffi::CString::new(name) else { return false };
        // SAFETY: `dst` is open; `c_name` is NUL-terminated and outlives the call.
        let removed = unsafe { libc::fremovexattr(dst, c_name.as_ptr()) } == 0;
        if !removed && !name.starts_with(b"security.") {
            return false;
        }
    }
    true
}

/// Save a document whose file is gone again where it was, if its folder is
/// still there (never made again), and only if nothing has taken the name
/// meanwhile. It gets the permissions it last had. Returns its metadata.
fn create_file(path: &Path, bytes: &[u8], permissions: Option<&fs::Permissions>) -> io::Result<fs::Metadata> {
    let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "it has no folder"))?;
    let (tmp, mut file) = temp_file_in(dir)?;
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(p) = permissions {
            file.set_permissions(p.clone())?;
        }
        crate::storage::flush(&file)?;
        let written = file.metadata()?;
        drop(file);
        rename_no_replace(&tmp, path)?;
        Ok(written)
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
    files.retain(|p| p.is_absolute() && listable(p));
    files.truncate(RECENT_MAX);
    files
}

/// Save the recent list. A path the list can't hold is left out, so it
/// never stops the others being saved.
pub fn save_recent(path: &Path, files: &[PathBuf]) -> io::Result<()> {
    let files = files.iter().filter(|p| listable(p)).cloned().collect();
    let bytes = serde_json::to_vec_pretty(&RecentFile { files }).map_err(io::Error::other)?;
    crate::storage::atomic_write(path, &bytes)
}

/// Whether the recent list (JSON text) can hold `path`: a path whose name
/// isn't valid Unicode can still be opened, but isn't listed.
fn listable(path: &Path) -> bool {
    path.to_str().is_some()
}

/// Put `path` first in `files`, keeping at most [`RECENT_MAX`]. A path the
/// list can't hold ([`listable`]) is left out.
pub fn remember(files: &mut Vec<PathBuf>, path: &Path) {
    if !listable(path) {
        return;
    }
    files.retain(|p| p != path);
    files.insert(0, path.to_path_buf());
    files.truncate(RECENT_MAX);
}

#[cfg(test)]
mod tests;

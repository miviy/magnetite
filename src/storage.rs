//! Persistence: the layout of the Magnetite folder, crash-safe atomic
//! writes, loading/saving the task store and settings, and the
//! completed-task archive. Where the folder is, and moving it, is `folder`.
//!
//! Layout of the Magnetite folder (see `folder` for its name and place):
//!
//! ```text
//! Magnetite/
//!   Notes database/     notes: Notes database/<Notebook>/<Section>/<Note>.md
//!     <folder>/.history/<Note>/  earlier versions of each note
//!     .trash/           deleted notes (restorable)
//!   Tasks/
//!     tasks.json        all folders, lists and active tasks
//!     task-history.jsonl earlier versions of tasks (see `history`)
//!     plan.json         which tasks are planned on which day (`plan`)
//!   Calendar/
//!     calendar.json     calendars, events and subscribed calendars
//!   Settings/
//!     settings.json     preferences
//!     recent-files.json documents last opened from other folders
//!     note-order.json   the order of notes and folders in the sidebar (`notes::order`)
//!   Archive/            Tasks, Lists, Calendars, Events and Notes
//!   Exports/            exported tasks (Markdown) and calendars (.ics)
//!   .magnetite-folder   marks the folder as Magnetite's (`folder::MARKER`)
//!   .magnetite.lock     one window or assistant writes at a time
//! ```

pub(crate) mod recovery;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::path::{Path, PathBuf};

use crate::events::EventStore;
use crate::model::{Settings, Task, TaskStore};
use crate::notes::order::NoteOrder;
use crate::plan::Plan;

pub const TASKS_FILE: &str = "tasks.json";
pub const CALENDAR_FILE: &str = "calendar.json";
pub const ARCHIVE_FILE: &str = "archive.jsonl";
pub const PLAN_FILE: &str = "plan.json";
pub const SETTINGS_FILE: &str = "settings.json";
pub const RECENT_FILES_FILE: &str = "recent-files.json";
pub const NOTE_ORDER_FILE: &str = "note-order.json";
/// The notes: New note, and everything Notes keeps, goes here.
pub const NOTES_DIR: &str = "Notes database";
pub const TASKS_DIR: &str = "Tasks";
pub const CALENDAR_DIR: &str = "Calendar";
pub const SETTINGS_DIR: &str = "Settings";
pub const EXPORTS_DIR: &str = "Exports";
pub const ARCHIVE_DIR: &str = "Archive";
/// Every folder the Magnetite folder holds.
pub const SUBFOLDERS: [&str; 6] = [NOTES_DIR, TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR, EXPORTS_DIR, ARCHIVE_DIR];
/// Held by the window, or an assistant's call, that writes the folder.
pub const LOCK_FILE: &str = ".magnetite.lock";

/// Each data directory has one writer. The OS releases this lock on exit,
/// including after a crash. Keep the file so later openers use the same inode.
/// The folder must exist: a folder that went missing (a drive that isn't
/// connected) is never made again here.
pub fn lock_data_dir(root: &Path) -> io::Result<File> {
    lock_data_dir_made(root).map(|(file, _)| file)
}

/// [`lock_data_dir`], also saying whether the lock file was made just now
/// (it wasn't there before): such a lock tells nothing of the folder.
pub fn lock_data_dir_made(root: &Path) -> io::Result<(File, bool)> {
    let path = root.join(LOCK_FILE);
    let (file, made) = match OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
        Ok(file) => (file, true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (open_lock(&path)?, false),
        Err(e) => return Err(e),
    };
    Ok((lock_opened(file, &path, root)?, made))
}

/// A lock held on a folder that was renamed while held, kept as the lock
/// of `root` if it is still the lock file there; else let go of.
pub fn keep_lock(file: File, root: &Path) -> Option<File> {
    let there = fs::metadata(root.join(LOCK_FILE)).ok()?;
    same_file(&file.metadata().ok()?, &there).then_some(file)
}

/// Whether a window holds the folder at `root`, looked at without making
/// anything there: no lock file is no window. Not sure counts as held.
pub fn is_held(root: &Path) -> bool {
    // Read and write, as a lock over the network (NFS) needs, but never
    // made or emptied here.
    match OpenOptions::new().read(true).write(true).open(root.join(LOCK_FILE)) {
        Ok(file) => !matches!(file.try_lock(), Ok(())),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

/// Lock `file`, opened at `path`. The window holding a lock file may remove
/// it, while it holds it (an emptied folder after a move). A window that
/// opened the file just before then would lock a file that is no longer
/// in the folder while another locks the one there now, so after locking,
/// the name must still lead to the file locked; if it doesn't, start again
/// with the file there now.
fn lock_opened(mut file: File, path: &Path, root: &Path) -> io::Result<File> {
    let busy = || io::Error::new(io::ErrorKind::WouldBlock, format!("Magnetite already has {} open", root.display()));
    for _ in 0..4 {
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => busy(),
            std::fs::TryLockError::Error(error) => error,
        })?;
        let named = match fs::metadata(path) {
            Ok(there) => same_file(&file.metadata()?, &there),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if named {
            return Ok(file);
        }
        // Unlocks the file that was removed.
        file = open_lock(path)?;
    }
    Err(busy())
}

/// Whether two files' metadata are of one file.
pub(crate) fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        // The file's id isn't available here; a lock file is made once, so
        // the time it was made tells two apart.
        use std::os::windows::fs::MetadataExt;
        a.creation_time() == b.creation_time()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        true
    }
}

#[cfg(test)]
thread_local! {
    // Fail flushes only once the named test file or directory is visible.
    static FAIL_AFTER: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Make the names in folder `dir` (a file just put there, say) last through
/// a power cut where the operating system supports directory sync. A
/// drive that can't flush a folder says so, and has nothing more to do.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_AFTER.with_borrow(|p| p.as_ref().is_some_and(|path| path.parent() == Some(dir) && path.exists())) {
        return Err(io::Error::other("simulated directory flush failure"));
    }
    #[cfg(unix)]
    {
        match File::open(dir)?.sync_all() {
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported) => Ok(()),
            other => other,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Flush the names in folder `dir` to the drive, and say so only if the
/// drive confirmed it: a drive or system that can't flush a folder is an
/// error here (unlike `sync_dir`), for what may delete data once it is.
pub fn flush_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(windows)]
    {
        // A folder opens only with this flag, and flushes only through a
        // handle that may write.
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir)?.sync_all()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

// A published edit is visible even if the final directory flush fails.
// Its caller must update the editor or return the new object's identity.
// The window and the offline assistant drain warnings on their own thread.
thread_local! {
    static WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn warn(message: String) {
    WARNINGS.with_borrow_mut(|messages| messages.push(message));
}

pub(crate) fn take_warnings() -> Vec<String> {
    WARNINGS.with_borrow_mut(std::mem::take)
}

pub(crate) fn confirmed(path: &Path, result: io::Result<()>) -> bool {
    if let Err(error) = result.or_else(|_| sync_dir(parent_dir(path))) {
        warn(format!("{} was saved, but the drive couldn't confirm the change. Check the file before shutting down ({error}).", path.display()));
        return false;
    }
    true
}

fn parent_dir(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

// Only failed mkdir confirmations need retrying. A later ensure_dir may
// see an existing descendant and otherwise skip the failed ancestor.
static UNCONFIRMED_DIRS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn confirm_new_dir(dir: &Path) -> io::Result<()> {
    sync_dir(parent_dir(dir)).inspect_err(|_| {
        let mut dirs = UNCONFIRMED_DIRS.lock().unwrap();
        if !dirs.iter().any(|d| d == dir) { dirs.push(dir.to_owned()); }
    })
}

pub(crate) fn retry_creation(dir: &Path) -> io::Result<()> {
    let mut dirs = UNCONFIRMED_DIRS.lock().unwrap();
    while let Some(i) = dirs.iter().position(|d| dir.starts_with(d)) {
        sync_dir(parent_dir(&dirs[i]))?;
        dirs.swap_remove(i);
    }
    Ok(())
}

/// Sync each new directory entry, including intermediate notebooks. A file
/// sync inside a new directory alone doesn't preserve the directory's name.
pub(crate) fn ensure_dir(dir: &Path) -> io::Result<()> {
    ensure_dir_with(dir, &fs::DirBuilder::new())
}

pub(crate) fn ensure_dir_with(dir: &Path, builder: &fs::DirBuilder) -> io::Result<()> {
    if dir.as_os_str().is_empty() { return Ok(()); }
    if dir.is_dir() { return retry_creation(dir); }
    let parent = parent_dir(dir);
    if parent != dir { ensure_dir_with(parent, builder)?; }
    match builder.create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        result => result,
    }?;
    confirm_new_dir(dir)
}

/// Write `bytes` to `path` atomically: write a sibling temp file, fsync it,
/// then rename over the target. A crash mid-write never leaves a truncated
/// file behind. Parent directories are created as needed.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_replace(path, Commit::Replace, |writer| writer.write_all(bytes))
}

/// Like [`atomic_write`], but fails with `AlreadyExists` instead of replacing
/// a file that already exists at `path`, even one created during the write.
pub fn atomic_create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_replace(path, Commit::Create, |writer| writer.write_all(bytes))
}

/// Rename `src` to `dst`, failing with `AlreadyExists` when `dst` exists. The
/// check and the rename are one operation where the platform supports it.
pub fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    rename_exclusive(src, dst)?;
    sync_move(src, dst);
    Ok(())
}

/// A successful move must never look like a collision or fail halfway
/// through updating links. Flush the destination first, then the source.
pub(crate) fn sync_move(src: &Path, dst: &Path) {
    let destination = parent_dir(dst);
    let source = parent_dir(src);
    for dir in std::iter::once(destination).chain((source != destination).then_some(source)) {
        if let Err(e) = sync_dir(dir).or_else(|_| sync_dir(dir)) {
            warn(format!("Moved {} to {}, but the drive couldn't confirm the change in {} ({e}).", src.display(), dst.display(), dir.display()));
        }
    }
}

#[cfg(windows)]
fn windows_move(src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (from, to) = (wide(src), wide(dst));
    if from[..from.len() - 1].contains(&0) || to[..to.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let flags = MOVEFILE_WRITE_THROUGH | if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
    // SAFETY: both arguments are valid NUL-terminated wide paths that outlive the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn rename_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    rename_exclusive_with(src, dst, rename_claiming)
}

fn rename_exclusive_with(src: &Path, dst: &Path, fallback: fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_FILENAME_EXCED_RANGE, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        let Err(error) = windows_move(src, dst, false) else { return Ok(()) };
        // A network share that can't move this way takes the way below.
        if !matches!(error.raw_os_error(), Some(e) if e == ERROR_FILENAME_EXCED_RANGE as i32
            || e == ERROR_INVALID_FUNCTION as i32 || e == ERROR_NOT_SUPPORTED as i32) {
            return Err(error);
        }
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
        let (from, to) = (c(src)?, c(dst)?);
        // SAFETY: both arguments are valid NUL-terminated paths that outlive the call.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        // SAFETY: as above; AT_FDCWD resolves relative paths like rename(2).
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
        if rc == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // Filesystems without an exclusive rename take the way below.
        if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP | libc::ENOSYS)) {
            return Err(error);
        }
    }
    fallback(src, dst)
}

/// Publish a staged edit without replacing a file created in the meantime.
fn publish_new(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    match fs::hard_link(src, dst) {
        Ok(()) => { let _ = fs::remove_file(src); return Ok(()); }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {}
    }
    rename_exclusive_with(src, dst, copy_exclusive)
}

// Without exclusive rename or hard links, a replacing rename over an
// empty reservation could destroy a different editor's file. Only write
// through the handle we created and keep the stage until the copy is durable.
fn copy_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(src)?.is_file() { return Err(io::ErrorKind::InvalidInput.into()); }
    let mut input = File::open(src)?;
    let meta = input.metadata()?;
    if !meta.is_file() { return Err(io::ErrorKind::InvalidInput.into()); }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut output = options.open(dst)?;
    #[cfg(test)]
    if REPLACE_CLAIM.replace(false) {
        fs::rename(dst, dst.with_extension("claimed"))?;
        fs::write(dst, "successor")?;
    }
    if io::copy(&mut input, &mut output)? != meta.len() {
        return Err(io::Error::other("The staged file changed while copying"));
    }
    output.set_permissions(meta.permissions())?;
    output.sync_all()?;
    sync_dir(parent_dir(dst))?;
    let named = fs::symlink_metadata(dst)?;
    if !named.is_file() || !same_file(&output.metadata()?, &named) || recovery::existing(src)? != recovery::existing(dst)? {
        return Err(io::Error::other("A different file appeared during the save"));
    }
    drop(input);
    let _ = fs::remove_file(src);
    Ok(())
}

#[cfg(test)]
thread_local! {
    static REPLACE_CLAIM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `rename_no_replace` without an exclusive rename. A file is hard-linked
/// to its new name, which publishes it only if the name is free, and the
/// old name is removed. Without hard links (and for folders) the new name
/// is first claimed with an empty placeholder that only this call could
/// create, and the rename then replaces that placeholder: a name that
/// someone else took is never replaced. A move that fails takes back only
/// the entry it made: one put in its place meanwhile stays.
fn rename_claiming(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_file() {
        match fs::hard_link(src, dst) {
            Ok(()) => {
                return match fs::remove_file(src) {
                    // Already gone: the move is complete.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => {
                        // Undo the new name so the move either happens or doesn't.
                        remove_own(dst, entry_identity(&meta), false);
                        Err(e)
                    }
                    ok => ok,
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {} // the volume has no hard links
        }
    }
    if !meta.is_dir() {
        let placeholder = fs::OpenOptions::new().write(true).create_new(true).open(dst)?.metadata()?;
        return fs::rename(src, dst).inspect_err(|_| remove_own(dst, entry_identity(&placeholder), false));
    }
    // A rename may replace an empty folder on Unix; Windows never lets a
    // rename replace a folder, so there the rename itself refuses.
    #[cfg(unix)]
    {
        fs::create_dir(dst)?;
        let placeholder = fs::symlink_metadata(dst).map(|m| entry_identity(&m));
        fs::rename(src, dst).inspect_err(|_| {
            if let Ok(made) = placeholder {
                remove_own(dst, made, true);
            }
        })
    }
    #[cfg(not(unix))]
    {
        fs::rename(src, dst).map_err(|e| {
            // Windows refuses a taken name with "access denied": report it
            // as taken, as the other platforms do. Looking after the refusal
            // decides nothing, so it opens no race.
            if e.kind() == io::ErrorKind::PermissionDenied && fs::symlink_metadata(dst).is_ok() {
                io::Error::new(io::ErrorKind::AlreadyExists, e)
            } else {
                e
            }
        })
    }
}

/// What tells an entry apart from one put at its name later: device and
/// inode on Unix; elsewhere its size and when it was last written.
fn entry_identity(meta: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let written = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        (meta.len(), written.map_or(0, |d| d.as_nanos() as u64))
    }
}

/// Remove `path` if it is still the entry `made` identifies (one this
/// call created); anything else there now stays.
fn remove_own(path: &Path, made: (u64, u64), dir: bool) {
    if fs::symlink_metadata(path).is_ok_and(|m| entry_identity(&m) == made) {
        let _ = if dir { fs::remove_dir(path) } else { fs::remove_file(path) };
    }
}

#[derive(Clone, Copy)]
enum Commit<'a> {
    // Use the original staging name even when replay publishes a fresh copy.
    Checked(u64, &'a Path, Option<&'a Path>),
    Replace,
    Create,
    PublishNew,
}

/// A new, empty temporary file in `dir`, which must exist, readable and
/// writable by the user alone (Unix) until its owner gives it the
/// permissions of the file it replaces. Its name (`.magnetite-<pid>-<n>.tmp`)
/// is never another writer's.
pub(crate) fn temp_file_in(dir: &Path) -> io::Result<(PathBuf, File)> {
    new_temp(dir, "tmp")
}

fn new_temp(dir: &Path, extension: &str) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".magnetite-{}-{serial}.{extension}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        // Private until the data is complete; the destination's own access
        // restrictions are copied over before it is replaced.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Build the replacement beside its destination. Each writer owns a distinct
/// temporary file, so interrupted or simultaneous writes cannot share a buffer.
fn atomic_replace(path: &Path, commit: Commit<'_>, write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>) -> io::Result<()> {
    stage_and_publish(path, commit, write)?
}

/// The location pointer needs to distinguish a failed rename from a
/// published change whose directory flush failed.
pub(crate) fn publish_pointer(path: &Path, bytes: &[u8]) -> io::Result<io::Result<()>> {
    stage_and_publish(path, Commit::Replace, |writer| writer.write_all(bytes))
}

fn stage_and_publish(path: &Path, commit: Commit<'_>, write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>) -> io::Result<io::Result<()>> {
    let parent = parent_dir(path);
    ensure_dir(parent)?;
    let (tmp, file) = temp_file_in(parent)?;
    let result = (|| {
        let mut writer = BufWriter::new(file);
        write(&mut writer)?;
        writer.flush()?;
        if !matches!(commit, Commit::Create | Commit::PublishNew) {
            match fs::symlink_metadata(path) {
                Ok(meta) if meta.is_file() => writer.get_ref().set_permissions(meta.permissions())?,
                Ok(_) => return Err(io::Error::other("Expected an ordinary file")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        writer.get_ref().sync_all()?;
        drop(writer);
        publish_file(&tmp, path, commit)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn replace_file(tmp: &Path, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_FILENAME_EXCED_RANGE, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        // std also handles long paths that require the extended Windows spelling.
        match windows_move(tmp, path, true) {
            Err(e) if matches!(e.raw_os_error(), Some(n) if n == ERROR_FILENAME_EXCED_RANGE as i32
                || n == ERROR_INVALID_FUNCTION as i32 || n == ERROR_NOT_SUPPORTED as i32) => {}
            result => return result,
        }
    }
    fs::rename(tmp, path)
}

fn publish_file(tmp: &Path, path: &Path, commit: Commit<'_>) -> io::Result<io::Result<()>> {
    match commit {
        Commit::Checked(before, stage, receipt) => return recovery::publish_checked(tmp, path, before, stage, receipt),
        Commit::Replace => replace_file(tmp, path)?,
        Commit::PublishNew => publish_new(tmp, path)?,
        #[cfg(windows)]
        Commit::Create => rename_exclusive(tmp, path)?,
        // On volumes without hard links use an exclusive rename.
        #[cfg(not(windows))]
        Commit::Create => match fs::hard_link(tmp, path) {
            Ok(()) => { let _ = fs::remove_file(tmp); }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => rename_exclusive(tmp, path)?,
        },
    }
    Ok(sync_dir(parent_dir(path)))
}

/// Rename just the old opt-in, preserving unrelated and unknown settings.
/// A server that predates recovery or the safer deletion rules defaults to
/// disabled without the original key. Only the window migrates the file.
fn upgrade_assistant_access(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut settings: serde_json::Value = serde_json::from_slice(bytes)?;
    if let Some(mcp) = settings.get_mut("mcp").and_then(serde_json::Value::as_object_mut) {
        if let Some(enabled) = mcp.remove("enabled_v2").or_else(|| mcp.remove("enabled")) {
            mcp.insert("enabled_v3".into(), enabled);
            atomic_write(path, &serde_json::to_vec_pretty(&settings)?)?;
        }
    }
    Ok(())
}

/// When a previous file could not be read, only publish new data after its
/// owner moves it aside. A concurrent restore keeps its contents.
#[derive(Clone, Debug, Default)]
struct LoadGuard {
    unreadable: std::cell::Cell<bool>,
    unconfirmed: std::cell::Cell<Option<u64>>,
}

impl LoadGuard {
    fn set(&self, unreadable: bool) {
        self.unreadable.set(unreadable);
        self.unconfirmed.set(None);
    }
}

fn save_after_load(path: &Path, bytes: &[u8], guard: &LoadGuard) -> io::Result<()> {
    let exists_error = || io::Error::new(io::ErrorKind::AlreadyExists,
        format!("Move the unreadable {} to a backup before saving.", path.display()));
    let before = if let Some(previous) = guard.unconfirmed.get() {
        match recovery::existing(path)? {
            Some(current) if current != previous => return Err(exists_error()),
            Some(_) => {
                recovery::retry_confirmation(parent_dir(path), path)?;
                if previous == recovery::fingerprint(bytes) {
                    sync_dir(parent_dir(path))?;
                    guard.set(false);
                    return Ok(());
                }
                // Never re-read the baseline between verification and staging.
                Some(previous)
            }
            None => None, // Moved aside. Recreate only if the name stays free.
        }
    } else if guard.unreadable.get() {
        if path.try_exists()? { return Err(exists_error()); }
        None
    } else {
        recovery::existing(path)?
    };
    let durable = recovery::store(path, bytes, before).map_err(|error| {
        if guard.unreadable.get() && error.kind() == io::ErrorKind::AlreadyExists { exists_error() } else { error }
    })?;
    if durable {
        guard.set(false);
    } else {
        guard.unconfirmed.set(Some(recovery::fingerprint(bytes)));
    }
    Ok(())
}

/// Handle to the data directory.
#[derive(Clone, Debug)]
pub struct Storage {
    pub root: PathBuf,
    // A failed load must never turn into an autosave over the only copy.
    task_file_unreadable: LoadGuard,
    settings_file_unreadable: LoadGuard,
    legacy_grants: std::cell::Cell<bool>,
    calendar_file_unreadable: LoadGuard,
    plan_file_unreadable: LoadGuard,
    note_order_unreadable: LoadGuard,
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            task_file_unreadable: LoadGuard::default(),
            settings_file_unreadable: LoadGuard::default(),
            legacy_grants: false.into(),
            calendar_file_unreadable: LoadGuard::default(),
            plan_file_unreadable: LoadGuard::default(),
            note_order_unreadable: LoadGuard::default(),
        }
    }

    pub fn tasks_path(&self) -> PathBuf {
        self.root.join(TASKS_DIR).join(TASKS_FILE)
    }
    pub fn task_history_path(&self) -> PathBuf {
        self.root.join(TASKS_DIR).join(crate::history::tasks::FILE)
    }
    /// The Plan view's days (`plan`).
    pub fn plan_path(&self) -> PathBuf {
        self.root.join(TASKS_DIR).join(PLAN_FILE)
    }
    pub fn calendar_path(&self) -> PathBuf {
        self.root.join(CALENDAR_DIR).join(CALENDAR_FILE)
    }
    pub fn settings_path(&self) -> PathBuf {
        self.root.join(SETTINGS_DIR).join(SETTINGS_FILE)
    }
    /// The documents last opened from outside the Magnetite folder.
    pub fn recent_files_path(&self) -> PathBuf {
        self.root.join(SETTINGS_DIR).join(RECENT_FILES_FILE)
    }
    /// The order the user gave notes and folders in the sidebar.
    pub fn note_order_path(&self) -> PathBuf {
        self.root.join(SETTINGS_DIR).join(NOTE_ORDER_FILE)
    }
    pub fn notes_root(&self) -> PathBuf {
        self.root.join(NOTES_DIR)
    }
    /// Where exported tasks and calendars go.
    pub fn exports_dir(&self) -> PathBuf {
        self.root.join(EXPORTS_DIR)
    }

    /// Create the folders of the layout that are missing.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        let mut result = Ok(());
        for dir in SUBFOLDERS {
            if let Err(e) = ensure_dir(&self.root.join(dir)) {
                result = result.and(Err(e));
            }
        }
        result
    }

    /// Load the task store. A missing file yields a fresh store with defaults.
    /// A corrupt file is moved aside (`tasks.json.corrupt-<ts>`) so it is never
    /// silently overwritten, and a fresh store is returned with an error note.
    pub fn load_tasks(&self) -> (TaskStore, Option<String>) {
        let path = self.tasks_path();
        self.task_file_unreadable.set(false);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<TaskStore>(&bytes) {
                Ok(mut s) => {
                    s.normalize();
                    s.dirty = false;
                    (s, None)
                }
                Err(e) => {
                    let message = match self.quarantine(&path) {
                        Ok(backup) => {
                            // The fresh store must not replace a tasks.json restored meanwhile.
                            self.task_file_unreadable.set(true);
                            format!("Could not read tasks.json ({e}). The original is at {backup}")
                        }
                        Err(error) => {
                            self.task_file_unreadable.set(true);
                            format!("Could not preserve the unreadable tasks.json: {error}")
                        }
                    };
                    self.fresh_tasks(Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.fresh_tasks(None),
            Err(e) => {
                self.task_file_unreadable.set(true);
                self.fresh_tasks(Some(format!("Could not open tasks.json: {e}")))
            }
        }
    }

    fn fresh_tasks(&self, mut warning: Option<String>) -> (TaskStore, Option<String>) {
        let mut store = TaskStore::with_defaults();
        // The archive can survive deleting or restoring tasks.json.
        if let Err(e) = self.for_each_archived(|task| {
            store.next_id = store.next_id.max(task.id.saturating_add(1));
        }) {
            let detail = format!("Could not read the archive: {e}");
            warning = Some(warning.map_or_else(|| detail.clone(), |first| format!("{first}. {detail}")));
        }
        (store, warning)
    }

    fn quarantine(&self, path: &Path) -> io::Result<String> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%f");
        let backup = path.with_extension(format!("json.corrupt-{stamp}"));
        rename_exclusive(path, &backup)?;
        Ok(match sync_dir(parent_dir(path)) {
            Ok(()) => backup.display().to_string(),
            Err(e) => format!("{} (the drive could not confirm the backup: {e})", backup.display()),
        })
    }

    /// Save the store if dirty. Compact JSON keeps the file and the write
    /// buffer small. Clears the dirty flag on success.
    pub fn save_tasks(&self, store: &mut TaskStore) -> io::Result<()> {
        if !store.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(store).map_err(io::Error::other)?;
        save_after_load(&self.tasks_path(), &bytes, &self.task_file_unreadable)?;
        store.dirty = false;
        Ok(())
    }

    /// Load calendars and events. A missing file yields the starter
    /// calendars; an unreadable one is moved aside like `tasks.json`.
    pub fn load_events(&self) -> (EventStore, Option<String>) {
        let path = self.calendar_path();
        self.calendar_file_unreadable.set(false);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<EventStore>(&bytes) {
                Ok(mut s) => {
                    s.normalize();
                    s.dirty = false;
                    (s, None)
                }
                Err(e) => {
                    self.calendar_file_unreadable.set(true);
                    let message = match self.quarantine(&path) {
                        Ok(backup) => format!("Could not read calendar.json ({e}). The original is at {backup}"),
                        Err(error) => format!("Could not preserve the unreadable calendar.json: {error}"),
                    };
                    (EventStore::with_defaults(), Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut fresh = EventStore::with_defaults();
                // Written with the first event, not just for opening the app.
                fresh.dirty = false;
                (fresh, None)
            }
            Err(e) => {
                self.calendar_file_unreadable.set(true);
                (EventStore::with_defaults(), Some(format!("Could not open calendar.json: {e}")))
            }
        }
    }

    /// Save calendars and events if dirty; clears the dirty flag on success.
    pub fn save_events(&self, store: &mut EventStore) -> io::Result<()> {
        if !store.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(store).map_err(io::Error::other)?;
        save_after_load(&self.calendar_path(), &bytes, &self.calendar_file_unreadable)?;
        store.dirty = false;
        Ok(())
    }

    /// Load the plan. A missing file is an empty plan; an unreadable one is
    /// moved aside like `tasks.json` and never saved over.
    pub fn load_plan(&self) -> (Plan, Option<String>) {
        let path = self.plan_path();
        self.plan_file_unreadable.set(false);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Plan>(&bytes) {
                Ok(mut plan) => {
                    plan.dirty = false;
                    (plan, None)
                }
                Err(e) => {
                    self.plan_file_unreadable.set(true);
                    let message = match self.quarantine(&path) {
                        Ok(backup) => format!("Could not read plan.json ({e}). The original is at {backup}"),
                        Err(error) => format!("Could not preserve the unreadable plan.json: {error}"),
                    };
                    (Plan::default(), Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Plan::default(), None),
            Err(e) => {
                self.plan_file_unreadable.set(true);
                (Plan::default(), Some(format!("Could not open plan.json: {e}")))
            }
        }
    }

    /// Save the plan if it changed; clears its dirty flag on success.
    pub fn save_plan(&self, plan: &mut Plan) -> io::Result<()> {
        if !plan.dirty {
            return Ok(());
        }
        let text = plan.to_json().map_err(io::Error::other)?;
        save_after_load(&self.plan_path(), text.as_bytes(), &self.plan_file_unreadable)?;
        plan.dirty = false;
        Ok(())
    }

    /// Load the sidebar's note order. A missing file is no order (folders
    /// then notes, by name); an unreadable one is moved aside like
    /// `tasks.json` and never saved over.
    pub fn load_note_order(&self) -> (NoteOrder, Option<String>) {
        self.read_note_order(true)
    }

    /// The note order as the file has it, changing nothing: an unreadable
    /// file is left where it is (the window sets it aside when it starts)
    /// and not saved over. For assistants with the window closed.
    pub fn peek_note_order(&self) -> (NoteOrder, Option<String>) {
        self.read_note_order(false)
    }

    fn read_note_order(&self, set_aside: bool) -> (NoteOrder, Option<String>) {
        let path = self.note_order_path();
        self.note_order_unreadable.set(false);
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<NoteOrder>(&bytes) {
                Ok(order) => (order.bounded(), None),
                Err(e) => {
                    self.note_order_unreadable.set(true);
                    let message = match set_aside.then(|| self.quarantine(&path)) {
                        Some(Ok(backup)) => format!("Could not read the order of your notes ({e}). The file is kept at {backup}"),
                        Some(Err(error)) => format!("Could not preserve the unreadable {NOTE_ORDER_FILE}: {error}"),
                        None => format!("Could not read the order of your notes ({e}). Magnetite will set the file aside when it opens."),
                    };
                    (NoteOrder::default(), Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (NoteOrder::default(), None),
            Err(e) => {
                self.note_order_unreadable.set(true);
                (NoteOrder::default(), Some(format!("Could not open {NOTE_ORDER_FILE}: {e}")))
            }
        }
    }

    /// Save the note order if it changed; clears its dirty flag on success.
    pub fn save_note_order(&self, order: &mut NoteOrder) -> io::Result<()> {
        if !order.dirty {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&*order).map_err(io::Error::other)?;
        save_after_load(&self.note_order_path(), &bytes, &self.note_order_unreadable)?;
        order.dirty = false;
        Ok(())
    }

    pub fn load_settings(&self) -> (Settings, Option<String>) {
        let path = self.settings_path();
        self.legacy_grants.set(false);
        if recovery::blocked(&self.root, SETTINGS_DIR) {
            // Never apply stale assistant permissions or archive policy.
            self.settings_file_unreadable.set(true);
            let mut settings = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok()).unwrap_or_default();
            settings.mcp = Default::default();
            settings.auto_archive_days = 0;
            return (sanitize_settings(settings), Some("An interrupted settings save needs attention. Assistants and automatic archiving are paused.".into()));
        }
        self.settings_file_unreadable.set(false);
        let error = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(settings) => {
                    // Once the window closes, a still-running older MCP server
                    // can take the folder lock again. Retire its opt-in first.
                    let warning = if settings.mcp.enabled {
                        upgrade_assistant_access(&path, &bytes).err().map(|e| {
                            self.legacy_grants.set(true);
                            format!("Could not update assistant settings ({e}). Quit older assistants before closing Magnetite.")
                        })
                    } else {
                        None
                    };
                    return (sanitize_settings(settings), warning);
                }
                Err(error) => match self.quarantine(&path) {
                    Ok(backup) => {
                        // The recovery defaults must not replace a settings file restored meanwhile.
                        self.settings_file_unreadable.set(true);
                        format!("Could not read settings.json ({error}). Original saved at {backup}")
                    }
                    Err(error) => {
                        self.settings_file_unreadable.set(true);
                        format!("Could not preserve unreadable settings.json: {error}")
                    }
                }
            },
            // A first run, unless an unreadable copy was moved aside and its
            // replacement never saved (a crash, a failed save).
            Err(e) if e.kind() == io::ErrorKind::NotFound => match self.settings_set_aside() {
                Ok(false) => return (Settings::default(), None),
                Ok(true) => {
                    self.settings_file_unreadable.set(true);
                    "settings.json is missing and an unreadable copy was set aside earlier, so Magnetite started with assistants off and auto-archive paused.".to_owned()
                }
                Err(e) => {
                    self.settings_file_unreadable.set(true);
                    format!("Could not check the data folder for settings: {e}")
                }
            },
            Err(e) => {
                self.settings_file_unreadable.set(true);
                format!("Could not open settings.json: {e}")
            }
        };
        // Keep completed tasks active until the user chooses an archive policy
        // again, and assistants out until the user lets them in again: the
        // lost file may have allowed less than the defaults.
        let mcp = crate::model::McpSettings { enabled: false, ..Default::default() };
        (Settings { auto_archive_days: 0, mcp, ..Settings::default() }, Some(error))
    }

    /// Whether an unreadable settings.json was moved aside (see `quarantine`).
    /// Until settings are saved again, a missing file isn't a first run.
    pub fn settings_set_aside(&self) -> io::Result<bool> {
        let set_aside = format!("{SETTINGS_FILE}.corrupt-");
        let entries = match fs::read_dir(self.root.join(SETTINGS_DIR)) {
            // No folder yet: a first run, which makes it.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            entries => entries?,
        };
        for entry in entries {
            if entry?.file_name().to_string_lossy().starts_with(&set_aside) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn save_settings(&self, s: &Settings) -> io::Result<()> {
        let path = self.settings_path();
        if self.legacy_grants.get() {
            // An older server ignores pending saves. Retire its opt-in
            // before even staging a new policy if migration failed on load.
            match fs::read(&path) {
                Ok(current) => upgrade_assistant_access(&path, &current)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => self.settings_file_unreadable.set(true),
                Err(e) => return Err(e),
            }
            sync_dir(parent_dir(&path))?;
            self.legacy_grants.set(false);
        }
        let bytes = serde_json::to_vec_pretty(&*s.for_disk()).map_err(io::Error::other)?;
        save_after_load(&path, &bytes, &self.settings_file_unreadable)
    }

    /// Never follow a link planted inside the archive, including its root.
    pub fn archive_dir(&self, kind: &str, create: bool) -> io::Result<PathBuf> {
        if !crate::archive::Kind::ALL.iter().any(|k| k.label() == kind) {
            return Err(io::Error::other("Unknown archive folder"));
        }
        let mut path = self.root.clone();
        for name in [ARCHIVE_DIR, kind] {
            path.push(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if !meta.is_dir() => return Err(io::Error::other(format!("Archive/{kind} needs ordinary folders"))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if create {
                        fs::create_dir(&path)?;
                        confirm_new_dir(&path)?;
                    }
                }
                Err(e) => return Err(e),
                _ => {}
            }
        }
        if create { retry_creation(&path)?; }
        Ok(path)
    }

    pub fn archive_log(&self, kind: &str, create: bool) -> io::Result<PathBuf> {
        let path = self.archive_dir(kind, create)?.join(ARCHIVE_FILE);
        check_file(&path)?;
        if kind == TASKS_DIR {
            let old = self.root.join(TASKS_DIR).join(ARCHIVE_FILE);
            check_file(&old)?;
            if old.try_exists()? {
                if !create && !path.try_exists()? { return Ok(old); }
                if path.try_exists()? {
                    return Err(io::Error::other("Two task archives found. Keep both files and combine their lines in Archive/Tasks/archive.jsonl."));
                }
                rename_no_replace(&old, &path)?;
            }
        }
        Ok(path)
    }

    #[cfg(test)]
    pub fn archive_path(&self) -> PathBuf {
        self.archive_log(TASKS_DIR, true).unwrap()
    }

    #[cfg(test)]
    pub fn append_archive(&self, tasks: &[Task]) -> io::Result<()> {
        let records = tasks.iter().map(serde_json::to_vec).collect::<Result<Vec<_>, _>>()?;
        self.append_records(TASKS_DIR, &records)
    }

    /// Write one batch with a single replacement, retaining unrecognized
    /// records byte for byte. Exact retries after a crash are idempotent.
    pub fn append_records(&self, kind: &str, records: &[Vec<u8>]) -> io::Result<()> {
        if records.is_empty() { return Ok(()); }
        let path = self.archive_log(kind, true)?;
        #[cfg(unix)]
        let dir = File::open(path.parent().unwrap())?;
        let mut incoming = std::collections::HashMap::<&[u8], Vec<usize>>::new();
        for (i, bytes) in records.iter().enumerate() {
            incoming.entry(bytes).or_default().push(i);
        }
        let mut stored = vec![false; records.len()];
        atomic_replace(&path, Commit::Replace, |out| {
            self.archive_lines(kind, |line| {
                let bytes = record_bytes(line);
                if let Some(i) = incoming.get_mut(bytes).and_then(Vec::pop) {
                    stored[i] = true;
                } else if kind == TASKS_DIR && std::str::from_utf8(bytes).is_ok_and(|line| line.contains("\"positions\":")) {
                    // Startup can save the pruned plan but fail to save tasks.
                    // Keep the richer record on retry. All task and parent
                    // fields must still match, not just a possibly reused ID.
                    if let Ok(mut saved) = serde_json::from_slice::<crate::archive::SavedTask>(bytes) {
                        saved.clear_plan();
                        if let Some(i) = incoming.get_mut(serde_json::to_vec(&saved)?.as_slice()).and_then(Vec::pop) {
                            stored[i] = true;
                        }
                    }
                }
                out.write_all(line)?;
                if !line.ends_with(b"\n") { out.write_all(b"\n")?; }
                Ok(())
            })?;
            for (bytes, saved) in records.iter().zip(stored) {
                if !saved {
                    out.write_all(bytes)?;
                    out.write_all(b"\n")?;
                }
            }
            Ok(())
        })?;
        #[cfg(unix)]
        dir.sync_all().map_err(|e| io::Error::other(format!("Archive published but not confirmed on disk. Both copies were kept. Retry after fixing the drive error ({e}).")))?;
        Ok(())
    }

    pub fn archive_lines(&self, kind: &str, mut visit: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let file = match File::open(self.archive_log(kind, false)?) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 { return Ok(()); }
            visit(&line)?;
        }
    }

    pub fn for_each_archived(&self, mut f: impl FnMut(Task)) -> io::Result<()> {
        self.for_each_archived_record(|task, _| f(task))?;
        self.archive_lines("Lists", |line| {
            let list = serde_json::from_slice::<crate::archive::SavedList>(line)?;
            for item in list.tasks { f(item.task); }
            Ok(())
        })
    }

    pub fn for_each_archived_record(&self, mut f: impl FnMut(Task, &[u8])) -> io::Result<()> {
        self.archive_lines(TASKS_DIR, |line| {
            if let Ok(task) = serde_json::from_slice::<Task>(line) { f(task, record_bytes(line)); }
            Ok(())
        })
    }

    #[cfg(test)]
    pub fn remove_from_archive(&self, record: &[u8]) -> io::Result<()> {
        self.remove_records(TASKS_DIR, &[record_bytes(record).to_vec()])
    }

    /// Only remove exact records after the corresponding store was saved.
    pub fn remove_records(&self, kind: &str, records: &[Vec<u8>]) -> io::Result<()> {
        if records.is_empty() { return Ok(()); }
        let path = self.archive_log(kind, true)?;
        let mut remove = std::collections::HashMap::<&[u8], usize>::new();
        for record in records { *remove.entry(record).or_default() += 1; }
        atomic_replace(&path, Commit::Replace, |out| {
            self.archive_lines(kind, |line| {
                match remove.get_mut(record_bytes(line)) {
                    Some(n) if *n > 0 => *n -= 1,
                    _ => out.write_all(line)?,
                }
                Ok(())
            })?;
            if remove.values().any(|&n| n != 0) {
                return Err(io::Error::other("The archive changed. Refresh and retry."));
            }
            Ok(())
        })
    }
}

fn check_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        _ => Err(io::Error::other("Archive records must be ordinary files")),
    }
}

/// A record without its line ending.
pub fn record_bytes(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Stable fingerprint of one archive record (FNV-1a over its bytes).
pub fn record_fingerprint(record: &[u8]) -> u64 {
    recovery::fingerprint(record_bytes(record))
}

/// The title bar preference alone, read before the window exists. Unlike
/// [`Storage::load_settings`] this never moves an unreadable file aside: the
/// full load that follows reports and preserves it.
pub fn peek_standard_title_bar(root: &Path) -> bool {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct TitleBar {
        standard_title_bar: bool,
    }
    fs::read(root.join(SETTINGS_DIR).join(SETTINGS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<TitleBar>(&bytes).ok())
        .is_some_and(|t| t.standard_title_bar)
}

/// The settings saved in `file`, read only: a file that is missing or
/// can't be read gives `None` and stays exactly as it is (the window's full
/// load reports and preserves it).
pub fn peek_settings(file: &Path) -> Option<Settings> {
    let bytes = fs::read(file).ok()?;
    serde_json::from_slice::<Settings>(&bytes).ok().map(sanitize_settings)
}

/// Clamp settings loaded from disk to sane ranges (hand edits, old versions).
pub fn sanitize_settings(mut s: Settings) -> Settings {
    let d = Settings::default();
    // Settings from before font choices: "System fonts" off meant egui's own font.
    if s.legacy_system_fonts.take() == Some(false) && s.fonts == d.fonts {
        let builtin = crate::fonts::Preset::Builtin.id();
        s.fonts.interface = builtin.into();
        s.fonts.notes = builtin.into();
        s.fonts.headings = builtin.into();
    }
    crate::fonts::sanitize(&mut s.fonts);
    if !(0.2..=5.0).contains(&s.zoom) || !s.zoom.is_finite() {
        s.zoom = d.zoom;
    }
    if !(8.0..=40.0).contains(&s.editor_font_size) || !s.editor_font_size.is_finite() {
        s.editor_font_size = d.editor_font_size;
    }
    if !(300.0..=4000.0).contains(&s.editor_max_width) || !s.editor_max_width.is_finite() {
        s.editor_max_width = d.editor_max_width;
    }
    if !(3..=15).contains(&s.link_suggestion_rows) {
        s.link_suggestion_rows = d.link_suggestion_rows;
    }
    if !(0.2..=60.0).contains(&s.autosave_secs) || !s.autosave_secs.is_finite() {
        s.autosave_secs = d.autosave_secs;
    }
    if !(120.0..=600.0).contains(&s.sidebar_width) || !s.sidebar_width.is_finite() {
        s.sidebar_width = d.sidebar_width;
    }
    if !crate::model::TOOLTIP_DELAY_MS.contains(&s.tooltip_delay_ms) {
        s.tooltip_delay_ms = d.tooltip_delay_ms;
    }
    s.reminder_snooze_min = s.reminder_snooze_min.clamp(1, crate::model::MAX_REMINDER_SNOOZE_MIN);
    s.pomodoro_work_min = s.pomodoro_work_min.clamp(1, 180);
    s.pomodoro_short_break_min = s.pomodoro_short_break_min.clamp(1, 60);
    s.pomodoro_long_break_min = s.pomodoro_long_break_min.clamp(1, 120);
    s.pomodoro_long_every = s.pomodoro_long_every.clamp(1, 12);
    s.auto_urgent_days = s.auto_urgent_days.min(60);
    if !crate::model::CALENDAR_HOUR_HEIGHT.contains(&s.calendar_hour_height) || !s.calendar_hour_height.is_finite() {
        s.calendar_hour_height = d.calendar_hour_height;
    }
    s.calendar_day_start = s.calendar_day_start.min(23);
    s.calendar_event_minutes = s.calendar_event_minutes.clamp(5, 24 * 60);
    s.calendar_alert_min = s.calendar_alert_min.map(|m| m.min(7 * 24 * 60));
    s.image_width = s.image_width.clamp(*crate::model::IMAGE_WIDTH_PCT.start(), *crate::model::IMAGE_WIDTH_PCT.end());
    if !crate::model::IMAGE_MAX_HEIGHT.contains(&s.image_max_height) || !s.image_max_height.is_finite() {
        s.image_max_height = d.image_max_height;
    }
    // A hand-edited folder that can't be a notebook-relative path falls back.
    match crate::notes::images::clean_folder(&s.image_folder) {
        Some(folder) => s.image_folder = folder,
        None => s.image_folder = d.image_folder.clone(),
    }
    // The task view is saved by id; `view` holds one older versions know.
    if let Some(view) = crate::model::ViewMode::from_id(&s.task_view) {
        s.view = view;
    }
    s.task_view = s.view.id().to_owned();
    if !s.tasks_section && !s.notes_section && !s.calendar_section {
        // A hand-edited file can't leave the window empty.
        s.tasks_section = true;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Magnetite folder of its own for one test, with the layout's folders.
    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tempo-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Storage::new(p.clone()).ensure_dirs().unwrap();
        p
    }

    /// An empty folder of its own for one test.
    fn plain_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tempo-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    // Unix: a file is removed while it's open (Windows may hold the name
    // until the last handle closes).
    #[cfg(unix)]
    #[test]
    fn a_lock_file_its_holder_removed_is_never_locked_beside_the_one_there_now() {
        let dir = plain_dir("lock-identity");
        let path = dir.join(LOCK_FILE);
        let holder = lock_data_dir(&dir).unwrap();
        // Another window opens the file, then pauses before locking it.
        let paused = open_lock(&path).unwrap();
        // The holder removes the file while it holds it (a folder emptied by
        // a move), and a third window locks a new one.
        fs::remove_file(&path).unwrap();
        drop(holder);
        let third = lock_data_dir(&dir).unwrap();
        // The paused window goes on, and finds the folder taken.
        assert_eq!(lock_opened(paused, &path, &dir).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(third);
        // Once it's free, the lock is on the file the folder holds.
        let again = lock_data_dir(&dir).unwrap();
        assert!(same_file(&again.metadata().unwrap(), &fs::metadata(&path).unwrap()));
        drop(again);
        // The holder removed the folder too: nothing is made again.
        let paused = open_lock(&path).unwrap();
        let holder = lock_data_dir(&dir).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
        drop(holder);
        assert_eq!(lock_opened(paused, &path, &dir).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!dir.exists());
    }

    #[test]
    fn an_exclusive_copy_never_renames_over_another_editors_file() {
        let dir = plain_dir("exclusive-copy");
        let draft = dir.join("draft");
        let path = dir.join("note");
        fs::write(&draft, "mine").unwrap();
        REPLACE_CLAIM.set(true);
        assert!(copy_exclusive(&draft, &path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"successor");
        assert_eq!(fs::read(&draft).unwrap(), b"mine");
        assert_eq!(fs::read(path.with_extension("claimed")).unwrap(), b"mine");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rename_without_an_exclusive_rename_never_replaces_a_name_taken() {
        let dir = plain_dir("rename-claiming");
        fs::write(dir.join("a"), "a").unwrap();
        fs::write(dir.join("taken"), "kept").unwrap();
        assert_eq!(rename_claiming(&dir.join("a"), &dir.join("taken")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(dir.join("taken")).unwrap(), "kept");
        rename_claiming(&dir.join("a"), &dir.join("b")).unwrap();
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "a");
        assert!(!dir.join("a").exists());
        // Folders, onto a free name and onto a taken one.
        fs::create_dir_all(dir.join("f/inner")).unwrap();
        fs::create_dir(dir.join("g")).unwrap();
        assert_eq!(rename_claiming(&dir.join("f"), &dir.join("g")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        rename_claiming(&dir.join("f"), &dir.join("h")).unwrap();
        assert!(dir.join("h/inner").is_dir() && !dir.join("f").exists());
        // A link can't be hard-linked: it takes the placeholder way.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("b", dir.join("l")).unwrap();
            assert_eq!(rename_claiming(&dir.join("l"), &dir.join("taken")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_to_string(dir.join("taken")).unwrap(), "kept");
            rename_claiming(&dir.join("l"), &dir.join("m")).unwrap();
            assert_eq!(fs::read_link(dir.join("m")).unwrap(), Path::new("b"));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// A move that fails takes back only its own placeholder: a file a
    /// sync app put at the name meanwhile stays.
    #[test]
    fn a_failed_move_never_removes_what_took_its_placeholders_place() {
        let dir = plain_dir("rename-rollback");
        let placeholder = dir.join("claimed");
        let made = entry_identity(&fs::OpenOptions::new().write(true).create_new(true).open(&placeholder).unwrap().metadata().unwrap());
        fs::write(dir.join("theirs.tmp"), "someone else's").unwrap();
        fs::rename(dir.join("theirs.tmp"), &placeholder).unwrap();
        remove_own(&placeholder, made, false);
        assert_eq!(fs::read_to_string(&placeholder).unwrap(), "someone else's");
        // Still its own: it goes.
        let mine = dir.join("mine");
        let made = entry_identity(&fs::OpenOptions::new().write(true).create_new(true).open(&mine).unwrap().metadata().unwrap());
        remove_own(&mine, made, false);
        assert!(!mine.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn title_bar_peek_reads_only_the_preference_and_never_moves_the_file() {
        let dir = tmpdir("title-bar-peek");
        assert!(!peek_standard_title_bar(&dir), "a missing file means the integrated bar");
        let storage = Storage::new(dir.clone());
        storage.save_settings(&Settings { standard_title_bar: true, ..Settings::default() }).unwrap();
        assert!(peek_standard_title_bar(&dir));
        let path = storage.settings_path();
        fs::write(&path, b"{ not json").unwrap();
        assert!(!peek_standard_title_bar(&dir));
        // The full load, not the peek, reports and preserves an unreadable file.
        assert_eq!(fs::read(&path).unwrap(), b"{ not json");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sidebar_sections_and_toolbar_choices_survive_a_restart() {
        use crate::customize::{default_tools, NoteNav, SidebarLayout, TaskNav};
        let dir = tmpdir("layout-choices");
        let storage = Storage::new(dir.clone());
        let mut tasks = SidebarLayout::default().items::<TaskNav>();
        tasks.rotate_left(6); // Lists and Tags first
        tasks[3].1 = false;
        let settings = Settings {
            notes_section: false,
            task_sidebar: SidebarLayout::from_items(&tasks),
            note_sidebar: SidebarLayout::default().with_shown(NoteNav::Home, true),
            note_toolbar: ["link", "bold", "table"].map(String::from).to_vec(),
            ..Settings::default()
        };
        storage.save_settings(&settings).unwrap();
        let (loaded, error) = Storage::new(dir.clone()).load_settings();
        assert!(error.is_none());
        assert_eq!(loaded, settings);
        assert_eq!(loaded.task_sidebar.items::<TaskNav>(), tasks);

        // Every section off can only come from a hand edit; Tasks comes back.
        fs::write(storage.settings_path(), br#"{"tasks_section": false, "notes_section": false, "calendar_section": false, "note_toolbar": ["bold", "glitter"]}"#).unwrap();
        let (loaded, _) = Storage::new(dir.clone()).load_settings();
        assert!(loaded.tasks_section && !loaded.notes_section && !loaded.calendar_section);
        assert_eq!(crate::customize::tools(&loaded.note_toolbar), [crate::customize::Tool::Bold]);
        assert_ne!(loaded.note_toolbar, default_tools());
        // A settings file from before the Calendar section turns it on.
        fs::write(storage.settings_path(), br#"{"tasks_section": false}"#).unwrap();
        let (loaded, _) = Storage::new(dir.clone()).load_settings();
        assert!(!loaded.tasks_section && loaded.calendar_section && loaded.notes_section);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn roundtrip_and_archive() {
        let dir = tmpdir("storage");
        let st = Storage::new(dir.clone());
        let (mut store, err) = st.load_tasks();
        assert!(err.is_none());
        let l = store.inbox_id();
        let id = store.add_task(l, "hello");
        st.save_tasks(&mut store).unwrap();
        assert!(!store.dirty);
        let (back, _) = st.load_tasks();
        assert_eq!(back.task(id).unwrap().title, "hello");

        st.append_archive(std::slice::from_ref(back.task(id).unwrap())).unwrap();
        let mut n = 0;
        st.for_each_archived(|_| n += 1).unwrap();
        assert_eq!(n, 1);
        st.remove_from_archive(&serde_json::to_vec(back.task(id).unwrap()).unwrap()).unwrap();
        let mut n = 0;
        st.for_each_archived(|_| n += 1).unwrap();
        assert_eq!(n, 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_plan_is_saved_beside_the_tasks_and_read_back() {
        let dir = tmpdir("plan");
        let storage = Storage::new(dir.clone());
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        let (plan, error) = storage.load_plan();
        assert!(error.is_none() && plan.day(day).is_empty(), "no file yet: an empty plan");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Exam");
        let mut plan = Plan::default();
        plan.plan(store.task(id).unwrap(), day, None);
        storage.save_plan(&mut plan).unwrap();
        assert!(!plan.dirty);
        assert_eq!(storage.plan_path(), dir.join(TASKS_DIR).join(PLAN_FILE));
        let (back, error) = storage.load_plan();
        assert!(error.is_none());
        assert_eq!(back.day(day), plan.day(day));
        assert!(!back.dirty);
        // Nothing changed: nothing is written.
        fs::remove_file(storage.plan_path()).unwrap();
        storage.save_plan(&mut plan).unwrap();
        assert!(!storage.plan_path().exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_note_order_saves_only_when_changed_and_an_unreadable_one_is_kept_aside() {
        use crate::model::At;
        let dir = tmpdir("note-order");
        let storage = Storage::new(dir.clone());
        assert_eq!(storage.note_order_path(), dir.join(SETTINGS_DIR).join(NOTE_ORDER_FILE));
        let (mut order, error) = storage.load_note_order();
        assert!(error.is_none());
        storage.save_note_order(&mut order).unwrap();
        assert!(!storage.note_order_path().exists(), "nothing changed: nothing written");
        assert!(order.place("", &["A", "B"], "B", At::Start));
        storage.save_note_order(&mut order).unwrap();
        assert!(!order.dirty);
        let (back, error) = storage.load_note_order();
        assert!(error.is_none());
        assert_eq!(back.rank("", "B"), Some(0));

        fs::write(storage.note_order_path(), b"[broken").unwrap();
        let (mut order, error) = storage.load_note_order();
        assert!(error.unwrap().contains("order of your notes"));
        assert_eq!(order.rank("", "B"), None);
        let kept = fs::read_dir(dir.join(SETTINGS_DIR))
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().starts_with("note-order.json.corrupt-"))
            .expect("the original, kept aside");
        assert_eq!(fs::read(kept.path()).unwrap(), b"[broken");
        // A file put back meanwhile isn't saved over.
        fs::write(storage.note_order_path(), b"theirs").unwrap();
        assert!(order.place("", &["A", "B"], "B", At::Start));
        assert!(storage.save_note_order(&mut order).is_err());
        assert_eq!(fs::read(storage.note_order_path()).unwrap(), b"theirs");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unreadable_plan_is_kept_aside_and_never_saved_over() {
        let dir = tmpdir("plan-corrupt");
        let storage = Storage::new(dir.clone());
        fs::write(storage.plan_path(), b"{ not json").unwrap();
        let (mut plan, error) = storage.load_plan();
        assert!(error.unwrap().contains("plan.json"));
        assert!(!storage.plan_path().exists());
        let kept = fs::read_dir(dir.join(TASKS_DIR))
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.file_name().to_string_lossy().starts_with("plan.json.corrupt-"))
            .expect("the original, kept aside");
        assert_eq!(fs::read(kept.path()).unwrap(), b"{ not json");
        // A file put back meanwhile isn't saved over.
        fs::write(storage.plan_path(), b"theirs").unwrap();
        plan.dirty = true;
        assert!(storage.save_plan(&mut plan).is_err());
        assert_eq!(fs::read(storage.plan_path()).unwrap(), b"theirs");
        fs::remove_file(storage.plan_path()).unwrap();
        storage.save_plan(&mut plan).unwrap();
        assert!(storage.plan_path().is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_plan_view_is_kept_where_older_versions_can_still_read_the_settings() {
        use crate::model::ViewMode;
        let dir = tmpdir("plan-settings");
        let storage = Storage::new(dir.clone());
        let settings = Settings { view: ViewMode::Plan, ..Settings::default() };
        storage.save_settings(&settings).unwrap();
        let text = fs::read_to_string(storage.settings_path()).unwrap();
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(raw["view"], "List", "a view older versions know");
        assert_eq!(raw["task_view"], "plan");
        let (back, error) = storage.load_settings();
        assert!(error.is_none());
        assert_eq!(back.view, ViewMode::Plan);
        // A file from before the Plan view keeps its view.
        fs::write(storage.settings_path(), br#"{"view":"Matrix"}"#).unwrap();
        assert_eq!(storage.load_settings().0.view, ViewMode::Matrix);
        // A view this version doesn't know (a newer one's) opens the list.
        fs::write(storage.settings_path(), br#"{"view":"Timeline","task_view":"timeline"}"#).unwrap();
        let (back, error) = storage.load_settings();
        assert!(error.is_none(), "{error:?}");
        assert_eq!(back.view, ViewMode::List);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let dir = tmpdir("corrupt");
        let st = Storage::new(dir.clone());
        fs::write(st.tasks_path(), b"{ not json").unwrap();
        let (store, err) = st.load_tasks();
        assert!(err.is_some());
        assert!(!store.lists.is_empty());
        assert!(!st.tasks_path().exists());
        let quarantined = fs::read_dir(dir.join(TASKS_DIR)).unwrap().filter_map(|e| e.ok()).any(|e| {
            e.file_name().to_string_lossy().starts_with("tasks.json.corrupt-")
        });
        assert!(quarantined);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn interrupted_archive_retry_keeps_one_copy_and_preserves_other_records() {
        let dir = tmpdir("archive-retry");
        let storage = Storage::new(dir.clone());
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Exam");
        let batch = std::slice::from_ref(store.task(id).unwrap());
        let original = b"unrecognized prior record\n";
        fs::write(storage.archive_path(), original).unwrap();
        storage.append_archive(batch).unwrap();
        storage.append_archive(batch).unwrap();
        let mut count = 0;
        storage.for_each_archived(|_| count += 1).unwrap();
        assert_eq!(count, 1);
        storage.remove_from_archive(&serde_json::to_vec(&batch[0]).unwrap()).unwrap();
        assert_eq!(fs::read(storage.archive_path()).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn archive_retains_distinct_tasks_with_reused_ids() {
        let dir = tmpdir("archive-id-reuse");
        let storage = Storage::new(dir.clone());
        let old = Task::new(2, 1, "Old essay");
        let recent = Task::new(2, 1, "New lab report");
        for task in [&old, &recent, &recent] {
            storage.append_archive(std::slice::from_ref(task)).unwrap();
        }
        storage.remove_from_archive(&serde_json::to_vec(&recent).unwrap()).unwrap();
        let mut remaining = Vec::new();
        storage.for_each_archived(|task| remaining.push(task)).unwrap();
        assert_eq!(remaining, [old]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn archive_retry_writes_each_record_of_a_batch_sharing_an_id() {
        let dir = tmpdir("archive-batch-id");
        let storage = Storage::new(dir.clone());
        let a = Task::new(5, 1, "Draft");
        let b = Task::new(5, 1, "Final");
        storage.append_archive(std::slice::from_ref(&b)).unwrap();
        storage.append_archive(&[a.clone(), b.clone()]).unwrap();
        storage.append_archive(&[a.clone(), b.clone()]).unwrap();
        let mut titles = Vec::new();
        storage.for_each_archived(|task| titles.push(task.title)).unwrap();
        assert_eq!(titles, ["Final", "Draft"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_a_record_keeps_records_that_decode_the_same() {
        let dir = tmpdir("archive-unknown-field");
        let storage = Storage::new(dir.clone());
        let task = Task::new(3, 1, "Essay");
        let plain = serde_json::to_vec(&task).unwrap();
        let mut value = serde_json::to_value(&task).unwrap();
        value["field_from_a_newer_version"] = serde_json::json!(true);
        let extended = serde_json::to_vec(&value).unwrap();
        fs::write(storage.archive_path(), [&plain[..], b"\n", &extended[..], b"\n"].concat()).unwrap();
        let mut records = Vec::new();
        storage.for_each_archived_record(|_, record| records.push(record.to_vec())).unwrap();
        assert_eq!(records, [plain.clone(), extended.clone()]);
        storage.remove_from_archive(&records[1]).unwrap();
        assert_eq!(fs::read(storage.archive_path()).unwrap(), [&plain[..], b"\n"].concat());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn archive_rewrite_keeps_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir("archive-perms");
        let storage = Storage::new(dir.clone());
        fs::write(storage.archive_path(), b"").unwrap();
        fs::set_permissions(storage.archive_path(), fs::Permissions::from_mode(0o600)).unwrap();
        storage.append_archive(&[Task::new(1, 1, "Private")]).unwrap();
        let mode = fs::metadata(storage.archive_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_save_keeps_an_unreadable_file_armed_until_it_commits() {
        let dir = tmpdir("recovery-guard");
        let storage = Storage::new(dir.clone());
        fs::create_dir(storage.tasks_path()).unwrap();
        let (mut store, _) = storage.load_tasks();
        store.dirty = true;
        // Moved aside, then a failed write: the guard must stay armed.
        fs::remove_dir(storage.tasks_path()).unwrap();
        fs::create_dir_all(dir.join("blocker")).unwrap();
        let blocked = Storage { root: dir.join("missing-parent-file").join("x"), ..storage.clone() };
        fs::write(dir.join("missing-parent-file"), b"not a folder").unwrap();
        assert!(blocked.save_tasks(&mut store).is_err());
        assert!(blocked.task_file_unreadable.unreadable.get());
        // The original returns before the next autosave: it is not replaced.
        fs::write(storage.tasks_path(), b"original").unwrap();
        assert!(storage.save_tasks(&mut store).is_err());
        assert_eq!(fs::read(storage.tasks_path()).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_settings_preserve_archive_policy_and_original_file() {
        let dir = tmpdir("settings-recovery");
        let storage = Storage::new(dir.clone());
        storage.ensure_dirs().unwrap();
        fs::write(storage.settings_path(), b"invalid preferences").unwrap();
        let (s, warning) = storage.load_settings();
        assert!(!s.mcp.enabled, "assistants stay out until the user lets them in again");
        assert!(warning.is_some());
        assert_eq!(s.auto_archive_days, 0);
        let backup = fs::read_dir(dir.join(SETTINGS_DIR)).unwrap().next().unwrap().unwrap().path();
        assert_ne!(backup, storage.settings_path());
        assert_eq!(fs::read(backup).unwrap(), b"invalid preferences");
        fs::create_dir(storage.settings_path()).unwrap();
        assert!(storage.load_settings().1.is_some());
        assert!(storage.save_settings(&s).is_err());
        fs::remove_dir(storage.settings_path()).unwrap();
        fs::write(storage.settings_path(), b"restored original").unwrap();
        assert!(storage.save_settings(&s).is_err());
        assert_eq!(fs::read(storage.settings_path()).unwrap(), b"restored original");
        fs::remove_file(storage.settings_path()).unwrap();
        storage.save_settings(&s).unwrap();
        storage.save_settings(&Settings { auto_archive_days: 7, ..s }).unwrap();
        assert_eq!(storage.load_settings().0.auto_archive_days, 7);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_set_aside_but_never_replaced_stay_safe() {
        let dir = tmpdir("settings-set-aside");
        // A folder not made yet holds nothing set aside.
        assert!(!Storage::new(dir.join("not yet")).settings_set_aside().unwrap());
        let storage = Storage::new(dir.clone());
        let (first, warning) = storage.load_settings();
        assert!(!first.mcp.enabled && warning.is_none(), "a first run gets the recommended settings, assistants off");
        assert_eq!(first.auto_archive_days, crate::model::Settings::default().auto_archive_days);
        fs::write(storage.settings_path(), b"{ broken").unwrap();
        assert!(storage.load_settings().1.is_some());
        // The window stopped before saving the recovered settings.
        let (s, warning) = storage.load_settings();
        assert!(warning.is_some());
        assert!(!s.mcp.enabled, "still no assistants");
        assert_eq!(s.auto_archive_days, 0);
        storage.save_settings(&s).unwrap();
        assert_eq!(storage.load_settings(), (s, None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unconfirmed_permission_migration_is_retried_before_a_policy_change() {
        let dir = tmpdir("permission-migration");
        let storage = Storage::new(dir.clone());
        let path = storage.settings_path();
        let legacy = br#"{"mcp":{"enabled_v2":true}}"#;
        fs::write(&path, legacy).unwrap();
        FAIL_AFTER.set(Some(path.clone()));
        let (mut settings, warning) = storage.load_settings();
        assert!(warning.is_some() && storage.legacy_grants.get());
        fs::write(&path, legacy).unwrap();
        settings.mcp.enabled = false;
        assert!(storage.save_settings(&settings).is_err());
        assert!(!recovery::blocked(&dir, SETTINGS_DIR));
        let disk: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(disk["mcp"].get("enabled_v2").is_none());
        FAIL_AFTER.set(None);
        storage.save_settings(&settings).unwrap();
        assert!(!storage.load_settings().0.mcp.enabled);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_move_reports_an_unconfirmed_destination_without_repeating_the_move() {
        let dir = tmpdir("move-confirmation");
        let from = dir.join("A");
        let to = dir.join(NOTES_DIR).join("B");
        fs::write(&from, b"text").unwrap();
        FAIL_AFTER.set(Some(to.clone()));
        rename_no_replace(&from, &to).unwrap();
        FAIL_AFTER.set(None);
        assert!(!from.exists());
        assert_eq!(fs::read(to).unwrap(), b"text");
        assert!(take_warnings().iter().any(|m| m.contains(NOTES_DIR)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_confirmation_never_repeats_a_published_edit() {
        let dir = tmpdir("confirmation");
        let storage = Storage::new(dir.clone());
        let path = storage.tasks_path();
        let (mut store, _) = storage.load_tasks();
        let id = store.add_task(store.inbox_id(), "Once");
        storage.task_file_unreadable.set(true);
        FAIL_AFTER.set(Some(path.clone()));
        storage.save_tasks(&mut store).unwrap();
        assert!(!store.dirty);
        assert_eq!(take_warnings().len(), 1);
        assert!(recovery::blocked(&dir, TASKS_DIR));
        assert!(recovery::recover(&dir).iter().any(|notice| !notice.saved));
        assert!(recovery::blocked(&dir, TASKS_DIR));
        let published = fs::read(&path).unwrap();
        assert_eq!(serde_json::from_slice::<TaskStore>(&published).unwrap().task(id).unwrap().title, "Once");
        FAIL_AFTER.set(None);
        fs::write(&path, "restored").unwrap();
        store.dirty = true;
        assert!(storage.save_tasks(&mut store).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"restored");
        fs::write(&path, published).unwrap();
        storage.save_tasks(&mut store).unwrap();
        assert!(!storage.task_file_unreadable.unreadable.get());
        assert!(storage.task_file_unreadable.unconfirmed.get().is_none());

        assert!(!recovery::blocked(&dir, TASKS_DIR));
        storage.task_file_unreadable.unconfirmed.set(Some(recovery::fingerprint(&fs::read(&path).unwrap())));
        fs::rename(&path, dir.join("Aside")).unwrap();
        store.dirty = true;
        storage.save_tasks(&mut store).unwrap();
        assert!(path.exists());

        let notebook = storage.notes_root().join("Later");
        FAIL_AFTER.set(Some(notebook.clone()));
        assert!(ensure_dir(&notebook).is_err());
        assert!(ensure_dir(&notebook.join("Nested")).is_err());
        FAIL_AFTER.set(None);
        ensure_dir(&notebook.join("Nested")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_resume_choice_keeps_the_rest_of_settings() {
        let s: Settings = serde_json::from_str(r#"{"zoom":1.25,"resume":{"selection":{"Smart":"Future"}}}"#).unwrap();
        assert!(s.resume.is_none());
        assert_eq!(s.zoom, 1.25);
    }

    #[test]
    fn recovery_defaults_do_not_replace_settings_restored_after_quarantine() {
        let dir = tmpdir("settings-restored");
        let storage = Storage::new(dir.clone());
        fs::write(storage.settings_path(), b"{ broken").unwrap();
        let (defaults, warning) = storage.load_settings();
        assert!(warning.is_some());
        fs::write(storage.settings_path(), b"{\"zoom\": 1.5}").unwrap();
        assert_eq!(storage.save_settings(&defaults).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(storage.settings_path()).unwrap(), b"{\"zoom\": 1.5}");
        fs::remove_dir_all(dir).unwrap();
    }

    /// Allow or deny deleting `path` with a macOS ACL. Called directly
    /// rather than through `chmod`, because a child process would briefly
    /// share the lock file of a test running beside this one.
    #[cfg(target_os = "macos")]
    fn deny_delete(path: &Path, deny: bool) -> io::Result<()> {
        use std::ffi::{c_char, c_int, c_void, CString};
        use std::os::unix::ffi::OsStrExt;
        extern "C" {
            fn acl_init(count: c_int) -> *mut c_void;
            fn acl_from_text(text: *const c_char) -> *mut c_void;
            fn acl_set_file(path: *const c_char, kind: c_int, acl: *mut c_void) -> c_int;
            fn acl_free(object: *mut c_void) -> c_int;
        }
        const ACL_TYPE_EXTENDED: c_int = 0x100;
        const DENY: &std::ffi::CStr = c"!#acl 1\ngroup:ABCDEFAB-CDEF-ABCD-EFAB-CDEF0000000C:everyone:12:deny:delete\n";
        let path = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
        // SAFETY: both strings are NUL-terminated, and the ACL is freed once set.
        unsafe {
            let acl = if deny { acl_from_text(DENY.as_ptr()) } else { acl_init(0) };
            if acl.is_null() {
                return Err(io::Error::last_os_error());
            }
            let status = acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, acl);
            let error = io::Error::last_os_error();
            acl_free(acl);
            if status == 0 { Ok(()) } else { Err(error) }
        }
    }

    // A macOS ACL lets the hard link succeed while the temporary file's
    // unlink is denied, which is the cleanup failure this test needs.
    #[cfg(target_os = "macos")]
    #[test]
    fn published_create_survives_temporary_file_cleanup_failure() {
        let dir = plain_dir("cleanup-failure");
        let path = dir.join("Created.md");
        let mut temporary = PathBuf::new();
        let result = atomic_replace(&path, Commit::Create, |out| {
            out.write_all(b"complete note")?;
            temporary = fs::read_dir(&dir)?.next().unwrap()?.path();
            deny_delete(&temporary, true)
        });
        let published = fs::read(&path);
        assert!(temporary.is_file(), "the temporary name survived the denied unlink");
        deny_delete(&temporary, false).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(published.unwrap(), b"complete note");
        assert!(result.is_ok(), "creation already published the note: {result:?}");
    }

    #[test]
    fn create_commit_preserves_a_destination_restored_during_the_write() {
        let dir = plain_dir("settings-commit");
        let path = dir.join(SETTINGS_FILE);
        let error = atomic_replace(&path, Commit::Create, |out| {
            out.write_all(b"recovered settings")?;
            fs::write(&path, b"restored original")
        }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"restored original");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_task_store_survives_autosave() {
        let dir = tmpdir("unreadable");
        let storage = Storage::new(dir.clone());
        fs::create_dir(storage.tasks_path()).unwrap();
        let (mut store, error) = storage.load_tasks();
        assert!(error.is_some());
        assert!(storage.save_tasks(&mut store).is_err());
        assert!(storage.tasks_path().is_dir());
        fs::remove_dir(storage.tasks_path()).unwrap();
        storage.save_tasks(&mut store).unwrap();
        assert!(storage.tasks_path().is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_one_writer_per_data_directory() {
        let dir = tmpdir("lock");
        let first = lock_data_dir(&dir).unwrap();
        assert_eq!(lock_data_dir(&dir).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(first);
        drop(lock_data_dir(&dir).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_sanitized() {
        let s = Settings { zoom: 99.0, editor_font_size: f32::NAN, ..Default::default() };
        let s = sanitize_settings(s);
        assert_eq!(s.zoom, 1.0);
        assert_eq!(s.editor_font_size, Settings::default().editor_font_size);
    }

    #[test]
    fn settings_from_before_font_choices_keep_their_font() {
        let dir = tmpdir("legacy-fonts");
        let storage = Storage::new(dir.clone());
        storage.ensure_dirs().unwrap();
        fs::write(storage.settings_path(), br#"{"system_fonts": false, "zoom": 1.25}"#).unwrap();
        let (s, error) = storage.load_settings();
        assert!(error.is_none());
        assert_eq!((s.fonts.interface.as_str(), s.fonts.notes.as_str(), s.fonts.code.as_str()), ("builtin", "builtin", "builtin"));
        assert_eq!(s.legacy_system_fonts, None);
        storage.save_settings(&s).unwrap();
        let saved = fs::read_to_string(storage.settings_path()).unwrap();
        assert!(!saved.contains("system_fonts"), "the old key isn't written again");
        assert_eq!(storage.load_settings().0, s);

        // A choice from a later version falls back instead of breaking the file.
        fs::write(storage.settings_path(), br#"{"system_fonts": true, "fonts": {"interface": "handwriting", "code": "serif"}}"#).unwrap();
        let (s, error) = storage.load_settings();
        assert!(error.is_none());
        assert_eq!((s.fonts.interface.as_str(), s.fonts.code.as_str()), ("system", "serif"));
        fs::remove_dir_all(dir).unwrap();
    }
}

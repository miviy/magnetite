//! Saves of notes and workspace JSON that can be finished after a crash.
//!
//! The new text goes to a `.pending` file beside its destination, is flushed,
//! and takes the destination's name in one step, so at every moment that name
//! holds a complete file. While this runs, a small record in the top-level
//! folder says which file it is for, and [`recover`] finishes the save on the
//! next launch. Only a record names a candidate: never guess from timestamps
//! or look through a notebook for temporary files.
use super::*;
use crate::notes::{format::Format, store::{truncate_bytes, NoteStore}};
use serde::{Deserialize, Serialize};
use std::io::Read;

const RECORD: &str = ".magnetite-save.json";
const FOLDERS: [&str; 4] = [TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR, NOTES_DIR];

#[derive(Serialize, Deserialize)]
struct Save {
    /// The file saved, relative to the top-level folder.
    target: String,
    /// The file beside it with the new content.
    staged: String,
    /// Fingerprints of what the save replaces (`None`: a new file) and writes.
    before: Option<u64>,
    after: u64,
}

// Change detection only. Include every byte, including trailing CR and LF.
const EMPTY: u64 = 0xcbf2_9ce4_8422_2325;

fn extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    extend(EMPTY, bytes)
}

/// The fingerprint of the file at `path`, or `None` if there is none.
fn existing(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, "Expected an ordinary file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut file = BufReader::new(File::open(path)?);
    let mut hash = EMPTY;
    loop {
        let bytes = file.fill_buf()?;
        if bytes.is_empty() { return Ok(Some(hash)); }
        hash = extend(hash, bytes);
        let len = bytes.len();
        file.consume(len);
    }
}

#[cfg(test)]
thread_local! { static NO_SWAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Swap two files' names in one step. `false` where the volume can't.
fn exchange(a: &Path, b: &Path) -> io::Result<bool> {
    #[cfg(test)]
    if NO_SWAP.get() { return Ok(false); }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let (from, to) = (CString::new(a.as_os_str().as_bytes())?, CString::new(b.as_os_str().as_bytes())?);
        // SAFETY: both NUL-terminated strings outlive the system call.
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_EXCHANGE) };
        // SAFETY: same lifetime as above.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
        if rc == 0 { return Ok(true); }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP | libc::ENOSYS)) { return Err(e); }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (a, b);
    Ok(false)
}

/// Give the staged file its destination's name, in one step: a crash leaves
/// either the earlier file or the new one there, on any volume.
fn publish(tmp: &Path, path: &Path, before: Option<u64>) -> io::Result<()> {
    let Some(before) = before else {
        publish_new(tmp, path)?;
        confirm(path);
        return Ok(());
    };
    if exchange(tmp, path)? {
        confirm(path);
        // The staged name now holds what was replaced, whatever it was: an
        // edit another program made in the last instant is kept.
        if matches!(existing(tmp), Ok(Some(hash)) if hash == before) {
            let _ = fs::remove_file(tmp);
        } else {
            let kept = set_aside(tmp, path, "external edit").unwrap_or_else(|_| tmp.display().to_string());
            warn(format!("Another program changed {} while it was being saved. Its version is in {kept}.", path.display()));
        }
        return Ok(());
    }
    // Without a swap (Windows, exFAT, network shares) look, then replace.
    // Moving the original aside first would also catch an edit made between
    // the two, but a crash there would leave no file at all.
    if existing(path)? != Some(before) {
        return Err(io::Error::other("The file changed during the save. Try again."));
    }
    replace_file(tmp, path)?;
    confirm(path);
    Ok(())
}

/// Give a copy that needs the user's attention a name they can see, beside
/// the file it belongs to: `Draft (recovered).md`. Returns the name.
fn set_aside(from: &Path, path: &Path, label: &str) -> io::Result<String> {
    let text = |s: Option<&std::ffi::OsStr>| s.unwrap_or_default().to_string_lossy().into_owned();
    let (stem, ext) = (text(path.file_stem()), text(path.extension()));
    let stem = truncate_bytes(&stem, 255usize.saturating_sub(label.len() + ext.len() + " () 10000.".len()));
    for i in 1..=10_000 {
        let number = if i == 1 { String::new() } else { format!(" {i}") };
        let name = format!("{stem} ({label}){number}.{ext}");
        match rename_no_replace(from, &path.with_file_name(&name)) {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("Could not find a free name"))
}

/// Save a JSON file of the workspace. `create`: only while there is none.
pub(super) fn store(path: &Path, bytes: &[u8], create: bool) -> io::Result<()> {
    // A link is replaced by the file, never written through.
    if !create && path.is_symlink() { return atomic_write(path, bytes); }
    let before = if create { None } else { existing(path)? };
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidInput)?;
    stage(parent_dir(path), name.to_owned(), path, bytes, before)?.commit()
}

/// Save a note that holds `old` (`None`: a new one).
pub(crate) fn note(root: &Path, path: &Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<()> {
    stage_note(root, path, bytes, old)?.commit()
}

/// Put `bytes` in place of the file at `path` that held what `before`
/// fingerprints. A change another program made meanwhile is kept beside it.
pub(crate) fn replace(path: &Path, bytes: &[u8], before: u64) -> io::Result<()> {
    let permissions = fs::metadata(path)?.permissions();
    if permissions.readonly() { return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The file is read-only")); }
    let (tmp, mut file) = new_temp(parent_dir(path), "tmp")?;
    let pending = Pending { path, tmp, record: None, before: Some(before), published: false };
    file.write_all(bytes)?;
    file.set_permissions(permissions)?;
    flush(&file)?;
    drop(file);
    pending.commit()
}

pub(crate) fn stage_note<'a>(root: &Path, path: &'a Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<Pending<'a>> {
    let rel = path.strip_prefix(root).ok().and_then(Path::to_str).ok_or(io::ErrorKind::InvalidInput)?;
    stage(root, rel.replace(std::path::MAIN_SEPARATOR, "/"), path, bytes, old.map(fingerprint))
}

/// A complete, flushed file waiting for its name. Dropping it gives the save
/// up. An abrupt exit leaves it, and its record, for the next launch.
pub(crate) struct Pending<'a> {
    path: &'a Path,
    tmp: PathBuf,
    record: Option<PathBuf>,
    before: Option<u64>,
    published: bool,
}

impl Pending<'_> {
    pub(crate) fn commit(mut self) -> io::Result<()> {
        publish(&self.tmp, self.path, self.before)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.published { let _ = fs::remove_file(&self.tmp); }
        if let Some(record) = &self.record { let _ = fs::remove_file(record); }
    }
}

fn stage<'a>(dir: &Path, target: String, path: &'a Path, bytes: &[u8], before: Option<u64>) -> io::Result<Pending<'a>> {
    let parent = parent_dir(path);
    ensure_dir(parent)?;
    let (tmp, mut file) = new_temp(parent, "pending")?;
    let staged = tmp.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut pending = Pending { path, tmp, record: None, before, published: false };
    pending.record = write_record(dir, &Save { target, staged, before, after: fingerprint(bytes) });
    file.write_all(bytes)?;
    if before.is_some() {
        if let Ok(meta) = fs::metadata(path) { file.set_permissions(meta.permissions())?; }
    }
    flush(&file)?;
    Ok(pending)
}

/// Best effort, and not flushed. The file saved is complete with or without
/// a record, so a lost one costs only the edit being saved, and waiting for
/// the drive here would keep that edit in memory for longer.
fn write_record(dir: &Path, save: &Save) -> Option<PathBuf> {
    // Not in a linked folder: `recover` never follows a workspace's links.
    if !fs::symlink_metadata(dir).ok()?.is_dir() { return None; }
    let bytes = serde_json::to_vec_pretty(save).ok()?;
    let path = dir.join(RECORD);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).ok()?;
    if file.write_all(&bytes).is_err() {
        let _ = fs::remove_file(&path);
        return None;
    }
    Some(path)
}

/// Whether the file of tasks or events in `folder` has an interrupted save
/// that isn't finished yet, so it may lack items that other files mention.
pub(crate) fn waiting(root: &Path, folder: &'static str) -> bool {
    let dir = root.join(Layout::of(root).name(folder));
    !dir.is_symlink() && fs::symlink_metadata(dir.join(RECORD)).is_ok()
}

/// Whether an interrupted save concerns `tool`. An assistant working without
/// the window must not change a file that the next launch will finish.
pub(crate) fn pending(root: &Path, tool: &str) -> bool {
    let layout = Layout::of(root);
    FOLDERS.into_iter().any(|folder| {
        let unrelated = matches!((tool, folder), ("tasks", CALENDAR_DIR) | ("calendar", TASKS_DIR | NOTES_DIR)
            | ("notes", CALENDAR_DIR) | ("agenda", NOTES_DIR));
        let dir = root.join(layout.name(folder));
        !unrelated && !dir.is_symlink() && fs::symlink_metadata(dir.join(RECORD)).is_ok()
    })
}

/// Finish the saves a crash interrupted. Called with the folder lock, before
/// anything is read. Returns what was finished; what needs a look is a
/// storage warning. A file that changed since is never replaced, and nothing
/// outside the workspace is touched, whatever a record says.
pub(crate) fn recover(root: &Path) -> Vec<String> {
    let mut finished = Vec::new();
    let layout = Layout::of(root);
    for key in FOLDERS {
        let folder = layout.name(key);
        let dir = root.join(folder);
        let record = dir.join(RECORD);
        if dir.is_symlink() || matches!(fs::symlink_metadata(&record), Err(e) if e.kind() == io::ErrorKind::NotFound) { continue; }
        let result = match recover_one(&dir, key, folder, &record) {
            // Damaged, or not Magnetite's. Keep it out of the way.
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory) => {
                warn(format!("A save in {folder} was interrupted, and Magnetite couldn't read which file it was for. Your files there weren't changed. If your latest edit is missing, look in {folder} and the folders in it for a hidden file named like \u{201c}.magnetite-123-4.pending\u{201d}, and open it in a text editor."));
                fs::rename(&record, record.with_extension("json.unreadable"))
            }
            Err(e) => Err(e),
            Ok(done) => {
                finished.extend(done);
                fs::remove_file(&record)
            }
        };
        if let Err(e) = result {
            warn(format!("Magnetite couldn't finish an interrupted save in {folder} ({e}). It will try again the next time it opens."));
        }
    }
    finished
}

/// `key`: which of `FOLDERS` it is, whatever its name.
fn recover_one(dir: &Path, key: &str, folder: &str, record: &Path) -> io::Result<Option<String>> {
    if !fs::symlink_metadata(record)?.is_file() { return Err(io::ErrorKind::InvalidData.into()); }
    let mut bytes = Vec::new();
    File::open(record)?.take(64 * 1024).read_to_end(&mut bytes)?;
    // The power went before the record reached the drive.
    if bytes.iter().all(|&b| b == 0) { return Ok(None); }
    let save: Save = serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
    let name = save.target.as_str();
    let path = match (key, name) {
        (TASKS_DIR, TASKS_FILE | PLAN_FILE) | (CALENDAR_DIR, CALENDAR_FILE) | (SETTINGS_DIR, SETTINGS_FILE | NOTE_ORDER_FILE | NOTE_MARKS_FILE | NOTE_TITLES_FILE) => dir.join(name),
        (NOTES_DIR, _) if Format::of(name).is_some() && (!cfg!(windows) || !name.contains(['\\', ':']))
            && name.split('/').all(|p| !p.is_empty() && !p.starts_with('.')) => NoteStore::new(dir.to_owned()).abs(name)?,
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !save.staged.strip_prefix(".magnetite-").and_then(|s| s.strip_suffix(".pending"))
        .and_then(|s| s.split_once('-')).is_some_and(|(a, b)| digits(a) && digits(b)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let tmp = path.with_file_name(&save.staged);
    let current = existing(&path)?;
    let published = current == Some(save.after);
    // The save may have stopped before its new name was flushed.
    if published { confirm(&path); }
    // Without a staged file the save was published, or given up.
    let Some(staged) = existing(&tmp)? else { return Ok(None) };
    // A new note's name may be held by an empty file: the placeholder of a
    // volume that can't rename without replacing. If it is someone else's,
    // it holds nothing to lose, and the note belongs under its own name.
    let vacant = save.before.is_none() && current.is_none_or(|hash| hash == EMPTY);
    if published && (staged == save.after || Some(staged) == save.before) {
        // What is left is the version it replaced.
        fs::remove_file(&tmp)?;
    } else if staged == save.after && (current == save.before || vacant) {
        // As the file is now: access may have changed, or not been copied yet.
        if current.is_some() { fs::set_permissions(&tmp, fs::metadata(&path)?.permissions())?; }
        // Windows flushes only through a handle that may write.
        flush(&OpenOptions::new().read(true).write(cfg!(windows)).open(&tmp)?)?;
        publish(&tmp, &path, current)?;
        return Ok(Some(format!("Finished saving {folder}/{name} after an interruption.")));
    } else if staged == EMPTY {
        // Stopped before any text was written.
        fs::remove_file(&tmp)?;
    } else if published {
        let kept = set_aside(&tmp, &path, "external edit")?;
        warn(format!("Another program changed {folder}/{name} while Magnetite was saving it. Its version is in \u{201c}{kept}\u{201d} beside it."));
    } else {
        let kept = set_aside(&tmp, &path, "recovered")?;
        let why = if staged == save.after { ", and the file changed afterwards" } else { " before all of it was written" };
        warn(format!("Saving {folder}/{name} was interrupted{why}. The file was left alone. What was being saved is in \u{201c}{kept}\u{201d} beside it."));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    fn workspace(tag: &str) -> Storage {
        let root = std::env::temp_dir().join(format!("magnetite-recovery-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        crate::folder::init(&root).unwrap();
        Storage::new(root)
    }

    /// What is in `dir`, without the `._` files macOS adds on exFAT.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.retain(|n| !n.starts_with("._"));
        names.sort();
        names
    }

    #[test]
    fn replacing_a_file_never_loses_what_else_was_put_there() {
        let st = workspace("replace");
        let path = st.root.join("a.png");
        for swap in [true, false] {
            NO_SWAP.set(!swap);
            fs::write(&path, "theirs").unwrap();
            let saved = replace(&path, b"mine", fingerprint(b"what was opened"));
            let copy = st.root.join("a (external edit).png");
            let kept = if saved.is_ok() { copy.clone() } else { path.clone() };
            assert_eq!(fs::read(kept).unwrap(), b"theirs");
            let _ = fs::remove_file(copy);
            fs::write(&path, "opened").unwrap();
            replace(&path, b"mine", fingerprint(b"opened")).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"mine");
        }
        NO_SWAP.set(false);
        take_warnings();
        assert!(names(&st.root).iter().all(|n| !n.ends_with(".tmp") && !n.contains("external")));
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn an_edit_made_while_a_note_is_being_saved_is_kept() {
        let st = workspace("late-edit");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        for swap in [true, false] {
            NO_SWAP.set(!swap);
            fs::write(&path, "first").unwrap();
            let save = stage_note(&notes, &path, b"mine", Some(b"first")).unwrap();
            fs::write(&path, "late edit").unwrap();
            let saved = save.commit();
            if saved.is_ok() {
                assert!(swap);
                assert_eq!(fs::read(&path).unwrap(), b"mine");
                assert_eq!(names(&notes), ["One (external edit).md", "One.md"]);
                assert_eq!(fs::read(notes.join("One (external edit).md")).unwrap(), b"late edit");
                assert!(take_warnings()[0].contains("One (external edit).md"));
                fs::remove_file(notes.join("One (external edit).md")).unwrap();
            } else {
                // Only some volumes can swap; the ones Linux tests run on do.
                assert!(!swap || cfg!(not(target_os = "linux")));
                assert_eq!(fs::read(&path).unwrap(), b"late edit");
                assert_eq!(names(&notes), ["One.md"]);
            }
        }
        // The replacement still works there, and leaves nothing behind.
        note(&notes, &path, b"mine", Some(b"late edit")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        assert_eq!(names(&notes), ["One.md"]);
        NO_SWAP.set(false);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_damaged_or_leftover_record_never_blocks_a_save() {
        let st = workspace("record");
        let notes = st.notes_root();
        let (path, record) = (notes.join("One.md"), notes.join(RECORD));
        for left in [&b""[..], &[0; 200], b"{", b"{}"] {
            fs::write(&record, left).unwrap();
            assert!(pending(&st.root, "notes") && !pending(&st.root, "calendar"));
            let old = fs::read(&path).ok();
            note(&notes, &path, b"saved", old.as_deref()).unwrap();
            assert_eq!(fs::read(&record).unwrap(), left, "only recovery clears it");
            assert!(recover(&st.root).is_empty());
            // An empty one is a power cut's and says nothing was lost.
            let aside = record.with_extension("json.unreadable");
            let warnings = take_warnings();
            assert_eq!(warnings.len(), usize::from(left.starts_with(b"{")));
            assert!(warnings.iter().all(|w| w.contains(".pending")), "says where an unsaved edit can be");
            assert_eq!(fs::read(&aside).ok().as_deref(), left.starts_with(b"{").then_some(left));
            let _ = fs::remove_file(aside);
            assert_eq!(names(&notes), ["One.md"]);
            assert_eq!(fs::read(&path).unwrap(), b"saved");
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_new_note_takes_over_its_empty_placeholder() {
        let st = workspace("placeholder");
        let notes = st.notes_root();
        let path = notes.join("First.md");
        for placeholder in [false, true] {
            std::mem::forget(stage_note(&notes, &path, b"draft", None).unwrap());
            if placeholder { fs::write(&path, "").unwrap(); }
            assert_eq!(recover(&st.root).len(), 1);
            assert_eq!(fs::read(&path).unwrap(), b"draft");
            assert_eq!(names(&notes), ["First.md"]);
            fs::remove_file(&path).unwrap();
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_notes_folder_is_saved_to_but_never_recovered() {
        let st = workspace("linked");
        let notes = st.notes_root();
        let linked = st.root.join("Earlier");
        fs::rename(&notes, &linked).unwrap();
        std::os::unix::fs::symlink(&linked, &notes).unwrap();
        let path = notes.join("One.md");
        fs::write(linked.join(RECORD), b"do not follow").unwrap();
        note(&notes, &path, b"one", None).unwrap();
        note(&notes, &path, b"two", Some(b"one")).unwrap();
        assert!(recover(&st.root).is_empty());
        assert_eq!(fs::read(linked.join(RECORD)).unwrap(), b"do not follow");
        assert_eq!(fs::read(linked.join("One.md")).unwrap(), b"two");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn interrupted_saves_resume_in_a_copy_before_loading_the_stores() {
        use crate::folder::transfer::{self, Mode, Progress, Source};
        let st = workspace("copy");
        let path = st.settings_path();
        st.save_settings(&Settings::default()).unwrap();
        let bytes = serde_json::to_vec(&Settings { zoom: 1.25, ..Default::default() }).unwrap();
        let _settings = stage(parent_dir(&path), SETTINGS_FILE.into(), &path, &bytes, existing(&path).unwrap()).unwrap();
        let mut tasks = TaskStore::with_defaults();
        let id = tasks.add_task(tasks.inbox_id(), "Outline");
        let file = st.tasks_path();
        let _tasks = stage(parent_dir(&file), TASKS_FILE.into(), &file, &serde_json::to_vec(&tasks).unwrap(), None).unwrap();
        let notes = st.notes_root();
        let note = notes.join("Study/Draft.TXT");
        ensure_dir(parent_dir(&note)).unwrap();
        let old = b"first\r\n";
        fs::write(&note, old).unwrap();
        let edited = b"first\r\nsecond\r\n";
        let _note = stage_note(&notes, &note, edited, Some(old)).unwrap();
        assert!(pending(&st.root, "notes"));
        let to = st.root.with_extension("copy");
        let _ = fs::remove_dir_all(&to);
        let plan = transfer::Plan { source: Source::Folder(st.root.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
        transfer::copy(&plan, &Progress::default()).unwrap();
        let lock = lock_data_dir(&to).unwrap();
        assert_eq!(recover(&to).len(), 3);
        assert!(recover(&to).is_empty());
        assert!(!pending(&to, "notes"));
        let app = AppState::new(Storage::new(to.clone()));
        assert_eq!(app.settings.zoom, 1.25);
        assert_eq!(app.store.task(id).unwrap().title, "Outline");
        assert_eq!(app.notes.open("Study/Draft.TXT").unwrap().text.as_bytes(), edited);
        assert_eq!(fs::read(note.as_path()).unwrap(), old);
        drop(lock);
        fs::remove_dir_all(to).unwrap();
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn an_interrupted_save_of_any_workspace_file_is_finished() {
        let st = workspace("each-file");
        for path in [st.tasks_path(), st.plan_path(), st.calendar_path(), st.settings_path(), st.note_order_path(), st.note_marks_path(), st.note_titles_path()] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            ensure_dir(parent_dir(&path)).unwrap();
            fs::write(&path, b"{}").unwrap();
            std::mem::forget(stage(parent_dir(&path), name.clone(), &path, br#"{"new":1}"#, existing(&path).unwrap()).unwrap());
            assert_eq!(recover(&st.root).len(), 1, "{name}");
            assert_eq!(fs::read(&path).unwrap(), br#"{"new":1}"#, "{name}");
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_partial_or_outdated_save_becomes_a_copy_beside_the_file() {
        let st = workspace("conflict");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        for (i, (disk, bytes)) in [("old", "par"), ("a newer edit", "complete")].into_iter().enumerate() {
            fs::write(&path, "old").unwrap();
            let save = stage_note(&notes, &path, b"complete", Some(b"old")).unwrap();
            fs::write(&save.tmp, bytes).unwrap();
            std::mem::forget(save);
            fs::write(&path, disk).unwrap();
            assert!(recover(&st.root).is_empty());
            let kept = ["One (recovered).md", "One (recovered) 2.md"][i];
            assert!(take_warnings()[0].contains(kept));
            assert_eq!(fs::read_to_string(notes.join(kept)).unwrap(), bytes);
            assert_eq!(fs::read_to_string(&path).unwrap(), disk);
            assert!(!pending(&st.root, "notes"));
        }
        // Stopped before the first byte: there is nothing to keep.
        let save = stage_note(&notes, &path, b"complete", Some(b"a newer edit")).unwrap();
        fs::write(&save.tmp, "").unwrap();
        std::mem::forget(save);
        assert!(recover(&st.root).is_empty() && take_warnings().is_empty());
        assert_eq!(names(&notes).len(), 3);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn a_save_interrupted_after_it_took_the_name_is_only_tidied() {
        let st = workspace("publish");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        // Between moving another program's version away and the save.
        fs::write(&path, "external edit").unwrap();
        std::mem::forget(stage_note(&notes, &path, b"mine", None).unwrap());
        let backup = notes.join("One (external edit).md");
        rename_no_replace(&path, &backup).unwrap();
        assert_eq!(recover(&st.root).len(), 1);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "external edit");
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
        fs::remove_file(&backup).unwrap();
        // Renamed over the file, and swapped with it.
        for (old, new, left) in [("mine", "new", None), ("new", "newer", Some("new")), ("newer", "newest", Some("another program's"))] {
            let save = stage_note(&notes, &path, new.as_bytes(), Some(old.as_bytes())).unwrap();
            fs::rename(&save.tmp, &path).unwrap();
            if let Some(left) = left { fs::write(&save.tmp, left).unwrap(); }
            std::mem::forget(save);
            assert!(recover(&st.root).is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), new);
            assert_eq!(names(&notes).len(), take_warnings().len() + 1);
        }
        assert_eq!(fs::read_to_string(&backup).unwrap(), "another program's");
        fs::remove_dir_all(st.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_save_keeps_the_access_the_file_has_now() {
        use std::os::unix::fs::PermissionsExt;
        let st = workspace("access");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let save = stage_note(&notes, &path, b"new", Some(b"old")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let set = fs::metadata(&path).unwrap().permissions().mode();
        std::mem::forget(save);
        assert_eq!(recover(&st.root).len(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode(), set);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn tasks_waiting_to_be_recovered_keep_their_plan() {
        let st = workspace("waiting");
        let mut app = AppState::new(st.clone());
        app.store.add_task(app.store.inbox_id(), "First");
        assert!(app.save_all());
        let before = fs::read(st.tasks_path()).unwrap();
        let id = app.store.add_task(app.store.inbox_id(), "Second");
        app.plan.plan(app.store.task(id).unwrap(), app.today, None);
        assert!(app.save_all());
        // The second task is only in the file that recovery couldn't finish.
        fs::write(st.tasks_path(), before).unwrap();
        fs::write(st.root.join(TASKS_DIR).join(RECORD), "{").unwrap();
        let plan = fs::read(st.plan_path()).unwrap();
        let mut app = AppState::new(st.clone());
        assert!(app.save_all());
        assert_eq!(fs::read(st.plan_path()).unwrap(), plan);
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn events_waiting_to_be_recovered_keep_their_history() {
        let st = workspace("events-waiting");
        let mut app = AppState::new(st.clone());
        let new = |app: &AppState, title: &str| crate::events::Event::new(app.events.writable_default(), title, app.now, app.now);
        let first = new(&app, "First");
        app.events.insert(first);
        assert!(app.save_all());
        let before = fs::read(st.calendar_path()).unwrap();
        let second = new(&app, "Second");
        let id = app.events.insert(second);
        assert!(app.save_all());
        let mut app = AppState::new(st.clone());
        app.events.event_mut(id).unwrap().title = "Changed".into();
        assert!(app.save_all());
        let history = fs::read(st.event_history_path()).unwrap();
        assert!(!history.is_empty());
        // The second event is only in the file that recovery couldn't finish.
        fs::write(st.calendar_path(), before).unwrap();
        let record = st.root.join(crate::storage::CALENDAR_DIR).join(RECORD);
        fs::write(&record, "{").unwrap();
        drop(AppState::new(st.clone()));
        assert_eq!(fs::read(st.event_history_path()).unwrap(), history);
        // Without one it was deleted, and its versions go.
        fs::remove_file(record).unwrap();
        drop(AppState::new(st.clone()));
        assert!(fs::read(st.event_history_path()).unwrap().is_empty());
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn recovery_refuses_untrusted_names_and_links() {
        let st = workspace("paths");
        let dir = st.notes_root();
        let outside = st.root.join("Outside.md");
        fs::write(&outside, b"original").unwrap();
        let staged = ".magnetite-1-1.pending";
        fs::write(st.root.join(staged), b"replacement").unwrap();
        fs::write(dir.join(staged), b"replacement").unwrap();
        let try_save = |target: &str, staged: &str| {
            let save = Save { target: target.into(), staged: staged.into(), before: Some(fingerprint(b"original")), after: fingerprint(b"replacement") };
            fs::write(dir.join(RECORD), serde_json::to_vec(&save).unwrap()).unwrap();
            assert!(recover(&st.root).is_empty());
            assert_eq!(take_warnings().len(), 1, "{target} {staged}");
            assert_eq!(fs::read(&outside).unwrap(), b"original");
            assert!(!pending(&st.root, "notes"));
        };
        for target in ["../Outside.md", "/Outside.md", "", ".hidden.md", "A/../../Outside.md", "A.exe"] { try_save(target, staged); }
        for staged in ["../.magnetite-1-1.pending", "A.md", ".magnetite-1.pending", ".magnetite-1-x.pending"] { try_save("A.md", staged); }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&st.root, dir.join("Link")).unwrap();
            try_save("Link/Outside.md", staged);
            fs::remove_file(dir.join(staged)).unwrap();
            std::os::unix::fs::symlink(&outside, dir.join(staged)).unwrap();
            try_save("A.md", staged);
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn failed_task_load_preserves_history_and_plan_across_restarts() {
        let st = workspace("history");
        let mut app = AppState::new(st.clone());
        let id = app.store.add_task(app.store.inbox_id(), "First");
        app.plan.plan(app.store.task(id).unwrap(), app.today, None);
        assert!(app.save_all());
        let mut app = AppState::new(st.clone());
        fs::write(st.task_history_path(), b"{\"partial\":").unwrap();
        app.store.task_mut(id).unwrap().title = "Second".into();
        assert!(app.save_all());
        assert_eq!(app.task_history.versions(app.store.task(id).unwrap()).unwrap()[0].item.title, "First");
        let history = fs::read(st.task_history_path()).unwrap();
        let plan = fs::read(st.plan_path()).unwrap();
        fs::write(st.tasks_path(), b"{").unwrap();
        for _ in 0..2 {
            let mut app = AppState::new(st.clone());
            assert!(app.save_all());
            assert_eq!(fs::read(st.task_history_path()).unwrap(), history);
            assert_eq!(fs::read(st.plan_path()).unwrap(), plan);
            assert!(!st.tasks_path().exists());
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn failed_calendar_load_preserves_event_history_across_restarts() {
        let st = workspace("event-history");
        let mut app = AppState::new(st.clone());
        let event = crate::events::Event::new(app.events.writable_default(), "First", app.now, app.now);
        let id = app.events.insert(event);
        assert!(app.save_all());
        let mut app = AppState::new(st.clone());
        app.events.event_mut(id).unwrap().title = "Second".into();
        assert!(app.save_all());
        assert_eq!(app.event_history.versions(app.events.event(id).unwrap()).unwrap()[0].item.title, "First");
        let history = fs::read(st.event_history_path()).unwrap();
        fs::write(st.calendar_path(), b"{").unwrap();
        for _ in 0..2 {
            let mut app = AppState::new(st.clone());
            assert!(app.save_all());
            assert_eq!(fs::read(st.event_history_path()).unwrap(), history);
            assert!(!st.calendar_path().exists());
        }
        fs::remove_dir_all(st.root).unwrap();
    }
}

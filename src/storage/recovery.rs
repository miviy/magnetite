//! A single writer owns each workspace. Before publishing a user edit, leave
//! a small receipt in the corresponding top-level folder. Only the receipt
//! names a candidate for recovery. Never guess from timestamps or scan a
//! notebook tree for temporary files.
use super::*;
use crate::notes::{format::Format, store::NoteStore};
use serde::{Deserialize, Serialize};
use std::io::Read;

const RECEIPT: &str = ".magnetite-save.json";
const FOLDERS: [&str; 4] = [TASKS_DIR, CALENDAR_DIR, SETTINGS_DIR, NOTES_DIR];

#[derive(Serialize, Deserialize)]
struct Save {
    target: String,
    staged: String,
    before: Option<u64>,
    after: u64,
}

// Change detection only. Include every byte, including trailing CR and LF.
const INITIAL: u64 = 0xcbf2_9ce4_8422_2325;

fn extend(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

pub(super) fn fingerprint(bytes: &[u8]) -> u64 {
    extend(INITIAL, bytes)
}

fn existing(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(io::Error::other("Expected an ordinary file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut file = BufReader::new(File::open(path)?);
    let mut hash = INITIAL;
    loop {
        let bytes = file.fill_buf()?;
        if bytes.is_empty() { return Ok(Some(hash)); }
        hash = extend(hash, bytes);
        let len = bytes.len();
        file.consume(len);
    }
}

pub(crate) fn store(path: &Path, bytes: &[u8], create: bool) -> io::Result<()> {
    let dir = parent_dir(path);
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidInput)?;
    let before = if create { None } else { existing(path)? };
    stage(dir, name, path, bytes, before)?.commit()
}

pub(crate) fn note(root: &Path, path: &Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<()> {
    stage_note(root, path, bytes, old)?.commit()
}

pub(crate) fn stage_note<'a>(root: &Path, path: &'a Path, bytes: &[u8], old: Option<&[u8]>) -> io::Result<Pending<'a>> {
    let rel = path.strip_prefix(root).ok().and_then(Path::to_str).ok_or(io::ErrorKind::InvalidInput)?;
    let rel = rel.replace(std::path::MAIN_SEPARATOR, "/");
    stage(root, &rel, path, bytes, old.map(fingerprint))
}

/// An ordinary error abandons our own staging files. An abrupt exit
/// bypasses Drop, leaving them for the next window.
pub(crate) struct Pending<'a> {
    path: &'a Path,
    tmp: PathBuf,
    receipt: PathBuf,
    before: Option<u64>,
    published: bool,
}

impl Pending<'_> {
    pub(crate) fn commit(mut self) -> io::Result<()> {
        let commit = if self.before.is_some() {
            if existing(self.path)? != self.before {
                return Err(io::Error::other("The file changed during the save. Try again."));
            }
            Commit::Replace
        } else {
            Commit::Create
        };
        let confirmed = publish_file(&self.tmp, self.path, commit)?;
        self.published = true;
        confirmed
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.published { let _ = fs::remove_file(&self.tmp); }
        let _ = fs::remove_file(&self.receipt);
    }
}

fn stage<'a>(dir: &Path, rel: &str, path: &'a Path, bytes: &[u8], before: Option<u64>) -> io::Result<Pending<'a>> {
    let parent = parent_dir(path);
    ensure_dir(dir)?;
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("Expected an ordinary workspace folder"));
    }
    if parent != dir { ensure_dir(parent)?; }
    let receipt = dir.join(RECEIPT);
    let (tmp, mut file) = new_temp(parent, "pending")?;
    let save = Save {
        target: rel.into(),
        staged: tmp.file_name().unwrap().to_string_lossy().into_owned(),
        before,
        after: fingerprint(bytes),
    };
    // Record the intended bytes before writing them. A crash at any
    // point in write_all can leave a prefix, never a trusted replacement.
    let confirmed = match stage_and_publish(&receipt, Commit::Create, |out| {
        serde_json::to_writer_pretty(out, &save).map_err(io::Error::other)
    }) {
        Ok(confirmed) => confirmed,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(tmp);
            return Err(io::Error::other(format!("Could not record the pending save. Check {RECEIPT}: {e}")));
        }
    };
    let pending = Pending { path, tmp, receipt, before, published: false };
    confirmed?;
    if parent != dir { sync_dir(parent)?; }
    file.write_all(bytes)?;
    if before.is_some() {
        file.set_permissions(fs::symlink_metadata(path)?.permissions())?;
    }
    file.sync_all()?;
    Ok(pending)
}

/// An assistant must not see stale permissions or run housekeeping in
/// place of the window after an interrupted session.
pub(crate) fn pending(root: &Path) -> io::Result<bool> {
    for folder in FOLDERS {
        if root.join(folder).join(RECEIPT).try_exists()? { return Ok(true); }
    }
    Ok(false)
}

pub(crate) struct Notice {
    pub saved: bool,
    pub text: String,
}

/// Called with the folder lock, before reading even the title bar setting.
/// Never replay a stale receipt over a changed file, or follow a path out
/// of a copied workspace. A disputed copy stays beside its destination.
pub(crate) fn recover(root: &Path) -> Result<Vec<Notice>, String> {
    let mut messages = Vec::new();
    for folder in FOLDERS {
        let dir = root.join(folder);
        let receipt = dir.join(RECEIPT);
        match recover_one(&dir, folder, &receipt) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => {}
            Err(e) => return Err(format!("Could not finish a save in {folder} ({e}). Check {RECEIPT} and the pending file before trying again.")),
        }
    }
    Ok(messages)
}

fn recover_one(dir: &Path, folder: &str, receipt: &Path) -> io::Result<Option<Notice>> {
    match fs::symlink_metadata(receipt) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() || !fs::symlink_metadata(dir)?.is_dir() => return Err(io::ErrorKind::InvalidData.into()),
        _ => {}
    }
    let save: Save = serde_json::from_reader(BufReader::new(File::open(receipt)?.take(64 * 1024)))?;
    let name = save.target.as_str();
    let path = match (folder, name) {
        (TASKS_DIR, TASKS_FILE | PLAN_FILE) | (CALENDAR_DIR, CALENDAR_FILE)
        | (SETTINGS_DIR, SETTINGS_FILE | NOTE_ORDER_FILE | RECENT_FILES_FILE) => dir.join(name),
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
    let mut message = None;
    if let Some(staged) = existing(&tmp)? {
        let current = existing(&path)?;
        if staged == save.after && current == save.before {
            // Copy verified bytes into a fresh file. A copied workspace
            // may contain hard links or permissions from another machine.
            let bytes = fs::read(&tmp)?;
            if fingerprint(&bytes) != staged || existing(&path)? != current {
                return Err(io::Error::other("The files changed during recovery"));
            }
            if current.is_some() { atomic_write(&path, &bytes)?; } else { atomic_create(&path, &bytes)?; }
            fs::remove_file(&tmp)?;
            message = Some(Notice { saved: true, text: format!("Finished saving {folder}/{name} after an interruption.") });
        } else if current == Some(staged) && staged == save.after {
            // Exclusive creation may have published a hard link already.
            fs::remove_file(&tmp)?;
        } else {
            // Keep the mapping too, even after the notification expires.
            rename_no_replace(receipt, &dir.join(format!("{}.json", save.staged)))?;
            sync_dir(dir)?;
            return Ok(Some(Notice {
                saved: false,
                text: format!("Kept {folder}/{name} unchanged. Check the interrupted copy beside it in {}.", save.staged),
            }));
        }
    }
    fs::remove_file(receipt)?;
    sync_dir(dir)?;
    Ok(message)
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

    #[test]
    fn interrupted_saves_resume_in_a_copy_before_loading_the_stores() {
        use crate::folder::transfer::{self, Mode, Progress, Source};
        let st = workspace("copy");
        let path = st.settings_path();
        st.save_settings(&Settings::default()).unwrap();
        let bytes = serde_json::to_vec(&Settings { zoom: 1.25, ..Default::default() }).unwrap();
        let _settings = stage(parent_dir(&path), SETTINGS_FILE, &path, &bytes, existing(&path).unwrap()).unwrap();
        let mut tasks = TaskStore::with_defaults();
        let id = tasks.add_task(tasks.inbox_id(), "Outline");
        let file = st.tasks_path();
        let _tasks = stage(parent_dir(&file), TASKS_FILE, &file, &serde_json::to_vec(&tasks).unwrap(), None).unwrap();
        let notes = st.notes_root();
        let note = notes.join("Study/Draft.TXT");
        ensure_dir(parent_dir(&note)).unwrap();
        let old = b"first\r\n";
        fs::write(&note, old).unwrap();
        let edited = b"first\r\nsecond\r\n";
        let _note = stage_note(&notes, &note, edited, Some(old)).unwrap();
        assert!(pending(&st.root).unwrap());
        let to = st.root.with_extension("copy");
        let _ = fs::remove_dir_all(&to);
        let plan = transfer::Plan { source: Source::Folder(st.root.clone()), to: to.clone(), mode: Mode::Copy, moving: None };
        transfer::copy(&plan, &Progress::default()).unwrap();
        let lock = lock_data_dir(&to).unwrap();
        assert_eq!(recover(&to).unwrap().len(), 3);
        assert!(recover(&to).unwrap().is_empty());
        assert!(!pending(&to).unwrap());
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
    fn partial_or_stale_stages_never_displace_a_good_file() {
        let st = workspace("conflict");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        for (disk, bytes) in [("old", "par"), ("a newer edit", "complete")] {
            fs::write(&path, "old").unwrap();
            let pending = stage_note(&notes, &path, b"complete", Some(b"old")).unwrap();
            fs::write(&pending.tmp, bytes).unwrap();
            fs::write(&path, disk).unwrap();
            assert_eq!(recover(&st.root).unwrap().len(), 1);
            assert_eq!(fs::read_to_string(&path).unwrap(), disk);
            assert_eq!(fs::read_to_string(&pending.tmp).unwrap(), bytes);
            assert!(recover(&st.root).unwrap().is_empty());
        }
        fs::remove_dir_all(st.root).unwrap();
    }

    #[test]
    fn recovery_after_publication_and_before_conflict_replacement_is_idempotent() {
        let st = workspace("publish");
        let notes = st.notes_root();
        let path = notes.join("One.md");
        fs::write(&path, "external edit").unwrap();
        let save = stage_note(&notes, &path, b"mine", None).unwrap();
        let backup = notes.join("One (external edit).md");
        rename_no_replace(&path, &backup).unwrap();
        recover(&st.root).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "external edit");
        assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
        drop(save);
        let save = stage_note(&notes, &path, b"new", Some(b"mine")).unwrap();
        fs::rename(&save.tmp, &path).unwrap();
        assert!(recover(&st.root).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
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
        let try_save = |target: &str, staged: &str| {
            let save = Save { target: target.into(), staged: staged.into(), before: Some(fingerprint(b"original")), after: fingerprint(b"replacement") };
            fs::write(dir.join(RECEIPT), serde_json::to_vec(&save).unwrap()).unwrap();
            assert!(recover(&st.root).is_err());
            assert_eq!(fs::read(&outside).unwrap(), b"original");
        };
        try_save("../Outside.md", staged);
        try_save("A.md", "../.magnetite-1-1.pending");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&st.root, dir.join("Link")).unwrap();
            try_save("Link/Outside.md", staged);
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
        assert_eq!(app.task_history.versions(app.store.task(id).unwrap()).unwrap()[0].task.title, "First");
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
}

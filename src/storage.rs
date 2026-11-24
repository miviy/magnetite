//! Persistence: data-directory discovery, crash-safe atomic writes,
//! loading/saving the task store and settings, and the completed-task archive.
//!
//! Layout of the data directory (default `~/Documents/Tempo`):
//!
//! ```text
//! Tempo/
//!   tasks.json        all folders, lists and active tasks
//!   archive.jsonl     old completed tasks, one JSON object per line
//!   settings.json     preferences
//!   notes/            Markdown notes: notes/<Notebook>/<Section>/<Note>.md
//!     .trash/         deleted notes (restorable)
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::path::{Path, PathBuf};

use crate::model::{Settings, Task, TaskStore};

pub const TASKS_FILE: &str = "tasks.json";
pub const ARCHIVE_FILE: &str = "archive.jsonl";
pub const SETTINGS_FILE: &str = "settings.json";
pub const NOTES_DIR: &str = "notes";

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Per-user configuration directory holding only the pointer to the data
/// directory (so the data folder itself can live anywhere, e.g. a synced drive).
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| h.join("Library/Application Support/Tempo"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Tempo"))
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|h| h.join(".config")))
            .map(|p| p.join("tempo"))
    }
}

fn pointer_file() -> Option<PathBuf> {
    config_dir().map(|c| c.join("data_dir.txt"))
}

/// Resolve the data directory:
/// 1. `TEMPO_DIR` environment variable,
/// 2. the path stored by [`set_data_dir`],
/// 3. `~/Documents/Tempo` (or `~/Tempo` when there is no Documents folder).
pub fn resolve_data_dir() -> PathBuf {
    if let Some(p) = ["MAGNETITE_DIR", "TEMPO_DIR"].iter().find_map(|key| std::env::var_os(key).filter(|p| !p.is_empty())) {
        return PathBuf::from(p);
    }
    if let Some(ptr) = pointer_file() {
        if let Ok(s) = fs::read_to_string(&ptr) {
            let s = s.trim();
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
    let docs = home.join("Documents");
    if docs.is_dir() { docs.join("Tempo") } else { home.join("Tempo") }
}

/// Persist a new data-directory location (takes effect on next start).
pub fn set_data_dir(dir: &Path) -> io::Result<()> {
    let ptr = pointer_file().ok_or_else(|| io::Error::other("no config directory"))?;
    atomic_write(&ptr, dir.to_string_lossy().as_bytes())
}

/// Each data directory has one writer. The OS releases this lock on exit,
/// including after a crash. Keep the file so later openers use the same inode.
pub fn lock_data_dir(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(root.join(".magnetite.lock"))?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock,
            format!("Magnetite already has {} open", root.display())),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

/// Write `bytes` to `path` atomically: write a sibling temp file, fsync it,
/// then rename over the target. A crash mid-write never leaves a truncated
/// file behind. Parent directories are created as needed.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_replace(path, |writer| writer.write_all(bytes))
}

/// Build the replacement beside its destination. Each writer owns a distinct
/// temporary file, so interrupted or simultaneous writes cannot share a buffer.
fn atomic_replace<T>(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> io::Result<T>) -> io::Result<T> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let (tmp, file) = loop {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".magnetite-{}-{serial}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        let mut writer = BufWriter::new(file);
        let result = write(&mut writer)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        fs::rename(&tmp, path)?;
        Ok(result)
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result
}

/// Handle to the data directory.
#[derive(Clone, Debug)]
pub struct Storage {
    pub root: PathBuf,
    // A failed load must never turn into an autosave over the only copy.
    task_file_unreadable: std::cell::Cell<bool>,
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Self { root, task_file_unreadable: std::cell::Cell::new(false) }
    }

    pub fn tasks_path(&self) -> PathBuf {
        self.root.join(TASKS_FILE)
    }
    pub fn archive_path(&self) -> PathBuf {
        self.root.join(ARCHIVE_FILE)
    }
    pub fn settings_path(&self) -> PathBuf {
        self.root.join(SETTINGS_FILE)
    }
    pub fn notes_root(&self) -> PathBuf {
        self.root.join(NOTES_DIR)
    }

    /// Create the directory skeleton if missing.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        fs::create_dir_all(self.notes_root())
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
                        Ok(backup) => format!("Could not read tasks.json ({e}). The original is at {}", backup.display()),
                        Err(error) => {
                            self.task_file_unreadable.set(true);
                            format!("Could not preserve the unreadable tasks.json: {error}")
                        }
                    };
                    (TaskStore::with_defaults(), Some(message))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (TaskStore::with_defaults(), None),
            Err(e) => {
                self.task_file_unreadable.set(true);
                (TaskStore::with_defaults(), Some(format!("Could not open tasks.json: {e}")))
            }
        }
    }

    fn quarantine(&self, path: &Path) -> io::Result<PathBuf> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%f");
        let backup = path.with_extension(format!("json.corrupt-{stamp}"));
        if backup.try_exists()? { return Err(io::Error::other("Backup already exists")); }
        fs::rename(path, &backup)?;
        Ok(backup)
    }

    /// Save the store if dirty. Compact JSON keeps the file and the write
    /// buffer small. Clears the dirty flag on success.
    pub fn save_tasks(&self, store: &mut TaskStore) -> io::Result<()> {
        if !store.dirty {
            return Ok(());
        }
        if self.task_file_unreadable.get() && self.tasks_path().try_exists()? {
            return Err(io::Error::other("The original tasks.json could not be loaded. Move it to a backup before saving new tasks."));
        }
        self.task_file_unreadable.set(false);
        let bytes = serde_json::to_vec(store).map_err(io::Error::other)?;
        atomic_write(&self.tasks_path(), &bytes)?;
        store.dirty = false;
        Ok(())
    }

    pub fn load_settings(&self) -> Settings {
        fs::read(self.settings_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(sanitize_settings)
            .unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(s).map_err(io::Error::other)?;
        atomic_write(&self.settings_path(), &bytes)
    }

    /// Atomically archive a batch. Retrying after a crash between saving the
    /// archive and saving tasks.json replaces the same IDs instead of duplicating them.
    pub fn append_archive(&self, tasks: &[Task]) -> io::Result<()> {
        if tasks.is_empty() { return Ok(()); }
        let ids: std::collections::HashSet<_> = tasks.iter().map(|t| t.id).collect();
        let path = self.archive_path();
        atomic_replace(&path, |out| {
            self.archive_lines(|line| {
                if !serde_json::from_slice::<Task>(line).is_ok_and(|t| ids.contains(&t.id)) {
                    out.write_all(line)?;
                    if !line.ends_with(b"\n") { out.write_all(b"\n")?; }
                }
                Ok(())
            })?;
            for task in tasks {
                serde_json::to_writer(&mut *out, task)?;
                out.write_all(b"\n")?;
            }
            Ok(())
        })
    }

    /// Pass through exact record bytes. Other versions may have written fields
    /// that this version doesn't understand.
    fn archive_lines(&self, mut visit: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let file = match File::open(self.archive_path()) {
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

    /// Stream the archive, calling `f` for every task (newest last).
    /// Streaming keeps memory flat however large the archive grows.
    pub fn for_each_archived(&self, mut f: impl FnMut(Task)) -> io::Result<()> {
        self.archive_lines(|line| {
            if let Ok(task) = serde_json::from_slice::<Task>(line) { f(task); }
            Ok(())
        })
    }

    pub fn take_from_archive(&self, id: u64) -> io::Result<Option<Task>> {
        let path = self.archive_path();
        if !path.try_exists()? { return Ok(None); }
        atomic_replace(&path, |out| {
            let mut found = None;
            self.archive_lines(|line| {
                match serde_json::from_slice::<Task>(line) {
                    Ok(task) if task.id == id => { found = Some(task); }
                    _ => out.write_all(line)?,
                }
                Ok(())
            })?;
            Ok(found)
        })
    }

}

/// Clamp settings loaded from disk to sane ranges (hand edits, old versions).
pub fn sanitize_settings(mut s: Settings) -> Settings {
    let d = Settings::default();
    if !(0.5..=3.0).contains(&s.zoom) || !s.zoom.is_finite() {
        s.zoom = d.zoom;
    }
    if !(8.0..=40.0).contains(&s.editor_font_size) || !s.editor_font_size.is_finite() {
        s.editor_font_size = d.editor_font_size;
    }
    if !(300.0..=4000.0).contains(&s.editor_max_width) || !s.editor_max_width.is_finite() {
        s.editor_max_width = d.editor_max_width;
    }
    if !(0.2..=60.0).contains(&s.autosave_secs) || !s.autosave_secs.is_finite() {
        s.autosave_secs = d.autosave_secs;
    }
    if !(120.0..=600.0).contains(&s.sidebar_width) || !s.sidebar_width.is_finite() {
        s.sidebar_width = d.sidebar_width;
    }
    s.pomodoro_work_min = s.pomodoro_work_min.clamp(1, 180);
    s.pomodoro_short_break_min = s.pomodoro_short_break_min.clamp(1, 60);
    s.pomodoro_long_break_min = s.pomodoro_long_break_min.clamp(1, 120);
    s.pomodoro_long_every = s.pomodoro_long_every.clamp(1, 12);
    s.auto_urgent_days = s.auto_urgent_days.min(60);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tempo-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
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
        let got = st.take_from_archive(id).unwrap();
        assert_eq!(got.unwrap().title, "hello");
        let mut n = 0;
        st.for_each_archived(|_| n += 1).unwrap();
        assert_eq!(n, 0);
        let _ = fs::remove_dir_all(dir);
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
        let quarantined = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).any(|e| {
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
        assert_eq!(storage.take_from_archive(id).unwrap().unwrap().title, "Exam");
        assert_eq!(fs::read(storage.archive_path()).unwrap(), original);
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
}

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
use std::io::{self, BufRead, BufReader, Write};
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
    if let Some(p) = std::env::var_os("TEMPO_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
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

/// Write `bytes` to `path` atomically: write a sibling temp file, fsync it,
/// then rename over the target. A crash mid-write never leaves a truncated
/// file behind. Parent directories are created as needed.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path.file_name().ok_or_else(|| io::Error::other("path has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(".tmp");
    let tmp = parent.join(tmp_name);
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Handle to the data directory.
#[derive(Clone, Debug)]
pub struct Storage {
    pub root: PathBuf,
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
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
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<TaskStore>(&bytes) {
                Ok(mut s) => {
                    s.normalize();
                    s.dirty = false;
                    (s, None)
                }
                Err(e) => {
                    let backup = self.quarantine(&path);
                    (
                        TaskStore::with_defaults(),
                        Some(format!("tasks.json could not be read ({e}); a copy was kept at {}", backup.display())),
                    )
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (TaskStore::with_defaults(), None),
            Err(e) => (TaskStore::with_defaults(), Some(format!("Could not open tasks.json: {e}"))),
        }
    }

    fn quarantine(&self, path: &Path) -> PathBuf {
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".corrupt-{ts}"));
        let backup = path.with_file_name(name);
        let _ = fs::rename(path, &backup);
        backup
    }

    /// Save the store if dirty. Compact JSON keeps the file and the write
    /// buffer small. Clears the dirty flag on success.
    pub fn save_tasks(&self, store: &mut TaskStore) -> io::Result<()> {
        if !store.dirty {
            return Ok(());
        }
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

    /// Append tasks to the archive (JSON Lines; appending never rewrites
    /// existing history).
    pub fn append_archive(&self, tasks: &[Task]) -> io::Result<()> {
        if tasks.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&self.root)?;
        let mut buf = Vec::with_capacity(tasks.len() * 256);
        for t in tasks {
            serde_json::to_writer(&mut buf, t).map_err(io::Error::other)?;
            buf.push(b'\n');
        }
        let mut f = OpenOptions::new().create(true).append(true).open(self.archive_path())?;
        f.write_all(&buf)?;
        f.sync_all()
    }

    /// Stream the archive, calling `f` for every task (newest last).
    /// Streaming keeps memory flat however large the archive grows.
    pub fn for_each_archived(&self, mut f: impl FnMut(Task)) -> io::Result<()> {
        let file = match File::open(self.archive_path()) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(t) = serde_json::from_str::<Task>(&line) {
                f(t);
            }
        }
        Ok(())
    }

    /// Remove one archived task by id (rewrites the archive file).
    /// Returns the removed task.
    pub fn take_from_archive(&self, id: u64) -> io::Result<Option<Task>> {
        let mut keep: Vec<u8> = Vec::new();
        let mut found = None;
        self.for_each_archived(|t| {
            if found.is_none() && t.id == id {
                found = Some(t);
            } else if let Ok(s) = serde_json::to_string(&t) {
                keep.extend_from_slice(s.as_bytes());
                keep.push(b'\n');
            }
        })?;
        if found.is_some() {
            atomic_write(&self.archive_path(), &keep)?;
        }
        Ok(found)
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

        let t = back.task(id).unwrap().clone();
        st.append_archive(&[t.clone()]).unwrap();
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
    fn settings_sanitized() {
        let s = Settings { zoom: 99.0, editor_font_size: f32::NAN, ..Default::default() };
        let s = sanitize_settings(s);
        assert_eq!(s.zoom, 1.0);
        assert_eq!(s.editor_font_size, Settings::default().editor_font_size);
    }
}

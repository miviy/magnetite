//! Copying or moving the Magnetite folder, and bringing a folder from
//! before into a new one. Nothing is lost on the way:
//!
//! 1. Everything is copied into a hidden folder beside the destination
//!    (`.<name>.magnetite-copy-…`), and each file is read back and compared
//!    with its original. A file that changes while it is copied is copied
//!    again.
//! 2. That folder becomes the destination in one rename, so the destination
//!    is either complete or not there at all.
//! 3. The caller saves the new location; only then, for a move, are the
//!    originals deleted (`remove_originals`), and only those still exactly
//!    as they were copied. Anything new stays in the old folder.
//!
//! A move of a Magnetite folder within one drive renames the whole folder
//! instead: one step, nothing copied. A folder from before is always copied
//! item by item (it may be the Desktop), never renamed.
//!
//! Runs on a helper thread; `Progress` is read by the window and can stop
//! the work until step 2.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::time::SystemTime;

use super::{init, older_items, CLUTTER, LOCK_FILE};
use crate::storage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The old folder stays as it is.
    Copy,
    /// The old folder's contents go once the copy is in place.
    Move,
}

/// What is copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A Magnetite folder: everything in it.
    Folder(PathBuf),
    /// A folder from Magnetite 0.2 or earlier: its items, each to its place.
    Older(PathBuf),
}

impl Source {
    pub fn path(&self) -> &Path {
        match self {
            Source::Folder(p) | Source::Older(p) => p,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub source: Source,
    /// The new Magnetite folder: not there yet, or empty.
    pub to: PathBuf,
    pub mode: Mode,
}

/// How far the work is, for the window to show.
#[derive(Debug, Default)]
pub struct Progress {
    phase: AtomicU8,
    files: AtomicU64,
    total_files: AtomicU64,
    bytes: AtomicU64,
    total_bytes: AtomicU64,
    stop: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Counting,
    Copying,
    Finishing,
    Removing,
}

impl Progress {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            0 => Phase::Counting,
            1 => Phase::Copying,
            2 => Phase::Finishing,
            _ => Phase::Removing,
        }
    }
    fn set_phase(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Relaxed);
    }
    /// (files done, files in all, bytes done, bytes in all).
    pub fn counts(&self) -> (u64, u64, u64, u64) {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        (get(&self.files), get(&self.total_files), get(&self.bytes), get(&self.total_bytes))
    }
    /// Ask the copy to stop. Honoured until the copy is put in place.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// Whether stopping still undoes anything.
    pub fn can_stop(&self) -> bool {
        matches!(self.phase(), Phase::Counting | Phase::Copying)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// Stopped on request; nothing changed.
    Stopped,
    /// Why, in a sentence for the user. Nothing changed.
    Failed(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::Stopped => "Stopped. Nothing was changed.".into(),
            Failure::Failed(why) => why.clone(),
        }
    }
}

/// An original that was copied, as it was then.
#[derive(Clone, Debug)]
struct Original {
    path: PathBuf,
    what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum What {
    Dir,
    /// `hash`: of the bytes the copy was checked against (once copied).
    File { len: u64, modified: Option<SystemTime>, hash: Option<u64> },
    Link { target: PathBuf },
}

/// A finished copy: what a move may delete.
#[derive(Debug, Default)]
pub struct Copied {
    originals: Vec<Original>,
    /// The whole folder was renamed: nothing is left to delete.
    pub renamed: bool,
    /// Things that couldn't be copied (a socket, say), left where they are.
    pub skipped: Vec<PathBuf>,
}

/// Names in a Magnetite folder that belong to the running window, never
/// copied: its lock, the assistants' endpoint, unfinished saves, unfinished
/// copies.
fn transient(name: &str) -> bool {
    name == LOCK_FILE || name == crate::mcp::bridge::ENDPOINT_FILE || unfinished(name)
}

/// An unfinished save (`storage::atomic_write`) or copy, at any depth.
fn unfinished(name: &str) -> bool {
    (name.starts_with(".magnetite-") && name.ends_with(".tmp")) || name.contains(STAGING)
}

const STAGING: &str = ".magnetite-copy-";
/// Inside a copy that isn't finished, naming the folder it is for.
const STAGING_MARK: &str = ".magnetite-unfinished-copy";

/// Copy (or, for a move within one drive, rename) the source to `plan.to`.
pub fn copy(plan: &Plan, progress: &Progress) -> Result<Copied, Failure> {
    let failed = |what: String| Failure::Failed(what);
    let to = &plan.to;
    let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(failed(format!("{} isn't a full path.", to.display())));
    };
    let Some(name) = to.file_name().and_then(|n| n.to_str()) else {
        return Err(failed(format!("{} has no usable name.", to.display())));
    };
    let from = fs::canonicalize(plan.source.path()).map_err(|e| failed(format!("Couldn't open {}: {e}", plan.source.path().display())))?;
    let real_parent = fs::canonicalize(parent).map_err(|e| failed(format!("Couldn't open {}: {e}", parent.display())))?;
    let real_to = real_parent.join(name);
    // A folder from before may hold the new one (its items move into it);
    // a Magnetite folder can't be copied into itself or into its own folder.
    let nested = matches!(plan.source, Source::Folder(_)) && (real_to.starts_with(&from) || from.starts_with(&real_to));
    if real_to == from || nested {
        return Err(failed("The new folder can't be the old one, or inside it.".into()));
    }
    ready_destination(to)?;
    sweep_stale_copies(parent, name);

    // A move within one drive: one rename, nothing copied.
    if let (Mode::Move, Source::Folder(_)) = (plan.mode, &plan.source) {
        if same_drive(&from, parent) {
            // A rename can't be stopped: say so before, and honour a Stop
            // asked for until then.
            progress.set_phase(Phase::Finishing);
            if progress.stopping() {
                return Err(Failure::Stopped);
            }
            if storage::rename_no_replace(&from, to).is_ok() {
                sync_dir(parent);
                return Ok(Copied { renamed: true, ..Default::default() });
            }
        }
    }

    progress.set_phase(Phase::Counting);
    let items: Vec<(PathBuf, PathBuf)> = match &plan.source {
        Source::Folder(root) => {
            let entries = fs::read_dir(root).map_err(|e| failed(format!("Couldn't read {}: {e}", root.display())))?;
            let mut items = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|e| failed(format!("Couldn't read {}: {e}", root.display())))?;
                let name = entry.file_name();
                if name.to_str().is_some_and(transient) {
                    continue;
                }
                items.push((entry.path(), PathBuf::from(name)));
            }
            items.sort();
            items
        }
        Source::Older(root) => older_items(root)
            .map_err(|e| failed(format!("Couldn't read {}: {e}", root.display())))?
            .into_iter()
            .map(|item| (item.from, item.to))
            .collect(),
    };
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    for (from, to) in &items {
        list(from, to, &mut entries, &mut skipped, progress).map_err(|e| failed(format!("Couldn't read {}: {e}", from.display())))?;
        if progress.stopping() {
            return Err(Failure::Stopped);
        }
    }
    // Nothing goes through a link the copy makes: an item mapped inside
    // one would be written wherever it leads (even onto its own original).
    let links: Vec<&Path> = entries.iter().filter(|e| matches!(e.what, What::Link { .. })).map(|e| e.to.as_path()).collect();
    for entry in &entries {
        if let Some(link) = links.iter().find(|link| entry.to != **link && entry.to.starts_with(link)) {
            return Err(failed(format!(
                "{} would go inside {}, which is a link. Move one of them out of the folder, then try again.",
                entry.from.display(),
                link.display()
            )));
        }
    }
    let total_bytes: u64 = entries.iter().map(|e| if let What::File { len, .. } = e.what { len } else { 0 }).sum();
    progress.total_files.store(entries.iter().filter(|e| matches!(e.what, What::File { .. })).count() as u64, Ordering::Relaxed);
    progress.total_bytes.store(total_bytes, Ordering::Relaxed);
    if let Some(free) = free_space(parent) {
        // Room for the copy, and a little to spare for saving afterwards.
        let need = total_bytes.saturating_add(16 * 1024 * 1024);
        if free < need {
            return Err(failed(format!(
                "There isn't enough free space there: the copy needs {}, and {} is free.",
                size_label(need),
                size_label(free)
            )));
        }
    }

    // Copy into a hidden folder beside the destination.
    let staging = staging_folder(parent, name).map_err(|e| failed(format!("Couldn't make a folder in {}: {e}", parent.display())))?;
    let result = (|| {
        storage::atomic_write(&staging.join(STAGING_MARK), name.as_bytes()).map_err(|e| failed(format!("Couldn't write in {}: {e}", parent.display())))?;
        progress.set_phase(Phase::Copying);
        let mut originals = Vec::with_capacity(entries.len());
        for entry in entries {
            if progress.stopping() {
                return Err(Failure::Stopped);
            }
            let dst = staging.join(&entry.to);
            let what = copy_entry(&entry, &dst, progress)?;
            originals.push(Original { path: entry.from, what });
        }
        // The layout's folders and the marker, so the copy is a Magnetite
        // folder the moment it appears.
        init(&staging).map_err(|e| failed(format!("Couldn't finish the copy: {e}")))?;
        let _ = fs::remove_file(staging.join(STAGING_MARK));
        sync_tree(&staging);
        if progress.stopping() {
            return Err(Failure::Stopped);
        }
        progress.set_phase(Phase::Finishing);
        // The destination appears whole, in one step.
        ready_destination(to)?;
        storage::rename_no_replace(&staging, to).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => failed(format!("Something else was put at {} meanwhile. Nothing was changed.", to.display())),
            _ => failed(format!("Couldn't put the copy in place at {}: {e}", to.display())),
        })?;
        sync_dir(parent);
        Ok(originals)
    })();
    match result {
        Ok(originals) => Ok(Copied { originals, renamed: false, skipped }),
        Err(failure) => {
            if fs::remove_dir_all(&staging).is_err() && staging.exists() {
                let failure = failure.message();
                return Err(Failure::Failed(format!("{failure} A partial copy was left at {}; you can delete it.", staging.display())));
            }
            Err(failure)
        }
    }
}

/// An entry to copy: where from, and where to (relative to the new folder).
struct Entry {
    from: PathBuf,
    to: PathBuf,
    what: What,
}

/// Add `from` and everything inside it, without following links.
fn list(from: &Path, to: &Path, out: &mut Vec<Entry>, skipped: &mut Vec<PathBuf>, progress: &Progress) -> io::Result<()> {
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((from, to)) = stack.pop() {
        if progress.stopping() {
            return Ok(());
        }
        let meta = fs::symlink_metadata(&from)?;
        let kind = meta.file_type();
        // An unfinished save or copy, left by a crash, isn't data.
        if from.file_name().and_then(|n| n.to_str()).is_some_and(unfinished) {
            continue;
        }
        if kind.is_symlink() {
            let target = fs::read_link(&from)?;
            out.push(Entry { from, to, what: What::Link { target } });
        } else if kind.is_dir() {
            let mut inner: Vec<(PathBuf, PathBuf)> = fs::read_dir(&from)?
                .map(|entry| entry.map(|e| (e.path(), to.join(e.file_name()))))
                .collect::<io::Result<_>>()?;
            // Popped in name order, after the folder itself.
            inner.sort_by(|a, b| b.0.cmp(&a.0));
            out.push(Entry { from, to, what: What::Dir });
            stack.extend(inner);
        } else if kind.is_file() {
            out.push(Entry { from, to, what: What::File { len: meta.len(), modified: meta.modified().ok(), hash: None } });
        } else {
            skipped.push(from);
        }
    }
    Ok(())
}

/// Copy one entry; returns the original as it was when copied.
fn copy_entry(entry: &Entry, dst: &Path, progress: &Progress) -> Result<What, Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't copy {}: {e}", entry.from.display()));
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    // Two items for one place: the second would replace the first.
    if !matches!(entry.what, What::Dir) && fs::symlink_metadata(dst).is_ok() {
        return Err(Failure::Failed(format!(
            "{} would replace something else copied to {}. Nothing was changed.",
            entry.from.display(),
            entry.to.display()
        )));
    }
    match &entry.what {
        What::Dir => {
            match fs::create_dir(dst) {
                Err(e) if !(e.kind() == io::ErrorKind::AlreadyExists && dst.is_dir()) => return Err(failed(e)),
                _ => {}
            }
            Ok(What::Dir)
        }
        What::Link { target } => {
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, dst).map_err(failed)?;
            #[cfg(windows)]
            {
                // The link's own kind, also while what it leads to is away.
                use std::os::windows::fs::FileTypeExt;
                let as_dir = fs::symlink_metadata(&entry.from).is_ok_and(|m| m.file_type().is_symlink_dir());
                let made = if as_dir { std::os::windows::fs::symlink_dir(target, dst) } else { std::os::windows::fs::symlink_file(target, dst) };
                made.map_err(failed)?;
            }
            Ok(What::Link { target: target.clone() })
        }
        What::File { len, modified, .. } => copy_file(&entry.from, dst, *len, *modified, progress),
    }
}

/// Copy a file, keep its modification time, flush it to the drive and
/// compare it with the original byte for byte. A file that changed while
/// it was copied is copied once more.
fn copy_file(from: &Path, to: &Path, mut len: u64, mut modified: Option<SystemTime>, progress: &Progress) -> Result<What, Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't copy {}: {e}", from.display()));
    for _ in 0..3 {
        fs::copy(from, to).map_err(failed)?;
        {
            let copy = open_for_times(to).map_err(failed)?;
            if let Some(time) = modified {
                // Sorting by date still works in the new folder.
                let _ = copy.set_modified(time);
            }
            flush(&copy).map_err(failed)?;
        }
        let hash = same_bytes(from, to, progress).map_err(failed)?;
        if hash.is_none() {
            if progress.stopping() {
                return Err(Failure::Stopped);
            }
            let changed = fs::symlink_metadata(from).map_err(failed)?;
            if (changed.len(), changed.modified().ok()) == (len, modified) {
                return Err(Failure::Failed(format!(
                    "The copy of {} didn't match the original. The drive may be failing; nothing was changed.",
                    from.display()
                )));
            }
        }
        let now = fs::symlink_metadata(from).map_err(failed)?;
        if hash.is_some() && (now.len(), now.modified().ok()) == (len, modified) {
            progress.files.fetch_add(1, Ordering::Relaxed);
            progress.bytes.fetch_add(len, Ordering::Relaxed);
            return Ok(What::File { len, modified, hash });
        }
        // Changed while it was copied: copy it as it is now.
        (len, modified) = (now.len(), now.modified().ok());
        let _ = fs::remove_file(to);
    }
    Err(Failure::Failed(format!(
        "{} kept changing while it was copied. Close the app that is changing it and try again.",
        from.display()
    )))
}

/// Open a copied file to set its time and flush it, even if it is read-only.
fn open_for_times(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES | GENERIC_READ: allowed on a read-only file.
        fs::OpenOptions::new().access_mode(0x0100 | 0x8000_0000).open(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

fn flush(file: &File) -> io::Result<()> {
    match file.sync_all() {
        // Windows flushes only with write access, which a read-only file
        // refuses; the copy is still checked byte for byte below.
        Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        other => other,
    }
}

/// Whether two files hold the same bytes: if so, a hash of them, to tell
/// later whether the original still holds them.
fn same_bytes(a: &Path, b: &Path, progress: &Progress) -> io::Result<Option<u64>> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(None);
    }
    let (mut x, mut y) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    let mut hasher = std::hash::DefaultHasher::new();
    loop {
        if progress.stopping() {
            return Ok(None);
        }
        let n = read_full(&mut a, &mut x)?;
        let m = read_full(&mut b, &mut y)?;
        if n != m || x[..n] != y[..m] {
            return Ok(None);
        }
        if n == 0 {
            return Ok(Some(std::hash::Hasher::finish(&hasher)));
        }
        std::hash::Hasher::write(&mut hasher, &x[..n]);
    }
}

/// The hash `same_bytes` gives a file.
fn hash_file(path: &Path) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut hasher = std::hash::DefaultHasher::new();
    loop {
        let n = read_full(&mut file, &mut buf)?;
        if n == 0 {
            return Ok(std::hash::Hasher::finish(&hasher));
        }
        std::hash::Hasher::write(&mut hasher, &buf[..n]);
    }
}

fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// The destination must be free: nothing there, or an empty folder (made
/// for it), which goes so the copy can take its name. Only the system's
/// clutter and a lock no window holds go with it; anything that appears
/// meanwhile keeps the folder, and the copy is refused.
fn ready_destination(to: &Path) -> Result<(), Failure> {
    match super::kind(to) {
        Ok(super::Kind::Missing) => Ok(()),
        Ok(super::Kind::Empty) => {
            let refused = |e: io::Error| Failure::Failed(format!("Couldn't use the empty folder at {}: {e}", to.display()));
            // Held while its file goes, so a window opening the folder
            // meanwhile gets a lock of its own (see `remove_if_emptied`).
            let lock = match storage::lock_data_dir(to) {
                Ok(lock) => lock,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return Err(Failure::Failed(format!("{} is open in another Magnetite window. Close it, or choose another place.", to.display())));
                }
                Err(e) => return Err(refused(e)),
            };
            for entry in fs::read_dir(to).map_err(refused)?.flatten() {
                let name = entry.file_name();
                let ours = name.to_str().is_some_and(|n| n == LOCK_FILE || CLUTTER.contains(&n));
                if ours && entry.file_type().is_ok_and(|t| t.is_file()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
            drop(lock);
            fs::remove_dir(to).map_err(refused)
        }
        Ok(_) => Err(Failure::Failed(format!("There's something at {} already. Choose another place or name.", to.display()))),
        Err(e) => Err(Failure::Failed(format!("Couldn't look at {}: {e}", to.display()))),
    }
}

/// A new, empty Magnetite folder at `to` (nothing there, or an empty
/// folder). Set up beside it and put in place in one step, so a failure
/// part way leaves nothing that looks like a Magnetite folder.
pub fn make_new(to: &Path) -> Result<(), Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't make {}: {e}", to.display()));
    let (Some(parent), Some(name)) = (to.parent().filter(|p| !p.as_os_str().is_empty()), to.file_name().and_then(|n| n.to_str())) else {
        return Err(Failure::Failed(format!("{} isn't a full path.", to.display())));
    };
    ready_destination(to)?;
    sweep_stale_copies(parent, name);
    let staging = staging_folder(parent, name).map_err(failed)?;
    let result = storage::atomic_write(&staging.join(STAGING_MARK), name.as_bytes())
        .and_then(|_| init(&staging))
        .and_then(|_| fs::remove_file(staging.join(STAGING_MARK)))
        .and_then(|_| {
            sync_tree(&staging);
            storage::rename_no_replace(&staging, to)
        });
    match result {
        Ok(()) => {
            sync_dir(parent);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            Err(match e.kind() {
                io::ErrorKind::AlreadyExists => Failure::Failed(format!("Something else was put at {} meanwhile. Nothing was changed.", to.display())),
                _ => failed(e),
            })
        }
    }
}

/// A new hidden folder beside the destination for the copy.
fn staging_folder(parent: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 0..1000u32 {
        let path = parent.join(format!(".{name}{STAGING}{}-{n}", std::process::id()));
        match super::make_private_dir(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
            Ok(()) => return Ok(path),
        }
    }
    Err(io::Error::other("too many unfinished copies"))
}

/// Unfinished copies for the same name that a crash left over a day ago.
fn sweep_stale_copies(parent: &Path, name: &str) {
    let prefix = format!(".{name}{STAGING}");
    let Ok(entries) = fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let Some(entry_name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !entry_name.starts_with(&prefix) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let mark = entry.path().join(STAGING_MARK);
        let old = fs::metadata(&mark).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|age| age.as_secs() > 24 * 60 * 60) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// After the new location is saved: delete each original that still holds
/// exactly what was copied, deepest first. Returns what stayed because it
/// changed or appeared meanwhile.
pub fn remove_originals(copied: &Copied, progress: &Progress) -> Vec<PathBuf> {
    progress.set_phase(Phase::Removing);
    let mut kept: Vec<PathBuf> = Vec::new();
    for original in copied.originals.iter().rev() {
        let now = fs::symlink_metadata(&original.path);
        let removed = match (&original.what, &now) {
            // Its bytes are read again: a file can change and keep its size and date.
            (What::File { len, modified, hash: Some(hash) }, Ok(meta))
                if meta.is_file() && meta.len() == *len && meta.modified().ok() == *modified && hash_file(&original.path).ok() == Some(*hash) =>
            {
                fs::remove_file(&original.path)
            }
            (What::Link { target }, Ok(meta)) if meta.file_type().is_symlink() && fs::read_link(&original.path).ok().as_ref() == Some(target) => {
                remove_link(&original.path)
            }
            // A folder goes once it is empty. One that still holds something
            // stays: what changed (said already), what couldn't be copied
            // (said separately), or something new (said here).
            (What::Dir, Ok(meta)) if meta.is_dir() => match fs::remove_dir(&original.path) {
                Ok(()) => Ok(()),
                Err(_) if kept.iter().chain(&copied.skipped).any(|p| p.starts_with(&original.path)) => Ok(()),
                Err(e) => Err(e),
            },
            (_, Err(e)) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(io::Error::other("changed")),
        };
        if removed.is_err() {
            kept.push(original.path.clone());
        }
    }
    kept
}

fn remove_link(path: &Path) -> io::Result<()> {
    // A link to a folder is removed as a folder on Windows.
    fs::remove_file(path).or_else(|e| if cfg!(windows) { fs::remove_dir(path) } else { Err(e) })
}

fn same_drive(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::metadata(a), fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev())
    }
    #[cfg(not(unix))]
    {
        // The rename itself refuses another drive.
        let _ = (a, b);
        true
    }
}

/// Make a folder's new entries last through a power cut (Unix).
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn sync_tree(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(entry.path());
                }
            }
        }
        sync_dir(&dir);
    }
}

/// Free space for this user on the drive holding `dir`, where it can be told.
fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
        // SAFETY: a NUL-terminated path and a zeroed struct statvfs fills in.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut free = 0u64;
        // SAFETY: a NUL-terminated path; the other outputs may be null.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
        };
        (ok != 0).then_some(free)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = dir;
        None
    }
}

/// "12.4 MB".
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return if bytes == 1 { "1 byte".into() } else { format!("{bytes} bytes") };
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

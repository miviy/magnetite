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

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::time::SystemTime;

use super::{init, older_items, CLUTTER, LOCK_FILE, MOVED_FILE, STAGING_MARK};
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
    /// A move's mark (`Config::begin_move`), put in the new folder before
    /// it appears, so the move's note can tell it is the folder this move
    /// made.
    pub moving: Option<String>,
}

/// How far the work is, for the window to show.
#[derive(Debug, Default)]
pub struct Progress {
    /// The phase, and `STOP` once a stop was asked for: one value, so a
    /// stop and the step that can't be undone never both win.
    state: AtomicU8,
    files: AtomicU64,
    total_files: AtomicU64,
    bytes: AtomicU64,
    total_bytes: AtomicU64,
}

const STOP: u8 = 0x80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Counting,
    Copying,
    Finishing,
    Removing,
}

impl Progress {
    pub fn phase(&self) -> Phase {
        match self.state.load(Ordering::Acquire) & !STOP {
            0 => Phase::Counting,
            1 => Phase::Copying,
            2 => Phase::Finishing,
            _ => Phase::Removing,
        }
    }
    // `fetch_update` is deprecated for `try_update`, which needs Rust 1.95. Drop
    // this and the other three `allow(deprecated)` here once Cargo.toml asks for that.
    #[allow(deprecated)]
    fn set_phase(&self, phase: Phase) {
        let _ = self.state.fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| Some((s & STOP) | phase as u8));
    }
    /// (files done, files in all, bytes done, bytes in all).
    pub fn counts(&self) -> (u64, u64, u64, u64) {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        (get(&self.files), get(&self.total_files), get(&self.bytes), get(&self.total_bytes))
    }
    /// Ask the copy to stop: false once it is being put in place, which
    /// can't be stopped.
    #[allow(deprecated)]
    pub fn stop(&self) -> bool {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| matches!(s & !STOP, 0 | 1).then_some(s | STOP))
            .is_ok()
    }
    pub fn stopping(&self) -> bool {
        self.state.load(Ordering::Acquire) & STOP != 0
    }
    /// Go on to putting the copy in place, unless a stop was asked for
    /// first: after this, `stop` is refused.
    #[allow(deprecated)]
    pub(crate) fn commit(&self) -> bool {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |s| (s & STOP == 0).then_some(Phase::Finishing as u8))
            .is_ok()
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
    /// Where its copy is, in the new folder.
    copy: PathBuf,
    /// A link's copy: where it leads.
    leads: Option<PathBuf>,
}

/// A folder as it was put in place, to tell later that the folder at its
/// name is still that one: not one put there since (by a sync app, say).
#[derive(Clone, Debug)]
pub struct Made {
    path: PathBuf,
    /// Looked at before it was renamed there: a rename keeps a folder's
    /// identity.
    was: fs::Metadata,
}

impl Made {
    /// The folder at `from`, about to be renamed to `to`.
    fn before_rename(from: &Path, to: &Path) -> io::Result<Self> {
        let was = fs::symlink_metadata(from)?;
        if !was.is_dir() {
            return Err(io::Error::other("not a folder"));
        }
        Ok(Self { path: to.to_path_buf(), was })
    }

    /// Whether the folder at `path` is this one.
    pub fn is_at(&self, path: &Path) -> bool {
        self.path == path && fs::symlink_metadata(path).is_ok_and(|now| now.is_dir() && storage::same_file(&now, &self.was))
    }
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
    /// A Magnetite folder copied whole: anything left in it after the
    /// originals go arrived meanwhile.
    root: Option<PathBuf>,
    /// Where the new folder keeps its settings, relative to it, as it was
    /// made: a sync app can change its marker later.
    settings: PathBuf,
    /// The new folder as it was put in place: it opens, and its originals
    /// go, only while it is still that folder.
    pub made: Option<Made>,
    /// The drive didn't confirm that the new folder was saved to it (its
    /// name in the folder above wasn't flushed): a move keeps its originals.
    pub unconfirmed: bool,
}

impl Copied {
    /// How much of what was in the folder isn't in the copy: links that lead
    /// out of it (copied as links, not what they lead to) and special files.
    pub fn left_out(&self) -> usize {
        self.skipped.len() + self.originals.iter().filter(|o| o.leads.as_ref().is_some_and(|l| l.is_absolute())).count()
    }
}

/// Names in a Magnetite folder that belong to the running window or to
/// unfinished work, never copied: its lock, the assistants' endpoint, a
/// move's or a copy's marks, unfinished saves and copies.
fn transient(name: &str, is_dir: bool) -> bool {
    let file = !is_dir && [LOCK_FILE, crate::mcp::bridge::ENDPOINT_FILE, MOVED_FILE, STAGING_MARK].contains(&name);
    file || unfinished(name, is_dir)
}

/// An unfinished save (`storage::atomic_write`) or copy that a crash left,
/// at any depth: by the exact name Magnetite gave it, and its kind, so a
/// document whose name only looks like one is still copied.
fn unfinished(name: &str, is_dir: bool) -> bool {
    let numbered = |rest: &str| rest.split_once('-').is_some_and(|(a, b)| digits(a) && digits(b));
    if is_dir {
        // `.<name>.magnetite-copy-<process>-<n>`
        name.starts_with('.') && name.rsplit_once(STAGING).is_some_and(|(_, rest)| numbered(rest))
    } else {
        // `.magnetite-<process>-<n>.tmp`
        name.strip_prefix(".magnetite-").and_then(|rest| rest.strip_suffix(".tmp")).is_some_and(numbered)
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

const STAGING: &str = ".magnetite-copy-";
/// An original taken aside while it is checked and removed.
const REMOVING: &str = ".magnetite-removing-";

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
    // Looked at only: an empty folder chosen stays until the copy goes in.
    check_destination(to)?;
    sweep_stale_copies(parent, name);

    // A move within one drive: one rename, nothing copied.
    if let (Mode::Move, Source::Folder(_)) = (plan.mode, &plan.source) {
        if same_drive(&from, parent) {
            // A rename can't be stopped: a Stop asked for until now wins,
            // and after this none is taken.
            if !progress.commit() {
                return Err(Failure::Stopped);
            }
            let emptied = ready_destination(to)?;
            // The folder goes marked as this move's (see `Plan::moving`).
            let mark = from.join(MOVED_FILE);
            if let Some(moving) = &plan.moving {
                if let Err(e) = storage::atomic_write(&mark, moving.as_bytes()) {
                    if emptied {
                        restore_empty(to);
                    }
                    return Err(failed(format!("Couldn't write in {}: {e}", from.display())));
                }
            }
            let made = Made::before_rename(&from, to).ok();
            if made.is_some() && storage::rename_no_replace(&from, to).is_ok() {
                // Should a power cut undo the rename, the move's note says
                // where to look: nothing is deleted after a rename.
                let _ = storage::sync_dir(parent);
                return Ok(Copied { renamed: true, made, ..Default::default() });
            }
            // Copied instead (another drive after all, say).
            if plan.moving.is_some() {
                let _ = fs::remove_file(&mark);
            }
            if emptied {
                restore_empty(to);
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
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if name.to_str().is_some_and(|name| transient(name, is_dir)) {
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
    let links: HashSet<&Path> = entries.iter().filter(|e| matches!(e.what, What::Link { .. })).map(|e| e.to.as_path()).collect();
    if !links.is_empty() {
        for (n, entry) in entries.iter().enumerate() {
            if n % 4096 == 0 && progress.stopping() {
                return Err(Failure::Stopped);
            }
            if let Some(link) = entry.to.ancestors().skip(1).find(|folder| links.contains(folder)) {
                return Err(failed(format!(
                    "{} would go inside {}, which is a link. Move one of them out of the folder, then try again.",
                    entry.from.display(),
                    link.display()
                )));
            }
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
    let places = Places::new(plan.source.path(), &from, &items);

    // Copy into a hidden folder beside the destination.
    let staging = staging_folder(parent, name).map_err(|e| failed(format!("Couldn't make a folder in {}: {e}", parent.display())))?;
    let result = (|| {
        // Kept until the copy is in place, so a copy a crash cut short is
        // told apart and swept away later (`sweep_stale_copies`); held all
        // the while, so one still going on never is.
        let _marked = mark_staging(&staging, name).map_err(|e| failed(format!("Couldn't write in {}: {e}", parent.display())))?;
        progress.set_phase(Phase::Copying);
        let mut originals = Vec::with_capacity(entries.len());
        for entry in entries {
            if progress.stopping() {
                return Err(Failure::Stopped);
            }
            let (what, leads) = copy_entry(&entry, &staging, &places, progress)?;
            originals.push(Original { path: entry.from, what, copy: entry.to, leads });
        }
        // The layout's folders and the marker, so the copy is a Magnetite
        // folder the moment it appears.
        init(&staging).map_err(|e| failed(format!("Couldn't finish the copy: {e}")))?;
        if let Some(moving) = &plan.moving {
            storage::atomic_write(&staging.join(MOVED_FILE), moving.as_bytes()).map_err(|e| failed(format!("Couldn't finish the copy: {e}")))?;
        }
        sync_tree(&staging).map_err(|e| failed(format!("Couldn't save the copy to the drive: {e}")))?;
        let made = Made::before_rename(&staging, to).map_err(|e| failed(format!("Couldn't finish the copy: {e}")))?;
        let settings = Path::new(storage::Layout::of(&staging).name(storage::SETTINGS_DIR)).join(storage::SETTINGS_FILE);
        if !progress.commit() {
            return Err(Failure::Stopped);
        }
        // The destination appears whole, in one step. (Windows may not
        // rename a folder with a file open in it: the mark is let go of
        // just before.)
        let emptied = ready_destination(to)?;
        #[cfg(windows)]
        drop(_marked);
        storage::rename_no_replace(&staging, to).map_err(|e| {
            if emptied {
                restore_empty(to);
            }
            match e.kind() {
                io::ErrorKind::AlreadyExists => failed(format!("Something else was put at {} meanwhile. Nothing was changed.", to.display())),
                _ => failed(format!("Couldn't put the copy in place at {}: {e}", to.display())),
            }
        })?;
        // In place: from here nothing fails. Only a folder the drive
        // confirms is there for good lets a move delete its originals; one
        // put at its name since (by a sync app, say) is never opened
        // (`Made::is_at`). A mark left by a crash now is taken away when the
        // folder next opens (`prepare`).
        let there = made.is_at(to);
        if there {
            let _ = fs::remove_file(to.join(STAGING_MARK));
        }
        let unconfirmed = !there || storage::flush_dir(parent).is_err();
        Ok((originals, settings, Some(made), unconfirmed))
    })();
    match result {
        Ok((originals, settings, made, unconfirmed)) => Ok(Copied {
            originals,
            renamed: false,
            skipped,
            root: matches!(plan.source, Source::Folder(_)).then(|| plan.source.path().to_path_buf()),
            settings,
            made,
            unconfirmed,
        }),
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
    #[cfg(target_os = "macos")]
    let foreign = !keeps_attributes(from);
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((from, to)) = stack.pop() {
        if progress.stopping() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if foreign && holds_attributes(&from) {
            continue;
        }
        let meta = fs::symlink_metadata(&from)?;
        let kind = meta.file_type();
        // An unfinished save or copy, left by a crash, isn't data.
        if from.file_name().and_then(|n| n.to_str()).is_some_and(|name| unfinished(name, kind.is_dir())) {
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

/// Whether the drive `path` is on keeps a file's attributes with the file.
/// On others (exFAT, say) macOS puts them in a hidden `._name` beside it.
#[cfg(target_os = "macos")]
fn keeps_attributes(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return true };
    // SAFETY: a NUL-terminated path and a zeroed struct statfs fills in,
    // whose name of the file system is NUL-terminated.
    let name = unsafe {
        let mut stat: libc::statfs = std::mem::zeroed();
        if libc::statfs(path.as_ptr(), &mut stat) != 0 {
            return true;
        }
        std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()).to_bytes().to_vec()
    };
    matches!(name.as_slice(), b"apfs" | b"hfs")
}

/// Whether `path` is such a `._name`: copying the file it belongs to brings
/// the attributes along, so it isn't copied as a file of its own.
#[cfg(target_os = "macos")]
fn holds_attributes(path: &Path) -> bool {
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    let Some(owner) = path.file_name().and_then(|n| n.as_bytes().strip_prefix(b"._")) else { return false };
    let mut magic = [0; 4];
    !owner.is_empty()
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && fs::symlink_metadata(path.with_file_name(std::ffi::OsStr::from_bytes(owner))).is_ok()
        && File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok()
        && magic == [0, 5, 0x16, 7]
}

/// Where the items copied come from, and go: for links between them.
struct Places {
    /// Each item: where it is (as given, and with links worked out), and
    /// where it goes in the new folder.
    items: Vec<(PathBuf, PathBuf, PathBuf)>,
}

impl Places {
    fn new(given: &Path, real: &Path, items: &[(PathBuf, PathBuf)]) -> Self {
        let items = items
            .iter()
            .map(|(from, to)| {
                let real_from = from.strip_prefix(given).map_or_else(|_| from.clone(), |rest| real.join(rest));
                (from.clone(), real_from, to.clone())
            })
            .collect();
        Self { items }
    }

    /// What the copy of the link at `from` (to go at `to`, in the new
    /// folder) leads to: the same place as the original. A link to
    /// something copied leads to its copy, worked out from where the link's
    /// copy is; a link to anything else leads there by its full path.
    /// Nothing is followed or copied.
    fn link_target(&self, from: &Path, to: &Path, target: &Path) -> PathBuf {
        let Some(leads) = from.parent().and_then(|folder| resolve(&folder.join(target))) else {
            return target.to_path_buf();
        };
        let copied = self.items.iter().find_map(|(given, real, item_to)| {
            let rest = leads.strip_prefix(given).or_else(|_| leads.strip_prefix(real)).ok()?;
            Some(if rest.as_os_str().is_empty() { item_to.clone() } else { item_to.join(rest) })
        });
        let Some(copy) = copied else {
            return if target.is_absolute() { target.to_path_buf() } else { leads };
        };
        let here = to.parent().unwrap_or(Path::new(""));
        // The link's own words, where they lead there still: going up only
        // first, through the copy's own folders (a `..` after a name could
        // follow a link).
        if !target.is_absolute() && ups_first(target) && tidy(&here.join(target)).as_deref() == Some(copy.as_path()) {
            return target.to_path_buf();
        }
        relative(here, &copy)
    }
}

/// Where `path` leads. A `..` after a link goes above where the link leads,
/// which the words alone can't tell: a path with one is looked up on the
/// drive (`None` if it isn't there).
fn resolve(path: &Path) -> Option<PathBuf> {
    if !path.components().any(|part| part == Component::ParentDir) {
        return tidy(path);
    }
    match (path.parent(), path.file_name()) {
        // The last name itself isn't followed: it may be a link copied too.
        (Some(folder), Some(name)) => fs::canonicalize(folder).ok().map(|folder| folder.join(name)),
        _ => fs::canonicalize(path).ok(),
    }
}

/// Whether every `..` in `path` comes before its first name.
fn ups_first(path: &Path) -> bool {
    let mut named = false;
    for part in path.components() {
        match part {
            Component::ParentDir if named => return false,
            Component::Normal(_) => named = true,
            _ => {}
        }
    }
    true
}

/// `path` with `.` and `..` worked out by its words alone. `None` for a
/// relative path that goes above where it starts.
fn tidy(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => {
                out.pop();
                depth -= 1;
            }
            // Above the top of the drive is the top.
            Component::ParentDir if path.has_root() => {}
            Component::ParentDir => return None,
            Component::Normal(_) => {
                out.push(part);
                depth += 1;
            }
            Component::Prefix(_) | Component::RootDir => out.push(part),
        }
    }
    Some(out)
}

/// The way from the folder `from` to `to`, both inside one folder.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for part in &b[common..] {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Copy one entry into `staging`; returns the original as it was when
/// copied, and for a link where its copy leads.
fn copy_entry(entry: &Entry, staging: &Path, places: &Places, progress: &Progress) -> Result<(What, Option<PathBuf>), Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't copy {}: {e}", entry.from.display()));
    let taken = || {
        Failure::Failed(format!(
            "{} would replace something else copied to {}. Nothing was changed.",
            entry.from.display(),
            entry.to.display()
        ))
    };
    // Every folder on the way is one the copy made, never a link copied
    // there: on some drives two names that differ only in case are one.
    if let Some(folder) = entry.to.parent() {
        match real_folders(staging, folder) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(taken()),
            other => other.map_err(failed)?,
        }
    }
    let dst = staging.join(&entry.to);
    // Two items for one place: the second would replace the first.
    if !matches!(entry.what, What::Dir) && fs::symlink_metadata(&dst).is_ok() {
        return Err(taken());
    }
    match &entry.what {
        What::Dir => {
            match fs::create_dir(&dst) {
                Ok(()) => {}
                // Made already, as a folder, for something mapped inside it.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(taken()),
                Err(e) => return Err(failed(e)),
            }
            Ok((What::Dir, None))
        }
        What::Link { target } => {
            let leads = places.link_target(&entry.from, &entry.to, target);
            #[cfg(unix)]
            std::os::unix::fs::symlink(&leads, &dst).map_err(failed)?;
            #[cfg(windows)]
            {
                // The link's own kind, also while what it leads to is away.
                use std::os::windows::fs::FileTypeExt;
                let as_dir = fs::symlink_metadata(&entry.from).is_ok_and(|m| m.file_type().is_symlink_dir());
                let made = if as_dir { std::os::windows::fs::symlink_dir(&leads, &dst) } else { std::os::windows::fs::symlink_file(&leads, &dst) };
                made.map_err(failed)?;
            }
            // As the original was, to tell later that it still is.
            Ok((What::Link { target: target.clone() }, Some(leads)))
        }
        What::File { len, modified, .. } => Ok((copy_file(&entry.from, &dst, *len, *modified, progress)?, None)),
    }
}

/// Make each folder of `inside` (relative to `root`) that isn't there yet;
/// each one there must be a real folder, not a link (`AlreadyExists`).
fn real_folders(root: &Path, inside: &Path) -> io::Result<()> {
    let mut path = root.to_path_buf();
    for part in inside.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} isn't a folder", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&path)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Copy a file, keep its modification time, flush it to the drive and
/// compare it with the original byte for byte. A file that changed while
/// it was copied is copied once more; one replaced meanwhile (by a link,
/// say) isn't copied.
fn copy_file(from: &Path, to: &Path, mut len: u64, mut modified: Option<SystemTime>, progress: &Progress) -> Result<What, Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't copy {}: {e}", from.display()));
    let replaced = || Failure::Failed(format!("{} was replaced while it was copied. Nothing was changed; try again.", from.display()));
    for _ in 0..3 {
        // The file listed, never what a link put at its name leads to: the
        // copy is checked against the bytes read through this handle.
        let mut original = open_original(from).map_err(|e| if e.kind() == io::ErrorKind::InvalidData { replaced() } else { failed(e) })?;
        fs::copy(from, to).map_err(failed)?;
        finish_copy(to, modified).map_err(failed)?;
        let hash = same_bytes(&mut original, to, progress).map_err(failed)?;
        if hash.is_none() && progress.stopping() {
            return Err(Failure::Stopped);
        }
        let now = original.metadata().map_err(failed)?;
        // Still the file at that name.
        let named = fs::symlink_metadata(from).map_err(failed)?;
        if !named.is_file() || !storage::same_file(&named, &now) {
            return Err(replaced());
        }
        let unchanged = (now.len(), now.modified().ok()) == (len, modified);
        match hash {
            Some(hash) if unchanged => {
                progress.files.fetch_add(1, Ordering::Relaxed);
                progress.bytes.fetch_add(len, Ordering::Relaxed);
                return Ok(What::File { len, modified, hash: Some(hash) });
            }
            None if unchanged => {
                return Err(Failure::Failed(format!(
                    "The copy of {} didn't match the original. The drive may be failing; nothing was changed.",
                    from.display()
                )));
            }
            _ => {}
        }
        // Changed while it was copied: copy it as it is now.
        #[allow(deprecated)]
        let _ = progress.total_bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |total| Some(total.saturating_sub(len).saturating_add(now.len())));
        (len, modified) = (now.len(), now.modified().ok());
        remove_copy(to);
    }
    Err(Failure::Failed(format!(
        "{} kept changing while it was copied. Close the app that is changing it and try again.",
        from.display()
    )))
}

/// Open the file at `path` to read, never through a link (where the system
/// can tell) and never anything but a file (`InvalidData`).
fn open_original(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Not through a link, and never waiting on a pipe put there.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let not_a_file = || io::Error::new(io::ErrorKind::InvalidData, "not a file");
    let file = options.open(path).map_err(|e| if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) { not_a_file() } else { e })?;
    if !file.metadata()?.is_file() {
        return Err(not_a_file());
    }
    Ok(file)
}

/// Give a copied file its original's date and flush it to the drive,
/// read-only or not.
fn finish_copy(path: &Path, modified: Option<SystemTime>) -> io::Result<()> {
    #[cfg(windows)]
    {
        // Windows flushes only through a handle that may write, which a
        // read-only file refuses: the copy may be written for the moment
        // this takes, and is read-only again through that handle.
        let mut permissions = fs::metadata(path)?.permissions();
        let read_only = permissions.readonly();
        if read_only {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions.clone())?;
        }
        let file = fs::OpenOptions::new().write(true).open(path)?;
        if let Some(time) = modified {
            // Sorting by date still works in the new folder.
            let _ = file.set_modified(time);
        }
        if read_only {
            permissions.set_readonly(true);
            file.set_permissions(permissions)?;
        }
        storage::flush(&file)
    }
    #[cfg(not(windows))]
    {
        let file = File::open(path)?;
        if let Some(time) = modified {
            // Sorting by date still works in the new folder.
            let _ = file.set_modified(time);
        }
        storage::flush(&file)
    }
}

/// Delete a copy that is to be made again, read-only or not.
fn remove_copy(path: &Path) {
    #[cfg(windows)]
    if let Ok(meta) = fs::symlink_metadata(path) {
        let mut permissions = meta.permissions();
        if meta.is_file() && permissions.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    let _ = fs::remove_file(path);
}

/// Whether the file open as `a` (read from its start) holds the same bytes
/// as the file at `b`: if so, a hash of them, to tell later whether the
/// original still holds them.
fn same_bytes(a: &mut File, b: &Path, progress: &Progress) -> io::Result<Option<u64>> {
    let mut b = File::open(b)?;
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(None);
    }
    let (mut x, mut y) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    let mut hasher = std::hash::DefaultHasher::new();
    loop {
        if progress.stopping() {
            return Ok(None);
        }
        let n = read_full(a, &mut x)?;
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

/// The hash `same_bytes` gives the file open as `file`, read from its start.
fn hash_open(file: &mut File) -> io::Result<u64> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut hasher = std::hash::DefaultHasher::new();
    loop {
        let n = read_full(file, &mut buf)?;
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

/// Whether `to` can take the new folder: nothing there, or an empty
/// folder no window holds. Nothing is changed.
fn check_destination(to: &Path) -> Result<(), Failure> {
    match super::kind(to) {
        Ok(super::Kind::Missing) => Ok(()),
        // Looked at without making a lock file there: nothing is written to
        // the destination before the copy is ready.
        Ok(super::Kind::Empty) if storage::is_held(to) => {
            Err(destination_refused(to, io::Error::new(io::ErrorKind::WouldBlock, "held")))
        }
        Ok(super::Kind::Empty) => Ok(()),
        Ok(_) => Err(Failure::Failed(format!("There's something at {} already. Choose another place or name.", to.display()))),
        Err(e) => Err(Failure::Failed(format!("Couldn't look at {}: {e}", to.display()))),
    }
}

fn destination_refused(to: &Path, e: io::Error) -> Failure {
    if e.kind() == io::ErrorKind::WouldBlock {
        Failure::Failed(format!("{} is open in another Magnetite window. Close it, or choose another place.", to.display()))
    } else {
        Failure::Failed(format!("Couldn't use the empty folder at {}: {e}", to.display()))
    }
}

/// Just before the new folder goes in: an empty folder at `to` goes (with
/// only Magnetite's lock and the system's clutter in it). True when one did.
fn ready_destination(to: &Path) -> Result<bool, Failure> {
    match super::kind(to) {
        Ok(super::Kind::Missing) => Ok(false),
        Ok(super::Kind::Empty) => {
            // Held while its file goes, so a window opening the folder
            // meanwhile gets a lock of its own (see `remove_if_emptied`).
            let lock = storage::lock_data_dir(to).map_err(|e| destination_refused(to, e))?;
            let refused = |e: io::Error| destination_refused(to, e);
            for entry in fs::read_dir(to).map_err(refused)?.flatten() {
                let name = entry.file_name();
                let ours = name.to_str().is_some_and(|n| n == LOCK_FILE || CLUTTER.contains(&n));
                if ours && entry.file_type().is_ok_and(|t| t.is_file()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
            drop(lock);
            fs::remove_dir(to).map_err(refused)?;
            Ok(true)
        }
        Ok(_) => Err(Failure::Failed(format!("There's something at {} already. Choose another place or name.", to.display()))),
        Err(e) => Err(Failure::Failed(format!("Couldn't look at {}: {e}", to.display()))),
    }
}

/// The new folder didn't go in: the empty folder chosen comes back (unless
/// something else is there now).
fn restore_empty(to: &Path) {
    let _ = fs::create_dir(to);
}

/// A new, empty Magnetite folder at `to` (nothing there, or an empty
/// folder). Set up beside it and put in place in one step, so a failure
/// part way leaves nothing that looks like a Magnetite folder. Returns the
/// folder made, to open only while it is still that one.
pub fn make_new(to: &Path) -> Result<Made, Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't make {}: {e}", to.display()));
    let (Some(parent), Some(name)) = (to.parent().filter(|p| !p.as_os_str().is_empty()), to.file_name().and_then(|n| n.to_str())) else {
        return Err(Failure::Failed(format!("{} isn't a full path.", to.display())));
    };
    check_destination(to)?;
    sweep_stale_copies(parent, name);
    let staging = staging_folder(parent, name).map_err(failed)?;
    // The mark stays, held, until the folder is in place (see `copy`).
    let set_up = mark_staging(&staging, name).and_then(|marked| {
        init(&staging)?;
        sync_tree(&staging)?;
        Ok((marked, Made::before_rename(&staging, to)?))
    });
    let (marked, made) = match set_up {
        Ok(set_up) => set_up,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(failed(e));
        }
    };
    let emptied = ready_destination(to);
    // Let go of before the rename: Windows may not rename a folder with a
    // file open in it (this takes a moment, unlike a copy).
    drop(marked);
    let emptied = match emptied {
        Ok(emptied) => emptied,
        Err(failure) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(failure);
        }
    };
    let result = storage::rename_no_replace(&staging, to).inspect_err(|_| {
        if emptied {
            restore_empty(to);
        }
    });
    match result {
        Ok(()) => {
            if made.is_at(to) {
                let _ = fs::remove_file(to.join(STAGING_MARK));
            }
            // Nothing in it yet to lose: should a power cut undo this, the
            // folder is made again.
            let _ = storage::sync_dir(parent);
            Ok(made)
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

/// Copy the file or folder at `from` to `to` (nothing there yet, in a folder
/// that is), read back and compared like everything `copy` copies. A folder
/// comes with everything in it, links kept as links.
pub fn copy_item(from: &Path, to: &Path) -> Result<(), Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't copy {}: {e}", from.display()));
    let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else {
        return Err(Failure::Failed(format!("{} isn't a full path.", to.display())));
    };
    let progress = Progress::default();
    let (mut entries, mut skipped) = (Vec::new(), Vec::new());
    list(from, Path::new(name), &mut entries, &mut skipped, &progress).map_err(failed)?;
    if !skipped.is_empty() || matches!(entries.first(), None | Some(Entry { what: What::Link { .. }, .. })) {
        return Err(failed(io::Error::other("it isn't a plain file or folder")));
    }
    let real = fs::canonicalize(from).map_err(failed)?;
    let places = Places::new(from, &real, &[(from.to_path_buf(), PathBuf::from(name))]);
    for entry in &entries {
        copy_entry(entry, folder, &places, &progress)?;
    }
    if fs::symlink_metadata(to).map_err(failed)?.is_dir() {
        sync_tree(to).map_err(failed)?;
    }
    Ok(())
}

/// Make the folder `to` (nothing there yet) in one step: `fill` writes what
/// goes in it into a hidden folder beside it, which then takes its name. If
/// anything fails, nothing is left. `kind` names the hidden folder, so one a
/// crash left is swept by a later call with the same `kind`.
pub fn make_whole(to: &Path, kind: &str, fill: impl FnOnce(&Path) -> Result<(), Failure>) -> Result<(), Failure> {
    let failed = |e: io::Error| Failure::Failed(format!("Couldn't make {}: {e}", to.display()));
    let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(Failure::Failed(format!("{} isn't a full path.", to.display())));
    };
    sweep_stale_copies(parent, kind);
    let staging = staging_folder(parent, kind).map_err(failed)?;
    let result = (|| {
        let marked = mark_staging(&staging, kind).map_err(failed)?;
        fill(&staging)?;
        sync_tree(&staging).map_err(failed)?;
        // Let go of before the rename (see `make_new`).
        drop(marked);
        storage::rename_no_replace(&staging, to).map_err(failed)
    })();
    if let Err(failure) = result {
        if fs::remove_dir_all(&staging).is_err() && staging.exists() {
            return Err(Failure::Failed(format!("{} A partial copy was left at {}; you can delete it.", failure.message(), staging.display())));
        }
        return Err(failure);
    }
    let _ = fs::remove_file(to.join(STAGING_MARK));
    let _ = storage::sync_dir(parent);
    Ok(())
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

/// Mark `staging` as a copy (or new folder) for `name` being made, and hold
/// the mark until it is in place: the handle returned.
fn mark_staging(staging: &Path, name: &str) -> io::Result<File> {
    let mark = staging.join(STAGING_MARK);
    storage::atomic_write(&mark, name.as_bytes())?;
    let file = fs::OpenOptions::new().read(true).write(true).open(&mark)?;
    file.lock()?;
    Ok(file)
}

/// Unfinished copies for the same name that a crash left over a day ago:
/// only those whose mark no one holds (a copy still going on holds its own).
fn sweep_stale_copies(parent: &Path, name: &str) {
    let prefix = format!(".{name}{STAGING}");
    let Ok(entries) = fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let Some(entry_name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !entry_name.starts_with(&prefix) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let mark = entry.path().join(STAGING_MARK);
        let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&mark) else { continue };
        if file.try_lock().is_err() {
            continue;
        }
        let old = file.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        // Let go of first: a file held open can't be deleted everywhere.
        drop(file);
        if old.is_some_and(|age| age.as_secs() > 24 * 60 * 60) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// After the new location is saved: delete each original that still holds
/// exactly what was copied, and whose copy is still in the new folder,
/// deepest first. Returns what stayed because it changed or appeared
/// meanwhile; `Err`, why nothing was deleted: the new folder isn't the one
/// the copy went into (moved away by a sync app, say, and another put at
/// its name).
///
/// A file or link is first taken aside under a hidden name, so a new version
/// put at its name meanwhile (by a sync app, say) is left alone, then checked
/// and deleted there (`remove_if_copied`). What isn't deleted goes back.
pub fn remove_originals(copied: &Copied, progress: &Progress) -> Result<Vec<PathBuf>, String> {
    progress.set_phase(Phase::Removing);
    if copied.renamed {
        // Nothing was copied, so nothing is left behind.
        return Ok(Vec::new());
    }
    let Some(made) = &copied.made else {
        return Err("the new folder couldn't be checked".into());
    };
    if !made.is_at(&made.path) {
        return Err(format!("{} isn't the folder the copy went into anymore", made.path.display()));
    }
    let mut kept: Vec<PathBuf> = Vec::new();
    for original in copied.originals.iter().rev() {
        // A file or link goes only while its copy is there, as it was made.
        if !copy_still(&made.path.join(&original.copy), original, &copied.settings) {
            kept.push(original.path.clone());
            continue;
        }
        let removed = match &original.what {
            What::Dir => match fs::symlink_metadata(&original.path) {
                // A folder goes once it is empty. One that still holds
                // something stays: what changed (said already), what
                // couldn't be copied (said separately), or something new
                // (said here).
                Ok(meta) if meta.is_dir() => match fs::remove_dir(&original.path) {
                    Ok(()) => Ok(()),
                    Err(_) if kept.iter().chain(&copied.skipped).any(|p| p.starts_with(&original.path)) => Ok(()),
                    Err(e) => Err(e),
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                _ => Err(io::Error::other("changed")),
            },
            what => match take_aside(&original.path) {
                Ok(Some(aside)) => match remove_if_copied(&aside, what) {
                    Ok(true) => Ok(()),
                    // Changed, or it couldn't be deleted: it goes back, and
                    // is reported where it is.
                    Ok(false) | Err(_) => {
                        kept.push(put_back(&aside, &original.path));
                        continue;
                    }
                },
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            },
        };
        if removed.is_err() {
            kept.push(original.path.clone());
        }
    }
    // Anything else in a folder copied whole arrived after the copy began.
    if let Some(root) = &copied.root {
        if let Ok(entries) = fs::read_dir(root) {
            let mut new: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| {
                    let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                    e.file_name().to_str().is_none_or(|n| !transient(n, is_dir) && !CLUTTER.contains(&n))
                })
                .map(|e| e.path())
                .filter(|p| !kept.iter().chain(&copied.skipped).any(|k| k.starts_with(p)))
                .collect();
            new.sort();
            kept.extend(new);
        }
    }
    Ok(kept)
}

/// Whether the copy at `copy` still is what `original` was copied as: a
/// file with the same bytes (not one a sync app put there since, say), a
/// link to where its copy was made to lead. `settings`: where the new folder
/// keeps its settings.
fn copy_still(copy: &Path, original: &Original, settings: &Path) -> bool {
    match &original.what {
        What::Dir => true,
        // Given the look chosen for the new folder before the originals go
        // (`shell::give_settings`): there is all it needs to be.
        What::File { .. } if original.copy == settings => fs::symlink_metadata(copy).is_ok_and(|m| m.is_file()),
        What::File { len, hash: Some(hash), .. } => {
            let Ok(mut file) = open_original(copy) else { return false };
            file.metadata().is_ok_and(|m| m.len() == *len) && hash_open(&mut file).is_ok_and(|now| now == *hash)
        }
        What::File { hash: None, .. } => false,
        What::Link { .. } => {
            fs::symlink_metadata(copy).is_ok_and(|m| m.file_type().is_symlink()) && fs::read_link(copy).ok() == original.leads
        }
    }
}

/// Rename `path` to a hidden name beside it: `None` if it is gone.
fn take_aside(path: &Path) -> io::Result<Option<PathBuf>> {
    let (Some(parent), Some(_)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("no name"));
    };
    // Short, whatever the name's length: the longest names still fit.
    for n in 0..100u32 {
        let aside = parent.join(format!("{REMOVING}{}-{n}", std::process::id()));
        match storage::rename_no_replace(path, &aside) {
            Ok(()) => return Ok(Some(aside)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("too many files set aside"))
}

/// Delete the entry at `aside` if it is the original as it was copied: a
/// file with the same size, date and bytes, or a link to the same place.
/// `Ok(false)`: it isn't, and stays.
///
/// Windows: the entry is held open so that nothing else can write, rename
/// or replace it, checked through that handle and deleted by it, so what is
/// deleted is exactly what was checked.
#[cfg(windows)]
fn remove_if_copied(aside: &Path, what: &What) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    };
    let mut file = fs::OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        // The link itself, not what it points to; a link to a folder too.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(aside)?;
    let meta = file.metadata()?;
    let same = match what {
        What::File { len, modified, hash: Some(hash) } => {
            meta.is_file() && meta.len() == *len && meta.modified().ok() == *modified && hash_open(&mut file)? == *hash
        }
        // Read by name, but nothing can rename or replace it while it is held.
        What::Link { target } => meta.file_type().is_symlink() && fs::read_link(aside)? == *target,
        _ => false,
    };
    if !same {
        return Ok(false);
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle is open for the call, with DELETE access, and
    // `info` is the structure the class names, at its size.
    let set = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    // Deleted as the handle closes.
    drop(file);
    Ok(true)
}

/// Delete the entry at `aside` if it is the original as it was copied: a
/// file with the same size, date and bytes, or a link to the same place.
/// `Ok(false)`: it isn't, and stays.
///
/// Elsewhere a file can't be deleted through an open handle: the bytes are
/// read through one, and the name must still be that same file (device and
/// inode) just before it is deleted. The hidden name is this process's own,
/// made a moment before, so nothing else has a reason to put a file there.
#[cfg(not(windows))]
fn remove_if_copied(aside: &Path, what: &What) -> io::Result<bool> {
    let before = fs::symlink_metadata(aside)?;
    let same = match what {
        What::File { len, modified, hash: Some(hash) } => {
            // Only a plain file is opened (a pipe put there would block).
            before.is_file() && {
                let mut file = File::open(aside)?;
                let meta = file.metadata()?;
                storage::same_file(&meta, &before)
                    && meta.len() == *len
                    && meta.modified().ok() == *modified
                    && hash_open(&mut file)? == *hash
                    // Not written meanwhile, through a handle opened before
                    // (the time of any change to it says).
                    && unchanged_since(&meta, &file.metadata()?)
            }
        }
        What::Link { target } => before.file_type().is_symlink() && fs::read_link(aside)? == *target,
        _ => false,
    };
    if !same || !storage::same_file(&fs::symlink_metadata(aside)?, &before) {
        return Ok(false);
    }
    // A link too, even one to a folder.
    fs::remove_file(aside)?;
    Ok(true)
}

/// Whether a file looked at as `a`, then as `b`, wasn't changed between.
#[cfg(not(windows))]
fn unchanged_since(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.len(), a.mtime(), a.mtime_nsec(), a.ctime(), a.ctime_nsec()) == (b.len(), b.mtime(), b.mtime_nsec(), b.ctime(), b.ctime_nsec())
}

/// An original that changed goes back to its name; if something new has
/// that name now, it keeps a name of its own beside it. Where it ends up.
fn put_back(aside: &Path, path: &Path) -> PathBuf {
    if storage::rename_no_replace(aside, path).is_ok() {
        return path.to_path_buf();
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { return aside.to_path_buf() };
    let name = Path::new(name);
    let stem = name.file_stem().unwrap_or(name.as_os_str()).to_string_lossy();
    let ext = name.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for n in 1..100u32 {
        let other = parent.join(if n == 1 { format!("{stem} (before the move){ext}") } else { format!("{stem} (before the move {n}){ext}") });
        if storage::rename_no_replace(aside, &other).is_ok() {
            return other;
        }
    }
    aside.to_path_buf()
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

/// Flush every folder in `root` (see `storage::sync_dir`).
fn sync_tree(root: &Path) -> io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                stack.push(entry.path());
            }
        }
        storage::sync_dir(&dir)?;
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_work_is_told_by_its_exact_name_and_kind() {
        assert!(unfinished(".magnetite-123-0.tmp", false));
        assert!(unfinished(".Magnetite.magnetite-copy-42-3", true));
        assert!(!unfinished(".magnetite-plan.tmp", false), "a name that only looks like one");
        assert!(!unfinished("draft.magnetite-copy-ideas.md", false));
        assert!(!unfinished(".Magnetite.magnetite-copy-42-3", false), "a file isn't a copy's folder");
        assert!(!unfinished(".magnetite-123-0.tmp", true));
        assert!(transient(LOCK_FILE, false) && !transient(LOCK_FILE, true));
    }

    #[test]
    fn link_paths_are_worked_out_by_their_words() {
        assert_eq!(tidy(Path::new("a/./b/../c")), Some(PathBuf::from("a/c")));
        assert_eq!(tidy(Path::new("a/../../c")), None, "above where it starts");
        #[cfg(unix)]
        assert_eq!(tidy(Path::new("/a/../../c")), Some(PathBuf::from("/c")));
        assert_eq!(relative(Path::new("Notes database/School"), Path::new("Tasks/tasks.json")), PathBuf::from("../../Tasks/tasks.json"));
        assert_eq!(relative(Path::new("a"), Path::new("a/b")), PathBuf::from("b"));
        assert_eq!(relative(Path::new("a"), Path::new("a")), PathBuf::from("."));
    }

    #[test]
    fn a_read_only_copy_is_flushed_and_stays_read_only() {
        let dir = std::env::temp_dir().join(format!("magnetite-transfer-flush-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("copy.md");
        fs::write(&path, "text").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let when = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        finish_copy(&path, Some(when)).unwrap();
        let meta = fs::metadata(&path).unwrap();
        assert!(meta.permissions().readonly());
        assert_eq!(meta.modified().unwrap(), when);
        remove_copy(&path);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_copied_through_a_link() {
        let root = std::env::temp_dir().join(format!("magnetite-transfer-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("staging")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        // A link copied where a folder is needed (two names one on a drive
        // that ignores case, say): nothing goes inside it.
        std::os::unix::fs::symlink(root.join("outside"), root.join("staging/Notes")).unwrap();
        assert_eq!(real_folders(&root.join("staging"), Path::new("Notes/School")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(!root.join("outside/School").exists());
        real_folders(&root.join("staging"), Path::new("Tasks/Old")).unwrap();
        assert!(root.join("staging/Tasks/Old").is_dir());
        // A file replaced by a link isn't read through it.
        fs::write(root.join("outside/secret"), "not this").unwrap();
        std::os::unix::fs::symlink(root.join("outside/secret"), root.join("file")).unwrap();
        assert_eq!(open_original(&root.join("file")).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let failure = copy_file(&root.join("file"), &root.join("copy"), 8, None, &Progress::default()).unwrap_err();
        assert!(failure.message().contains("replaced"), "{failure:?}");
        assert!(!root.join("copy").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copy_still_going_on_is_never_swept_away() {
        let parent = std::env::temp_dir().join(format!("magnetite-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&parent).unwrap();
        let (going, crashed) = (parent.join(".Magnetite.magnetite-copy-1-0"), parent.join(".Magnetite.magnetite-copy-2-0"));
        fs::create_dir(&going).unwrap();
        fs::create_dir(&crashed).unwrap();
        let held = mark_staging(&going, "Magnetite").unwrap();
        drop(mark_staging(&crashed, "Magnetite").unwrap());
        // Both marked two days ago.
        let old = SystemTime::now() - std::time::Duration::from_secs(48 * 60 * 60);
        for stage in [&going, &crashed] {
            fs::OpenOptions::new().write(true).open(stage.join(STAGING_MARK)).unwrap().set_modified(old).unwrap();
        }
        sweep_stale_copies(&parent, "Magnetite");
        assert!(going.exists(), "its mark is held");
        assert!(!crashed.exists());
        drop(held);
        fs::remove_dir_all(parent).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_way_up_after_a_link_is_looked_up_on_the_drive() {
        let root = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("magnetite-resolve-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Shared/subdir")).unwrap();
        fs::create_dir_all(root.join("Shared/notes")).unwrap();
        fs::create_dir_all(root.join("Old/notes")).unwrap();
        std::os::unix::fs::symlink(root.join("Shared/subdir"), root.join("Old/alias")).unwrap();
        // `alias/..` is Shared, not Old.
        assert_eq!(resolve(&root.join("Old/alias/../notes/Store.json")), Some(root.join("Shared/notes/Store.json")));
        assert_eq!(resolve(&root.join("Old/./notes/Store.json")), Some(root.join("Old/notes/Store.json")));
        assert!(ups_first(Path::new("../../a/b")) && !ups_first(Path::new("a/../b")));
        fs::remove_dir_all(root).unwrap();
    }
}

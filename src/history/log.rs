//! Earlier versions of the items in a saved store (tasks, events), one per
//! line in a `.jsonl` file beside the store's own file.
//!
//! Each line is one version: `{"at": "<when it was last edited>", "task": {…}}`
//! (or `"event"`). Items change in many places (views, drags, reminders, the
//! editors, assistants), so versions are recorded in one place, when the
//! store is saved: every item is compared with how it was last saved, and
//! [`super::worth_keeping`] decides whether the replaced state becomes a
//! version. What counts as content is up to the item ([`Versioned`]).

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::NaiveDateTime;
use serde::de::DeserializeOwned;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

use crate::model::Id;

/// Something in a store whose earlier versions are kept.
pub trait Versioned: Clone + PartialEq + Serialize + DeserializeOwned {
    /// Its name in a version's line and in messages.
    const NAME: &'static str;
    type Store;

    /// The items of the store that keep versions.
    fn all(store: &Self::Store) -> Vec<&Self>;
    fn find(store: &Self::Store, id: Id) -> Option<&Self>;
    /// Replace the item with the same id, marking the store for saving.
    fn put(self, store: &mut Self::Store);

    fn id(&self) -> Id;
    fn created(&self) -> Option<NaiveDateTime>;
    /// Bytes every line about the item with this id contains.
    fn mark(id: Id) -> String;

    /// An edit worth a version: it changed content rather than bookkeeping.
    fn edited(before: &Self, after: &Self) -> bool;
    /// The edit picked something (a date, a list) rather than typed it.
    fn picked(before: &Self, after: &Self) -> bool;
    /// No part a version keeps differs.
    fn same(a: &Self, b: &Self) -> bool;
    /// Its text, for spotting edits that remove much of it.
    fn words(&self) -> String;
    /// `self` with the content of `version`.
    fn with_content(self, version: &Self, store: &Self::Store) -> Self;
    /// Repair values only a hand-edited file can hold, as loading a store does.
    fn repair(&mut self) {}
}

/// An item's identity across edits. Ids alone can be reused after an item is
/// deleted, so its creation time is part of it. Events from older files have none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
struct Key {
    id: Id,
    #[serde(default)]
    created: Option<NaiveDateTime>,
}

impl Key {
    fn of<T: Versioned>(item: &T) -> Self {
        Key { id: item.id(), created: item.created() }
    }
}

/// One earlier version.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Version<T> {
    pub at: NaiveDateTime,
    #[serde(alias = "task", alias = "event")]
    pub item: T,
}

impl<T: Versioned> Serialize for Version<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut line = s.serialize_map(Some(2))?;
        line.serialize_entry("at", &self.at)?;
        line.serialize_entry(T::NAME, &self.item)?;
        line.end()
    }
}

/// Just enough of a line to sort and thin the file without decoding items.
#[derive(Deserialize)]
struct Header {
    at: NaiveDateTime,
    #[serde(alias = "task", alias = "event")]
    item: Key,
}

/// An item as last saved, and when its content last changed (`None`: before
/// this session, as loaded).
struct Saved<T> {
    item: T,
    since: Option<(Instant, NaiveDateTime)>,
}

/// The versions of one item read for display, or what went wrong.
pub type Loaded<T> = Result<Vec<Version<T>>, String>;

pub struct History<T: Versioned> {
    #[cfg(test)]
    pub(crate) fail_flush: bool,
    path: PathBuf,
    /// When the loaded items were last saved: the time of their content.
    loaded_at: NaiveDateTime,
    /// Every item as last saved: what the next save's edits replace.
    saved: HashMap<Id, Saved<T>>,
    /// When this session last kept a version of each item, or first saved an
    /// edit to it (the periodic checkpoint counts from there).
    checkpoints: HashMap<Key, Instant>,
    /// The versions of the item whose history is on screen, read once.
    view: Option<(Key, Loaded<T>)>,
}

impl<T: Versioned> History<T> {
    /// The history kept in `path` of a store just loaded from `file`.
    pub fn open(path: PathBuf, store: &T::Store, file: &Path) -> Self {
        let loaded_at = std::fs::metadata(file)
            .and_then(|m| m.modified())
            .map_or_else(|_| crate::model::now(), |t| chrono::DateTime::<chrono::Local>::from(t).naive_local());
        Self::new(path, store, loaded_at)
    }

    /// `loaded_at`: when the store's file was last written.
    pub fn new(path: PathBuf, store: &T::Store, loaded_at: NaiveDateTime) -> Self {
        let saved = T::all(store).into_iter().map(|t| (t.id(), Saved { item: t.clone(), since: None })).collect();
        Self {
            #[cfg(test)]
            fail_flush: false,
            path, loaded_at, saved, checkpoints: HashMap::new(), view: None,
        }
    }

    /// Read `item`'s versions for display, unless they are already loaded.
    pub fn load_view(&mut self, item: &T) {
        let key = Key::of(item);
        if self.view.as_ref().is_none_or(|(k, _)| *k != key) {
            self.view = Some((key, self.versions(item).map_err(|e| e.to_string())));
        }
    }

    /// The versions loaded by [`Self::load_view`] for `item`, newest first.
    pub fn view(&self, item: &T) -> Option<&Loaded<T>> {
        self.view.as_ref().filter(|(k, _)| *k == Key::of(item)).map(|(_, v)| v)
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Before saving the store: keep the replaced state of every item whose
    /// content changed at a meaningful moment. On failure nothing is marked
    /// as recorded, so the next save tries again.
    pub fn record(&mut self, store: &T::Store) -> io::Result<()> {
        let (instant, now) = (Instant::now(), crate::model::now());
        let mut lines = Vec::new();
        let mut kept = Vec::new();
        let items = T::all(store);
        for &item in &items {
            let Some(saved) = self.saved.get(&item.id()) else { continue };
            let key = Key::of(item);
            if Key::of(&saved.item) != key || !T::edited(&saved.item, item) {
                continue;
            }
            // A date picked and then picked again is two decisions, not
            // typing still under way: the first one rests sooner.
            let rest = if T::picked(&saved.item, item) { super::SETTLED } else { super::PAUSE };
            let rested = saved.since.is_none_or(|(at, _)| at.elapsed() >= rest);
            let since = self.checkpoints.get(&key).map(Instant::elapsed);
            if super::worth_keeping(saved.item.words().as_bytes(), item.words().as_bytes(), rested, since) {
                // The file's exact time, so that a version recorded again
                // after a failed save is the same row (see `versions`).
                let at = saved.since.map_or(self.loaded_at, |(_, at)| at.min(now));
                serde_json::to_writer(&mut lines, &Version { at, item: saved.item.clone() })?;
                lines.push(b'\n');
                kept.push(key);
            }
        }
        if !lines.is_empty() {
            self.append(&lines)?;
        }
        for key in kept {
            self.checkpoints.insert(key, instant);
        }
        // Everything is accounted for: this state is what the next edits replace.
        let mut present = HashSet::with_capacity(items.len());
        for item in items {
            present.insert(item.id());
            match self.saved.get_mut(&item.id()) {
                Some(saved) if saved.item == *item => {}
                Some(saved) if Key::of(&saved.item) == Key::of(item) => {
                    // Bookkeeping alone (order, reminder state) doesn't make
                    // the content any newer.
                    if T::edited(&saved.item, item) {
                        saved.since = Some((instant, now));
                        self.checkpoints.entry(Key::of(item)).or_insert(instant);
                    }
                    saved.item.clone_from(item);
                }
                _ => {
                    self.saved.insert(item.id(), Saved { item: item.clone(), since: Some((instant, now)) });
                }
            }
        }
        self.saved.retain(|id, _| present.contains(id));
        Ok(())
    }

    /// Add complete rows, flushed before the store's file replaces what they hold.
    fn append(&mut self, lines: &[u8]) -> io::Result<()> {
        self.view = None;
        let mut options = OpenOptions::new();
        options.create(true).read(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&self.path)?;
        let len = file.metadata()?.len();
        let mut last = *b"\n";
        if len > 0 {
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
        }
        let written = (|| {
            // A crash may have left part of a row: keep it apart.
            if last != *b"\n" {
                file.write_all(b"\n")?;
            }
            file.write_all(lines)?;
            #[cfg(test)]
            if self.fail_flush {
                return Err(io::Error::other("simulated history flush failure"));
            }
            crate::storage::flush(&file)
        })();
        if written.is_err() {
            // The next save records these again.
            // Windows doesn't cut a file through a handle that only appends.
            let _ = file.set_len(len).or_else(|_| OpenOptions::new().write(true).open(&self.path)?.set_len(len));
        } else if len == 0 {
            crate::storage::confirm(&self.path);
        }
        written
    }

    /// Earlier versions of `item`, newest first. One recorded again because
    /// the save after it failed or never happened is listed once.
    pub fn versions(&self, item: &T) -> io::Result<Vec<Version<T>>> {
        let key = Key::of(item);
        // Cheap prefilter before decoding.
        let needle = T::mark(item.id());
        let mut out = Vec::new();
        for_each_line(&self.path, |line| {
            if contains(line, needle.as_bytes()) {
                if let Ok(mut version) = serde_json::from_slice::<Version<T>>(line) {
                    version.item.repair();
                    if Key::of(&version.item) == key && !out.contains(&version) {
                        out.push(version);
                    }
                }
            }
            Ok(())
        })?;
        // Newest first; versions from the same second keep their file order.
        out.reverse();
        out.sort_by_key(|v| std::cmp::Reverse(v.at));
        Ok(out)
    }

    /// Restore the content of `version` to the item, first keeping the
    /// current state as a version so the restore can be undone.
    pub fn restore(&mut self, store: &mut T::Store, id: Id, version: &T) -> io::Result<()> {
        let Some(current) = T::find(store, id).cloned() else {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("The {} no longer exists", T::NAME)));
        };
        let newest = self.versions(&current)?.into_iter().next();
        if newest.as_ref().is_none_or(|v| !T::same(&v.item, &current)) {
            // Like every version, stamped with when its content last changed.
            let at = match self.saved.get(&id) {
                Some(saved) if saved.item == current => saved.since.map_or(self.loaded_at, |(_, at)| at),
                _ => crate::model::now(),
            };
            let mut line = serde_json::to_vec(&Version { at, item: current.clone() })?;
            line.push(b'\n');
            self.append(&line)?;
        }
        let restored = current.with_content(version, store);
        // The replaced state is kept, so saving the restore adds nothing.
        let (instant, now) = (Instant::now(), crate::model::now());
        self.checkpoints.insert(Key::of(&restored), instant);
        self.saved.insert(id, Saved { item: restored.clone(), since: Some((instant, now)) });
        restored.put(store);
        Ok(())
    }

    /// Delete every earlier version of `item`. Returns how many were removed.
    pub fn clear(&mut self, item: &T) -> io::Result<usize> {
        let key = Key::of(item);
        let mut removed = 0;
        self.view = None;
        rewrite(&self.path, |header| {
            let drop = header.is_some_and(|h| h.item == key);
            removed += usize::from(drop);
            !drop
        })?;
        self.checkpoints.remove(&key);
        Ok(removed)
    }

    /// Thin the file (see [`super::retained`]) and drop the versions of items
    /// that no longer exist: not in the store, and not in the archive, where
    /// they can still be restored. Rewrites only when something goes. Lines
    /// this version can't read are kept as they are.
    pub fn compact(&self, store: &T::Store, archived: impl FnOnce(&mut dyn FnMut(&T)) -> io::Result<()>) -> io::Result<()> {
        let mut times: HashMap<Key, Vec<NaiveDateTime>> = HashMap::new();
        for_each_line(&self.path, |line| {
            if let Ok(h) = serde_json::from_slice::<Header>(line) {
                times.entry(h.item).or_default().push(h.at);
            }
            Ok(())
        })?;
        if times.is_empty() {
            return Ok(());
        }
        let mut alive: HashSet<Key> = T::all(store).into_iter().map(Key::of).collect();
        if times.keys().any(|k| !alive.contains(k)) {
            archived(&mut |t| {
                alive.insert(Key::of(t));
            })?;
        }
        let now = crate::model::now();
        // Per item: the times to keep, as a sorted list to look up while rewriting.
        let mut keep: HashMap<Key, Vec<NaiveDateTime>> = HashMap::new();
        let mut dropping = false;
        for (key, mut at) in times {
            if !alive.contains(&key) {
                dropping = true;
                continue;
            }
            at.sort_unstable();
            let mask = super::retained(&at, now);
            dropping |= mask.contains(&false);
            keep.insert(key, at.into_iter().zip(mask).filter(|(_, k)| *k).map(|(t, _)| t).collect());
        }
        if !dropping {
            return Ok(());
        }
        rewrite(&self.path, |header| match header {
            None => true,
            Some(h) => keep.get_mut(&h.item).is_some_and(|times| match times.binary_search(&h.at) {
                // Each kept time admits one line: exact duplicates thin out too.
                Ok(i) => {
                    times.remove(i);
                    true
                }
                Err(_) => false,
            }),
        })
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Stream the history file line by line (a missing file has no lines).
fn for_each_line(path: &Path, mut visit: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let record = line.strip_suffix(b"\n").unwrap_or(&line);
        if !record.is_empty() {
            visit(record)?;
        }
    }
}

/// Atomically rewrite the file with the lines `keep` accepts (it gets each
/// line's header, `None` for a line it can't read). A missing file stays missing.
fn rewrite(path: &Path, mut keep: impl FnMut(Option<&Header>) -> bool) -> io::Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    let mut out = Vec::new();
    for_each_line(path, |line| {
        let header = serde_json::from_slice::<Header>(line).ok();
        if keep(header.as_ref()) {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        Ok(())
    })?;
    // Keeps the file's permissions: private (0600) unless the user changed them.
    crate::storage::atomic_write(path, &out)
}

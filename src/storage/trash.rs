//! The trash files: deleted tasks and lists in `Tasks/trash.jsonl`, deleted
//! events and calendars in `Calendar/trash.jsonl`, one [`Record`] per line.
//!
//! They are files of their own because an older Magnetite drops what it
//! doesn't know from `tasks.json` when it saves. Lines this version can't
//! read are kept byte for byte.
//!
//! The order of writes keeps an item in at least one place whenever the app
//! or the computer stops: [`Storage::save_tasks`] first adds what was deleted
//! to the trash, then saves the tasks without it, and only then removes what
//! was restored from the trash.

use std::collections::HashSet;
use std::time::SystemTime;

use chrono::{DateTime, Local};
use serde::Deserialize;

use super::*;
use crate::trash::{Bin, Queue, Record};

pub const TRASH_FILE: &str = "trash.jsonl";
/// When items past the limit were first found (see [`past_limit`]).
const TRASH_CHECK: &str = ".trash-auto-delete";

/// The part of a line that says which record it is.
#[derive(Deserialize)]
struct Header {
    key: u64,
}

fn key_of(line: &[u8]) -> Option<u64> {
    serde_json::from_slice::<Header>(line).ok().map(|h| h.key)
}

impl Storage {
    pub fn trash_path(&self, bin: Bin) -> PathBuf {
        self.root.join(bin.dir()).join(TRASH_FILE)
    }

    fn trash_lines(&self, bin: Bin, mut visit: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let path = self.trash_path(bin);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
            _ => return Err(io::Error::other(format!("{}/{TRASH_FILE} is not an ordinary file", bin.dir()))),
        }
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                return Ok(());
            }
            visit(&line)?;
        }
    }

    /// Every record this version can read, oldest first. Returns whether that
    /// was all of them: if not, nothing may be cleaned up because it isn't in
    /// the trash.
    pub fn trash_records(&self, bin: Bin, mut visit: impl FnMut(Record)) -> io::Result<bool> {
        let mut all = true;
        self.trash_lines(bin, |line| {
            match serde_json::from_slice(line) {
                Ok(record) => visit(record),
                Err(_) => all &= line.trim_ascii().is_empty(),
            }
            Ok(())
        })?;
        Ok(all)
    }

    /// The ids of the tasks in the trash, on their own or in a list. `None`
    /// when a record can't be read, so there can be more.
    pub fn trashed_tasks(&self) -> io::Result<Option<HashSet<crate::model::Id>>> {
        let mut ids = HashSet::new();
        let all = self.trash_records(Bin::Tasks, |r| ids.extend(r.item.tasks().iter().map(|t| t.id)))?;
        Ok(all.then_some(ids))
    }

    /// Keep new ids clear of those in the trash, also when the store's file
    /// was lost or replaced: what is restored gets its own id back, and with
    /// it its plan and history.
    pub(super) fn skip_trashed_ids(&self, bin: Bin, next_id: &mut crate::model::Id) {
        let _ = self.trash_records(bin, |r| *next_id = (*next_id).max(r.item.last_id().saturating_add(1)));
    }

    pub fn trash_record(&self, bin: Bin, key: u64) -> io::Result<Option<Record>> {
        let mut found = None;
        self.trash_lines(bin, |line| {
            if found.is_none() && key_of(line) == Some(key) {
                found = serde_json::from_slice(line).ok();
            }
            Ok(())
        })?;
        Ok(found)
    }

    /// Add `records` in one replacement of the file. One already there (a
    /// save that failed half way is tried again) isn't added twice.
    fn add_to_trash(&self, bin: Bin, records: &[Record]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let path = self.trash_path(bin);
        atomic_replace(&path, Commit::Replace, |out| {
            let mut there = HashSet::new();
            self.trash_lines(bin, |line| {
                there.extend(key_of(line));
                out.write_all(line)?;
                if !line.ends_with(b"\n") {
                    out.write_all(b"\n")?;
                }
                Ok(())
            })?;
            for record in records.iter().filter(|r| !there.contains(&r.key)) {
                serde_json::to_writer(&mut *out, record)?;
                out.write_all(b"\n")?;
            }
            Ok(())
        })?;
        confirm(&path);
        Ok(())
    }

    /// Remove exactly the records with these keys for good. Returns how many
    /// there were.
    pub fn remove_from_trash(&self, bin: Bin, keys: &HashSet<u64>) -> io::Result<usize> {
        let gone = |line: &[u8]| key_of(line).is_some_and(|k| keys.contains(&k));
        let mut n = 0;
        if !keys.is_empty() {
            self.trash_lines(bin, |line| {
                n += usize::from(gone(line));
                Ok(())
            })?;
        }
        if n > 0 {
            let path = self.trash_path(bin);
            atomic_replace(&path, Commit::Replace, |out| {
                self.trash_lines(bin, |line| if gone(line) { Ok(()) } else { out.write_all(line) })
            })?;
            confirm(&path);
        }
        Ok(n)
    }

    /// Let `change` edit records in place; it says whether it did. The file
    /// is only written when one changed.
    pub fn edit_trash(&self, bin: Bin, mut change: impl FnMut(&mut Record) -> bool) -> io::Result<()> {
        let mut edited = std::collections::HashMap::new();
        self.trash_records(bin, |mut record| {
            if change(&mut record) {
                edited.insert(record.key, record);
            }
        })?;
        if edited.is_empty() {
            return Ok(());
        }
        let path = self.trash_path(bin);
        atomic_replace(&path, Commit::Replace, |out| {
            self.trash_lines(bin, |line| match key_of(line).and_then(|k| edited.get(&k)) {
                Some(record) => {
                    serde_json::to_writer(&mut *out, record)?;
                    out.write_all(b"\n")
                }
                None => out.write_all(line),
            })
        })?;
        confirm(&path);
        Ok(())
    }

    /// Before a store is saved without what was deleted from it.
    pub(super) fn keep_deleted(&self, bin: Bin, queue: &mut Queue) -> io::Result<()> {
        self.add_to_trash(bin, queue.added()).map_err(|e| {
            io::Error::new(e.kind(), format!("what you deleted couldn't be kept in the trash ({}/{TRASH_FILE}): {e}", bin.dir()))
        })?;
        queue.kept();
        Ok(())
    }

    /// Once a store is saved with what was restored to it. What can't be
    /// removed now is by the next save; until then it isn't shown.
    pub(super) fn drop_restored(&self, bin: Bin, queue: &mut Queue) {
        if queue.restored().is_empty() || self.remove_from_trash(bin, queue.restored()).is_ok() {
            queue.dropped();
        }
    }

    /// The records to delete because they have been in the trash for `days`
    /// full days, by the rules of [`past_limit`]. A time before Magnetite had
    /// this trash is a wrong clock's: those stay.
    pub fn expired_records(&self, bin: Bin, days: u32, now: DateTime<Local>) -> io::Result<HashSet<u64>> {
        use chrono::Datelike;
        let Some(cutoff) = days_before(now, days).filter(|_| days > 0) else { return Ok(HashSet::new()) };
        let mut past = Vec::new();
        self.trash_records(bin, |r| {
            let deleted = Some(r.deleted).filter(|t| t.year() >= 2026).and_then(|t| t.and_local_timezone(Local).latest());
            if let Some(at) = deleted.filter(|at| *at <= cutoff) {
                past.push((r.key, r.key, SystemTime::from(at)));
            }
        })?;
        Ok(past_limit(&self.trash_check(bin), days, now, past)?.into_iter().collect())
    }

    fn trash_check(&self, bin: Bin) -> PathBuf {
        self.root.join(bin.dir()).join(TRASH_CHECK)
    }

    /// Auto-delete was turned off: turned on again, it starts over.
    pub fn forget_trash_checks(&self) {
        for bin in Bin::ALL {
            let _ = fs::remove_file(self.trash_check(bin));
        }
    }
}

/// `days` before `at`. A century is as good as Never, and keeps dates in
/// every system's range.
pub(crate) fn days_before(at: DateTime<Local>, days: u32) -> Option<DateTime<Local>> {
    at.checked_sub_days(chrono::Days::new(days.min(36_500).into()))
}

/// Of items in the trash for `days` or longer (`past`, with what identifies
/// each and the time that counts for it), those that already were at an
/// earlier look, an hour or more ago. The first look is kept in the file
/// `check` with the items it found, so the two can be in two runs of the app,
/// and an item that arrives later (a synced folder) gets two of its own.
/// Nobody is asked before an item goes, and this leaves time to notice a
/// wrong clock or a mistyped limit; another limit, or a clock set back,
/// starts over.
pub(crate) fn past_limit<T>(check: &Path, days: u32, now: DateTime<Local>, past: Vec<(T, u64, SystemTime)>) -> io::Result<Vec<T>> {
    if past.is_empty() {
        return Ok(Vec::new());
    }
    // The time and the limit, then the items.
    let text = fs::read_to_string(check).unwrap_or_default();
    let mut words = text.split_whitespace();
    let first = words.next().zip(words.next())
        .and_then(|(at, limit)| (limit.parse() == Ok(days)).then_some(at.parse().ok()?))
        .and_then(|at| DateTime::from_timestamp(at, 0))
        .map(|at| at.with_timezone(&Local))
        .filter(|at| *at <= now);
    if first.is_some_and(|at| now - at < chrono::Duration::hours(1)) {
        return Ok(Vec::new());
    }
    let then = first.and_then(|at| days_before(at, days)).map(SystemTime::from);
    let seen: HashSet<u64> = words.filter_map(|id| id.parse().ok()).collect();
    let count = past.len();
    let mut found = format!("{} {days}", now.timestamp());
    for (_, id, _) in &past {
        found.push_str(&format!(" {id}"));
    }
    let up: Vec<T> = past.into_iter().filter(|(_, id, used)| seen.contains(id) && then.is_some_and(|then| *used <= then)).map(|(item, ..)| item).collect();
    if up.len() < count {
        found.push('\n');
        atomic_write(check, found.as_bytes())?;
    }
    Ok(up)
}

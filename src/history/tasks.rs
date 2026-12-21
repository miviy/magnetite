//! Earlier versions of tasks, in `task-history.jsonl` beside `tasks.json`.
//!
//! Each line is one version: `{"at": "<when it was last edited>", "task": {…}}`.
//! Tasks change in many places (views, drags, reminders, the editor), so
//! versions are recorded in one place, when the store is saved: every task is
//! compared with how it was last saved, and [`super::worth_keeping`] decides
//! whether the replaced state becomes a version.
//!
//! A version keeps a task's content: title, notes, list, dates, reminder,
//! repeat rule, priority, flags, tags, subtasks and estimate. Bookkeeping the
//! app maintains is left alone, both when deciding what changed and when
//! restoring: completion, order, focus sessions, reminder state and the
//! linked note's path (which follows the note when it is renamed).

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::model::{Id, Task, TaskStore};

pub const FILE: &str = "task-history.jsonl";

/// A task's identity across edits. Ids alone can be reused after a task is
/// deleted, so its creation time is part of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
struct Key {
    id: Id,
    created: NaiveDateTime,
}

impl Key {
    fn of(task: &Task) -> Self {
        Key { id: task.id, created: task.created }
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    at: NaiveDateTime,
    task: Task,
}

/// Just enough of a record to sort and thin the file without decoding tasks.
#[derive(Deserialize)]
struct Header {
    at: NaiveDateTime,
    task: Key,
}

/// One earlier version of a task.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskVersion {
    pub at: NaiveDateTime,
    pub task: Task,
}

/// A part of a task that versions keep, for listing what an old version
/// would change back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Title,
    Notes,
    List,
    Due,
    Start,
    Reminder,
    Repeat,
    Priority,
    Important,
    Urgent,
    Tags,
    Subtasks,
    Estimate,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Title => "Title",
            Field::Notes => "Notes",
            Field::List => "List",
            Field::Due => "Due date",
            Field::Start => "Start date",
            Field::Reminder => "Reminder",
            Field::Repeat => "Repeat",
            Field::Priority => "Priority",
            Field::Important => "Important",
            Field::Urgent => "Urgent",
            Field::Tags => "Tags",
            Field::Subtasks => "Subtasks",
            Field::Estimate => "Estimate",
        }
    }
}

/// The parts of `b` that differ from `a`, in the order the details panel shows them.
pub fn changed_fields(a: &Task, b: &Task) -> Vec<Field> {
    let checks = [
        (Field::Title, a.title != b.title),
        (Field::Notes, a.notes != b.notes),
        (Field::List, a.list != b.list),
        (Field::Due, a.due != b.due || a.due_time != b.due_time),
        (Field::Start, a.start != b.start),
        (Field::Reminder, a.reminder != b.reminder),
        (Field::Repeat, a.recurrence != b.recurrence),
        (Field::Priority, a.priority != b.priority),
        (Field::Important, a.important != b.important),
        (Field::Urgent, a.urgent != b.urgent),
        (Field::Tags, a.tags != b.tags),
        (Field::Subtasks, a.subtasks != b.subtasks),
        (Field::Estimate, a.estimate_min != b.estimate_min),
    ];
    checks.into_iter().filter(|(_, differs)| *differs).map(|(f, _)| f).collect()
}

/// An edit worth a version: it changed the task's content. Ticking subtasks
/// and completing a task are everyday progress that one click reverses, so
/// their effects don't count: completing a repeating task moves its dates
/// forward and unticks its subtasks. Other changes saved together with a
/// completion still do.
fn edited(before: &Task, after: &Task) -> bool {
    let completed = after.completions != before.completions;
    let ticked_only = before.subtasks.len() == after.subtasks.len()
        && before.subtasks.iter().zip(&after.subtasks).all(|(x, y)| x.title == y.title);
    changed_fields(before, after).iter().any(|f| match f {
        Field::Subtasks => !ticked_only,
        Field::Due | Field::Start | Field::Reminder => !completed,
        _ => true,
    })
}

/// The text of a task, for spotting edits that remove much of it.
fn words(task: &Task) -> String {
    let mut s = String::with_capacity(task.title.len() + task.notes.len() + 1);
    s.push_str(&task.title);
    s.push('\n');
    s.push_str(&task.notes);
    for sub in &task.subtasks {
        s.push('\n');
        s.push_str(&sub.title);
    }
    s
}

/// Copy the content a version keeps onto `dst` (see the module docs).
fn apply_content(dst: &mut Task, src: &Task, store: &TaskStore) {
    dst.title.clone_from(&src.title);
    dst.notes.clone_from(&src.notes);
    if store.list(src.list).is_some() {
        dst.list = src.list;
    }
    dst.due = src.due;
    dst.due_time = src.due_time;
    dst.start = src.start;
    if dst.reminder != src.reminder {
        dst.reminder = src.reminder;
        dst.snoozed_until = None;
        // A reminder time that has already passed is not shown again.
        dst.reminder_fired = src.reminder.is_some_and(|at| at <= crate::model::now());
    }
    dst.recurrence = src.recurrence;
    dst.priority = src.priority;
    dst.important = src.important;
    dst.urgent = src.urgent;
    dst.tags.clone_from(&src.tags);
    dst.subtasks.clone_from(&src.subtasks);
    dst.estimate_min = src.estimate_min;
}

/// A task as last saved, and when its content last changed (`None`: before
/// this session, as loaded).
struct Saved {
    task: Task,
    since: Option<(Instant, NaiveDateTime)>,
}

struct Pending {
    file: File,
    lines: Vec<u8>,
    written: usize,
}

// A new assistant call can retry a save after the previous process wrote
// rows but failed to sync them or publish tasks.json. Match the exact
// serialized versions (including the original task file's timestamp).
// Read the last 16 KiB or one batch, whichever is larger. This covers
// interleaved retries without scanning the full history on every save.
fn resume_batch(file: &mut File, len: u64, lines: &mut Vec<u8>) -> io::Result<usize> {
    if len == 0 { return Ok(0); }
    let start = len.saturating_sub(lines.len().max(16 * 1024) as u64 + 1);
    let mut tail = vec![0; (len - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut tail)?;
    let mut recent = HashSet::new();
    let first = lines.split(|&b| b == b'\n').next().unwrap();
    let mut offset = 0;
    for row in tail.split(|&b| b == b'\n') {
        if offset > 0 || start == 0 {
            if row == first && lines.starts_with(&tail[offset..]) {
                let written = tail.len() - offset;
                if written == lines.len() || tail.last() != Some(&b'\n') {
                    return Ok(written);
                }
            }
            recent.insert(row);
        }
        offset += row.len() + 1;
    }
    // Leave an unrecognized partial line intact, separate from the next row.
    if tail.last() != Some(&b'\n') { file.write_all(b"\n")?; }
    // An assistant can retry a subset of the tasks in an earlier batch.
    // Compare full records, including the version time, not just task IDs.
    let mut keep = 0;
    let mut from = 0;
    for end in 0..lines.len() {
        if lines[end] != b'\n' { continue; }
        if !recent.contains(&lines[from..end]) {
            lines.copy_within(from..=end, keep);
            keep += end + 1 - from;
        }
        from = end + 1;
    }
    lines.truncate(keep);
    Ok(0)
}

pub struct TaskHistory {
    // Retry on the same handle even if the file at its path changes.
    pending: Option<Pending>,
    #[cfg(test)]
    pub(crate) fail_flush: bool,
    #[cfg(test)]
    fail_after_row: bool,
    path: PathBuf,
    /// When the loaded tasks were last saved: the time of their content.
    loaded_at: NaiveDateTime,
    /// Every task as last saved: what the next save's edits replace.
    saved: HashMap<Id, Saved>,
    /// When this session last kept a version of each task, or first saved an
    /// edit to it (the periodic checkpoint counts from there).
    checkpoints: HashMap<Key, Instant>,
    /// The versions of the task whose history is on screen, read once.
    view: Option<(Key, Result<Vec<TaskVersion>, String>)>,
}

impl TaskHistory {
    /// `loaded_at`: when the store's file was last written.
    pub fn new(path: PathBuf, store: &TaskStore, loaded_at: NaiveDateTime) -> Self {
        let saved = store.tasks.iter().map(|t| (t.id, Saved { task: t.clone(), since: None })).collect();
        Self {
            pending: None,
            #[cfg(test)]
            fail_flush: false,
            #[cfg(test)]
            fail_after_row: false,
            path, loaded_at, saved, checkpoints: HashMap::new(), view: None,
        }
    }

    /// Read `task`'s versions for display, unless they are already loaded.
    pub fn load_view(&mut self, task: &Task) {
        let key = Key::of(task);
        if self.view.as_ref().is_none_or(|(k, _)| *k != key) {
            self.view = Some((key, self.versions(task).map_err(|e| e.to_string())));
        }
    }

    /// The versions loaded by [`Self::load_view`] for `task`, newest first.
    pub fn view(&self, task: &Task) -> Option<&Result<Vec<TaskVersion>, String>> {
        self.view.as_ref().filter(|(k, _)| *k == Key::of(task)).map(|(_, v)| v)
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Before saving the store: keep the replaced state of every task whose
    /// content changed at a meaningful moment. Retry incomplete writes,
    /// but never append a complete batch twice if only the flush failed.
    pub fn record(&mut self, store: &TaskStore) -> io::Result<()> {
        self.flush_pending()?;
        let (instant, now) = (Instant::now(), crate::model::now());
        let mut lines = Vec::new();
        let mut kept = Vec::new();
        for task in &store.tasks {
            let Some(saved) = self.saved.get(&task.id) else { continue };
            if Key::of(&saved.task) != Key::of(task) || !edited(&saved.task, task) {
                continue;
            }
            let key = Key::of(task);
            let rested = saved.since.is_none_or(|(at, _)| at.elapsed() >= super::PAUSE);
            let since = self.checkpoints.get(&key).map(Instant::elapsed);
            if super::worth_keeping(words(&saved.task).as_bytes(), words(task).as_bytes(), rested, since) {
                // Keep the exact file timestamp across retries. Capping a
                // subsecond mtime at the current whole second changes the
                // serialized row when a second process retries it later.
                let at = saved.since.map_or(self.loaded_at, |(_, at)| at.min(now));
                serde_json::to_writer(&mut lines, &Record { at, task: saved.task.clone() })?;
                lines.push(b'\n');
                kept.push(key);
            }
        }
        if !lines.is_empty() {
            self.append(lines)?;
        }
        for key in kept {
            self.checkpoints.insert(key, instant);
        }
        // Everything is accounted for: this state is what the next edits replace.
        let mut present = HashSet::with_capacity(store.tasks.len());
        for task in &store.tasks {
            present.insert(task.id);
            match self.saved.get_mut(&task.id) {
                Some(saved) if saved.task == *task => {}
                Some(saved) if Key::of(&saved.task) == Key::of(task) => {
                    // Bookkeeping alone (order, reminder state) doesn't make
                    // the content any newer.
                    if edited(&saved.task, task) {
                        saved.since = Some((instant, now));
                        self.checkpoints.entry(Key::of(task)).or_insert(instant);
                    }
                    saved.task.clone_from(task);
                }
                _ => {
                    self.saved.insert(task.id, Saved { task: task.clone(), since: Some((instant, now)) });
                }
            }
        }
        self.saved.retain(|id, _| present.contains(id));
        self.flush_pending()
    }

    fn append(&mut self, mut lines: Vec<u8>) -> io::Result<()> {
        self.view = None;
        let mut options = OpenOptions::new();
        options.create(true).read(true).append(true);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&self.path)?;
        let meta = file.metadata()?;
        if !meta.is_file() { return Err(io::Error::other("Expected a task history file")); }
        let written = resume_batch(&mut file, meta.len(), &mut lines)?;
        self.pending = Some(Pending { file, lines, written });
        Ok(())
    }

    pub(crate) fn flush_pending(&mut self) -> io::Result<()> {
        let Some(Pending { file, lines, written }) = &mut self.pending else { return Ok(()) };
        while *written < lines.len() {
            self.view = None;
            #[cfg(test)]
            if self.fail_after_row {
                let n = lines.iter().position(|&b| b == b'\n').unwrap() + 4;
                file.write_all(&lines[*written..n])?;
                *written = n;
                return Err(io::Error::other("simulated partial batch"));
            }
            match file.write(&lines[*written..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => *written += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        #[cfg(test)]
        if self.fail_flush { return Err(io::Error::other("simulated history flush failure")); }
        file.sync_all()?;
        self.pending = None;
        // An earlier append could have published the name but failed its flush.
        if let Some(dir) = self.path.parent() {
            // The rows are complete. Advance the baseline even if only
            // the directory flush fails, so a retry never appends them twice.
            crate::storage::confirmed(&self.path, crate::storage::sync_dir(dir));
        }
        Ok(())
    }

    /// Earlier versions of `task`, newest first.
    pub fn versions(&self, task: &Task) -> io::Result<Vec<TaskVersion>> {
        let key = Key::of(task);
        // Cheap prefilter before decoding: records are written as {"at":…,"task":{"id":N,…
        let needle = format!("\"task\":{{\"id\":{},", task.id);
        let mut out = Vec::new();
        for_each_line(&self.path, |line| {
            if contains(line, needle.as_bytes()) {
                if let Ok(r) = serde_json::from_slice::<Record>(line) {
                    if Key::of(&r.task) == key {
                        out.push(TaskVersion { at: r.at, task: r.task });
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

    /// Restore the content of `version` to the task, first keeping the
    /// current state as a version so the restore can be undone.
    pub fn restore(&mut self, store: &mut TaskStore, id: Id, version: &Task) -> io::Result<()> {
        self.flush_pending()?;
        let Some(current) = store.task(id).cloned() else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "The task no longer exists"));
        };
        let newest = self.versions(&current)?.into_iter().next();
        if newest.as_ref().is_none_or(|v| !changed_fields(&v.task, &current).is_empty()) {
            // Like every version, stamped with when its content last changed.
            let at = match self.saved.get(&id) {
                Some(saved) if saved.task == current => saved.since.map_or(self.loaded_at, |(_, at)| at),
                _ => crate::model::now(),
            };
            let mut line = serde_json::to_vec(&Record { at, task: current.clone() })?;
            line.push(b'\n');
            self.append(line)?;
            self.flush_pending()?;
        }
        let mut restored = current;
        apply_content(&mut restored, version, store);
        // The replaced state is kept, so saving the restore adds nothing.
        let (instant, now) = (Instant::now(), crate::model::now());
        self.checkpoints.insert(Key::of(&restored), instant);
        self.saved.insert(id, Saved { task: restored.clone(), since: Some((instant, now)) });
        if let Some(t) = store.task_mut(id) {
            *t = restored;
        }
        Ok(())
    }

    /// Delete every earlier version of `task`. Returns how many were removed.
    pub fn clear(&mut self, task: &Task) -> io::Result<usize> {
        self.flush_pending()?;
        let key = Key::of(task);
        let mut removed = 0;
        self.view = None;
        rewrite(&self.path, |header| {
            let drop = header.is_some_and(|h| h.task == key);
            removed += usize::from(drop);
            !drop
        })?;
        self.checkpoints.remove(&key);
        Ok(removed)
    }

    /// Thin the file (see [`super::retained`]) and drop the versions of tasks
    /// that no longer exist: not in the store, and not in the archive, where a
    /// completed task can still be reopened. Rewrites only when something
    /// goes. Lines this version can't read are kept as they are.
    pub fn compact(&self, store: &TaskStore, archived: impl FnOnce(&mut dyn FnMut(&Task)) -> io::Result<()>) -> io::Result<()> {
        let mut times: HashMap<Key, Vec<NaiveDateTime>> = HashMap::new();
        for_each_line(&self.path, |line| {
            if let Ok(h) = serde_json::from_slice::<Header>(line) {
                times.entry(h.task).or_default().push(h.at);
            }
            Ok(())
        })?;
        if times.is_empty() {
            return Ok(());
        }
        let mut alive: HashSet<Key> = store.tasks.iter().map(Key::of).collect();
        if times.keys().any(|k| !alive.contains(k)) {
            archived(&mut |t| {
                alive.insert(Key::of(t));
            })?;
        }
        let now = crate::model::now();
        // Per task: the times to keep, as a sorted list to look up while rewriting.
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
            Some(h) => keep.get_mut(&h.task).is_some_and(|times| match times.binary_search(&h.at) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Priority, Subtask};
    use chrono::NaiveDate;
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("magnetite-task-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
    }

    #[test]
    fn a_subset_retried_after_another_batch_keeps_only_new_versions() {
        let dir = tmp("subset");
        let mut original = TaskStore::with_defaults();
        for title in ["First", "Second", "Third", "Fourth"] {
            original.add_task(original.inbox_id(), title);
        }
        let loaded = crate::model::now();
        let new_history = || TaskHistory::new(dir.join(FILE), &original, loaded);
        for indices in [vec![0, 1], vec![2], vec![0, 3], vec![1]] {
            let mut edited = original.clone();
            for index in indices { edited.tasks[index].title.push('!'); }
            new_history().record(&edited).unwrap();
        }
        for task in &original.tasks {
            assert_eq!(new_history().versions(task).unwrap().len(), 1);
        }
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap().lines().count(), 4);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_and_unconfirmed_batches_resume_once_even_after_reopening() {
        let dir = tmp("batch");
        let mut original = TaskStore::with_defaults();
        let a = original.add_task(original.inbox_id(), "First");
        let b = original.add_task(original.inbox_id(), "Second");
        let mut edited = original.clone();
        edited.task_mut(a).unwrap().title = "Changed first".into();
        edited.task_mut(b).unwrap().title = "Changed second".into();
        let loaded = crate::model::now() + chrono::Duration::milliseconds(1500);
        for reopen in [false, true] {
            let path = dir.join(format!("{reopen}.jsonl"));
            fs::write(&path, b"unknown\n").unwrap();
            let new_history = || TaskHistory::new(path.clone(), &original, loaded);
            let mut history = new_history();
            history.fail_after_row = true;
            assert!(history.record(&edited).is_err());
            if reopen { history = new_history(); }
            history.fail_after_row = false;
            history.fail_flush = true;
            assert!(history.record(&edited).is_err());
            drop(history);
            let complete = fs::read(&path).unwrap();
            let mut retry = new_history();
            retry.record(&edited).unwrap();
            assert_eq!(fs::read(&path).unwrap(), complete);
            assert_eq!(complete.iter().filter(|&&b| b == b'\n').count(), 3);
            for task in &original.tasks {
                let versions = retry.versions(task).unwrap();
                assert_eq!(versions.len(), 1);
                assert_eq!(versions[0].at, loaded);
                assert_eq!(versions[0].task, *task);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retrying_a_file_flush_never_appends_the_same_batch_twice() {
        let dir = tmp("flush");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Original");
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        store.task_mut(id).unwrap().title = "Updated".into();
        history.fail_flush = true;
        assert!(history.record(&store).is_err());
        assert!(history.record(&store).is_err());
        assert!(history.pending.is_some());
        history.fail_flush = false;
        history.record(&store).unwrap();
        assert!(history.pending.is_none());
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].task.title, "Original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn first_edit_of_a_session_keeps_the_original_and_typing_keeps_nothing_more() {
        let dir = tmp("first-edit");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Essay");
        store.task_mut(id).unwrap().notes = "Outline: intro, three arguments, conclusion".into();
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());

        // A burst of typing in the notes, saved every few hundred milliseconds.
        for word in [" Cite", " two", " sources"] {
            store.task_mut(id).unwrap().notes.push_str(word);
            history.record(&store).unwrap();
        }
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].task.notes, "Outline: intro, three arguments, conclusion");

        // Clearing the notes removes much of the text: the typed state is kept.
        store.task_mut(id).unwrap().notes.clear();
        history.record(&store).unwrap();
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].task.notes, "Outline: intro, three arguments, conclusion Cite two sources");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bookkeeping_and_progress_are_not_versions() {
        let dir = tmp("bookkeeping");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Lab report");
        store.task_mut(id).unwrap().subtasks.push(Subtask { title: "Collect data".into(), done: false });
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        let t = store.task_mut(id).unwrap();
        t.order += 10;
        t.pomodoros += 1;
        t.subtasks[0].done = true;
        t.note = Some("Labs/Report.md".into());
        history.record(&store).unwrap();
        store.set_status(id, crate::model::Status::Done);
        history.record(&store).unwrap();
        // A repeating task moves its dates forward when completed.
        store.task_mut(id).unwrap().recurrence = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Week));
        store.task_mut(id).unwrap().due = Some(day(3));
        let fresh = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        let mut history = fresh;
        store.set_status(id, crate::model::Status::Todo);
        store.set_status(id, crate::model::Status::Done);
        history.record(&store).unwrap();
        assert_ne!(store.task(id).unwrap().due, Some(day(3)), "rolled forward");
        assert!(history.versions(store.task(id).unwrap()).unwrap().is_empty());
        assert!(!history.path().exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_edit_saved_together_with_completing_the_task_is_kept() {
        let dir = tmp("edit-and-complete");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Weekly reading");
        {
            let t = store.task_mut(id).unwrap();
            t.notes = "Chapter 4 summary, then the discussion questions".into();
            t.recurrence = Some(crate::model::Recurrence::simple(1, crate::model::RecurUnit::Week));
            t.due = Some(day(3));
        }
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        // Within one save: the notes are cleared, then the task is ticked off.
        store.task_mut(id).unwrap().notes.clear();
        store.set_status(id, crate::model::Status::Done);
        history.record(&store).unwrap();
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.len(), 1, "the cleared notes are not lost behind the completion");
        assert_eq!(versions[0].task.notes, "Chapter 4 summary, then the discussion questions");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_brings_back_content_and_keeps_the_replaced_state() {
        let dir = tmp("restore");
        let mut store = TaskStore::with_defaults();
        let inbox = store.inbox_id();
        let id = store.add_task(inbox, "Problem set 4");
        {
            let t = store.task_mut(id).unwrap();
            t.due = Some(day(4));
            t.notes = "Questions 1-6, show work".into();
            t.priority = Priority::High;
        }
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        {
            let t = store.task_mut(id).unwrap();
            t.due = Some(day(9));
            t.notes = "Questions 1-3".into();
            t.order = 42;
        }
        history.record(&store).unwrap();
        let old = history.versions(store.task(id).unwrap()).unwrap().remove(0);
        assert_eq!(changed_fields(&old.task, store.task(id).unwrap()), [Field::Notes, Field::Due]);

        history.restore(&mut store, id, &old.task).unwrap();
        let t = store.task(id).unwrap();
        assert_eq!((t.due, t.notes.as_str(), t.order), (Some(day(4)), "Questions 1-6, show work", 42));
        let versions = history.versions(t).unwrap();
        assert_eq!(versions.len(), 2, "the replaced state is a version too");
        assert_eq!(versions[0].task.due, Some(day(9)));
        assert_eq!(versions[0].task.notes, "Questions 1-3");

        // Saving the restore records nothing more: its "before" is already kept.
        history.record(&store).unwrap();
        assert_eq!(history.versions(store.task(id).unwrap()).unwrap().len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn versions_survive_a_restart_and_deleted_tasks_lose_theirs() {
        let dir = tmp("restart");
        let path = dir.join(FILE);
        let mut store = TaskStore::with_defaults();
        let keep = store.add_task(store.inbox_id(), "Keep");
        let gone = store.add_task(store.inbox_id(), "Gone");
        let archived = store.add_task(store.inbox_id(), "Archived");
        let mut history = TaskHistory::new(path.clone(), &store, crate::model::now());
        for id in [keep, gone, archived] {
            store.task_mut(id).unwrap().notes = "Edited".into();
        }
        history.record(&store).unwrap();
        fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"from\":\"a newer version\"}\n").unwrap();

        let archived_task = store.delete_task(archived).unwrap();
        store.delete_task(gone);
        let restarted = TaskHistory::new(path.clone(), &store, crate::model::now());
        restarted.compact(&store, |visit| {
            visit(&archived_task);
            Ok(())
        }).unwrap();
        assert_eq!(restarted.versions(store.task(keep).unwrap()).unwrap()[0].task.notes, "");
        assert_eq!(restarted.versions(&archived_task).unwrap().len(), 1);
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"title\":\"Gone\""));
        assert!(text.contains("a newer version"), "unreadable lines are kept");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let mut restarted = restarted;
        assert_eq!(restarted.clear(store.task(keep).unwrap()).unwrap(), 1);
        assert!(restarted.versions(store.task(keep).unwrap()).unwrap().is_empty());
        assert_eq!(restarted.versions(&archived_task).unwrap().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_reused_id_does_not_inherit_versions() {
        let dir = tmp("reused-id");
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Old");
        let mut history = TaskHistory::new(dir.join(FILE), &store, crate::model::now());
        store.task_mut(id).unwrap().title = "Old, edited".into();
        history.record(&store).unwrap();
        let mut other = store.delete_task(id).unwrap();
        other.created -= chrono::Duration::days(3);
        other.title = "Unrelated".into();
        store.tasks.push(other);
        history.record(&store).unwrap();
        assert!(history.versions(store.task(id).unwrap()).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}

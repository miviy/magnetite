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

pub struct TaskHistory {
    #[cfg(test)]
    pub(crate) fail_flush: bool,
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
            #[cfg(test)]
            fail_flush: false,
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
    /// content changed at a meaningful moment. On failure nothing is marked
    /// as recorded, so the next save tries again.
    pub fn record(&mut self, store: &TaskStore) -> io::Result<()> {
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
                // The file's exact time, so that a version recorded again
                // after a failed save is the same row (see `versions`).
                let at = saved.since.map_or(self.loaded_at, |(_, at)| at.min(now));
                serde_json::to_writer(&mut lines, &Record { at, task: saved.task.clone() })?;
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
        Ok(())
    }

    /// Add complete rows, flushed before tasks.json replaces what they hold.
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
            let _ = file.set_len(len);
        } else if len == 0 {
            crate::storage::confirm(&self.path);
        }
        written
    }

    /// Earlier versions of `task`, newest first. One recorded again because
    /// the save after it failed or never happened is listed once.
    pub fn versions(&self, task: &Task) -> io::Result<Vec<TaskVersion>> {
        let key = Key::of(task);
        // Cheap prefilter before decoding: records are written as {"at":…,"task":{"id":N,…
        let needle = format!("\"task\":{{\"id\":{},", task.id);
        let mut out = Vec::new();
        for_each_line(&self.path, |line| {
            if contains(line, needle.as_bytes()) {
                if let Ok(r) = serde_json::from_slice::<Record>(line) {
                    let version = TaskVersion { at: r.at, task: r.task };
                    if Key::of(&version.task) == key && !out.contains(&version) {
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

    /// Restore the content of `version` to the task, first keeping the
    /// current state as a version so the restore can be undone.
    pub fn restore(&mut self, store: &mut TaskStore, id: Id, version: &Task) -> io::Result<()> {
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
            self.append(&line)?;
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
    fn a_version_recorded_again_after_an_interruption_is_listed_once() {
        let dir = tmp("again");
        let path = dir.join(FILE);
        let mut original = TaskStore::with_defaults();
        for title in ["First", "Second", "Third"] {
            original.add_task(original.inbox_id(), title);
        }
        // Finer than the whole seconds of `now`, as a file's time is.
        let loaded = crate::model::now() + chrono::Duration::milliseconds(1500);
        let edited = |indices: &[usize]| {
            let mut store = original.clone();
            for &i in indices { store.tasks[i].title.push('!'); }
            store
        };
        // The row's end, written by a session that then stopped.
        fs::write(&path, b"{\"partial\":").unwrap();
        for indices in [&[0, 1][..], &[2], &[0, 2], &[1]] {
            // Each session starts from the same tasks.json: the last never saved it.
            TaskHistory::new(path.clone(), &original, loaded).record(&edited(indices)).unwrap();
        }
        let history = TaskHistory::new(path, &original, loaded);
        for task in &original.tasks {
            assert_eq!(history.versions(task).unwrap(), [TaskVersion { at: loaded, task: task.clone() }]);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_flush_is_taken_back_and_recorded_by_the_next_save() {
        let dir = tmp("flush");
        let path = dir.join(FILE);
        let mut store = TaskStore::with_defaults();
        let id = store.add_task(store.inbox_id(), "Original");
        fs::write(&path, b"earlier\n").unwrap();
        let mut history = TaskHistory::new(path.clone(), &store, crate::model::now());
        store.task_mut(id).unwrap().title = "Updated".into();
        history.fail_flush = true;
        assert!(history.record(&store).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"earlier\n");
        history.fail_flush = false;
        history.record(&store).unwrap();
        history.record(&store).unwrap();
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.iter().map(|v| v.task.title.as_str()).collect::<Vec<_>>(), ["Original"]);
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

//! Earlier versions of tasks, in `task-history.jsonl` beside `tasks.json`
//! (how they are kept: [`super::log`]).
//!
//! A version keeps a task's content: title, notes, list and folder, dates, reminder,
//! repeat rule, priority, flags, tags, subtasks and estimate. Bookkeeping the
//! app maintains is left alone, both when deciding what changed and when
//! restoring: completion, order, focus sessions, reminder state and the
//! linked note's path (which follows the note when it is renamed).

use chrono::NaiveDateTime;

use super::log::{History, Versioned};
use crate::model::{Id, Task, TaskStore};

pub const FILE: &str = "task-history.jsonl";
pub type TaskHistory = History<Task>;

/// A part of a task that versions keep, for listing what an old version
/// would change back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Title,
    Notes,
    List,
    Folder,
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
            Field::Folder => "Folder",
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
        // A folder belongs to its list, so another list says it all.
        (Field::Folder, a.list == b.list && a.folder != b.folder),
        (Field::Due, a.due != b.due || a.due_time != b.due_time),
        (Field::Start, a.start != b.start),
        (Field::Reminder, a.reminder_choice() != b.reminder_choice()),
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
        // Loose in the list if that folder is gone.
        dst.folder = store.valid_place(src.place()).folder;
    }
    dst.due = src.due;
    dst.due_time = src.due_time;
    dst.start = src.start;
    if dst.reminder_choice() != src.reminder_choice() {
        dst.set_reminder(src.reminder_choice());
        // A reminder time that has already passed is not shown again.
        dst.reminder_fired = dst.reminder.is_some_and(|at| at <= crate::model::now());
    }
    dst.recurrence = src.recurrence;
    dst.priority = src.priority;
    dst.important = src.important;
    dst.urgent = src.urgent;
    dst.tags.clone_from(&src.tags);
    dst.subtasks.clone_from(&src.subtasks);
    dst.estimate_min = src.estimate_min;
}

impl Versioned for Task {
    const NAME: &'static str = "task";
    type Store = TaskStore;

    fn all(store: &TaskStore) -> Vec<&Self> {
        store.tasks.iter().collect()
    }
    fn find(store: &TaskStore, id: Id) -> Option<&Self> {
        store.task(id)
    }
    fn put(self, store: &mut TaskStore) {
        if let Some(task) = store.task_mut(self.id) {
            *task = self;
        }
    }

    fn id(&self) -> Id {
        self.id
    }
    fn created(&self) -> Option<NaiveDateTime> {
        Some(self.created)
    }
    fn mark(id: Id) -> String {
        format!("\"task\":{{\"id\":{id},")
    }

    fn edited(before: &Self, after: &Self) -> bool {
        edited(before, after)
    }
    fn picked(before: &Self, after: &Self) -> bool {
        changed_fields(before, after).iter().any(|f| !matches!(f, Field::Title | Field::Notes | Field::Tags | Field::Subtasks))
    }
    fn same(a: &Self, b: &Self) -> bool {
        changed_fields(a, b).is_empty()
    }
    fn words(&self) -> String {
        words(self)
    }
    fn with_content(mut self, version: &Self, store: &TaskStore) -> Self {
        apply_content(&mut self, version, store);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::log::Version;
    use crate::model::{Priority, Subtask};
    use chrono::NaiveDate;
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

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
    fn a_version_knows_its_folder_and_restores_into_it_while_it_exists() {
        use crate::model::TaskPlace;
        let mut store = TaskStore::with_defaults();
        let inbox = store.inbox_id();
        let folder = store.add_task_folder(inbox, "Tests").unwrap();
        let id = store.add_task_in(TaskPlace { list: inbox, folder: Some(folder) }, "Unit 1");
        let old = store.task(id).unwrap().clone();
        store.move_task(id, TaskPlace::list(inbox));
        let now = store.task(id).unwrap().clone();
        assert!(changed_fields(&old, &now).contains(&Field::Folder));
        let mut back = now.clone();
        apply_content(&mut back, &old, &store);
        assert_eq!(back.folder, Some(folder));
        store.delete_task_folder(inbox, folder);
        apply_content(&mut back, &old, &store);
        assert_eq!(back.place(), TaskPlace::list(inbox));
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
            assert_eq!(history.versions(task).unwrap(), [Version { at: loaded, item: task.clone() }]);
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
        assert_eq!(versions.iter().map(|v| v.item.title.as_str()).collect::<Vec<_>>(), ["Original"]);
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
        assert_eq!(versions[0].item.notes, "Outline: intro, three arguments, conclusion");

        // Clearing the notes removes much of the text: the typed state is kept.
        store.task_mut(id).unwrap().notes.clear();
        history.record(&store).unwrap();
        let versions = history.versions(store.task(id).unwrap()).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].item.notes, "Outline: intro, three arguments, conclusion Cite two sources");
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
        assert_eq!(versions[0].item.notes, "Chapter 4 summary, then the discussion questions");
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
        assert_eq!(changed_fields(&old.item, store.task(id).unwrap()), [Field::Notes, Field::Due]);

        history.restore(&mut store, id, &old.item).unwrap();
        let t = store.task(id).unwrap();
        assert_eq!((t.due, t.notes.as_str(), t.order), (Some(day(4)), "Questions 1-6, show work", 42));
        let versions = history.versions(t).unwrap();
        assert_eq!(versions.len(), 2, "the replaced state is a version too");
        assert_eq!(versions[0].item.due, Some(day(9)));
        assert_eq!(versions[0].item.notes, "Questions 1-3");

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
        assert_eq!(restarted.versions(store.task(keep).unwrap()).unwrap()[0].item.notes, "");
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

use super::*;
use crate::model::{Recurrence, RecurUnit};
use std::fs;
use std::path::PathBuf;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("magnetite-archive-{tag}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn open(&self) -> AppState { AppState::new(Storage::new(self.0.clone())) }
}

impl Drop for TestRoot {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn keys(st: &AppState, archived: bool) -> Vec<Key> {
    let (rows, report) = browse(st, archived);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    rows.into_iter().map(|r| r.key).collect()
}

fn apply(st: &mut AppState, selection: &[Key], restore: bool) {
    let result = run(st, selection, restore, false);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.moved, selection.len());
}

#[test]
fn all_types_survive_restart_with_ids_links_order_and_dates() {
    let root = TestRoot::new("all");
    let mut st = root.open();
    let folder = st.store.add_folder("Projects");
    let list = st.store.add_list("Planning", Some(folder));
    let a = st.store.add_task(list, "First");
    let b = st.store.add_task(st.store.inbox_id(), "Second");
    let c = st.store.add_task(list, "Third");
    let doc = st.notes.create_note("", "Index", Default::default(), "# Index\r\n").unwrap();
    let task = st.store.task_mut(a).unwrap();
    task.note = Some(doc.clone());
    task.tags.push("alpha".to_owned());
    task.notes = "One\nTwo".to_owned();
    task.recurrence = Some(Recurrence::simple(2, RecurUnit::Day));
    let original = task.clone();
    for id in [c, b, a] { st.plan.plan(st.store.task(id).unwrap(), st.today, None); }
    let plan = st.plan.day(st.today).to_vec();
    let cal = st.events.add_calendar("Work", [90, 180, 220]);
    st.events.default_calendar = cal;
    st.events.calendar_mut(cal).unwrap().visible = false;
    let mut event = Event::new(cal, "Review", st.now, st.now + chrono::Duration::hours(1));
    event.repeat = Some(Recurrence::simple(1, RecurUnit::Week));
    event.skip.push(st.today);
    event.alert_min = Some(20);
    event.notes = "Agenda".into();
    let id = st.events.insert(event);
    let events = st.events.events.clone();
    let calendars = st.events.calendars.clone();
    let lists = st.store.lists.clone();
    let all = keys(&st, false);
    apply(&mut st, &all, false);
    assert!(st.store.tasks.is_empty() && st.events.events.is_empty() && st.notes.notes().next().is_none());
    assert!(st.plan.day(st.today).is_empty());
    assert_eq!(st.events.calendars.len(), 1);
    assert_eq!(st.store.lists.len(), 1);
    for kind in Kind::ALL {
        let dir = root.0.join("Archive").join(kind.label());
        assert!(fs::read_dir(dir).unwrap().next().is_some());
    }
    let mut st = root.open();
    let archived = keys(&st, true);
    assert_eq!(archived.len(), all.len());
    apply(&mut st, &archived, true);
    let st = root.open();
    assert!(keys(&st, true).is_empty());
    assert_eq!(st.events.calendars, calendars);
    assert_eq!(st.events.default_calendar, cal);
    assert_eq!(st.events.events, events);
    assert!(st.events.event(id).is_some());
    assert_eq!(st.store.lists, lists);
    let mut restored = st.store.task(a).unwrap().clone();
    restored.restored_from = None;
    assert_eq!(restored, original);
    assert_eq!(st.plan.day(st.today), plan);
    assert_eq!(st.notes.read(&doc).unwrap(), "# Index\r\n");
}

#[test]
fn groups_travel_together_and_a_used_placeholder_is_never_deleted() {
    let root = TestRoot::new("groups");
    let mut st = root.open();
    let list = st.store.inbox_id();
    let t = st.store.add_task(list, "Draft");
    let cal = st.events.default_calendar;
    let e = st.events.insert(Event::new(cal, "Meeting", st.now, st.now + chrono::Duration::minutes(45)));
    let own = crate::model::ListOwn { view: Some(crate::model::ViewMode::Plan), compact_rows: Some(true), ..Default::default() };
    st.store.list_mut(list).unwrap().own = own;
    apply(&mut st, &[Key::Active(Kind::Lists, list), Key::Active(Kind::Calendars, cal)], false);
    assert!(st.store.task(t).is_none() && st.events.event(e).is_none());
    let new = st.store.add_task(st.store.inbox_id(), "Keep me");
    let archived = keys(&st, true);
    assert_eq!(archived.len(), 2);
    apply(&mut st, &archived, true);
    assert_eq!(st.events.event(e).unwrap().calendar, cal);
    assert_eq!(st.events.default_calendar, cal);
    assert_eq!(st.store.task(t).unwrap().list, list);
    assert_eq!(st.store.list(list).unwrap().own, own);
    assert_ne!(st.store.task(new).unwrap().list, list);
}

#[test]
fn documents_keep_exact_bytes_history_and_images_and_never_overwrite() {
    let root = TestRoot::new("notes");
    let mut st = root.open();
    let folder = st.notes.root.join("Course/Week");
    fs::create_dir_all(folder.join(".history/Topic")).unwrap();
    fs::create_dir_all(folder.join("Topic.assets")).unwrap();
    let note = b"# Topic\r\n\r\n![chart](Topic.assets/chart.png)\r\n";
    fs::write(folder.join("Topic.md"), note).unwrap();
    fs::write(folder.join(".history/Topic/2026-01-01 12-00-00.md"), b"# Previous\n").unwrap();
    fs::write(folder.join("Topic.assets/chart.png"), b"image").unwrap();
    fs::write(folder.join("Source.py"), b"print('text')\r\n").unwrap();
    let rel = "Course/Week/Topic.md";
    st.notes.scan();
    assert!(st.open_note(rel));
    let docs: Vec<_> = keys(&st, false).into_iter().filter(|k| k.kind() == Kind::Notes).collect();
    apply(&mut st, &docs, false);
    assert!(st.open_note.is_none());
    assert_eq!(fs::read(root.0.join("Archive/Notes").join(rel)).unwrap(), note);
    fs::write(folder.join("Topic.md"), b"replacement").unwrap();
    let archived = keys(&st, true);
    let report = run(&mut st, &archived, true, false);
    assert_eq!(report.moved, 1);
    assert_eq!(report.warnings.len(), 1);
    assert_eq!(fs::read(folder.join("Source.py")).unwrap(), b"print('text')\r\n");
    assert_eq!(fs::read(folder.join("Topic.md")).unwrap(), b"replacement");
    fs::rename(folder.join("Topic.md"), folder.join("Other.md")).unwrap();
    let remaining = keys(&st, true);
    apply(&mut st, &remaining, true);
    assert_eq!(fs::read(folder.join("Topic.md")).unwrap(), note);
    assert_eq!(st.notes.versions(rel).unwrap().len(), 1);
    assert_eq!(fs::read(folder.join("Topic.assets/chart.png")).unwrap(), b"image");
    assert!(st.open_note(rel));
    assert!(st.save_open_note());
    assert_eq!(fs::read(folder.join("Topic.md")).unwrap(), note);
}

#[test]
fn legacy_archive_migrates_and_bad_lines_or_stale_selections_cannot_drop_records() {
    let root = TestRoot::new("legacy");
    let old = root.0.join("Tasks/archive.jsonl");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    let task = Task::new(23, 1, "Old");
    fs::write(&old, [b"broken\r\n".as_slice(), &serde_json::to_vec(&task).unwrap()].concat()).unwrap();
    let mut st = root.open();
    assert!(!old.exists());
    let (rows, warnings) = browse(&st, true);
    assert_eq!(warnings.warnings.len(), 1);
    assert_eq!(rows.len(), 1);
    let path = st.storage.archive_path();
    let original = fs::read(&path).unwrap();
    fs::write(&path, [b"\n".as_slice(), &original].concat()).unwrap();
    let key = [rows[0].key.clone()];
    assert!(!run(&mut st, &key, true, false).warnings.is_empty());
    assert!(st.store.task(23).is_none());
    fs::write(&path, original).unwrap();
    apply(&mut st, &key, true);
    assert_eq!(fs::read(path).unwrap(), b"broken\r\n");
    assert_eq!(st.store.task(23).unwrap().title, "Old");
}

#[test]
fn automatic_archive_preserves_plan_and_deliberate_restore_survives_next_launch() {
    let root = TestRoot::new("automatic");
    let mut st = root.open();
    let id = st.store.add_task(st.store.inbox_id(), "Completed");
    st.plan.plan(st.store.task(id).unwrap(), st.today, None);
    st.store.set_status(id, Status::Done);
    let then = st.now - chrono::Duration::days(90);
    st.store.task_mut(id).unwrap().completed = Some(then);
    assert!(st.save_all());
    let mut st = root.open();
    assert!(st.store.task(id).is_none());
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    let st = root.open();
    assert_eq!(st.store.task(id).unwrap().completed, Some(then));
    assert_eq!(st.plan.day(st.today)[0].task, id);
}

#[test]
fn failed_writes_leave_the_only_copy_recoverable() {
    let root = TestRoot::new("failed");
    let mut st = root.open();
    let id = st.store.add_task(st.store.inbox_id(), "Important");
    let path = st.storage.archive_path();
    fs::create_dir(&path).unwrap();
    let selection = [Key::Active(Kind::Tasks, id)];
    assert!(!run(&mut st, &selection, false, false).warnings.is_empty());
    assert!(st.store.task(id).is_some());
    fs::remove_dir(&path).unwrap();
    apply(&mut st, &selection, false);
    let archived = keys(&st, true);
    let tasks = st.storage.tasks_path();
    fs::rename(&tasks, tasks.with_extension("backup")).unwrap();
    fs::create_dir(&tasks).unwrap();
    assert!(!run(&mut st, &archived, true, false).warnings.is_empty());
    assert!(st.store.task(id).is_none());
    assert_eq!(keys(&st, true), archived);
    fs::remove_dir(&tasks).unwrap();
    apply(&mut st, &archived, true);
    assert!(st.store.task(id).is_some());
}

#[cfg(unix)]
#[test]
fn linked_archive_paths_are_refused() {
    let root = TestRoot::new("linked");
    let mut st = root.open();
    let rel = st.notes.create_note("", "Local", Default::default(), "text").unwrap();
    let notes = root.0.join("Archive/Notes");
    fs::remove_dir(&notes).unwrap();
    std::os::unix::fs::symlink(root.0.join("Exports"), notes).unwrap();
    let key = Key::note(&st.notes, &rel).unwrap();
    let report = run(&mut st, &[key], false, false);
    assert!(!report.warnings.is_empty());
    assert!(st.notes.exists(&rel));
    assert!(!root.0.join("Exports").join(rel).exists());
}

#[test]
fn interrupted_archive_keeps_one_task_and_missing_parents_are_recovered() {
    let root = TestRoot::new("interrupted");
    let mut st = root.open();
    let folder = st.store.add_folder("Study");
    let list = st.store.add_list("Reading", Some(folder));
    let id = st.store.add_task(list, "Summary");
    st.save_tasks().unwrap();
    write_tasks(&st.storage, &st.store, &st.plan, st.store.tasks.iter()).unwrap();
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert_eq!(st.store.tasks.len(), 1);
    let selected = [Key::Active(Kind::Tasks, id)];
    apply(&mut st, &selected, false);
    st.store.delete_list(list);
    st.store.delete_folder(folder);
    let archived = keys(&st, true);
    let report = run(&mut st, &archived, true, false);
    assert_eq!(report.moved, 1);
    assert!(!report.warnings.is_empty());
    assert_eq!(st.store.task(id).unwrap().list, list);
    assert_eq!(st.store.list(list).unwrap().folder, Some(folder));
    assert_eq!(st.store.folder(folder).unwrap().name, "Study");
}

#[test]
fn archiving_an_open_edited_document_keeps_the_changes_and_original_day() {
    let root = TestRoot::new("edited");
    let mut st = root.open();
    let rel = st.notes.create_file("", "Lines", "txt", "First\r\n").unwrap();
    let day = NaiveDate::from_ymd_opt(2024, 6, 7).unwrap();
    st.store.note_created.insert(rel.clone(), day);
    assert!(st.open_note(&rel));
    st.open_note.as_mut().unwrap().text.push_str("Second\r\n");
    let key = Key::note(&st.notes, &rel).unwrap();
    apply(&mut st, &[key], false);
    let mut st = root.open();
    let rows = browse(&st, true).0;
    assert_eq!(rows[0].created, Some(day));
    apply(&mut st, std::slice::from_ref(&rows[0].key), true);
    assert_eq!(st.store.note_created.get(&rel), Some(&day));
    assert!(st.open_note(&rel));
    assert_eq!(st.open_note.unwrap().text, "First\r\nSecond\r\n");
}

#[test]
fn retry_with_pruned_plan_keeps_the_original_positions_and_only_one_copy() {
    let root = TestRoot::new("pruned");
    let mut st = root.open();
    let id = st.store.add_task(st.store.inbox_id(), "Keep plan");
    st.plan.plan(st.store.task(id).unwrap(), st.today, None);
    write_tasks(&st.storage, &st.store, &st.plan, st.store.tasks.iter()).unwrap();
    st.plan = Plan::default();
    apply(&mut st, &[Key::Active(Kind::Tasks, id)], false);
    let archived = keys(&st, true);
    assert_eq!(archived.len(), 1);
    apply(&mut st, &archived, true);
    assert_eq!(st.plan.day(st.today)[0].task, id);
}

#[test]
fn restoring_individually_preserves_surrounding_tasks_and_a_replanned_day() {
    let root = TestRoot::new("order");
    let mut st = root.open();
    let [a, b, c] = ["A", "B", "C"].map(|name| st.store.add_task(st.store.inbox_id(), name));
    for id in [a,b,c] { st.plan.plan(st.store.task(id).unwrap(), st.today, None); }
    apply(&mut st, &[a,b].map(|id| Key::Active(Kind::Tasks, id)), false);
    let path = st.storage.archive_path();
    let original = fs::read(&path).unwrap();
    for title in ["B", "A"] {
        let row = browse(&st, true).0.into_iter().find(|r| r.title == title).unwrap();
        apply(&mut st, &[row.key], true);
    }
    assert_eq!(st.plan.day(st.today).iter().map(|e| e.task).collect::<Vec<_>>(), [a,b,c]);
    let tomorrow = st.today.succ_opt().unwrap();
    st.plan.plan(st.store.task(b).unwrap(), tomorrow, None);
    fs::write(&path, original).unwrap();
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert_eq!(st.plan.day(st.today).iter().map(|e| e.task).collect::<Vec<_>>(), [a,c]);
    assert_eq!(st.plan.day(tomorrow)[0].task, b);
}

#[test]
fn plan_write_failure_reports_committed_moves_and_leaves_the_plan_dirty() {
    let root = TestRoot::new("blocked-plan");
    let mut st = root.open();
    let id = st.store.add_task(st.store.inbox_id(), "Important");
    st.plan.plan(st.store.task(id).unwrap(), st.today, None);
    fs::create_dir(st.storage.plan_path()).unwrap();
    let report = run(&mut st, &[Key::Active(Kind::Tasks, id)], false, false);
    assert_eq!(report.moved, 1);
    assert!(!report.warnings.is_empty());
    assert!(st.plan.dirty && st.plan.day(st.today).is_empty());
    let archived = keys(&st, true);
    assert_eq!(archived.len(), 1);
    assert!(!run(&mut st, &archived, true, false).warnings.is_empty());
    fs::remove_dir(st.storage.plan_path()).unwrap();
    apply(&mut st, &archived, true);
    assert_eq!(st.store.tasks.len(), 1);
    assert_eq!(st.plan.day(st.today).len(), 1);
}

#[test]
fn folders_inside_a_list_come_back_with_it_and_with_their_tasks() {
    use crate::model::TaskPlace;
    let root = TestRoot::new("list-folders");
    let mut st = root.open();
    let list = st.store.add_list("AP Calc", None);
    let tests = st.store.add_task_folder(list, "Tests").unwrap();
    let homework = st.store.add_task_folder(list, "Homework").unwrap();
    let place = TaskPlace { list, folder: Some(tests) };
    let (a, b) = (st.store.add_task_in(place, "Unit 1"), st.store.add_task_in(TaskPlace { list, folder: Some(homework) }, "Sheet"));
    // The whole list.
    let before = st.store.list(list).unwrap().folders.clone();
    apply(&mut st, &[Key::Active(Kind::Lists, list)], false);
    assert!(st.store.list(list).is_none());
    let mut st = root.open();
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert_eq!(st.store.list(list).unwrap().folders, before);
    assert_eq!(st.store.task(a).unwrap().place(), place);
    assert_eq!(st.store.task(b).unwrap().folder, Some(homework));
    // A task whose folder is still there, then one whose folder is gone.
    for gone in [false, true] {
        apply(&mut st, &[Key::Active(Kind::Tasks, a)], false);
        if gone { st.store.delete_task_folder(list, tests); }
        let archived = keys(&st, true);
        let report = run(&mut st, &archived, true, false);
        assert_eq!((report.moved, report.warnings.len()), (1, usize::from(gone)));
        assert_eq!(st.store.task(a).unwrap().place(), place);
        assert_eq!(st.store.task_folder(list, tests).unwrap().name, "Tests");
    }
}

#[test]
fn a_list_comes_back_after_one_of_its_tasks_did_with_other_folders() {
    use crate::model::TaskPlace;
    let root = TestRoot::new("list-after-task");
    let mut st = root.open();
    let list = st.store.add_list("AP Calc", None);
    let tests = st.store.add_task_folder(list, "Tests").unwrap();
    let a = st.store.add_task_in(TaskPlace { list, folder: Some(tests) }, "Unit 1");
    apply(&mut st, &[Key::Active(Kind::Tasks, a)], false);
    let homework = st.store.add_task_folder(list, "Homework").unwrap();
    st.store.list_mut(list).unwrap().folders.reverse();
    let b = st.store.add_task_in(TaskPlace { list, folder: Some(homework) }, "Sheet");
    apply(&mut st, &[Key::Active(Kind::Lists, list)], false);
    let own = crate::model::ListOwn { sort: Some(crate::model::SortBy::Due), ..Default::default() };
    for kind in [Kind::Tasks, Kind::Lists] {
        let key = keys(&st, true).into_iter().find(|k| matches!(k, Key::Record(x, ..) if *x == kind)).unwrap();
        assert_eq!(run(&mut st, &[key], true, false).moved, 1);
        // Set while only the task is back: still the same list.
        st.store.list_mut(list).unwrap().own = own;
    }
    assert_eq!(st.store.list(list).unwrap().own, own);
    assert!(keys(&st, true).is_empty());
    assert_eq!(st.store.task(a).unwrap().folder, Some(tests));
    assert_eq!(st.store.task(b).unwrap().folder, Some(homework));
    let mut names: Vec<_> = st.store.list(list).unwrap().folders.iter().map(|f| f.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Homework", "Tests"]);
}

#[test]
fn a_deleted_folder_does_not_double_a_task_in_both_places() {
    use crate::model::TaskPlace;
    let root = TestRoot::new("folder-both");
    let mut st = root.open();
    let list = st.store.inbox_id();
    let tests = st.store.add_task_folder(list, "Tests").unwrap();
    let id = st.store.add_task_in(TaskPlace { list, folder: Some(tests) }, "Unit 1");
    // Archived, but the tasks could not be saved without it.
    st.save_tasks().unwrap();
    write_tasks(&st.storage, &st.store, &st.plan, st.store.tasks.iter()).unwrap();
    st.store.delete_task_folder(list, tests);
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert_eq!(st.store.tasks.len(), 1);
    assert_eq!(st.store.task(id).unwrap().folder, None);
}

#[test]
fn a_task_put_in_a_folder_of_another_name_says_so() {
    use crate::model::TaskPlace;
    let root = TestRoot::new("folder-reused");
    let mut st = root.open();
    let list = st.store.inbox_id();
    let tests = st.store.add_task_folder(list, "Tests").unwrap();
    let id = st.store.add_task_in(TaskPlace { list, folder: Some(tests) }, "Unit 1");
    apply(&mut st, &[Key::Active(Kind::Tasks, id)], false);
    st.store.rename_task_folder(list, tests, "Homework");
    let archived = keys(&st, true);
    let report = run(&mut st, &archived, true, false);
    assert_eq!(report.moved, 1);
    assert!(report.warnings.len() == 1 && report.warnings[0].contains("“Homework”, which was “Tests”"), "{:?}", report.warnings);
    // Deleted and made again: back in the one of the same name.
    st.store.rename_task_folder(list, tests, "Tests");
    apply(&mut st, &[Key::Active(Kind::Tasks, id)], false);
    st.store.delete_task_folder(list, tests);
    let again = st.store.add_task_folder(list, "Tests").unwrap();
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert_eq!(st.store.task(id).unwrap().folder, Some(again));
    assert_eq!(st.store.list(list).unwrap().folders.len(), 1);
}

#[test]
fn new_parents_with_old_ids_are_conflicts_but_renames_are_safe() {
    let root = TestRoot::new("parents");
    let mut st = root.open();
    let list = st.store.inbox_id();
    let cal = st.events.default_calendar;
    let task = st.store.add_task(list, "Read");
    let event = st.events.insert(Event::new(cal, "Talk", st.now, st.now + chrono::Duration::hours(1)));
    st.store.list_mut(list).unwrap().created = None;
    st.events.calendar_mut(cal).unwrap().created = None;
    apply(&mut st, &[Key::Active(Kind::Tasks, task), Key::Active(Kind::Events, event)], false);
    let mut st = root.open();
    let identity = (st.store.list(list).unwrap().archive_identity, st.events.calendar(cal).unwrap().archive_identity);
    st.store.list_mut(list).unwrap().archive_identity = None;
    st.events.calendar_mut(cal).unwrap().archive_identity = None;
    let archived = keys(&st, true);
    let report = run(&mut st, &archived, true, false);
    assert_eq!((report.moved, report.warnings.len()), (0, 2));
    assert_eq!(keys(&st, true), archived);
    st.store.list_mut(list).unwrap().archive_identity = identity.0;
    st.events.calendar_mut(cal).unwrap().archive_identity = identity.1;
    st.store.list_mut(list).unwrap().name = "Renamed".into();
    st.events.calendar_mut(cal).unwrap().name = "Renamed".into();
    apply(&mut st, &archived, true);
    assert_eq!(st.store.task(task).unwrap().list, list);
    assert_eq!(st.events.event(event).unwrap().calendar, cal);
}

#[test]
fn interrupted_cleanup_after_restart_preserves_edits_to_groups_and_events() {
    let root = TestRoot::new("receipt");
    let mut st = root.open();
    let list = st.store.inbox_id();
    let t = st.store.add_task(list, "Read");
    let cal = st.events.add_calendar("Class", [1,2,3]);
    let event = st.events.insert(Event::new(st.events.default_calendar, "Talk", st.now, st.now + chrono::Duration::hours(1)));
    apply(&mut st, &[Key::Active(Kind::Lists, list), Key::Active(Kind::Calendars, cal), Key::Active(Kind::Events, event)], false);
    let logs = [Kind::Lists, Kind::Calendars, Kind::Events].map(|kind| {
        let path = st.storage.archive_log(kind.label(), false).unwrap();
        let bytes = fs::read(&path).unwrap();
        (path, bytes)
    });
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    // Simulate an interrupted cleanup and a later edit or feed refresh.
    for (path, bytes) in logs { fs::write(path, bytes).unwrap(); }
    for key in &archived {
        let Key::Record(kind, _, hash) = key else { unreachable!() };
        if *kind == Kind::Lists { st.store.pending_archive_cleanup.insert(*hash); }
        else { st.events.pending_archive_cleanup.insert(*hash); }
    }
    st.store.list_mut(list).unwrap().name = "Edited".into();
    st.store.task_mut(t).unwrap().title = "Edited".into();
    st.events.calendar_mut(cal).unwrap().name = "Edited".into();
    st.events.event_mut(event).unwrap().title = "Edited".into();
    assert!(st.save_all());
    let mut st = root.open();
    apply(&mut st, &archived, true);
    assert!(keys(&st, true).is_empty());
    assert_eq!(st.store.tasks.len(), 1);
    assert_eq!(st.store.task(t).unwrap().title, "Edited");
    assert_eq!(st.store.list(list).unwrap().name, "Edited");
    assert_eq!(st.events.calendar(cal).unwrap().name, "Edited");
    assert_eq!(st.events.event(event).unwrap().title, "Edited");
}

#[test]
fn document_replacements_pending_images_and_old_names_are_protected() {
    use crate::notes::links::{Names, Target};
    let root = TestRoot::new("alias");
    let mut st = root.open();
    let rel = st.notes.create_note("", "Latest", Default::default(), "First").unwrap();
    let stale = Key::note(&st.notes, &rel).unwrap();
    let path = st.notes.abs(&rel).unwrap();
    fs::rename(&path, path.with_extension("backup")).unwrap();
    fs::write(&path, "Replacement").unwrap();
    assert_eq!(run(&mut st, &[stale], false, false).moved, 0);
    st.store.note_aliases.insert("Old.md".into(), rel.clone());
    let key = Key::note(&st.notes, &rel).unwrap();
    apply(&mut st, &[key], false);
    let mut st = root.open();
    let names = Names::new(&st.notes.entries, &st.store.note_aliases);
    assert!(matches!(names.target("Old", "Index.md"), Target::Archived));
    assert!(matches!(names.target("Latest", "Index.md"), Target::Archived));
    let archived = keys(&st, true);
    apply(&mut st, &archived, true);
    assert!(!st.store.note_aliases.contains_key(&rel));
    assert_eq!(st.store.note_aliases.get("Old.md"), Some(&rel));
    assert!(st.open_note(&rel));
    st.editor.insert_image("![image](Latest.assets/pic.png)".into(), None);
    let key = Key::note(&st.notes, &rel).unwrap();
    assert_eq!(run(&mut st, &[key], false, false).moved, 0);
    assert!(st.notes.exists(&rel));
}

#[test]
fn plan_slots_survive_separate_archives_restarts_and_interrupted_cleanup() {
    let root = TestRoot::new("slots");
    let mut st = root.open();
    let [a, b, c] = ["A", "B", "C"].map(|name| st.store.add_task(st.store.inbox_id(), name));
    for id in [a, b, c] { st.plan.plan(st.store.task(id).unwrap(), st.today, None); }
    let original = st.plan.day(st.today).to_vec();
    let restore_one = |st: &mut AppState, name: &str| {
        let row = browse(st, true).0.into_iter().find(|r| r.title == name).unwrap();
        apply(st, &[row.key], true);
    };
    for id in [b, a] {
        apply(&mut st, &[Key::Active(Kind::Tasks, id)], false);
        st = root.open();
    }
    restore_one(&mut st, "B");
    st = root.open();
    restore_one(&mut st, "A");
    assert_eq!(st.plan.day(st.today), original);
    apply(&mut st, &[a,b].map(|id| Key::Active(Kind::Tasks, id)), false);
    let path = st.storage.archive_path();
    let log = fs::read(&path).unwrap();
    restore_one(&mut st, "A");
    fs::write(path, log).unwrap(); // A was committed but still appears in the log.
    st = root.open();
    restore_one(&mut st, "B");
    assert_eq!(st.plan.day(st.today), original);
    restore_one(&mut st, "A");
    assert_eq!(st.plan.day(st.today), original);
}

#[test]
fn archived_events_keep_their_versions_until_they_return() {
    let root = TestRoot::new("event-history");
    let mut st = root.open();
    let cal = st.events.add_calendar("Work", [90, 180, 220]);
    let add = |st: &mut AppState, title: &str| st.events.insert(Event::new(cal, title, st.now, st.now + chrono::Duration::hours(1)));
    let ids = [add(&mut st, "Alone"), add(&mut st, "With its calendar")];
    assert!(st.save_all());
    let mut st = root.open();
    for id in ids { st.events.event_mut(id).unwrap().location = "Moved".into(); }
    assert!(st.save_all());
    apply(&mut st, &[Key::Active(Kind::Events, ids[0])], false);
    apply(&mut st, &[Key::Active(Kind::Calendars, cal)], false);
    drop(st);
    // Tidying at launch looks for the events in the archive.
    let mut st = root.open();
    assert!(ids.iter().all(|&id| st.events.event(id).is_none()));
    let selection: Vec<_> = keys(&st, true).into_iter().filter(|k| matches!(k.kind(), Kind::Events | Kind::Calendars)).collect();
    apply(&mut st, &selection, true);
    assert!(st.save_all());
    let st = root.open();
    for id in ids {
        let e = st.events.event(id).unwrap();
        let versions = st.event_history.versions(e).unwrap();
        assert_eq!(versions.len(), 1, "{}", e.title);
        assert_eq!(versions[0].item.location, "");
    }
}

use super::*;
use crate::model::{now, Recurrence, RecurUnit, Status};
use crate::notes::format::Format;
use crate::notes::store::TRASH_DIR;
use crate::storage::trash::TRASH_FILE;
use crate::storage::Storage;
use std::fs;
use std::path::{Path, PathBuf};

fn start(tag: &str) -> (PathBuf, AppState) {
    let root = std::env::temp_dir().join(format!("magnetite-trash-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let mut st = AppState::new(Storage::new(root.clone()));
    st.store.dirty = true;
    st.events.dirty = true;
    save(&mut st);
    (root, st)
}

fn save(st: &mut AppState) {
    st.save_tasks().unwrap();
    st.save_events().unwrap();
}

/// The app started again on the same folder.
fn again(root: &Path) -> AppState {
    let st = AppState::new(Storage::new(root.to_path_buf()));
    assert!(st.toasts.is_empty(), "{:?}", st.toasts.iter().map(|t| &t.text).collect::<Vec<_>>());
    st
}

fn names(st: &mut AppState) -> Vec<String> {
    entries(st).iter().map(|e| e.name.clone()).collect()
}

fn key(st: &mut AppState, name: &str) -> Key {
    entries(st).iter().find(|e| e.name == name).unwrap_or_else(|| panic!("{name} isn't in the trash")).key
}

fn file(root: &Path, bin: Bin) -> String {
    fs::read_to_string(root.join(bin.dir()).join(TRASH_FILE)).unwrap_or_default()
}

fn ask(st: &mut AppState) {
    st.confirm = Some(crate::state::Confirm {
        title: String::new(),
        message: String::new(),
        confirm_label: String::new(),
        action: crate::state::ConfirmAction::EmptyTrash { notes: Vec::new(), items: Vec::new() },
    });
}

/// A list "Physics" in the folder "School" with a folder "Labs" and three
/// tasks, one of them done long ago, one in the folder.
fn physics(st: &mut AppState) -> (Id, [Id; 3]) {
    let school = st.store.add_folder("School");
    let list = st.store.add_list("Physics", Some(school));
    let labs = st.store.add_task_folder(list, "Labs").unwrap();
    let ids = ["Read chapter 4", "Lab report", "Old quiz"].map(|t| st.store.add_task(list, t));
    st.store.move_task(ids[1], TaskPlace { list, folder: Some(labs) });
    st.store.task_mut(ids[1]).unwrap().tags = vec!["Lab".into()];
    st.store.tag_colors.insert("lab".into(), [1, 2, 3]);
    st.store.list_mut(list).unwrap().color = [9, 8, 7];
    st.store.list_mut(list).unwrap().own.show_completed = Some(false);
    st.store.set_status(ids[2], Status::Done);
    st.store.task_mut(ids[2]).unwrap().completed = Some(now() - chrono::Duration::days(400));
    (list, ids)
}

#[test]
fn a_deleted_list_comes_back_as_it_was() {
    let (root, mut st) = start("list");
    let (list, ids) = physics(&mut st);
    st.plan.plan(&st.store.task(ids[0]).unwrap().clone(), st.today, None);
    st.storage.save_plan(&mut st.plan).unwrap();
    save(&mut st);
    // An earlier version of one of its tasks, to be kept while it is gone.
    st.store.task_mut(ids[0]).unwrap().title = "Read chapter 5".into();
    save(&mut st);
    let versions = |st: &AppState| fs::read_to_string(st.storage.task_history_path()).unwrap_or_default();
    let (was_list, was_tasks) = (st.store.list(list).unwrap().clone(), ids.map(|id| st.store.task(id).unwrap().clone()));
    let kept_versions = versions(&st);

    assert_eq!(st.store.delete_list(list), 3);
    assert!(st.store.tasks.is_empty() && st.store.list(list).is_none());
    // Listed at once, and after it is saved.
    assert_eq!(names(&mut st), ["Physics"]);
    save(&mut st);
    assert!(!fs::read_to_string(st.storage.tasks_path()).unwrap().contains("Physics"));
    assert_eq!(names(&mut st), ["Physics"]);
    let entry = entries(&mut st)[0].clone();
    assert_eq!((entry.kind, entry.place().as_str()), (Kind::List, "List with 3 tasks  \u{b7}  School"));
    drop(st);

    let mut st = again(&root);
    st.settings.auto_archive_days = 30;
    assert_eq!(versions(&st), kept_versions);
    st.store.set_tag_color("lab", None);
    let k = key(&mut st, "Physics");
    let done = restore(&mut st, k).unwrap();
    assert_eq!((done.id, done.elsewhere, done.message.as_str()), (list, false, "Restored \u{201c}Physics\u{201d} and its 3 tasks"));
    assert_eq!(st.store.list(list), Some(&was_list));
    for was in &was_tasks {
        // A task done long ago isn't archived the moment it is back.
        assert_eq!(st.store.task(was.id), Some(&Task { keep_completed: was.completed, ..was.clone() }));
    }
    assert_eq!(st.store.tag_colors.get("lab"), Some(&[1, 2, 3]));
    assert_eq!(st.plan.open_day(st.store.task(ids[0]).unwrap()), Some(st.today), "still planned");
    assert!(entries(&mut st).is_empty());
    assert!(file(&root, Bin::Tasks).contains("Physics"), "in the trash until it is saved in the tasks");
    save(&mut st);
    assert_eq!(file(&root, Bin::Tasks), "");
    assert!(st.store.next_id > ids[2]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_task_goes_to_the_nearest_place_there_is() {
    let (root, mut st) = start("task");
    let (list, ids) = physics(&mut st);
    let labs = st.store.task(ids[1]).unwrap().folder.unwrap();
    st.store.delete_task(ids[1]);
    let name = "Lab report";
    let k = key(&mut st, name);
    assert_eq!(entries(&mut st)[0].place(), "Physics / Labs");
    let done = restore(&mut st, k).unwrap();
    assert_eq!((done.elsewhere, done.message.as_str()), (false, "Restored \u{201c}Lab report\u{201d} to Physics / Labs"));
    // The same thing twice does nothing.
    assert!(restore(&mut st, k).is_none());
    assert_eq!(st.store.tasks.iter().filter(|t| t.title == name).count(), 1);

    // Without its folder: loose in the list.
    st.store.delete_task(ids[1]);
    st.store.delete_task_folder(list, labs);
    let k = key(&mut st, name);
    let done = restore(&mut st, k).unwrap();
    assert!(done.elsewhere && done.message.contains("Its folder, \u{201c}Labs\u{201d}, is gone"), "{}", done.message);
    assert_eq!(st.store.task(ids[1]).unwrap().place(), TaskPlace::list(list));

    // Without its list: a list of that name, else the inbox.
    st.store.delete_task(ids[1]);
    st.store.delete_list(list);
    save(&mut st);
    let k = key(&mut st, name);
    let done = restore(&mut st, k).unwrap();
    assert!(done.elsewhere && done.message.contains("to Inbox. Its list, \u{201c}Physics\u{201d}, is gone"), "{}", done.message);
    assert_eq!(st.store.task(ids[1]).unwrap().list, st.store.inbox_id());
    st.store.task_mut(ids[1]).unwrap().list = list; // as it was
    st.store.delete_task(ids[1]);
    let other = st.store.add_list("Physics", None);
    // The deletion says the list by name only if there was one.
    if let Some(Item::Task { list, .. }) = st.store.trash.added.last_mut().map(|r| &mut r.item) {
        *list = "Physics".into();
    }
    let k = key(&mut st, name);
    assert!(!restore(&mut st, k).unwrap().elsewhere);
    assert_eq!(st.store.task(ids[1]).unwrap().list, other);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ids_taken_since_are_never_shared() {
    let (root, mut st) = start("ids");
    let (list, ids) = physics(&mut st);
    st.store.delete_list(list);
    save(&mut st);
    // tasks.json was lost, or replaced by another: its ids start over.
    st.store = TaskStore::with_defaults();
    for i in 0..12 {
        let inbox = st.store.inbox_id();
        st.store.add_task(inbox, &format!("New {i}"));
    }
    save(&mut st);
    let mut st = again(&root);
    let k = key(&mut st, "Physics");
    let done = restore(&mut st, k).unwrap();
    assert!(done.id != list && done.message.contains("at the top level. Its folder, \u{201c}School\u{201d}, is gone"), "{}", done.message);
    let restored: Vec<&Task> = st.store.tasks.iter().filter(|t| t.list == done.id).collect();
    assert_eq!(restored.len(), 3);
    let lab = restored.iter().find(|t| t.title == "Lab report").unwrap();
    assert_eq!(st.store.place_name(lab.place()), "Physics / Labs");
    let mut all: Vec<Id> = st.store.tasks.iter().map(|t| t.id).chain(st.store.lists.iter().map(|l| l.id)).collect();
    all.extend(st.store.lists.iter().flat_map(|l| l.folders.iter().map(|f| f.id)));
    let n = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), n, "every id is used once");
    assert!(st.store.next_id > *all.last().unwrap());

    // The list "Physics" was in has an id that another one took: by name.
    let done = {
        let mut lab = st.store.tasks.iter().find(|t| t.title == "Lab report").unwrap().clone();
        let taken = st.store.add_list("Other", None);
        let folder = st.store.add_task_folder(taken, "Not Labs");
        (lab.list, lab.folder) = (taken, folder);
        let long_ago = Some(now() - chrono::Duration::days(9));
        put_back(&mut st, Item::Task { task: lab, list: "Physics".into(), list_created: long_ago, folder: "Labs".into(), tag_colors: TagColors::new() })
    };
    assert_eq!(done.message, "Restored \u{201c}Lab report\u{201d} to Physics / Labs");

    // Without a tasks file at all, new ids stay clear of those in the trash.
    st.store.delete_task(ids[0]);
    save(&mut st);
    let last = entries(&mut st).len();
    assert_eq!(last, 1);
    fs::remove_file(st.storage.tasks_path()).unwrap();
    let (fresh, _) = st.storage.load_tasks();
    assert!(fresh.next_id > ids[0]);
    fs::remove_dir_all(root).unwrap();
}

/// Magnetite can stop between any two writes. What was deleted or restored
/// is then in the trash, in its store or in both, and never gone.
#[test]
fn stopping_between_any_two_writes_loses_nothing() {
    let (root, mut st) = start("crash");
    let (list, ids) = physics(&mut st);
    st.store.task_mut(ids[2]).unwrap().completed = Some(now()); // not archived at the next start
    save(&mut st);
    let tasks = st.storage.tasks_path();
    let before = fs::read(&tasks).unwrap();

    // Deleting: the trash has it, tasks.json still does too.
    st.store.delete_list(list);
    save(&mut st);
    let after = fs::read(&tasks).unwrap();
    fs::write(&tasks, &before).unwrap();
    let mut st = again(&root);
    assert!(st.store.list(list).is_some());
    assert!(entries(&mut st).is_empty(), "it was never gone, so it isn't in the trash");
    st.store.dirty = true;
    save(&mut st);
    assert_eq!(file(&root, Bin::Tasks), "", "and the record goes with the next save");

    // Restoring: tasks.json has it again, the trash still does too.
    st.store.delete_list(list);
    save(&mut st);
    assert_eq!(fs::read(&tasks).unwrap().len(), after.len());
    // One had a snooze that ended while it was there: restoring drops that.
    st.storage.edit_trash(Bin::Tasks, |r| {
        r.item.tasks_mut()[0].snoozed_until = Some(st.now - chrono::Duration::hours(1));
        true
    }).unwrap();
    let trashed = file(&root, Bin::Tasks);
    let k = key(&mut st, "Physics");
    restore(&mut st, k).unwrap();
    save(&mut st);
    fs::write(root.join("Tasks").join(TRASH_FILE), &trashed).unwrap();
    let mut st = again(&root);
    assert!(st.store.list(list).is_some() && entries(&mut st).is_empty());

    st.store.list_mut(list).unwrap().color = [1, 1, 1];
    st.trash.entries = None;
    st.store.trash.restored.clear();
    assert_eq!(names(&mut st), ["Physics"], "a setting that differs is a difference too");

    // If it was changed after that, the trash may have the only copy of
    // what it was: it stays, and restoring it adds a second one.
    let mut st = again(&root);
    let task = st.store.tasks.iter().find(|t| t.list == list).unwrap().id;
    st.store.task_mut(task).unwrap().notes = "Changed".into();
    save(&mut st);
    let k = key(&mut st, "Physics");
    let copy = restore(&mut st, k).unwrap();
    assert_ne!(copy.id, list);
    assert_eq!(st.store.tasks.iter().filter(|t| t.list == copy.id).count(), 3);
    assert_eq!(st.store.tasks.iter().filter(|t| t.list == list).count(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nothing_leaves_the_tasks_before_the_trash_has_it() {
    let (root, mut st) = start("fail");
    let inbox = st.store.inbox_id();
    let id = st.store.add_task(inbox, "Essay");
    save(&mut st);
    // The trash can't be written: a folder is in its place.
    let trash = root.join("Tasks").join(TRASH_FILE);
    fs::create_dir(&trash).unwrap();
    st.store.delete_task(id);
    let e = st.save_tasks().unwrap_err().to_string();
    assert!(e.contains("couldn't be kept in the trash (Tasks/trash.jsonl)"), "{e}");
    assert!(st.store.dirty && fs::read_to_string(st.storage.tasks_path()).unwrap().contains("Essay"));
    // Undo works meanwhile, and so does saving again.
    let k = Key { bin: Bin::Tasks, key: st.store.trash.added()[0].key };
    undo(&mut st, &[k]);
    assert!(st.store.task(id).is_some());
    save(&mut st);
    st.store.delete_task(id);
    assert!(st.save_tasks().is_err());
    fs::remove_dir(&trash).unwrap();
    // tasks.json can't be saved, then can: one record all the same.
    let tasks = st.storage.tasks_path();
    fs::rename(&tasks, root.join("aside")).unwrap();
    fs::create_dir(&tasks).unwrap();
    assert!(st.save_tasks().is_err());
    assert!(st.save_tasks().is_err());
    fs::remove_dir(&tasks).unwrap();
    save(&mut st);
    assert_eq!(file(&root, Bin::Tasks).lines().count(), 1);
    assert_eq!(names(&mut st), ["Essay"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn what_another_version_wrote_is_left_alone() {
    let (root, mut st) = start("versions");
    let path = root.join("Tasks").join(TRASH_FILE);
    let newer = "{\"key\":7,\"deleted\":\"2026-12-01T10:00:00\",\"item\":{\"board\":{\"id\":3}}}\r\nnot json";
    fs::write(&path, newer).unwrap();
    let inbox = st.store.inbox_id();
    let id = st.store.add_task(inbox, "Essay");
    st.store.delete_task(id);
    save(&mut st);
    assert_eq!(names(&mut st), ["Essay"]);
    assert!(file(&root, Bin::Tasks).starts_with(&format!("{newer}\n")));
    let k = key(&mut st, "Essay");
    assert_eq!(delete(&mut st, &[k]).unwrap(), 1);
    assert_eq!(file(&root, Bin::Tasks), format!("{newer}\n"));
    // What it can't read may be a planned task with earlier versions.
    let gone = st.store.add_task(inbox, "Newer kind");
    st.plan.plan(&st.store.task(gone).unwrap().clone(), st.today, None);
    st.storage.save_plan(&mut st.plan).unwrap();
    st.store.tasks.retain(|t| t.id != gone);
    st.store.dirty = true;
    save(&mut st);
    assert_eq!(again(&root).plan.day(st.today).len(), 1);
    fs::remove_file(&path).unwrap();
    assert!(again(&root).plan.day(st.today).is_empty());
    // Older versions know nothing of the trash: tasks.json doesn't mention it.
    let json = fs::read_to_string(st.storage.tasks_path()).unwrap();
    assert!(!json.contains("trash") && !json.contains("Essay"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn events_and_calendars_come_back_but_subscriptions_are_not_kept() {
    let (root, mut st) = start("events");
    let trip = st.events.add_calendar("Trip", [4, 5, 6]);
    let day = |d: u32| chrono::NaiveDate::from_ymd_opt(2030, 5, d).unwrap().and_hms_opt(9, 0, 0).unwrap();
    let flight = st.events.insert(Event::new(trip, "Flight", day(1), day(1) + chrono::Duration::hours(2)));
    let mut walk = Event::new(trip, "Walk", day(2), day(2) + chrono::Duration::hours(1));
    walk.repeat = Some(Recurrence::simple(1, RecurUnit::Day));
    let walk = st.events.insert(walk);
    st.events.delete_occurrence(walk, day(3));
    assert!(entries(&mut st).is_empty(), "one day of a series isn't an item");
    let was = st.events.event(walk).unwrap().clone();
    let calendar = st.events.calendar(trip).unwrap().clone();
    save(&mut st);

    st.events.delete(flight);
    st.events.delete_calendar(trip);
    save(&mut st);
    let mut st = again(&root);
    assert_eq!(names(&mut st), ["Trip", "Flight"]);
    assert_eq!(entries(&mut st)[1].place(), "May 1, 2030  \u{b7}  Trip");
    // Its calendar is in the trash as well: the event goes to another.
    let k = key(&mut st, "Flight");
    let done = restore(&mut st, k).unwrap();
    assert!(done.elsewhere && done.message.contains("Its calendar, \u{201c}Trip\u{201d}, is gone"), "{}", done.message);
    assert_eq!(st.events.event(flight).unwrap().calendar, st.events.writable_default());
    let k = key(&mut st, "Trip");
    assert_eq!(restore(&mut st, k).unwrap().message, "Restored \u{201c}Trip\u{201d} and its 1 event");
    assert_eq!((st.events.event(walk), st.events.calendar(trip).map(|c| &c.name)), (Some(&was), Some(&calendar.name)));
    save(&mut st);
    assert_eq!(file(&root, Bin::Calendar), "");

    // A link to a subscription is a secret: it doesn't stay behind.
    let feed = st.events.add_calendar("Canvas", [0; 3]);
    st.events.calendar_mut(feed).unwrap().feed =
        Some(crate::events::Feed { url: "https://example.com/secret.ics".into(), refresh_min: 60, fetched: None, error: None });
    st.events.events.push(Event { id: 900, ..Event::new(feed, "Lecture", day(4), day(5)) });
    st.events.delete_calendar(feed);
    save(&mut st);
    assert!(entries(&mut st).is_empty() && file(&root, Bin::Calendar).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_deleted_task_keeps_its_note_and_misses_no_reminder_twice() {
    let (root, mut st) = start("note");
    let inbox = st.store.inbox_id();
    let ids = ["Saved", "Not saved yet"].map(|t| st.store.add_task(inbox, t));
    for id in ids {
        let t = st.store.task_mut(id).unwrap();
        t.note = Some("School/Essay.md".into());
        t.reminder = Some(st.now - chrono::Duration::hours(1));
    }
    st.store.delete_task(ids[0]);
    save(&mut st);
    st.store.delete_task(ids[1]);
    notes_moved(&mut st, "School", "College");
    for id in ids {
        let k = entries(&mut st).iter().find(|e| e.name == if id == ids[0] { "Saved" } else { "Not saved yet" }).unwrap().key;
        restore(&mut st, k).unwrap();
        let t = st.store.task(id).unwrap();
        assert_eq!((t.note.as_deref(), t.reminder_fired), (Some("College/Essay.md"), true));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_section_that_is_off_keeps_its_items_out_of_the_trash() {
    let (root, mut st) = start("sections");
    let inbox = st.store.inbox_id();
    let id = st.store.add_task(inbox, "Essay");
    st.store.delete_task(id);
    let note = st.notes.create_note("", "Draft", Format::Markdown, "x").unwrap();
    st.notes.trash(&note).unwrap();
    assert_eq!(count(&mut st), 2);
    st.settings.tasks_section = false;
    assert_eq!(count(&mut st), 1);
    st.settings.notes_section = false;
    assert_eq!(count(&mut st), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn old_records_expire_after_two_looks() {
    let (root, mut st) = start("records-expiry");
    let inbox = st.store.inbox_id();
    for title in ["Old", "Later", "From a wrong clock"] {
        let id = st.store.add_task(inbox, title);
        st.store.delete_task(id);
    }
    let (day, hour, start) = (chrono::Duration::days(1), chrono::Duration::hours(1), now() + chrono::Duration::days(8));
    st.store.trash.added[1].deleted = start - day * 6;
    st.store.trash.added[2].deleted = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
    save(&mut st);
    st.settings_dirty = false;
    st.settings.trash_retention_days = 7;
    st.now = start;
    expire(&mut st);
    assert_eq!(entries(&mut st).len(), 3, "the first look only takes note of them");
    // The second can be in another run of the app.
    st.trash.check = None;
    st.now = start + hour / 2;
    expire(&mut st);
    assert_eq!(entries(&mut st).len(), 3, "looks are an hour apart");
    st.trash.check = None;
    st.now = start + hour;
    st.settings.tasks_section = false;
    expire(&mut st);
    assert_eq!(file(&root, Bin::Tasks).lines().count(), 3, "a section that is off keeps its data");
    st.settings.tasks_section = true;
    st.trash.check = None;
    expire(&mut st);
    assert_eq!(names(&mut st), ["Later", "From a wrong clock"]);
    assert!(st.toasts.is_empty());
    // One that arrives later, already old, gets two looks as well.
    let later = st.now;
    let id = st.store.add_task(inbox, "Synced");
    st.store.delete_task(id);
    st.store.trash.added[0].deleted = start - day * 30;
    save(&mut st);
    for looks_left in [true, false] {
        st.now += hour;
        expire(&mut st);
        assert_eq!(names(&mut st).contains(&"Synced".to_owned()), looks_left);
    }
    st.now = later;
    // Another limit starts over.
    st.settings.trash_retention_days = 6;
    st.now += hour;
    expire(&mut st);
    assert_eq!(entries(&mut st).len(), 2);
    st.now += hour;
    expire(&mut st);
    assert_eq!(names(&mut st), ["From a wrong clock"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_what_was_confirmed_is_deleted() {
    let (root, mut st) = start("confirmed");
    let inbox = st.store.inbox_id();
    let ids = ["One", "Two"].map(|t| st.store.add_task(inbox, t));
    st.store.delete_task(ids[0]);
    let k = key(&mut st, "One");
    st.store.delete_task(ids[1]); // after the user was asked
    // Neither is saved yet.
    assert_eq!(delete(&mut st, &[k, k]).unwrap(), 1);
    assert_eq!(names(&mut st), ["Two"]);
    let mut st = again(&root);
    assert_eq!(names(&mut st), ["Two"]);
    assert!(st.store.tasks.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn automatic_deletion_waits_for_the_user_and_forgets_names() {
    let root = std::env::temp_dir().join(format!("magnetite-trash-expiry-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let mut st = AppState::new(Storage::new(root.clone()));
    let draft = st.notes.create_note("", "Draft", Format::Markdown, "x").unwrap();
    let folder = st.notes.create_dir("", "Notebook").unwrap();
    st.notes.create_note(&folder, "Child", Format::Markdown, "x").unwrap();
    let draft = st.notes.trash(&draft).unwrap();
    let folder = st.notes.trash(&folder).unwrap();
    st.store.auto_note_names.insert(draft.clone(), crate::model::AutoName::new("Draft", None));
    st.store.note_aliases.insert("First".into(), format!("{folder}/Child.md"));
    let (hour, start) = (chrono::Duration::hours(1), crate::model::now() + chrono::Duration::days(8));
    let left = |st: &AppState| st.notes.trash_items().len();

    // Never, by default.
    for n in 0..3 {
        st.now = start + hour * n;
        expire(&mut st);
    }
    assert!(st.trash.check.is_none() && left(&st) == 2);

    // Not while anything about it is being decided.
    st.settings.trash_retention_days = 7;
    let busy: [fn(&mut AppState, bool); 4] = [
        |st, on| st.show_settings = on,
        |st, on| st.settings_dirty = on,
        |st, on| st.trash.open = on,
        |st, on| if on { ask(st) } else { st.confirm = None },
    ];
    for (i, set) in busy.iter().enumerate() {
        set(&mut st, true);
        expire(&mut st);
        assert!(st.trash.check.is_none(), "{i}");
        set(&mut st, false);
    }

    st.now = start;
    st.settings_dirty = true;
    assert!(st.save_all());
    assert_eq!(st.storage.load_settings().0.trash_retention_days, 7);
    expire(&mut st);
    assert_eq!(left(&st), 2, "the first look only takes note of them");
    // Turned off and on again, it starts over.
    st.settings.trash_retention_days = 0;
    expire(&mut st);
    st.settings.trash_retention_days = 7;
    st.now += hour;
    expire(&mut st);
    assert_eq!(left(&st), 2);
    st.now += hour / 2;
    expire(&mut st);
    assert_eq!(left(&st), 2, "looks are an hour apart");
    // Notes that are turned off are kept.
    st.trash.check = None;
    st.now += hour / 2;
    st.settings.notes_section = false;
    expire(&mut st);
    assert_eq!(left(&st), 2);
    st.settings.notes_section = true;
    // The second look can be in another run of the app.
    st.trash.check = None;
    st.notes_ui.trash = Some(st.notes.trash_items());
    expire(&mut st);
    assert_eq!(left(&st), 0);
    assert!(st.notes_ui.trash.is_none() && st.toasts.is_empty());
    assert!(st.store.auto_note_names.is_empty() && st.store.note_aliases.is_empty());
    assert_eq!(fs::read_dir(st.notes.root.join(TRASH_DIR)).unwrap().count(), 1, "only the check's own note is left");
    fs::remove_dir_all(root).unwrap();
}

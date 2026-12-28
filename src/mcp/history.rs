//! `history` and `restore`: earlier versions of tasks, events and notes, and
//! the trash. What is in the stores or the trash runs on the app's whole
//! state (`manage::call`), as the Trash does; the versions of a note need
//! only the note store, like any change of its text.

use serde_json::Value;

use super::access::{self, Perm};
use super::pictures::Pictures;
use super::tools::{self, Args, Cx, Outcome};
use crate::history::{events, tasks};
use crate::history::log::Version;
use crate::model::Id;
use crate::state::AppState;
use crate::trash::{self, Bin, Entry, Key, Kind};

/// Versions, or things in the trash, listed at once unless asked for more.
const ROWS: usize = 50;
const MOST_ROWS: usize = 200;

/// Run it on tasks or events.
pub fn call(st: &mut AppState, tool: &str, args: &Value) -> Outcome {
    let writes = tools::check_write(tool, args)?;
    let Some(items) = tools::items(tool, args)? else { return one(st, tool, args) };
    // All of them, or none.
    let before = writes.then(|| (st.store.clone(), st.events.clone()));
    let mut said: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if !writes && said.iter().map(String::len).sum::<usize>() > tools::MOST_TEXT {
            said.push(format!("(Items {} to {} didn't fit: read them in another call)", i + 1, items.len()));
            break;
        }
        match one(st, tool, item) {
            Ok(text) => said.push(text.trim_end().to_owned()),
            Err(e) => {
                let none = if writes { ". Nothing was changed" } else { "" };
                if let Some((store, events)) = before {
                    (st.store, st.events) = (store, events);
                }
                return Err(format!("Item {}: {e}{none}", i + 1));
            }
        }
    }
    if !writes || said.len() == 1 {
        return Ok(said.join("\n\n"));
    }
    Ok(format!("Restored {} things:\n{}", said.len(), said.join("\n")))
}

fn one(st: &mut AppState, tool: &str, args: &Value) -> Outcome {
    let map = args.as_object().ok_or("Arguments must be an object")?;
    let a = if tool == "tasks" { Args::new(map, tools::TASK_FIELDS)? } else { Args::new(map, tools::EVENT_FIELDS)? };
    let bin = if tool == "tasks" { Bin::Tasks } else { Bin::Calendar };
    let restoring = map.get("action").and_then(Value::as_str) == Some("restore");
    if restoring {
        if let Some(key) = trash_key(&a, "id")? {
            let key = u64::from_str_radix(key.trim(), 16).map_err(|_| NO_KEY)?;
            // Said by the trash, in the answer, when it can't.
            let done = trash::restore(st, Key { bin, key }).ok_or(NO_KEY)?;
            let more = match done.kind {
                Kind::Task | Kind::Event => format!(" (#{})", done.id),
                Kind::List | Kind::Calendar => String::new(),
            };
            return Ok(done.message + &more);
        }
    } else if a.int("id")?.is_none() {
        if a.str("version")?.is_some() {
            return Err("version needs id".into());
        }
        return in_trash(st, bin, &a);
    }
    let id = a.id()?;
    match bin {
        Bin::Tasks => {
            let task = st.store.task(id).cloned().ok_or_else(|| gone("task", id))?;
            let versions = st.task_history.versions(&task).map_err(|e| unread(&e))?;
            let Some(name) = a.str("version")? else {
                let changed = |a: &_, b: &_| tasks::changed_fields(a, b).into_iter().map(tasks::Field::label).collect();
                return list(&format!("#{id} {}", task.title), &versions, &task, |t| &t.title, changed, &a);
            };
            let version = &versions[find(&versions, name)?].item;
            if !restoring {
                let text = with_cx(st, |cx| tools::task_detail(cx, version));
                return Ok(format!("As it was on {}:\n{text}", name.trim()));
            }
            allow(st, Perm::TasksChange)?;
            st.task_history.restore(&mut st.store, id, version).map_err(|e| failed(&e))?;
            Ok(format!("Restored #{id} {} to its version of {}", version.title, name.trim()))
        }
        Bin::Calendar => {
            let event = st.events.event(id).cloned().ok_or_else(|| gone("event", id))?;
            if st.events.is_read_only(event.calendar) {
                return Err("Its calendar is a subscribed one, which keeps no versions".into());
            }
            let versions = st.event_history.versions(&event).map_err(|e| unread(&e))?;
            let Some(name) = a.str("version")? else {
                let changed = |a: &_, b: &_| events::changed_fields(a, b).into_iter().map(events::Field::label).collect();
                return list(&format!("#{id} {}", event.title), &versions, &event, |e| &e.title, changed, &a);
            };
            let version = &versions[find(&versions, name)?].item;
            if !restoring {
                return Ok(format!("As it was on {}:\n{}", name.trim(), tools::event_detail(&st.events, version)));
            }
            allow(st, Perm::CalendarChange)?;
            st.event_history.restore(&mut st.events, id, version).map_err(|e| failed(&e))?;
            Ok(format!("Restored #{id} {} to its version of {}", version.title, name.trim()))
        }
    }
}

const NO_KEY: &str = "Nothing in the trash has that name; history without an id or path lists what is there";

fn allow(st: &AppState, perm: Perm) -> Result<(), String> {
    access::require(&st.settings.mcp, perm).map_err(|r| r.message())
}

fn gone(what: &str, id: Id) -> String {
    format!("No {what} #{id}. If it was deleted, history without id lists the trash")
}

fn unread(e: &std::io::Error) -> String {
    format!("The earlier versions can't be read: {e}")
}

fn no_trash(e: &dyn std::fmt::Display) -> String {
    format!("The trash can't be read: {e}")
}

fn failed(e: &std::io::Error) -> String {
    format!("Couldn't restore that version: {e}")
}

/// What `trash` names, for a restore: that, or a version of one thing.
fn trash_key<'a>(a: &Args<'a>, thing: &str) -> Result<Option<&'a str>, String> {
    let key = a.str("trash")?;
    let version = a.str("version")?.is_some();
    match key {
        Some(_) if version => Err(format!("Give trash, or {thing} with version, not both")),
        None if !version => Err(format!("Give trash (from history), or {thing} with version")),
        key => Ok(key),
    }
}

/// Names for the versions (newest first): when each was written, numbered
/// where one second has several.
fn names<T>(versions: &[Version<T>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(versions.len());
    let mut same = 1;
    for (i, v) in versions.iter().enumerate().rev() {
        same = if versions.get(i + 1).is_some_and(|older| older.at.format(STAMP).to_string() == v.at.format(STAMP).to_string()) { same + 1 } else { 1 };
        let stamp = v.at.format(STAMP);
        out.push(if same > 1 { format!("{stamp} ({same})") } else { stamp.to_string() });
    }
    out.reverse();
    out
}

const STAMP: &str = "%Y-%m-%d %H:%M:%S";

fn find<T>(versions: &[Version<T>], name: &str) -> Result<usize, String> {
    names(versions).iter().position(|n| n == name.trim()).ok_or_else(|| format!("No version {}; history lists them", name.trim()))
}

fn list<T>(what: &str, versions: &[Version<T>], now: &T, title: impl Fn(&T) -> &String, changed: impl Fn(&T, &T) -> Vec<&'static str>, a: &Args) -> Outcome {
    if versions.is_empty() {
        return Ok(format!("{what} has no earlier versions\n"));
    }
    let (limit, offset) = (a.limit(ROWS, MOST_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
    let rows = names(versions).into_iter().enumerate().skip(offset).take(limit).map(|(i, name)| {
        let next = i.checked_sub(1).map_or(now, |newer| &versions[newer].item);
        let what = changed(&versions[i].item, next).join(", ").to_lowercase();
        let then = if what.is_empty() { String::new() } else { format!(" (changed after: {what})") };
        format!("{name}: {}{then}", title(&versions[i].item))
    });
    Ok(tools::page(versions.len(), offset, &format!("earlier versions of {what}, newest first"), rows))
}

fn with_cx<R>(st: &mut AppState, look: impl FnOnce(&Cx) -> R) -> R {
    look(&Cx {
        store: &mut st.store,
        events: &mut st.events,
        notes: &mut st.notes,
        plan: &mut st.plan,
        plan_problem: None,
        settings: &st.settings,
        storage: &st.storage,
        now: st.now,
        touched: Vec::new(),
        pictures: Pictures::default(),
    })
}

fn in_trash(st: &mut AppState, bin: Bin, a: &Args) -> Outcome {
    let wanted = query(a)?;
    let all = trash::listed(st, bin).map_err(|e| no_trash(&e))?;
    let found: Vec<&Entry> = all.iter().filter(|e| wanted(&format!("{} {}", e.name, e.was_in))).collect();
    let rows = found.iter().map(|e| {
        let place = e.place().replace("  \u{b7}  ", " \u{b7} ");
        let place = if place.is_empty() { place } else { format!(" \u{b7} {place}") };
        (format!("{:x}", e.key.key), format!("{}{place}", e.name), Some(e.deleted))
    });
    trashed(found.len(), rows, a)
}

/// The deleted notes and folders.
pub fn notes_in_trash(st: &mut AppState, a: &Args) -> Outcome {
    if a.str("version")?.is_some() {
        return Err("version needs path".into());
    }
    let wanted = query(a)?;
    let items: Vec<(String, String)> = st.notes.read_trash().map_err(|e| no_trash(&e))?.into_iter().filter(|(_, was)| wanted(was)).collect();
    let rows = items.iter().map(|(name, was)| (name.clone(), was.clone(), crate::notes::store::trash_deleted_at(name)));
    trashed(items.len(), rows, a)
}

fn query(a: &Args) -> Result<impl Fn(&str) -> bool, String> {
    let words: Vec<String> = a.str("query")?.unwrap_or_default().split_whitespace().map(str::to_lowercase).collect();
    Ok(move |text: &str| {
        let text = text.to_lowercase();
        words.iter().all(|w| text.contains(w))
    })
}

fn trashed(total: usize, rows: impl Iterator<Item = (String, String, Option<chrono::NaiveDateTime>)>, a: &Args) -> Outcome {
    let (limit, offset) = (a.limit(ROWS, MOST_ROWS)?, a.count("offset", 0, usize::MAX >> 1)?);
    let rows = rows.skip(offset).take(limit).map(|(key, what, deleted)| {
        let when = deleted.map(|at| format!(" (deleted {})", at.format("%Y-%m-%d %H:%M"))).unwrap_or_default();
        format!("trash=\"{key}\": {what}{when}")
    });
    Ok(tools::page(total, offset, "things in the trash", rows))
}

/// Bring a note or folder back from the trash.
pub fn restore_note(st: &mut AppState, a: &Args) -> Outcome {
    let name = trash_key(a, "path")?.ok_or("trash is required")?.trim();
    if a.str("path")?.is_some() {
        return Err("Give trash alone: it goes back where it was".into());
    }
    if !st.notes.read_trash().map_err(|e| no_trash(&e))?.iter().any(|(n, _)| n == name) {
        return Err(NO_KEY.into());
    }
    let keep_links = Perm::NotesChange.allowed(&st.settings.mcp);
    let rel = crate::notes::ui::bring_back(st, name, keep_links).map_err(|e| format!("Couldn't restore it: {e}"))?;
    Ok(format!("Restored {rel}"))
}

/// The earlier versions of a note, or the text of one.
pub fn note_versions(cx: &mut Cx, a: &Args) -> Outcome {
    let rel = tools::resolve_note(cx.notes, a.need_str("path")?)?;
    let versions = cx.notes.versions(&rel).map_err(|e| unread(&e))?;
    if let Some(name) = a.str("version")? {
        let version = versions.iter().find(|v| note_version(v) == name.trim()).ok_or_else(|| no_version(&rel, name))?;
        let text = cx.notes.version_text(&rel, version).map_err(|e| unread(&e))?;
        let (page, _) = tools::read_page(&format!("{rel} as it was on {}", name.trim()), &text, a)?;
        // `write` needs the version of the note as it is now, not this one's.
        return Ok(page.replacen(&format!(", version {}", tools::version_of(&text)), "", 1));
    }
    if a.str("query")?.is_some() {
        return Err("query looks through the trash, without path".into());
    }
    let offset = a.count("offset", 0, usize::MAX >> 1)?;
    if versions.is_empty() {
        return Ok(format!("{rel} has no earlier versions\n"));
    }
    let limit = a.limit(ROWS, MOST_ROWS)?;
    let rows = versions.iter().rev().skip(offset).take(limit).map(|v| {
        let lines = cx.notes.version_text(&rel, v).map_or_else(|_| "can't be read".to_owned(), |t| {
            let first = t.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            format!("{} lines, {}", t.lines().count(), crate::widgets::ellipsize(first, 60))
        });
        format!("{}: {lines}", note_version(v))
    });
    Ok(tools::page(versions.len(), offset, &format!("earlier versions of {rel}, newest first"), rows))
}

fn no_version(rel: &str, name: &str) -> String {
    format!("No version {} of {rel}; history lists them", name.trim())
}

/// What a version is called: its file, without the extension.
fn note_version(v: &crate::notes::history::Version) -> &str {
    v.file.rsplit_once('.').map_or(&v.file, |(stem, _)| stem)
}

/// Put a note's text back to an earlier version. The text it replaces is
/// kept as one.
pub fn note_to_version(cx: &mut Cx, a: &Args) -> Outcome {
    let name = a.need_str("version")?.trim();
    let rel = tools::resolve_note(cx.notes, a.need_str("path")?)?;
    super::organize::allow(cx, Perm::NotesChange)?;
    let versions = cx.notes.versions(&rel).map_err(|e| unread(&e))?;
    let version = versions.iter().find(|v| note_version(v) == name).ok_or_else(|| no_version(&rel, name))?;
    let mut note = cx.notes.open(&rel).map_err(|e| e.to_string())?;
    cx.notes.restore_version(&mut note, version).map_err(|e| failed(&e))?;
    cx.touched.push(rel.clone());
    Ok(format!("Restored {rel} to its version of {name}"))
}

#[cfg(test)]
mod tests {
    use super::super::bridge::{run, run_in_app};
    use super::*;
    use crate::storage::Storage;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    /// A data folder, used through the files or in a window.
    struct World(PathBuf);

    impl World {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("magnetite-restore-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let w = Self(root);
            w.allow(access::everything());
            w
        }

        fn allow(&self, mcp: crate::model::McpSettings) {
            Storage::new(self.0.clone()).save_settings(&crate::model::Settings { mcp, ..Default::default() }).unwrap();
        }

        fn ok(&self, tool: &str, args: Value) -> String {
            run(&self.0, tool, &args).unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
        }

        fn err(&self, tool: &str, args: Value) -> String {
            run(&self.0, tool, &args).expect_err(&args.to_string())
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The names a listing of the trash gives.
    fn keys(list: &str) -> Vec<String> {
        list.lines().filter_map(|l| l.strip_prefix("trash=\"")?.split_once("\":").map(|(k, _)| k.to_owned())).collect()
    }

    /// The version named first (the newest).
    fn newest(list: &str) -> String {
        list.lines().nth(1).and_then(|l| l.split_once(": ")).unwrap_or_else(|| panic!("{list}")).0.to_owned()
    }

    fn id(said: &str) -> i64 {
        said.split_once('#').unwrap().1.split(' ').next().unwrap().parse().unwrap()
    }

    #[test]
    fn deleted_tasks_and_events_come_back_from_the_trash() {
        let w = World::new("trash");
        assert_eq!(w.ok("tasks", json!({"action": "history"})), "No things in the trash\n");
        w.ok("tasks", json!({"action": "add", "list": "Inbox", "items": ["Essay", "Lab", "Quiz"]}));
        w.ok("tasks", json!({"action": "delete", "items": [id(&w.ok("tasks", json!({"action": "list", "query": "Essay"}))), id(&w.ok("tasks", json!({"action": "list", "query": "Lab"})))]}));
        let event = id(&w.ok("calendar", json!({"action": "add", "title": "Practice", "start": "2030-01-02 10:00"})));
        w.ok("calendar", json!({"action": "delete", "id": event}));
        let list = w.ok("tasks", json!({"action": "history"}));
        assert!(list.starts_with("2 things in the trash:\n") && list.contains("Lab \u{b7} Inbox (deleted ") && !list.contains("Practice"), "{list}");
        assert_eq!(keys(&w.ok("tasks", json!({"action": "history", "query": "essay"}))).len(), 1);
        // All of them or none.
        let mut both = keys(&list);
        let mut wrong = both.clone();
        wrong.push("abc".into());
        let e = w.err("tasks", json!({"action": "restore", "items": wrong}));
        assert!(e.starts_with("Item 3: ") && e.contains("Nothing was changed"), "{e}");
        assert_eq!(keys(&w.ok("tasks", json!({"action": "history"}))).len(), 2);
        let said = w.ok("tasks", json!({"action": "restore", "items": both}));
        assert!(said.starts_with("Restored 2 things:\nRestored \u{201c}") && said.contains("to Inbox (#"), "{said}");
        assert!(w.ok("tasks", json!({"action": "list"})).contains("3 "));
        assert_eq!(w.ok("tasks", json!({"action": "history"})), "No things in the trash\n");
        assert!(w.err("tasks", json!({"action": "restore", "trash": both.remove(0)})).contains("no longer in the trash"));
        let key = keys(&w.ok("calendar", json!({"action": "history"}))).remove(0);
        assert!(w.err("tasks", json!({"action": "restore", "trash": key.clone()})).contains("trash"), "each tool has its own");
        w.ok("calendar", json!({"action": "restore", "trash": key}));
        assert!(w.ok("calendar", json!({"action": "list", "query": "Practice"})).contains("Practice"));
    }

    #[test]
    fn a_task_and_an_event_go_back_to_an_earlier_version() {
        let w = World::new("versions");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay", "notes": "Three pages on the causes of the war, with sources"})));
        assert_eq!(w.ok("tasks", json!({"action": "history", "id": task})), format!("#{task} Essay has no earlier versions\n"));
        w.ok("tasks", json!({"action": "update", "id": task, "title": "Poem", "notes": ""}));
        let list = w.ok("tasks", json!({"action": "history", "id": task}));
        assert!(list.starts_with(&format!("1 earlier versions of #{task} Poem, newest first:\n")) && list.contains("Essay (changed after: title, notes)"), "{list}");
        let version = newest(&list);
        assert!(w.ok("tasks", json!({"action": "history", "id": task, "version": version})).contains("causes of the war"));
        let said = w.ok("tasks", json!({"action": "restore", "id": task, "version": version}));
        assert_eq!(said, format!("Restored #{task} Essay to its version of {version}"));
        assert!(w.ok("tasks", json!({"action": "get", "id": task})).contains("causes of the war"));
        // What it replaced can come back too.
        let list = w.ok("tasks", json!({"action": "history", "id": task}));
        assert!(list.contains(": Poem ("), "{list}");

        let event = id(&w.ok("calendar", json!({"action": "add", "title": "Practice", "start": "2030-01-02 10:00", "notes": "Bring the good racket and two bottles of water"})));
        w.ok("calendar", json!({"action": "update", "id": event, "start": "2030-01-03 10:00", "notes": ""}));
        let version = newest(&w.ok("calendar", json!({"action": "history", "id": event})));
        let was = w.ok("calendar", json!({"action": "history", "id": event, "version": version}));
        assert!(was.contains("2030-01-02 10:00-11:00 Practice") && was.contains("\nnotes:\nBring the good racket"), "{was}");
        w.ok("calendar", json!({"action": "restore", "id": event, "version": version}));
        assert!(w.ok("calendar", json!({"action": "list", "query": "racket"})).contains("2030-01-02"));
        for bad in [
            json!({"action": "restore", "id": task}),
            json!({"action": "restore"}),
            json!({"action": "restore", "id": task, "version": "2001-01-01 00:00:00"}),
            json!({"action": "restore", "trash": "1", "id": task, "version": version}),
            json!({"action": "history", "version": version}),
            json!({"action": "history", "id": 9999}),
        ] {
            assert!(run(&w.0, "tasks", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_note_goes_back_to_an_earlier_version_or_comes_back_from_the_trash() {
        let w = World::new("notes");
        let file = |rel: &str| std::fs::read_to_string(w.0.join("Notes database").join(rel));
        w.ok("notes", json!({"action": "create", "path": "School/Essay", "text": "# Essay\nThe first draft of it, with a lot to say\n"}));
        w.ok("notes", json!({"action": "edit", "path": "Essay", "find": "The first draft of it, with a lot to say", "replace": "Gone"}));
        let list = w.ok("notes", json!({"action": "history", "path": "Essay"}));
        assert!(list.starts_with("1 earlier versions of School/Essay.md, newest first:\n") && list.contains(": 2 lines, # Essay"), "{list}");
        let version = newest(&list);
        assert!(w.ok("notes", json!({"action": "history", "path": "Essay", "version": version})).ends_with("(2 lines)\n# Essay\nThe first draft of it, with a lot to say\n"));
        assert_eq!(w.ok("notes", json!({"action": "history", "path": "Essay", "version": version, "limit": 1})).lines().last(), Some("(more: offset=2)"));
        w.ok("notes", json!({"action": "restore", "path": "Essay", "version": version}));
        assert!(file("School/Essay.md").unwrap().contains("first draft"));
        assert!(w.err("notes", json!({"action": "restore", "path": "Essay", "version": "../../x"})).contains("No version"));

        w.ok("notes", json!({"action": "delete", "path": "Essay"}));
        let key = keys(&w.ok("notes", json!({"action": "history", "query": "essay"}))).remove(0);
        assert_eq!(w.ok("notes", json!({"action": "restore", "trash": key})), "Restored School/Essay.md");
        assert!(file("School/Essay.md").is_ok());
        for bad in ["../x", "nope", ".x"] {
            assert!(run(&w.0, "notes", &json!({"action": "restore", "trash": bad})).is_err());
        }
    }

    #[test]
    fn in_the_window_an_open_note_shows_what_was_restored() {
        let w = World::new("window");
        w.ok("notes", json!({"action": "create", "path": "Essay", "text": "# Essay\nThe first draft of it, with a lot to say\n"}));
        w.ok("notes", json!({"action": "edit", "path": "Essay", "find": "The first draft of it, with a lot to say", "replace": "Gone"}));
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Lab"})));
        w.ok("tasks", json!({"action": "delete", "id": task}));
        let mut st = AppState::new(Storage::new(w.0.clone()));
        let inbox = st.store.inbox_id();
        let mine = st.store.add_task(inbox, "Mine");
        st.store.delete_task(mine); // Not saved yet.
        st.open_note = Some(st.notes.open("Essay.md").unwrap());
        let version = newest(&run_in_app(&mut st, "notes", &json!({"action": "history", "path": "Essay"})).unwrap());
        run_in_app(&mut st, "notes", &json!({"action": "restore", "path": "Essay", "version": version})).unwrap();
        assert!(st.open_note.as_ref().unwrap().text.contains("first draft"));
        let key = keys(&run_in_app(&mut st, "tasks", &json!({"action": "history", "query": "lab"})).unwrap()).remove(0);
        run_in_app(&mut st, "tasks", &json!({"action": "restore", "trash": key})).unwrap();
        assert!(st.store.tasks.iter().any(|t| t.title == "Lab") && !st.store.dirty);
        // Undo is for what the call deleted, not for what the user did.
        assert!(st.toasts.iter().any(|t| t.text.starts_with("Assistant: Restored \u{201c}Lab\u{201d} to Inbox") && t.undo.is_empty()));
        assert_eq!(keys(&run_in_app(&mut st, "tasks", &json!({"action": "history"})).unwrap()).len(), 1);
    }

    #[test]
    fn a_trash_that_cannot_be_read_is_not_an_empty_one() {
        let w = World::new("unread");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Lab"})));
        w.ok("tasks", json!({"action": "delete", "id": task}));
        let file = w.0.join(crate::storage::TASKS_DIR).join("trash.jsonl");
        let bytes = std::fs::read(&file).unwrap();
        let mut st = AppState::new(Storage::new(w.0.clone()));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap(); // Opens, but doesn't read.
        for _ in 0..2 {
            assert!(run_in_app(&mut st, "tasks", &json!({"action": "history"})).unwrap_err().contains("can't be read"));
        }
        run_in_app(&mut st, "calendar", &json!({"action": "history"})).unwrap();
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(keys(&run_in_app(&mut st, "tasks", &json!({"action": "history"})).unwrap()).len(), 1);
        // The notes have a trash of their own.
        std::fs::write(w.0.join("Notes database/.trash"), "").unwrap();
        assert!(run_in_app(&mut st, "notes", &json!({"action": "history"})).unwrap_err().contains("can't be read"));
    }

    #[test]
    fn a_version_needs_leave_to_change_and_the_trash_leave_to_add() {
        let w = World::new("perms");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay", "notes": "Three pages on the causes of the war, with sources"})));
        w.ok("tasks", json!({"action": "update", "id": task, "notes": ""}));
        w.ok("notes", json!({"action": "create", "path": "Essay", "text": "The first draft of it, with a lot to say\n"}));
        w.ok("notes", json!({"action": "write", "path": "Essay", "text": "x", "version": version_of(&w.0)}));
        w.ok("notes", json!({"action": "create", "path": "Old", "text": "x"}));
        w.ok("notes", json!({"action": "delete", "path": "Old"}));
        let task_version = newest(&w.ok("tasks", json!({"action": "history", "id": task})));
        let note_version = newest(&w.ok("notes", json!({"action": "history", "path": "Essay"})));
        let key = keys(&w.ok("notes", json!({"action": "history"}))).remove(0);
        w.allow(crate::model::McpSettings { tasks_change: false, notes_change: false, ..access::everything() });
        assert!(w.err("tasks", json!({"action": "restore", "id": task, "version": task_version})).contains("turned off changing tasks"));
        assert!(w.err("notes", json!({"action": "restore", "path": "Essay", "version": note_version})).contains("turned off changing note text"));
        w.ok("notes", json!({"action": "restore", "trash": key}));
        w.allow(crate::model::McpSettings { tasks_add: false, ..access::everything() });
        assert!(w.err("tasks", json!({"action": "restore", "trash": "1"})).contains("turned off adding tasks"));
        w.allow(crate::model::McpSettings { tasks_read: false, ..access::everything() });
        assert!(w.err("tasks", json!({"action": "history"})).contains("turned off seeing tasks"));
    }

    fn version_of(root: &Path) -> String {
        run(root, "notes", &json!({"action": "read", "path": "Essay"})).unwrap().split_once("version ").unwrap().1[..8].to_owned()
    }
}

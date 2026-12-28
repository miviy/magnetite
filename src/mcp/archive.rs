//! `archive`, and what `history` and `restore` do with `archived`: the
//! app's own archive (Settings > Archive), for tasks, lists, events and
//! calendars. It runs on the app's whole state (`manage::call`), and
//! `archive::run` saves each kind of thing itself, so a call is one run.

use std::collections::HashSet;

use serde_json::Value;

use super::access::{self, Perm};
use super::history::query;
use super::organize::named;
use super::tools::{self, Args, Outcome};
use crate::archive::{self, Key, Kind, Row};
use crate::model::Id;
use crate::quickadd::name_eq;
use crate::state::AppState;

/// Whether the call is about the archive.
pub fn handles(args: &Value) -> bool {
    let archived = |v: &Value| v.get("archived").is_some_and(|a| !a.is_null() && *a != Value::Bool(false));
    match args.get("action").and_then(Value::as_str) {
        Some("archive") => true,
        Some("history" | "restore") => archived(args) || args.get("items").and_then(Value::as_array).is_some_and(|all| all.iter().any(archived)),
        _ => false,
    }
}

pub fn call(st: &mut AppState, tool: &str, args: &Value) -> Outcome {
    tools::check_write(tool, args)?;
    let several = tools::items(tool, args)?;
    let numbered = several.is_some();
    let calls = several.unwrap_or_else(|| vec![args.clone()]);
    let fields = if tool == "tasks" { tools::TASK_FIELDS } else { tools::EVENT_FIELDS };
    let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
    let mut picked = Picked::default();
    let mut listed = Vec::new();
    for (i, call) in calls.iter().enumerate() {
        let one = |st: &AppState, picked: &mut Picked| {
            let a = Args::new(call.as_object().ok_or("Arguments must be an object")?, fields)?;
            match action {
                "archive" if tool == "tasks" => tasks(st, &a, picked),
                "archive" => events(st, &a, picked),
                "restore" => {
                    let key = a.str("archived")?.ok_or("Archived things are restored in a call of their own: give archived for each")?;
                    if a.str("trash")?.is_some() || a.int("id")?.is_some() || a.str("version")?.is_some() {
                        return Err("Give archived alone".into());
                    }
                    let hash = u64::from_str_radix(key.trim(), 16).map_err(|_| NO_KEY)?;
                    picked.hashes.push(hash);
                    Ok(())
                }
                _ => Err(String::new()),
            }
        };
        let done = if action == "history" {
            let a = Args::new(call.as_object().ok_or("Arguments must be an object")?, fields)?;
            list(st, tool, &a).map(|text| listed.push(text))
        } else {
            one(st, &mut picked)
        };
        done.map_err(|e| if numbered { format!("Item {}: {e}{}", i + 1, if action == "history" { "" } else { ". Nothing was changed" }) } else { e })?;
    }
    match action {
        "history" => Ok(listed.join("\n")),
        "archive" => put_away(st, picked),
        _ => bring_back(st, tool, &picked.hashes),
    }
}

const NO_KEY: &str = "Nothing in the archive has that name; history with archived=true lists what is there";

#[derive(Default)]
struct Picked {
    keys: Vec<Key>,
    /// What each part of the call takes, for the answer.
    said: Vec<String>,
    hashes: Vec<u64>,
}

impl Picked {
    fn add(&mut self, key: Key, what: String) {
        if !self.keys.contains(&key) {
            self.keys.push(key);
            self.said.push(what);
        }
    }
}

fn tasks(st: &AppState, a: &Args, picked: &mut Picked) -> Result<(), String> {
    let id = a.int("id")?.is_some().then(|| a.id()).transpose()?;
    let finished = match a.str("show")? {
        None => false,
        Some("done") => true,
        Some(_) => return Err("archive takes show=done, for finished tasks, or none".into()),
    };
    if let Some(id) = id {
        if finished || a.str("list")?.is_some() || a.str("folder")?.is_some() {
            return Err("Give id, or a list, or show=done, with a list for only its finished tasks".into());
        }
        let t = st.store.task(id).ok_or_else(|| tools::no_task(id))?;
        picked.add(Key::Active(Kind::Tasks, id), format!("#{id} {}", t.title));
        return Ok(());
    }
    let place = tools::find_place(&st.store, a, None)?;
    if finished {
        let whole = a.str("folder")?.is_none() && place.is_some_and(|p| p.folder.is_none());
        let ids: Vec<Id> = st.store.tasks.iter()
            .filter(|t| t.is_done() && place.is_none_or(|p| t.list == p.list && (whole || t.folder == p.folder)))
            .map(|t| t.id).collect();
        if ids.is_empty() {
            return Err("There are no finished tasks there".into());
        }
        let n = ids.len();
        let have: HashSet<Id> = picked.keys.iter().filter_map(|k| if let Key::Active(Kind::Tasks, id) = k { Some(*id) } else { None }).collect();
        picked.keys.extend(ids.into_iter().filter(|id| !have.contains(id)).map(|id| Key::Active(Kind::Tasks, id)));
        let of = place.map(|p| format!(" of {}", st.store.place_name(p))).unwrap_or_default();
        picked.said.push(format!("{n} finished {}{of}", if n == 1 { "task" } else { "tasks" }));
        return Ok(());
    }
    let place = place.ok_or("Say what to archive: id, list, or show=done for finished tasks")?;
    let list = st.store.list(place.list).ok_or("No such list")?;
    // The start of a name is enough to put a task somewhere, not to clear a list away.
    let given = a.str("list")?.unwrap_or_default().trim();
    let in_group = given.to_lowercase().ends_with(&format!("/{}", list.name.trim().to_lowercase()));
    if place.folder.is_none() && !name_eq(&list.name, given) && !in_group {
        return Err(format!("No list \u{201c}{given}\u{201d}; the closest is {}", list.name));
    }
    if !in_group && st.store.lists.iter().filter(|l| name_eq(&l.name, given)).count() > 1 {
        return Err(format!("There are several lists called {}; name it as Group/List", list.name));
    }
    if place.folder.is_some() || a.str("folder")?.is_some() {
        return Err("A folder can't be archived by itself: give its list, the ids of its tasks, or show=done with it".into());
    }
    let n = st.store.tasks.iter().filter(|t| t.list == list.id).count();
    picked.add(Key::Active(Kind::Lists, list.id), format!("the list {} with {n} {}", list.name, if n == 1 { "task" } else { "tasks" }));
    Ok(())
}

fn events(st: &AppState, a: &Args, picked: &mut Picked) -> Result<(), String> {
    match (a.int("id")?, a.str("calendar")?) {
        (Some(_), None) => {
            let id = a.id()?;
            let e = st.events.event(id).ok_or_else(|| format!("No event #{id}"))?;
            if st.events.is_read_only(e.calendar) {
                return Err("Its calendar is a subscribed one, which can only be archived whole".into());
            }
            let all = if e.repeat.is_some() { " (every occurrence)" } else { "" };
            picked.add(Key::Active(Kind::Events, id), format!("#{id} {}{all}", e.title));
        }
        (None, Some(name)) => {
            let id = named(st.events.calendars.iter().map(|c| (c.id, c.name.as_str())), name, "calendars")?;
            let c = id.and_then(|id| st.events.calendar(id)).ok_or_else(|| format!("No calendar \u{201c}{}\u{201d}", name.trim()))?;
            let n = st.events.events.iter().filter(|e| e.calendar == c.id).count();
            picked.add(Key::Active(Kind::Calendars, c.id), format!("the calendar {} with {n} {}", c.name, if n == 1 { "event" } else { "events" }));
        }
        _ => return Err("Say what to archive: id or calendar".into()),
    }
    Ok(())
}

/// Several in lines of their own, under a first line that the window shows.
fn told(verb: &str, said: &[String]) -> String {
    match said {
        [one] => format!("{verb} {one}"),
        _ => format!("{verb} {} things:\n{}", said.len(), said.join("\n")),
    }
}

fn put_away(st: &mut AppState, picked: Picked) -> Outcome {
    let report = archive::run(st, &picked.keys, false, false);
    if report.moved == 0 {
        return Err(format!("Couldn't archive it: {}", report.warnings.join("\n")));
    }
    let mut out = if report.moved < picked.keys.len() {
        // Tasks and lists (or events and calendars) are saved one after the other.
        format!("Archived {} of {} things; history with archived=true shows which", report.moved, picked.keys.len())
    } else {
        told("Archived", &picked.said)
    };
    for w in &report.warnings {
        out.push('\n');
        out.push_str(w);
    }
    Ok(out)
}

fn kinds(tool: &str) -> [Kind; 2] {
    if tool == "tasks" { [Kind::Lists, Kind::Tasks] } else { [Kind::Calendars, Kind::Events] }
}

fn hash(row: &Row) -> Option<u64> {
    if let Key::Record(_, _, hash) = row.key { Some(hash) } else { None }
}

fn bring_back(st: &mut AppState, tool: &str, hashes: &[u64]) -> Outcome {
    let perm = if tool == "tasks" { Perm::TasksArchive } else { Perm::CalendarArchive };
    access::require(&st.settings.mcp, perm).map_err(|r| r.message())?;
    let (rows, _) = archive::archived(st, &kinds(tool));
    let mut wanted: Vec<&Row> = Vec::new();
    for h in hashes {
        let row = rows.iter().find(|r| hash(r) == Some(*h)).ok_or(NO_KEY)?;
        if !wanted.iter().any(|w| w.key == row.key) {
            wanted.push(row);
        }
    }
    let mut before: HashSet<Id> = st.events.events.iter().map(|e| e.id).collect();
    let keys: Vec<Key> = wanted.iter().map(|r| r.key.clone()).collect();
    let report = archive::run(st, &keys, true, false);
    if report.moved == 0 {
        return Err(format!("Couldn't restore it: {}", report.warnings.join("\n")));
    }
    let mut out = if report.moved < keys.len() {
        format!("Restored {} of {} things; history with archived=true shows what is left", report.moved, keys.len())
    } else {
        let said: Vec<String> = wanted.iter().map(|r| match r.key.kind() {
            Kind::Lists => format!("the list {} with {}", r.title, r.detail),
            Kind::Calendars => format!("the calendar {}", r.title),
            Kind::Tasks => {
                let id = st.store.tasks.iter().find(|t| t.restored_from.is_some() && t.restored_from == hash(r)).map(|t| t.id);
                id.map_or_else(|| r.title.clone(), |id| format!("#{id} {}", r.title))
            }
            _ => {
                let id = st.events.events.iter().find(|e| e.title == r.title && !before.contains(&e.id)).map(|e| e.id);
                // Another of the same name is the next one.
                before.extend(id);
                id.map_or_else(|| r.title.clone(), |id| format!("#{id} {}", r.title))
            }
        }).collect();
        told("Restored", &said)
    };
    for w in &report.warnings {
        out.push('\n');
        out.push_str(w);
    }
    Ok(out)
}

fn list(st: &AppState, tool: &str, a: &Args) -> Outcome {
    if a.bool("archived")? != Some(true) {
        return Err("archived is true or not given in history".into());
    }
    if a.int("id")?.is_some() || a.str("version")?.is_some() {
        return Err("archived lists the archive; it doesn't go with id or version".into());
    }
    let wanted = query(a)?;
    let (rows, report) = archive::archived(st, &kinds(tool));
    let found: Vec<&Row> = rows.iter().filter(|r| wanted(&format!("{} {}", r.title, r.detail))).collect();
    let (limit, offset) = tools::rows(a)?;
    let lines = found.iter().skip(offset).take(limit).map(|r| {
        let what = match r.key.kind() {
            Kind::Lists => "list, ",
            Kind::Calendars => "calendar, ",
            _ => "",
        };
        let done = if r.reopen { ", done" } else { "" };
        format!("archived=\"{:x}\": {} ({what}{}{done})", hash(r).unwrap_or_default(), r.title, r.detail)
    });
    let mut out = tools::page(found.len(), offset, "archived things", lines);
    for w in report.warnings {
        out.push_str(&w);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::access;
    use super::super::bridge::{run, run_in_app};
    use super::super::tools::tests_support::{id, World};
    use super::*;
    use crate::model::McpSettings;
    use serde_json::json;

    fn keys(list: &str) -> Vec<String> {
        list.lines().filter_map(|l| l.strip_prefix("archived=\"")?.split_once('"').map(|(k, _)| k.to_owned())).collect()
    }

    #[test]
    fn tasks_and_lists_go_to_the_archive_and_come_back_with_their_plan() {
        let w = World::new("archive-tasks");
        w.ok("tasks", json!({"action": "organize", "list": "School/Labs"}));
        let essay = id(&w.ok("tasks", json!({"action": "add", "title": "Essay", "list": "School", "plan": "2030-01-02"})));
        let lab = id(&w.ok("tasks", json!({"action": "add", "title": "Lab", "list": "School/Labs", "status": "done"})));
        let milk = id(&w.ok("tasks", json!({"action": "add", "title": "Milk", "status": "done", "list": "Inbox"})));
        assert_eq!(w.ok("tasks", json!({"action": "history", "archived": true})), "No archived things\n");
        // Nothing is archived by half a name, by a folder, or without saying what.
        assert!(w.err("tasks", json!({"action": "archive", "list": "Sch"})).contains("the closest is School"));
        assert!(w.err("tasks", json!({"action": "archive", "list": "School/Labs"})).contains("by itself"));
        assert!(w.err("tasks", json!({"action": "archive"})).starts_with("Say what"));
        assert!(w.err("tasks", json!({"action": "archive", "id": essay, "list": "School"})).starts_with("Give id"));
        let e = w.err("tasks", json!({"action": "archive", "items": [essay, 999_999]}));
        assert!(e.starts_with("Item 2: No task") && e.ends_with("Nothing was changed"), "{e}");

        let said = w.ok("tasks", json!({"action": "archive", "id": essay}));
        assert_eq!(said, format!("Archived #{essay} Essay"));
        assert!(!w.ok("tasks", json!({"action": "list", "plan": "2030-01-02"})).contains("Essay"));
        let list = w.ok("tasks", json!({"action": "history", "archived": true}));
        assert!(list.starts_with("1 archived things:") && list.contains("Essay (School)"), "{list}");
        let back = w.ok("tasks", json!({"action": "restore", "archived": keys(&list)[0]}));
        assert_eq!(back, format!("Restored #{essay} Essay"));
        assert!(w.ok("tasks", json!({"action": "list", "plan": "2030-01-02"})).contains("Essay"), "its place in the plan came back");
        assert!(w.err("tasks", json!({"action": "restore", "archived": keys(&list)[0]})).starts_with("Nothing in the archive"));

        // Finished ones only, of a folder and then everywhere.
        assert_eq!(w.ok("tasks", json!({"action": "archive", "show": "done", "list": "School/Labs"})), "Archived 1 finished task of School / Labs");
        assert_eq!(w.ok("tasks", json!({"action": "archive", "show": "done"})), "Archived 1 finished task");
        assert!(w.err("tasks", json!({"action": "archive", "show": "done"})).contains("no finished tasks"));
        let list = w.ok("tasks", json!({"action": "history", "archived": true}));
        assert!(list.contains("Lab (School, done)") && list.contains("Milk (Inbox, done)"), "{list}");
        let both: Vec<Value> = keys(&list).into_iter().map(|k| json!({"archived": k})).collect();
        let back = w.ok("tasks", json!({"action": "restore", "items": both}));
        assert!(back.starts_with("Restored 2 things:\n") && back.contains(&format!("#{lab} Lab")) && back.contains(&format!("#{milk} Milk")), "{back}");

        // A list goes with what is in it, and an unknown one goes nowhere.
        assert_eq!(w.ok("tasks", json!({"action": "archive", "items": ["School", milk]})).lines().next(), Some("Archived 2 things:"));
        assert!(!w.ok("tasks", json!({"action": "lists"})).contains("School"));
        let list = w.ok("tasks", json!({"action": "history", "archived": true, "query": "school"}));
        assert_eq!(w.ok("tasks", json!({"action": "restore", "archived": keys(&list)[0]})), "Restored the list School with 2 tasks");
        assert!(w.ok("tasks", json!({"action": "get", "id": essay})).contains("planned"));
        // The trash is another place, asked for in another call.
        assert!(w.err("tasks", json!({"action": "restore", "items": [{"archived": "1"}, {"trash": "2"}]})).starts_with("Item 2: "));
    }

    #[test]
    fn an_unreadable_plan_stops_archiving_instead_of_being_replaced() {
        let w = World::new("archive-plan");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay", "plan": "2030-01-02"})));
        let plan = crate::storage::Storage::new(w.0.clone()).plan_path();
        std::fs::write(&plan, "{ not json").unwrap();
        assert!(w.err("tasks", json!({"action": "archive", "id": task})).contains("plan.json"));
        assert_eq!(std::fs::read_to_string(&plan).unwrap(), "{ not json");
        assert!(w.ok("tasks", json!({"action": "list"})).contains("Essay"));
    }

    #[test]
    fn events_of_one_name_come_back_with_their_own_numbers() {
        let w = World::new("archive-twins");
        let add = |day: &str| id(&w.ok("calendar", json!({"action": "add", "title": "Quiz", "start": day})));
        let ids = [add("2030-01-02 10:00"), add("2030-01-09 10:00")];
        w.ok("calendar", json!({"action": "archive", "items": ids}));
        let list = w.ok("calendar", json!({"action": "history", "archived": true}));
        let keys: Vec<&str> = list.split("archived=\"").skip(1).map(|s| s.split('"').next().unwrap()).collect();
        let items: Vec<_> = keys.iter().map(|k| json!({"archived": k})).collect();
        let said = w.ok("calendar", json!({"action": "restore", "items": items}));
        assert!(ids.iter().all(|id| said.contains(&format!("#{id} Quiz"))), "{said}");
    }

    #[test]
    fn events_and_calendars_go_to_the_archive_and_come_back() {
        let w = World::new("archive-events");
        let quiz = id(&w.ok("calendar", json!({"action": "add", "title": "Quiz", "start": "2030-01-02 10:00"})));
        w.ok("calendar", json!({"action": "organize", "calendar": "School"}));
        w.ok("calendar", json!({"action": "add", "title": "Exam", "start": "2030-01-03 10:00", "calendar": "School"}));
        let said = w.ok("calendar", json!({"action": "archive", "items": [quiz, "School"]}));
        assert!(said.contains(&format!("#{quiz} Quiz")) && said.contains("the calendar School with 1 event"), "{said}");
        let day = json!({"action": "list", "from": "2030-01-01"});
        assert!(!w.ok("calendar", day.clone()).contains("Exam"));
        let list = w.ok("calendar", json!({"action": "history", "archived": true}));
        let both: Vec<Value> = keys(&list).into_iter().map(|k| json!({"archived": k})).collect();
        assert_eq!(both.len(), 2, "{list}");
        w.ok("calendar", json!({"action": "restore", "items": both}));
        let shown = w.ok("calendar", day);
        assert!(shown.contains("Quiz") && shown.contains("Exam"), "{shown}");
    }

    #[test]
    fn the_archive_has_its_own_permission() {
        let w = World::new("archive-allowed");
        let task = id(&w.ok("tasks", json!({"action": "add", "title": "Essay"})));
        w.ok("tasks", json!({"action": "archive", "id": task}));
        let key = keys(&w.ok("tasks", json!({"action": "history", "archived": true}))).remove(0);
        w.allow(McpSettings { tasks_archive: false, ..access::everything() });
        assert!(w.err("tasks", json!({"action": "archive", "show": "done"})).contains("archiving tasks"));
        assert!(w.err("tasks", json!({"action": "restore", "archived": key})).contains("archiving tasks"));
        w.allow(access::recommended());
        assert!(w.err("calendar", json!({"action": "archive", "id": 1})).contains("archiving events"));
        w.ok("tasks", json!({"action": "restore", "archived": key}));
    }

    #[test]
    fn in_the_window_archiving_lets_go_of_what_showed_it() {
        let w = World::new("archive-window");
        run(&w.0, "tasks", &json!({"action": "add", "title": "Essay"})).unwrap();
        let mut st = w.window();
        let task = st.store.tasks[0].id;
        st.reminder_alerts.push(task);
        st.selected_task = Some(task);
        run_in_app(&mut st, "tasks", &json!({"action": "archive", "id": task})).unwrap();
        assert!(st.store.tasks.is_empty() && st.reminder_alerts.is_empty() && st.selected_task.is_none());
        assert!(st.toasts.iter().any(|t| t.text.contains("Assistant: Archived Essay")));
        let said = run_in_app(&mut st, "tasks", &json!({"action": "history", "archived": true})).unwrap();
        run_in_app(&mut st, "tasks", &json!({"action": "restore", "archived": keys(&said)[0]})).unwrap();
        assert_eq!(st.store.tasks[0].id, task);
    }
}
